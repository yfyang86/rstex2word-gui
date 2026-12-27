//! The tex-copilot agent — a compact port of `app/agent.py`: a tool loop over
//! the project (list/read/search/outline/check) that proposes edits as
//! reviewable changes; nothing is written until the user applies them.

use std::collections::BTreeMap;

use serde_json::{json, Value};

use crate::db::Database;
use crate::projects::ProjectStore;

/// The agent uses the live connection (SQLite is single-connection here).
fn shallow_db(db: &Database) -> Database {
    Database {
        conn: db.conn.clone(),
    }
}

pub fn tool_specs() -> Vec<Value> {
    vec![
        json!({
            "type": "function",
            "function": {
                "name": "list_files",
                "description": "List the project's files with sizes and roles.",
                "parameters": { "type": "object", "properties": {} },
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "read_file",
                "description": "Read a text file's content (binary files are refused).",
                "parameters": { "type": "object", "properties": { "path": { "type": "string" } }, "required": ["path"] },
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "search",
                "description": "Search all text files for a regular expression; returns path:line matches.",
                "parameters": { "type": "object", "properties": { "pattern": { "type": "string" } }, "required": ["pattern"] },
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "outline",
                "description": "The sections, floats and equations of a file (or the main file).",
                "parameters": { "type": "object", "properties": { "path": { "type": "string" } } },
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "check",
                "description": "Convert the project and return the report (warnings, errors, math coverage).",
                "parameters": { "type": "object", "properties": {} },
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "edit_file",
                "description": "Propose replacing a file's content. The change is staged for user review, not written yet.",
                "parameters": { "type": "object", "properties": { "path": { "type": "string" }, "content": { "type": "string" } }, "required": ["path", "content"] },
            }
        }),
    ]
}

fn outline_of(content: &str) -> Value {
    // reuse the engine-side scanner via the preview outline? keep it light:
    // headings, floats, equations by line
    let mut items = Vec::new();
    let re = fancy_regex::Regex::new(r"\\(part|chapter|section|subsection|subsubsection|paragraph|subparagraph)\*?\s*(?:\[[^\]]*\])?\{([^}]*)\}").unwrap();
    for (i, line) in content.lines().enumerate() {
        if let Ok(Some(m)) = re.captures(line) {
            items.push(json!({ "type": "heading", "level": m.get(1).map(|g| g.as_str()).unwrap_or(""), "text": m.get(2).map(|g| g.as_str()).unwrap_or(""), "line": i + 1 }));
        } else if line.contains("\\begin{figure}") {
            items.push(json!({ "type": "figure", "line": i + 1 }));
        } else if line.contains("\\begin{table}") {
            items.push(json!({ "type": "table", "line": i + 1 }));
        } else if line.contains("\\begin{equation}") || line.contains("\\begin{align}") {
            items.push(json!({ "type": "equation", "line": i + 1 }));
        }
    }
    Value::Array(items)
}

struct AgentCtx {
    files: BTreeMap<String, String>,
    main: String,
    changes: Vec<Value>, // staged: {path, content, base}
}

