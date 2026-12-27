//! Chat sessions — a compact port of `app/chat.py`: a message tree per
//! conversation (branching via `parent_id`, versions via sibling children).

use rusqlite::OptionalExtension;
use serde_json::{json, Value};

use crate::db::{new_id, now, Database};

pub struct ChatStore<'a> {
    pub db: &'a Database,
}

fn msg_public(
    id: &str,
    role: &str,
    content: &str,
    skill: Option<&str>,
    parent: Option<&str>,
    meta: Option<&Value>,
    created: &str,
) -> Value {
    json!({
        "id": id,
        "role": role,
        "content": content,
        "skill": skill,
        "parent_id": parent,
        "meta": meta.cloned().unwrap_or(Value::Null),
        "created_at": created,
    })
}

impl<'a> ChatStore<'a> {
    // -- conversations -----------------------------------------------------

    pub fn create_conversation(
        &self,
        project_id: &str,
        title: Option<&str>,
        settings: Option<&Value>,
    ) -> Value {
        let id = new_id();
        let title = title.filter(|t| !t.trim().is_empty()).unwrap_or("New chat");
        let settings = settings.cloned().unwrap_or(Value::Null);
        let conn = self.db.conn.lock();
        let _ = conn.execute(
            "INSERT INTO conversations (id, project_id, title, summary, summary_upto, settings, created_at, updated_at) \
             VALUES (?1,?2,?3,'',0,?4,?5,?5)",
            rusqlite::params![id, project_id, title, settings.to_string(), now()],
        );
        drop(conn);
        self.conversation(&id).unwrap()
    }

