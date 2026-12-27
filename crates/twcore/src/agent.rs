//! The tex-copilot agent — a compact port of `app/agent.py`: a tool loop over
//! the project (list/read/search/outline/check) that proposes edits as
//! reviewable changes; nothing is written until the user applies them.

use std::collections::BTreeMap;

use serde_json::{json, Value};
use tex2word_backend::tikz::DRAWING_ENVS;

use crate::db::Database;
use crate::projects::ProjectStore;
use crate::router::ApiError;

/// Room for `edit_file` to carry a whole file.
const MAX_REPLY_TOKENS: u32 = 8192;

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
    /// The project's text files, with this turn's staged edits applied.
    files: BTreeMap<String, String>,
    main: String,
    /// One staged change per path: {path, before, after, status}.
    changes: Vec<Value>,
    /// Chat mode reads only.
    read_only: bool,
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
            'files: for (p, c) in &ctx.files {
                for (i, line) in c.lines().enumerate() {
                    if re.is_match(line).unwrap_or(false) {
                        hits.push(format!("{p}:{}: {}", i + 1, line.trim()));
                        if hits.len() >= 50 {
                            break 'files;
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
        "check" => check(ctx),
        "edit_file" if !ctx.read_only => {
            let path = args["path"]
                .as_str()
                .ok_or("edit_file needs a string \"path\"; nothing was staged")?;
            crate::safepath::check(path)?;
            let content = args["content"].as_str().ok_or(
                "edit_file needs the file's whole new text in a string \"content\"; nothing was staged",
            )?;
            let Some(current) = ctx.files.get_mut(path) else {
                return Err(format!("no file {path}"));
            };
            match ctx.changes.iter_mut().find(|c| c["path"] == path) {
                Some(change) => change["after"] = content.into(),
                None => ctx.changes.push(json!({
                    "path": path, "before": current.clone(),
                    "after": content, "status": "pending",
                })),
            }
            *current = content.to_string();
            Ok("staged (the user reviews it before anything is written)".into())
        }
        _ => Err(format!("unknown tool {name}")),
    }
}

/// Convert the project for the model. Converting compiles drawing code with
/// the local TeX engines, so while edits await approval the drawings are left
/// out; nothing the user has not seen gets compiled.
fn check(ctx: &AgentCtx) -> Result<String, String> {
    let mut files = ctx.files.clone();
    let mut left_out = false;
    if !ctx.changes.is_empty() {
        // PostScript and PDF are run by the rasteriser: use the approved text
        for c in &ctx.changes {
            let path = c["path"].as_str().unwrap_or("");
            let lower = path.to_ascii_lowercase();
            if [".eps", ".ps", ".pdf"].iter().any(|e| lower.ends_with(e)) {
                files.insert(path.into(), c["before"].as_str().unwrap_or("").into());
            }
        }
        for text in files.values_mut() {
            for env in DRAWING_ENVS {
                let begin = format!("\\begin{{{env}}}");
                if text.contains(&begin) {
                    left_out = true;
                    *text = text
                        .replace(&begin, "\\begin{twnodraw}")
                        .replace(&format!("\\end{{{env}}}"), "\\end{twnodraw}");
                }
            }
        }
        // a macro can still spell a drawing environment: ask the parser
        if parses_a_drawing(&files, &ctx.main)? {
            return Ok(
                "check skipped: the staged edits reach drawing code that would be \
                       compiled, which needs the user to apply them first"
                    .into(),
            );
        }
    }
    let assets = BTreeMap::new();
    Ok(
        match crate::service::convert_project(
            &files,
            &ctx.main,
            &crate::service::ConvertOptions::default(),
            &assets,
        ) {
            Ok((_docx, mut report)) => {
                if left_out {
                    report["note"] =
                        "drawings were left out: they are not compiled before the user applies the edits"
                            .into();
                }
                report.to_string()
            }
            Err(e) => format!("conversion failed: {e}"),
        },
    )
}

/// Whether the parsed document holds drawing source (which the writer would
/// compile). Parsing alone runs no external tool.
fn parses_a_drawing(files: &BTreeMap<String, String>, main: &str) -> Result<bool, String> {
    let Some(source) = files.get(main) else {
        return Ok(false);
    };
    // the converter's confinement rule: parsing opens whatever `\input` names
    crate::service::check_project_sources(files, &BTreeMap::new(), main)
        .map_err(|e| format!("conversion failed: {e}"))?;
    let dir = std::env::temp_dir().join(format!("tw-agent-{}", crate::db::new_id()));
    let parsed = (|| {
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        for (path, text) in files {
            crate::safepath::check(path)?;
            let dest = dir.join(path);
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            std::fs::write(dest, text).map_err(|e| e.to_string())?;
        }
        tex2word_frontend::parser::parse_document(source, &dir.display().to_string(), None)
            .map_err(|e| format!("conversion failed: {e}"))
    })();
    let _ = std::fs::remove_dir_all(&dir);
    let (document, _) = parsed?;
    let dump = format!("{document:?}");
    Ok(DRAWING_ENVS
        .iter()
        .any(|env| dump.contains(&format!("begin{{{env}}}"))))
}

/// The one-line outcome the SPA shows beside a tool step.
fn step_summary(name: &str, args: &Value, result: &Result<String, String>) -> String {
    let text = match result {
        Err(e) => e.clone(),
        Ok(out) => match name {
            "read_file" | "edit_file" | "outline" => args["path"].as_str().unwrap_or("").into(),
            "search" => args["pattern"].as_str().unwrap_or("").into(),
            "check" => match serde_json::from_str::<Value>(out) {
                Ok(r) => format!(
                    "{} warning(s), {} error(s)",
                    r["counts"]["warnings"], r["counts"]["errors"]
                ),
                Err(_) => out.clone(),
            },
            _ => String::new(),
        },
    };
    text.chars().take(160).collect()
}

/// The message to the model: what the user typed (through the skill's
/// template) plus what they were looking at.
fn instruction_for(
    ctx: &AgentCtx,
    body: &Value,
    skill: Option<&Value>,
    content: &str,
    with_contents: bool,
) -> String {
    let active = body
        .get("active_file")
        .and_then(Value::as_str)
        .filter(|p| ctx.files.contains_key(*p));
    let file = active.unwrap_or(&ctx.main);
    let selection = body
        .get("selection")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty());
    let mut out = match skill {
        None => content.to_string(),
        Some(s) => {
            let prompt = s["prompt"].as_str().unwrap_or("");
            let target = match selection {
                Some(_) => "the selected text".to_string(),
                None => format!("the file {file}"),
            };
            let source = selection
                .or_else(|| ctx.files.get(file).map(String::as_str))
                .unwrap_or("");
            let mut text =
                crate::llmcore::render_skill_body(prompt, source, Some(content), "", file, &target);
            if !prompt.contains("{input}") && !content.is_empty() {
                text.push_str(&format!("\n\n{content}"));
            }
            text
        }
    };
    if let Some(path) = active {
        out.push_str(&format!("\n\nThe file open in the editor is {path}."));
        if let Some(line) = body.get("cursor_line").and_then(Value::as_u64) {
            out.push_str(&format!(" The cursor is on line {line}."));
        }
    }
    if let Some(sel) = selection {
        let lines = match (
            body["selection_lines"][0].as_u64(),
            body["selection_lines"][1].as_u64(),
        ) {
            (Some(a), Some(b)) => format!(" (lines {a}-{b})"),
            _ => String::new(),
        };
        out.push_str(&format!("\n\nSelected text{lines}:\n```latex\n{sel}\n```"));
    }
    let mentioned: Vec<&str> = body["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|p| ctx.files.contains_key(*p))
        .collect();
    if !mentioned.is_empty() {
        out.push_str(&format!(
            "\n\nThe user mentioned: {}.",
            mentioned.join(", ")
        ));
    }
    // a model without tools cannot read them itself
    if with_contents {
        let mut shown: Vec<&str> = active.into_iter().chain(mentioned).collect();
        shown.dedup();
        for path in shown {
            out.push_str(&format!(
                "\n\nContents of {path}:\n```latex\n{}\n```",
                ctx.files[path]
            ));
        }
    }
    out
}

/// Run one agent turn over the project; persists it into the conversation.
/// Returns the SSE event batch the SPA reads: `start`, `text`, `tool_start`,
/// `tool_end`, `notice`, `usage`, `changes`, then `done` or `error`.
///
/// Body: `content`, `skill`, `provider`, `model`, `mode` ("agent" | "chat"),
/// `active_file`, `cursor_line`, `selection`, `selection_lines`, `files`,
/// `parent_id` (a message id, or "root"), `regenerate` (a user message id).
pub fn agent_turn(app: &crate::App, cid: &str, body: &Value) -> Result<Vec<Value>, ApiError> {
    let started = std::time::Instant::now();
    let db = &app.db;
    let chat = crate::chat::ChatStore { db };
    let Some(conv) = chat.conversation(cid) else {
        return Err(ApiError::not_found("conversation"));
    };
    let pid = conv["project_id"].as_str().unwrap_or("").to_string();
    if !app.workspace.exists(&pid) {
        return Err(ApiError::not_found("project"));
    }
    let st = ProjectStore::new(std::sync::Arc::new(shallow_db(db)));
    let project = st
        .meta(&pid)
        .ok_or_else(|| ApiError::not_found("project"))?;

    let text = |key: &str| {
        body.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    };
    let messages = chat.all_messages(cid);
    let find = |id: &str| messages.iter().find(|m| m["id"] == id);
    let regenerate = match text("regenerate") {
        None => None,
        Some(id) => Some(
            find(id)
                .filter(|m| m["role"] == "user")
                .ok_or_else(|| ApiError::unprocessable("no user message to reply to"))?,
        ),
    };
    let content = match regenerate {
        Some(m) => m["content"].as_str().unwrap_or(""),
        None => body.get("content").and_then(Value::as_str).unwrap_or(""),
    };
    let skill_name = match regenerate {
        Some(m) => m["skill"].as_str(),
        None => text("skill"),
    };
    if regenerate.is_none() && skill_name.is_none() && content.trim().is_empty() {
        return Err(ApiError::unprocessable("the message is empty"));
    }
    let parent = match text("parent_id") {
        Some("root") => None,
        Some(id) => {
            find(id).ok_or_else(|| ApiError::unprocessable("no such parent message"))?;
            Some(id.to_string())
        }
        None => chat.tip(cid),
    };
    let skills = crate::llmcore::SkillStore { db };
    let skill = skill_name.and_then(|s| skills.resolve(s));
    let mode = match text("mode").or_else(|| skill.as_ref().and_then(|s| s["mode"].as_str())) {
        Some("chat") => "chat",
        _ => "agent",
    };

    let provider_store = crate::llmcore::ProviderStore { db };
    let (default_name, default_model) = crate::llmcore::defaults(db);
    let pname = text("provider")
        .map(str::to_string)
        .or_else(|| default_name.clone())
        .or_else(|| provider_store.list().first().map(|p| p.name.clone()));
    let Some(pname) = pname else {
        return Err(ApiError::new(
            422,
            "no LLM provider is configured — add one in Assistant settings",
        ));
    };
    let provider = provider_store
        .get(&pname)
        .filter(|p| p.enabled)
        .ok_or_else(|| ApiError::new(422, format!("no provider named {pname}")))?;
    if mode == "agent" && !provider.tools {
        return Err(ApiError::new(
            422,
            format!("{pname} does not support tools"),
        ));
    }
    let model = text("model")
        .map(str::to_string)
        .or_else(|| default_model.filter(|_| default_name.as_deref() == Some(pname.as_str())))
        .or_else(|| Some(provider.default_model.clone()).filter(|m| !m.is_empty()))
        .or_else(|| provider.models.first().cloned());

    let mut ctx = AgentCtx {
        files: app
            .workspace
            .file_map(&pid)
            .ok_or_else(|| ApiError::not_found("project"))?,
        main: project["main_path"]
            .as_str()
            .unwrap_or("main.tex")
            .to_string(),
        changes: Vec::new(),
        read_only: mode == "chat",
    };

    let mut events = Vec::new();
    let (user_id, new_message) = match regenerate {
        Some(m) => (m["id"].as_str().unwrap_or("").to_string(), None),
        None => {
            // marks a deliberate second root (see `ChatStore::all_messages`)
            let root = (parent.is_none() && !messages.is_empty()).then(|| json!({ "root": true }));
            let m = chat.add_message(
                cid,
                "user",
                content,
                skill_name,
                parent.as_deref(),
                root.as_ref(),
            );
            (m["id"].as_str().unwrap_or("").to_string(), Some(m))
        }
    };
    events.push(json!({
        "type": "start", "user_message": new_message, "model": model, "mode": mode,
    }));

    let memory = st.get_memory(&pid).unwrap_or_default();
    let summary = chat.summary(cid);
    let settings = crate::llmcore::assistant_settings(db);
    let max_steps = settings["max_steps"].as_u64().unwrap_or(24).clamp(1, 64) as usize;
    let tools: Vec<Value> = if provider.tools {
        tool_specs()
            .into_iter()
            .filter(|t| !ctx.read_only || t["function"]["name"] != "edit_file")
            .collect()
    } else {
        Vec::new()
    };
    let system = format!(
        "{}\n\n{} Extra instructions: {}",
        crate::llmcore::system_prompt(Some(&memory), Some(&summary)),
        if ctx.read_only {
            "This is chat mode: answer the user; you cannot edit the project."
        } else {
            "You can use tools to inspect and edit the project. Edits are staged for user review."
        },
        settings["instructions"].as_str().unwrap_or("")
    );

    let mut history: Vec<Value> = chat
        .branch_messages(cid, Some(&user_id))
        .iter()
        .filter(|m| m["id"] != user_id.as_str())
        .filter_map(|m| {
            let said = m["content"].as_str().unwrap_or("");
            let said = match m["skill"].as_str().filter(|_| m["role"] == "user") {
                Some(s) if !said.starts_with('/') => format!("/{s} {said}"),
                _ => said.to_string(),
            };
            // providers reject empty messages (a failed turn leaves one)
            (!said.is_empty()).then(|| json!({ "role": m["role"], "content": said }))
        })
        .collect();
    let instruction = instruction_for(&ctx, body, skill.as_ref(), content, tools.is_empty());
    history.push(json!({ "role": "user", "content": instruction }));

    let mut said: Vec<String> = Vec::new();
    let mut steps: Vec<Value> = Vec::new();
    let mut notices: Vec<String> = Vec::new();
    let mut usage: Option<(u64, u64)> = None;
    let mut failure: Option<String> = None;
    let mut unfinished = false;
    for _ in 0..max_steps {
        let turn = match crate::llmcore::complete_with_tools(
            &provider,
            &system,
            &history,
            &tools,
            MAX_REPLY_TOKENS,
            model.as_deref(),
        ) {
            Ok(turn) => turn,
            Err(e) => {
                failure = Some(e);
                unfinished = false;
                break;
            }
        };
        if let Some((i, o)) = turn.usage {
            let (a, b) = usage.unwrap_or_default();
            usage = Some((a + i, b + o));
        }
        if let Some(t) = &turn.text {
            let gap = if said.is_empty() { "" } else { "\n\n" };
            events.push(json!({ "type": "text", "text": format!("{gap}{t}") }));
            said.push(t.clone());
        }
        if turn.truncated {
            let n = "The model's reply was cut off at its output limit.";
            events.push(json!({ "type": "notice", "text": n }));
            notices.push(n.into());
        }
        unfinished = !turn.calls.is_empty();
        if !unfinished {
            break;
        }
        let mut results: Vec<String> = Vec::new();
        for call in &turn.calls {
            // the file text is in the change set; keep the step small
            let args = match call.name.as_str() {
                "edit_file" => json!({ "path": call.args["path"] }),
                _ => call.args.clone(),
            };
            events.push(json!({
                "type": "tool_start", "id": call.id, "name": call.name, "args": args,
            }));
            let result = if turn.truncated && call.name == "edit_file" {
                Err("the reply was cut off, so this edit may be incomplete; nothing was staged. Make a smaller change.".to_string())
            } else {
                run_tool(&mut ctx, &call.name, &call.args)
            };
            let summary = step_summary(&call.name, &call.args, &result);
            let ok = result.is_ok();
            events.push(json!({ "type": "tool_end", "id": call.id, "ok": ok, "summary": summary }));
            steps.push(json!({
                "id": call.id, "name": call.name, "args": args, "ok": ok, "summary": summary,
            }));
            results.push(result.unwrap_or_else(|e| format!("error: {e}")));
        }
        crate::llmcore::push_tool_exchange(&mut history, &provider, &turn, &results);
    }
    if unfinished {
        let n = format!("Stopped after {max_steps} tool steps.");
        events.push(json!({ "type": "notice", "text": n }));
        notices.push(n);
    }

    ctx.changes.retain(|c| c["before"] != c["after"]);
    let mut meta = json!({
        "changes": ctx.changes, "provider": provider.name, "model": model, "mode": mode,
        "steps": steps, "notices": notices, "ms": started.elapsed().as_millis() as u64,
    });
    if let Some((input, output)) = usage {
        meta["usage"] = json!({ "input": input, "output": output });
        events.push(json!({ "type": "usage", "input": input, "output": output }));
    }
    if let Some(e) = &failure {
        meta["error"] = json!(e);
    }
    let reply = chat.add_message(
        cid,
        "assistant",
        &said.join("\n\n"),
        skill_name,
        Some(&user_id),
        Some(&meta),
    );
    if !ctx.changes.is_empty() {
        events.push(json!({ "type": "changes", "changes": ctx.changes }));
    }
    events.push(match failure {
        Some(e) => json!({ "type": "error", "error": e, "message": reply }),
        None => json!({ "type": "done", "message": reply }),
    });
    Ok(events)
}

/// Apply or reject a message's staged changes. A change is written only if the
/// file still reads as it did when the edit was proposed; otherwise it is
/// marked `conflict`. Returns every change with its status, and what was
/// written as `[{path, content}]`.
pub fn apply_changes(
    app: &crate::App,
    cid: &str,
    mid: &str,
    action: &str,
    paths: Option<&[String]>,
) -> Result<Value, ApiError> {
    let db = &app.db;
    let chat = crate::chat::ChatStore { db };
    let msgs = chat.all_messages(cid);
    let Some(m) = msgs.iter().find(|m| m["id"] == mid) else {
        return Err(ApiError::not_found("message"));
    };
    let mut meta = m["meta"].clone();
    let mut changes = meta["changes"].as_array().cloned().unwrap_or_default();
    let pid = chat
        .conversation(cid)
        .and_then(|c| c["project_id"].as_str().map(str::to_string))
        .unwrap_or_default();
    let mut written = Vec::new();
    let mut failure = None;
    for ch in &mut changes {
        let path = ch["path"].as_str().unwrap_or("").to_string();
        if paths.is_some_and(|want| !want.contains(&path))
            || !matches!(ch["status"].as_str(), Some("pending" | "conflict"))
        {
            continue;
        }
        if action != "apply" {
            ch["status"] = "rejected".into();
            continue;
        }
        let Some(after) = ch["after"].as_str().map(str::to_string) else {
            continue;
        };
        if let Err(e) = crate::safepath::check(&path) {
            failure = Some(ApiError::unprocessable(e));
            break;
        }
        let Some(current) = app.workspace.file(&pid, &path) else {
            failure = Some(ApiError::not_found("project"));
            break;
        };
        let reads = |want: Option<&str>| match (&current, want) {
            (None, None) => true,
            (Some((false, bytes)), Some(text)) => bytes == text.as_bytes(),
            _ => false,
        };
        if !reads(Some(&after)) {
            if !reads(ch["before"].as_str()) {
                ch["status"] = "conflict".into();
                continue;
            }
            if !app.workspace.write_text(&pid, &path, &after) {
                failure = Some(ApiError::not_found("project"));
                break;
            }
        }
        ch["status"] = "applied".into();
        written.push(json!({ "path": path, "content": after }));
    }
    if !written.is_empty() {
        // applying assistant edits is an explicit user action: persist now
        app.workspace.flush(&pid);
    }
    if meta.is_object() {
        meta["changes"] = Value::Array(changes.clone());
        chat.set_meta(mid, &meta);
    }
    match failure {
        Some(e) => Err(e),
        None => Ok(json!({ "changes": changes, "written": written })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::router::{dispatch, Out};
    use std::io::{Read, Write};
    use std::sync::{Arc, Mutex};

    /// A local stand-in for a provider: serves the queued bodies in order and
    /// keeps the request bodies.
    fn mock(replies: Vec<String>) -> (String, Arc<Mutex<Vec<Value>>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for reply in replies {
                let Ok((mut s, _)) = listener.accept() else {
                    return;
                };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let body = loop {
                    let n = s.read(&mut chunk).unwrap_or(0);
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf);
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let len: usize = head
                            .lines()
                            .filter_map(|l| l.split_once(':'))
                            .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                            .and_then(|(_, v)| v.trim().parse().ok())
                            .unwrap_or(0);
                        if body.len() >= len {
                            break body.to_string();
                        }
                    }
                    if n == 0 {
                        break String::new();
                    }
                };
                log.lock()
                    .unwrap()
                    .push(serde_json::from_str(&body).unwrap_or(Value::Null));
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
            }
        });
        (base, seen)
    }

    fn json_of(r: Result<Out, ApiError>) -> Value {
        match r {
            Ok(Out::Json(v, _)) => v,
            Ok(_) => panic!("not JSON"),
            Err(e) => panic!("{} {}", e.status, e.detail),
        }
    }

    /// (app, project id, conversation id) with a keyless provider "m".
    fn setup(ptype: &str, base: &str, main: &str) -> (Arc<crate::App>, String, String) {
        let app = crate::App::test_app();
        let p = json_of(dispatch(
            &app,
            "POST",
            "/api/projects",
            json!({ "name": "p", "files": { "main.tex": main } }),
        ));
        let pid = p["id"].as_str().unwrap().to_string();
        crate::llmcore::ProviderStore { db: &app.db }
            .upsert(
                "m",
                &json!({ "type": ptype, "api_base": base, "models": ["x"] }),
                true,
            )
            .unwrap();
        let c = crate::chat::ChatStore { db: &app.db }.create_conversation(&pid, None, None);
        let cid = c["id"].as_str().unwrap().to_string();
        (app, pid, cid)
    }

    fn openai(content: &str, calls: &[(&str, &str, Value)]) -> String {
        let calls: Vec<Value> = calls
            .iter()
            .map(|(id, name, args)| {
                json!({ "id": id, "type": "function",
                        "function": { "name": name, "arguments": args.to_string() } })
            })
            .collect();
        json!({ "choices": [{ "finish_reason": "stop",
                              "message": { "content": content, "tool_calls": calls } }] })
        .to_string()
    }

    fn turn(app: &crate::App, cid: &str, body: Value) -> Vec<Value> {
        json_of(dispatch(
            app,
            "POST",
            &format!("/api/conversations/{cid}/agent"),
            body,
        ))["__sse"]
            .as_array()
            .unwrap()
            .clone()
    }

    fn file(app: &crate::App, pid: &str) -> String {
        String::from_utf8(app.workspace.file(pid, "main.tex").unwrap().unwrap().1).unwrap()
    }

    #[test]
    fn a_turn_streams_typed_events_keeps_history_and_applies_reviewed_edits() {
        let edit = json!({ "path": "main.tex", "content": "new\n" });
        let (base, seen) = mock(vec![
            openai("", &[("abc", "edit_file", json!({ "path": "main.tex" }))]),
            openai("", &[("def", "edit_file", edit)]),
            openai("Done.", &[]),
            openai("Again.", &[]),
        ]);
        let (app, pid, cid) = setup("openai", &base, "old\n");

        let events = turn(
            &app,
            &cid,
            json!({ "content": "change it", "mode": "agent" }),
        );
        let types: Vec<&str> = events.iter().filter_map(|e| e["type"].as_str()).collect();
        assert_eq!(
            types,
            [
                "start",
                "tool_start",
                "tool_end",
                "tool_start",
                "tool_end",
                "text",
                "changes",
                "done"
            ]
        );
        assert_eq!(events[0]["user_message"]["content"], "change it");
        // no "content" argument: refused, nothing staged from it
        assert_eq!(events[2]["ok"], false);
        let change =
            json!({ "path": "main.tex", "before": "old\n", "after": "new\n", "status": "pending" });
        assert_eq!(events[6]["changes"], json!([change]));
        assert_eq!(file(&app, &pid), "old\n");

        {
            let seen = seen.lock().unwrap();
            let msgs = seen[2]["messages"].as_array().unwrap();
            assert_eq!(msgs[0]["role"], "system");
            let ids: Vec<&Value> = msgs.iter().filter_map(|m| m.get("tool_call_id")).collect();
            assert_eq!(ids, [&json!("abc"), &json!("def")]);
        }

        let mid = events[7]["message"]["id"].as_str().unwrap().to_string();
        let url = format!("/api/conversations/{cid}/messages/{mid}/changes");
        let r = json_of(dispatch(
            &app,
            "POST",
            &url,
            json!({ "action": "apply", "paths": null }),
        ));
        assert_eq!(r["changes"][0]["status"], "applied");
        assert_eq!(
            r["written"],
            json!([{ "path": "main.tex", "content": "new\n" }])
        );
        assert_eq!(file(&app, &pid), "new\n");
        // the status is persisted, and a decided change stays decided
        let r = json_of(dispatch(&app, "POST", &url, json!({ "action": "reject" })));
        assert_eq!(r["changes"][0]["status"], "applied");

        turn(&app, &cid, json!({ "content": "and again" }));
        let seen = seen.lock().unwrap();
        let said: Vec<&str> = seen[3]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|m| m["content"].as_str())
            .skip(1)
            .collect();
        assert_eq!(said[..2], ["change it", "Done."]);
        assert!(said[2].starts_with("and again"));
    }

    #[test]
    fn plain_chat_messages_carry_the_history() {
        let (base, seen) = mock(vec![openai("a1", &[]), openai("a2", &[])]);
        let (app, _, cid) = setup("openai", &base, "x\n");
        let url = format!("/api/conversations/{cid}/message");
        json_of(dispatch(&app, "POST", &url, json!({ "content": "q1" })));
        json_of(dispatch(&app, "POST", &url, json!({ "content": "q2" })));
        let seen = seen.lock().unwrap();
        let said: Vec<&str> = seen[1]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|m| m["content"].as_str())
            .skip(1)
            .collect();
        assert_eq!(said, ["q1", "a1", "q2"]);
    }

    #[test]
    fn apply_does_not_overwrite_a_file_the_user_changed() {
        let edit = json!({ "path": "main.tex", "content": "agent\n" });
        let (base, _) = mock(vec![
            openai("", &[("1", "edit_file", edit)]),
            openai("ok", &[]),
        ]);
        let (app, pid, cid) = setup("openai", &base, "old\n");
        let events = turn(&app, &cid, json!({ "content": "go" }));
        let mid = events.last().unwrap()["message"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        app.workspace.write_text(&pid, "main.tex", "mine\n");
        let r = apply_changes(&app, &cid, &mid, "apply", None).unwrap();
        assert_eq!(r["changes"][0]["status"], "conflict");
        assert_eq!(file(&app, &pid), "mine\n");
        // the SPA's "apply anyway" writes the file, then applies again
        app.workspace.write_text(&pid, "main.tex", "agent\n");
        let r = apply_changes(&app, &cid, &mid, "apply", None).unwrap();
        assert_eq!(r["changes"][0]["status"], "applied");
    }

    #[test]
    fn claude_results_share_one_message_and_keep_their_ids() {
        let step = |id: &str| {
            json!({ "stop_reason": "tool_use", "content": [
                { "type": "tool_use", "id": format!("{id}a"), "name": "list_files", "input": {} },
                { "type": "tool_use", "id": format!("{id}b"), "name": "outline", "input": {} },
            ] })
            .to_string()
        };
        let end = json!({ "content": [{ "type": "text", "text": "ok" }] }).to_string();
        let (base, seen) = mock(vec![step("t1"), step("t2"), end]);
        let (app, _, cid) = setup("claude", &base, "x\n");
        turn(&app, &cid, json!({ "content": "go" }));
        let seen = seen.lock().unwrap();
        let msgs = seen[2]["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 5); // user, (assistant, results) x 2
        for (i, id) in [(2, "t1"), (4, "t2")] {
            assert_eq!(msgs[i]["content"][0]["tool_use_id"], format!("{id}a"));
            assert_eq!(msgs[i]["content"][1]["tool_use_id"], format!("{id}b"));
        }
    }

    #[test]
    fn a_truncated_edit_is_not_staged_and_a_failed_call_is_reported_in_the_stream() {
        let cut = json!({ "choices": [{ "finish_reason": "length", "message": { "content": null,
            "tool_calls": [{ "id": "1", "type": "function", "function": {
                "name": "edit_file",
                "arguments": "{\"path\":\"main.tex\",\"content\":\"ha\"}" } }] } }] })
        .to_string();
        let (base, _) = mock(vec![cut, "not json".into()]);
        let (app, _, cid) = setup("openai", &base, "old\n");
        let events = turn(&app, &cid, json!({ "content": "go" }));
        let last = events.last().unwrap();
        assert_eq!(last["type"], "error");
        assert!(last["message"]["meta"]["error"].as_str().is_some());
        assert_eq!(last["message"]["meta"]["changes"], json!([]));
        assert!(events.iter().any(|e| e["type"] == "notice"));
    }

    #[test]
    fn chat_mode_cannot_edit_and_regenerate_adds_a_version() {
        let edit = json!({ "path": "main.tex", "content": "no\n" });
        let (base, seen) = mock(vec![
            openai("", &[("1", "edit_file", edit)]),
            openai("one", &[]),
            openai("two", &[]),
        ]);
        let (app, _, cid) = setup("openai", &base, "old\n");
        let first = turn(&app, &cid, json!({ "content": "why?", "mode": "chat" }));
        assert!(first.iter().all(|e| e["type"] != "changes"));
        let uid = first[0]["user_message"]["id"].clone();
        let again = turn(&app, &cid, json!({ "content": "", "regenerate": uid }));
        assert!(again[0]["user_message"].is_null());
        let conv = crate::chat::ChatStore { db: &app.db }
            .conversation(&cid)
            .unwrap();
        let msgs = conv["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[1]["content"], "two");
        assert_eq!(msgs[1]["branch"]["count"], 2);
        let seen = seen.lock().unwrap();
        assert_eq!(seen[2]["messages"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn check_leaves_unapproved_drawings_uncompiled() {
        let ctx = |after: &str| {
            let main = |body: &str| {
                format!(
                    "\\documentclass{{article}}\n\\begin{{document}}\n{body}\n\\end{{document}}\n"
                )
            };
            AgentCtx {
                files: [("main.tex".to_string(), main(after))].into(),
                main: "main.tex".into(),
                changes: vec![
                    json!({ "path": "main.tex", "before": main("x"), "after": main(after) }),
                ],
                read_only: false,
            }
        };
        let drawing = "\\begin{figure}\\begin{tikzpicture}\\draw (0,0) -- (1,1);\\end{tikzpicture}\\end{figure}";
        let c = ctx(drawing);
        assert!(parses_a_drawing(&c.files, "main.tex").unwrap());
        let out = check(&c).unwrap();
        assert!(
            out.contains("drawings were left out") || out.contains("check skipped"),
            "{out}"
        );
        // a drawing whose \begin is spelled by a macro
        let hidden = "\\newcommand\\b[1]{\\begin{#1}}\\newcommand\\e[1]{\\end{#1}}\n\\begin{figure}\\b{tikzpicture}\\draw (0,0) -- (1,1);\\e{tikzpicture}\\end{figure}";
        let out = check(&ctx(hidden)).unwrap();
        assert!(out.starts_with("check skipped"), "{out}");
    }
}