fn run_tool(ctx: &mut AgentCtx, name: &str, args: &Value) -> Result<String, String> {
    match name {
        "list_files" => Ok(ctx
            .files
            .iter()
            .map(|(p, c)| {
                format!(
                    "{p}\t{} bytes\t{}",
                    c.len(),
                    if p.as_str() == ctx.main { "main" } else { "" }
                )
            })
            .collect::<Vec<_>>()
            .join("\n")),
        "read_file" => {
            let path = args["path"].as_str().unwrap_or("");
            match ctx.files.get(path) {
                Some(c) => Ok(c.clone()),
                None => Err(format!("no file {path}")),
            }
        }
        "search" => {
            let pattern = args["pattern"].as_str().unwrap_or("");
            let re = fancy_regex::Regex::new(pattern).map_err(|e| format!("bad pattern: {e}"))?;
            let mut hits = Vec::new();
            for (p, c) in &ctx.files {
                for (i, line) in c.lines().enumerate() {
                    if re.is_match(line).unwrap_or(false) {
                        hits.push(format!("{p}:{}: {}", i + 1, line.trim()));
                        if hits.len() >= 50 {
                            break;
                        }
                    }
                }
            }
            Ok(if hits.is_empty() {
                "no matches".into()
            } else {
                hits.join("\n")
            })
        }
        "outline" => {
            let path = args["path"].as_str().unwrap_or(&ctx.main).to_string();
            match ctx.files.get(&path) {
                Some(c) => Ok(serde_json::to_string(&outline_of(c)).unwrap()),
                None => Err(format!("no file {path}")),
            }
        }
        "check" => {
            let assets = BTreeMap::new();
            match crate::service::convert_project(
                &ctx.files,
                &ctx.main,
                &crate::service::ConvertOptions::default(),
                &assets,
            ) {
                Ok((_docx, report)) => Ok(report.to_string()),
                Err(e) => Ok(format!("conversion failed: {e}")),
            }
        }
        "edit_file" => {
            let path = args["path"].as_str().unwrap_or("").to_string();
            let content = args["content"].as_str().unwrap_or("").to_string();
            if !ctx.files.contains_key(&path) {
                return Err(format!("no file {path}"));
            }
            let base = ctx.files[&path].clone();
            ctx.files.insert(path.clone(), content.clone());
            ctx.changes
                .push(json!({ "path": path, "content": content, "base": base }));
            Ok("staged (the user reviews it before anything is written)".into())
        }
        _ => Err(format!("unknown tool {name}")),
    }
}

/// Run one agent turn over the project; persists events into the conversation.
/// Returns the SSE event batch.
pub fn agent_turn(
    app: &crate::App,
    cid: &str,
    body: &Value,
) -> Result<Vec<Value>, crate::router::ApiError> {
    let db = &app.db;
    let chat = crate::chat::ChatStore { db };
    let Some(conv) = chat.conversation(cid) else {
        return Err(crate::router::ApiError::not_found("conversation"));
    };
    let pid = conv["project_id"].as_str().unwrap_or("").to_string();
    if !app.workspace.exists(&pid) {
        return Err(crate::router::ApiError::not_found("project"));
    }
    let st = ProjectStore::new(std::sync::Arc::new(shallow_db(db)));
    let project = st
        .meta(&pid)
        .ok_or_else(|| crate::router::ApiError::not_found("project"))?;
    let mut ctx = AgentCtx {
        files: app
            .workspace
            .file_map(&pid)
            .ok_or_else(|| crate::router::ApiError::not_found("project"))?,
        main: project["main_path"]
            .as_str()
            .unwrap_or("main.tex")
            .to_string(),
        changes: Vec::new(),
    };

    let content = body.get("content").and_then(Value::as_str).unwrap_or("");
    let user_msg = chat.add_message(
        cid,
        "user",
        content,
        body.get("skill").and_then(Value::as_str),
        None,
        None,
    );
    let events: Vec<Value> = Vec::new();

    let provider_store = crate::llmcore::ProviderStore { db };
    let (default_name, _) = crate::llmcore::defaults(db);
    let pname = body
        .get("provider")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or(default_name)
        .or_else(|| provider_store.list().first().map(|p| p.name.clone()));
    let Some(pname) = pname else {
        return Err(crate::router::ApiError::new(
            422,
            "no LLM provider is configured — add one in Assistant settings",
        ));
    };
    let provider = provider_store
        .get(&pname)
        .filter(|p| p.enabled && p.tools)
        .ok_or_else(|| {
            crate::router::ApiError::new(422, format!("{pname} does not support tools"))
        })?;

    let settings = crate::llmcore::assistant_settings(db);
    let max_steps = settings["max_steps"].as_u64().unwrap_or(24).clamp(1, 64) as usize;
    let memory = st.get_memory(&pid).unwrap_or_default();
    let skills = crate::llmcore::SkillStore { db };
    let skill = body
        .get("skill")
        .and_then(Value::as_str)
        .and_then(|s| skills.resolve(s));
    let instruction = format!(
        "{}{}",
        skill
            .as_ref()
            .map(|s| crate::llmcore::render_skill_body(
                s["prompt"].as_str().unwrap_or(""),
                "",
                Some(content),
                "",
                &ctx.main,
                ""
            ))
            .unwrap_or_default(),
        if skill.is_some() {
            String::new()
        } else {
            content.to_string()
        }
    );

    let summary = chat.summary(cid);
    let system = crate::llmcore::system_prompt(
        if memory.is_empty() {
            None
        } else {
            Some(memory.as_str())
        },
        if summary.is_empty() {
            None
        } else {
            Some(summary.as_str())
        },
    );
    let system = format!(
        "{system}\n\nYou can use tools to inspect and edit the project. Edits are staged for user review. Extra instructions: {}",
        settings["instructions"].as_str().unwrap_or("")
    );

    let mut history: Vec<Value> = chat
        .branch_messages(cid, Some(user_msg["id"].as_str().unwrap_or("")))
        .iter()
        .map(|m| json!({ "role": m["role"], "content": m["content"] }))
        .collect();
    // the last entry is the fresh user message; fold instruction text in
    if let Some(last) = history.last_mut() {
        last["content"] = Value::String(instruction.clone());
    }

    let tools = tool_specs();
    let mut all_changes: Vec<Value> = Vec::new();
    let mut final_text = String::new();
    for _ in 0..max_steps {
        let (text, calls) = crate::llmcore::complete_with_tools(
            &provider,
            &system,
            &history,
            &tools,
            4096,
            body.get("model").and_then(Value::as_str),
        )
        .map_err(|e| crate::router::ApiError::new(502, e))?;
        if let Some(t) = text.clone() {
            final_text = t;
        }
        if calls.is_empty() {
            break;
        }
        let mut results: Vec<String> = Vec::new();
        for (name, args) in &calls {
            let r = run_tool(&mut ctx, name, args).unwrap_or_else(|e| format!("error: {e}"));
            results.push(r);
        }
        // record staged edits from this step
        for ch in ctx.changes.drain(..) {
            all_changes.push(ch);
        }
        if provider.ptype == "claude" {
            crate::llmcore::push_tool_exchange_claude(&mut history, &calls, &results);
        } else {
            crate::llmcore::push_tool_exchange(&mut history, &calls, &results);
        }
    }

    let meta = json!({ "changes": all_changes, "provider": provider.name });
    let asst = chat.add_message(
        cid,
        "assistant",
        &final_text,
        body.get("skill").and_then(Value::as_str),
        user_msg["id"].as_str(),
        Some(&meta),
    );
    let mut out = vec![json!({ "delta": final_text })];
    out.push(json!({
        "done": true,
        "reply": final_text,
        "message": asst,
        "changes": meta["changes"],
        "conversation": chat.conversation(cid).unwrap_or(Value::Null),
    }));
    Ok(events.into_iter().chain(out.into_iter()).collect())
}