    pub fn conversations(&self, project_id: &str, q: Option<&str>) -> Vec<Value> {
        let rows: Vec<Value> = {
            let conn = self.db.conn.lock();
            let mut stmt = conn
                .prepare(
                    "SELECT c.id, c.title, c.pinned, c.updated_at, c.settings, \
                     (SELECT COUNT(*) FROM messages m WHERE m.conversation_id = c.id) AS n \
                     FROM conversations c WHERE c.project_id = ?1 ORDER BY c.pinned DESC, c.updated_at DESC",
                )
                .unwrap();
            stmt.query_map(rusqlite::params![project_id], |r| {
                let settings: Option<String> = r.get(4)?;
                Ok(json!({
                    "id": r.get::<_, String>(0)?,
                    "title": r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    "pinned": r.get::<_, Option<i64>>(2)?.unwrap_or(0) != 0,
                    "updated_at": r.get::<_, String>(3)?,
                    "settings": settings.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null),
                    "messages": r.get::<_, i64>(5)?,
                }))
            })
            .unwrap()
            .filter_map(|r| r.ok())
            .collect()
        };
        match q.map(str::to_lowercase) {
            Some(q) if !q.is_empty() => {
                let q = q.to_lowercase();
                rows.into_iter()
                    .filter(|c| {
                        c["title"]
                            .as_str()
                            .map(|t| t.to_lowercase().contains(&q))
                            .unwrap_or(false)
                    })
                    .collect()
            }
            _ => rows,
        }
    }

    fn conv_row(
        r: &rusqlite::Row,
    ) -> rusqlite::Result<(String, String, i64, String, String, usize, String)> {
        Ok((
            r.get(0)?, // id
            r.get(1)?, // title
            r.get(2)?, // pinned
            r.get(3)?, // summary
            r.get(4)?, // updated
            r.get(5)?, // msg count
            r.get(6)?, // project
        ))
    }

    pub fn conversation(&self, cid: &str) -> Option<Value> {
        let (id, title, pinned, summary, updated, n, project) = {
            let conn = self.db.conn.lock();
            conn.query_row(
                "SELECT id, title, pinned, summary, updated_at, \
                 (SELECT COUNT(*) FROM messages m WHERE m.conversation_id = c.id), project_id \
                 FROM conversations c WHERE id = ?1",
                rusqlite::params![cid],
                Self::conv_row,
            )
            .optional()
            .unwrap_or(None)?
        };
        let messages = self.branch_messages(cid, None);
        let branches = self.branches(cid);
        Some(json!({
            "id": id,
            "project_id": project,
            "title": title,
            "pinned": pinned != 0,
            "summary": summary,
            "updated_at": updated,
            "messages": messages,
            "branches": branches,
        }))
    }

    pub fn update_conversation(&self, cid: &str, body: &Value) -> Result<Value, String> {
        let conn = self.db.conn.lock();
        if let Some(t) = body
            .get("title")
            .and_then(Value::as_str)
            .filter(|t| !t.trim().is_empty())
        {
            let _ = conn.execute(
                "UPDATE conversations SET title=?1 WHERE id=?2",
                rusqlite::params![t, cid],
            );
        }
        if let Some(p) = body.get("pinned").and_then(Value::as_bool) {
            let _ = conn.execute(
                "UPDATE conversations SET pinned=?1 WHERE id=?2",
                rusqlite::params![if p { 1i64 } else { 0 }, cid],
            );
        }
        if let Some(s) = body.get("settings") {
            let _ = conn.execute(
                "UPDATE conversations SET settings=?1 WHERE id=?2",
                rusqlite::params![s.to_string(), cid],
            );
        }
        let _ = conn.execute(
            "UPDATE conversations SET updated_at=?1 WHERE id=?2",
            rusqlite::params![now(), cid],
        );
        drop(conn);
        self.conversation(cid)
            .ok_or_else(|| "no conversation".into())
    }

    pub fn delete_conversation(&self, cid: &str) -> bool {
        let conn = self.db.conn.lock();
        conn.execute(
            "DELETE FROM conversations WHERE id = ?1",
            rusqlite::params![cid],
        )
        .map(|n| n > 0)
        .unwrap_or(false)
    }

    /// The head pointer: the most recent message on the selected branch.
    fn head_id(&self, cid: &str) -> Option<String> {
        let conn = self.db.conn.lock();
        conn.query_row(
            "SELECT head_id FROM conversations WHERE id = ?1",
            rusqlite::params![cid],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()
        .unwrap_or(None)
        .flatten()
    }

    /// Messages from the root down the selected branch (through `head_id`).
    pub fn branch_messages(&self, cid: &str, head: Option<&str>) -> Vec<Value> {
        let all = self.all_messages(cid);
        let head = head
            .map(str::to_string)
            .or_else(|| self.head_id(cid))
            .or_else(|| {
                all.last()
                    .map(|m| m["id"].as_str().unwrap_or("").to_string())
            });
        let Some(head) = head else { return all };
        let by_id: std::collections::HashMap<String, &Value> = all
            .iter()
            .map(|m| (m["id"].as_str().unwrap_or("").to_string(), m))
            .collect();
        let mut chain: Vec<Value> = Vec::new();
        let mut cur = head;
        while let Some(m) = by_id.get(&cur) {
            chain.push((*m).clone());
            match m["parent_id"].as_str() {
                Some(p) if !p.is_empty() => cur = p.to_string(),
                _ => break,
            }
        }
        chain.reverse();
        chain
    }

    pub fn all_messages(&self, cid: &str) -> Vec<Value> {
        let conn = self.db.conn.lock();
        let mut stmt = conn
            .prepare("SELECT id, role, content, skill, parent_id, meta, created_at FROM messages WHERE conversation_id = ?1 ORDER BY created_at")
            .unwrap();
        stmt.query_map(rusqlite::params![cid], |r| {
            let skill: Option<String> = r.get(3)?;
            let parent: Option<String> = r.get(4)?;
            let meta: Option<String> = r.get(5)?;
            Ok(msg_public(
                &r.get::<_, String>(0)?,
                &r.get::<_, String>(1)?,
                &r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                skill.as_deref(),
                parent.as_deref(),
                meta.as_deref()
                    .and_then(|m| serde_json::from_str(m).ok())
                    .as_ref(),
                &r.get::<_, String>(6)?,
            ))
        })
        .unwrap()
        .filter_map(|r| r.ok())
        .collect()
    }

    /// Where the tree branches: a message with several children (per parent).
    pub fn branches(&self, cid: &str) -> Vec<Value> {
        let all = self.all_messages(cid);
        let mut by_parent: std::collections::HashMap<String, Vec<&Value>> =
            std::collections::HashMap::new();
        for m in &all {
            let p = m["parent_id"].as_str().unwrap_or("").to_string();
            by_parent.entry(p).or_default().push(m);
        }
        let mut out = Vec::new();
        for (_, children) in by_parent {
            if children.len() > 1 {
                out.push(json!({
                    "parent": children[0]["parent_id"],
                    "versions": children.iter().map(|c| {
                        json!({ "id": c["id"], "role": c["role"], "preview": c["content"].as_str().map(|s| s.chars().take(60).collect::<String>()).unwrap_or_default() })
                    }).collect::<Vec<_>>(),
                }));
            }
        }
        out
    }

    pub fn add_message(
        &self,
        cid: &str,
        role: &str,
        content: &str,
        skill: Option<&str>,
        parent: Option<&str>,
        meta: Option<&Value>,
    ) -> Value {
        let id = new_id();
        let conn = self.db.conn.lock();
        let _ = conn.execute(
            "INSERT INTO messages (id, conversation_id, role, content, skill, parent_id, meta, created_at) \
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
            rusqlite::params![id, cid, role, content, skill, parent, meta.map(|m| m.to_string()), now()],
        );
        let _ = conn.execute(
            "UPDATE conversations SET head_id = ?1, updated_at = ?2 WHERE id = ?3",
            rusqlite::params![id, now(), cid],
        );
        drop(conn);
        msg_public(&id, role, content, skill, parent, meta, &now())
    }

    pub fn messages_after(&self, cid: &str, mid: &str) -> Vec<Value> {
        let all = self.all_messages(cid);
        let pos = all.iter().position(|m| m["id"] == mid);
        match pos {
            Some(p) => all[p + 1..].to_vec(),
            None => all,
        }
    }

    /// Delete a message and everything that follows it (in creation order).
    pub fn delete_message(&self, cid: &str, mid: &str) -> bool {
        let all = self.all_messages(cid);
        let Some(pos) = all.iter().position(|m| m["id"] == mid) else {
            return false;
        };
        let ids: Vec<&str> = all[pos..].iter().filter_map(|m| m["id"].as_str()).collect();
        let conn = self.db.conn.lock();
        for id in ids {
            let _ = conn.execute("DELETE FROM messages WHERE id = ?1", rusqlite::params![id]);
        }
        let new_head = all
            .get(pos.saturating_sub(1))
            .and_then(|m| m["id"].as_str());
        let _ = conn.execute(
            "UPDATE conversations SET head_id = ?1, updated_at = ?2 WHERE id = ?3",
            rusqlite::params![new_head, now(), cid],
        );
        true
    }

    pub fn select_branch(&self, cid: &str, mid: &str) -> Result<Value, String> {
        let conn = self.db.conn.lock();
        let _ = conn.execute(
            "UPDATE conversations SET head_id = ?1 WHERE id = ?2",
            rusqlite::params![mid, cid],
        );
        drop(conn);
        self.conversation(cid)
            .ok_or_else(|| "no conversation".into())
    }

    pub fn fork(
        &self,
        cid: &str,
        upto: Option<&str>,
        title: Option<&str>,
        settings: Option<&Value>,
    ) -> Result<Value, String> {
        let Some(src) = self.conversation(cid) else {
            return Err("no conversation".into());
        };
        let branch: Vec<Value> = match upto {
            Some(m) => {
                let msgs = self.branch_messages(cid, None);
                match msgs.iter().position(|x| x["id"] == m) {
                    Some(p) => msgs[..=p].to_vec(),
                    None => msgs,
                }
            }
            None => src["messages"].as_array().cloned().unwrap_or_default(),
        };
        let new = self.create_conversation(
            src["project_id"].as_str().unwrap_or(""),
            Some(title.unwrap_or(&format!(
                "{} (fork)",
                src["title"].as_str().unwrap_or("New chat")
            ))),
            settings.or(src["settings"]
                .as_object()
                .map(|o| Value::Object(o.clone()))
                .as_ref()),
        );
        let nid = new["id"].as_str().unwrap_or("").to_string();
        let mut parent: Option<String> = None;
        for m in &branch {
            let added = self.add_message(
                &nid,
                m["role"].as_str().unwrap_or("user"),
                m["content"].as_str().unwrap_or(""),
                m["skill"].as_str(),
                parent.as_deref(),
                m["meta"]
                    .as_object()
                    .map(|o| Value::Object(o.clone()))
                    .as_ref(),
            );
            parent = added["id"].as_str().map(str::to_string);
        }
        Ok(self.conversation(&nid).unwrap_or(new))
    }

    /// The selected branch as Markdown.
    pub fn export_markdown(&self, cid: &str) -> String {
        let c = self.conversation(cid).unwrap_or(json!({}));
        let mut out = format!("# {}\n\n", c["title"].as_str().unwrap_or("Chat"));
        for m in c["messages"].as_array().cloned().unwrap_or_default() {
            let role = m["role"].as_str().unwrap_or("user");
            out.push_str(&format!(
                "**{}**: {}\n\n",
                if role == "assistant" {
                    "Assistant"
                } else {
                    "You"
                },
                m["content"].as_str().unwrap_or("")
            ));
        }
        out
    }

    pub fn summary(&self, cid: &str) -> String {
        let conn = self.db.conn.lock();
        conn.query_row(
            "SELECT summary FROM conversations WHERE id = ?1",
            rusqlite::params![cid],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()
        .unwrap_or(None)
        .flatten()
        .unwrap_or_default()
    }

    pub fn set_summary(&self, cid: &str, summary: &str) {
        let conn = self.db.conn.lock();
        let _ = conn.execute(
            "UPDATE conversations SET summary = ?1, updated_at = ?2 WHERE id = ?3",
            rusqlite::params![summary, now(), cid],
        );
    }
}