/// Apply or reject a message's staged changes.
pub fn apply_changes(
    app: &crate::App,
    cid: &str,
    mid: &str,
    action: &str,
    paths: Option<&[String]>,
) -> Result<Value, crate::router::ApiError> {
    let db = &app.db;
    let chat = crate::chat::ChatStore { db };
    let msgs = chat.all_messages(cid);
    let Some(m) = msgs.iter().find(|m| m["id"] == mid) else {
        return Err(crate::router::ApiError::not_found("message"));
    };
    let changes = m["meta"]["changes"].as_array().cloned().unwrap_or_default();
    let pid = chat
        .conversation(cid)
        .and_then(|c| c["project_id"].as_str().map(str::to_string))
        .unwrap_or_default();
    let mut written = Vec::new();
    let mut remaining = Vec::new();
    for ch in changes {
        let path = ch["path"].as_str().unwrap_or("").to_string();
        if let Some(want) = paths {
            if !want.iter().any(|p| *p == path) {
                remaining.push(ch);
                continue;
            }
        }
        if action == "apply" {
            let content = ch["content"].as_str().unwrap_or("");
            if !app.workspace.write_text(&pid, &path, content) {
                return Err(crate::router::ApiError::not_found("project"));
            }
            written.push(path);
        }
        // rejected (or applied) changes leave the staged set
    }
    if !written.is_empty() {
        // applying assistant edits is an explicit user action: persist now
        app.workspace.flush(&pid);
    }
    Ok(json!({ "changes": remaining, "written": written }))
}
