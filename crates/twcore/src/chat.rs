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
                    "SELECT c.id, c.title, c.pinned, c.updated_at, c.settings, c.forked_from \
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
                    "forked_from": Self::json_column(r.get(5)?),
                }))
            })
            .unwrap()
            .filter_map(|r| r.ok())
            .collect()
        };
        // outside the lock above: reading the messages takes it again
        let rows: Vec<Value> = rows.into_iter().map(|c| self.with_counts(c)).collect();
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

    fn json_column(text: Option<String>) -> Value {
        text.and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(Value::Null)
    }

    /// Add what the session list shows about a conversation's messages: how
    /// many, how many branches, and the last question on the current one.
    fn with_counts(&self, mut row: Value) -> Value {
        let cid = row["id"].as_str().unwrap_or("").to_string();
        let all = self.all_messages(&cid);
        let branches = all
            .iter()
            .filter_map(|m| m["id"].as_str())
            .filter(|id| Self::children(&all, Some(id)).is_empty())
            .count();
        let preview: String = self
            .tip(&cid)
            .map(|tip| Self::chain(&all, &tip))
            .unwrap_or_default()
            .iter()
            .rev()
            .find(|m| m["role"] == "user")
            .and_then(|m| m["content"].as_str())
            .map(|t| t.chars().take(120).collect())
            .unwrap_or_default();
        row["message_count"] = all.len().into();
        row["branch_count"] = branches.into();
        row["preview"] = preview.into();
        row
    }

    pub fn conversation(&self, cid: &str) -> Option<Value> {
        let row = {
            let conn = self.db.conn.lock();
            conn.query_row(
                "SELECT id, title, pinned, summary, updated_at, project_id, forked_from \
                 FROM conversations WHERE id = ?1",
                rusqlite::params![cid],
                |r| {
                    Ok(json!({
                        "id": r.get::<_, String>(0)?,
                        "title": r.get::<_, String>(1)?,
                        "pinned": r.get::<_, i64>(2)? != 0,
                        "summary": r.get::<_, String>(3)?,
                        "updated_at": r.get::<_, String>(4)?,
                        "project_id": r.get::<_, String>(5)?,
                        "forked_from": Self::json_column(r.get(6)?),
                    }))
                },
            )
            .optional()
            .unwrap_or(None)?
        };
        let mut conv = row;
        conv["messages"] = self.branch_messages(cid, None).into();
        conv["branches"] = self.branches(cid).into();
        Some(conv)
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

    /// The message the next one answers: the head, else the newest.
    pub fn tip(&self, cid: &str) -> Option<String> {
        self.head_id(cid).or_else(|| {
            self.all_messages(cid)
                .last()
                .and_then(|m| m["id"].as_str().map(str::to_string))
        })
    }

    /// The path from the root through `head`.
    fn chain(all: &[Value], head: &str) -> Vec<Value> {
        let mut by_id: std::collections::HashMap<&str, &Value> = all
            .iter()
            .map(|m| (m["id"].as_str().unwrap_or(""), m))
            .collect();
        let mut chain: Vec<Value> = Vec::new();
        let mut cur = head;
        // `remove` also ends the walk should a parent ever point back
        while let Some(m) = by_id.remove(cur) {
            chain.push(m.clone());
            match m["parent_id"].as_str() {
                Some(p) if !p.is_empty() => cur = p,
                _ => break,
            }
        }
        chain.reverse();
        chain
    }

    /// The ids of the messages answering `parent` (`None`: the roots), oldest first.
    fn children<'v>(all: &'v [Value], parent: Option<&str>) -> Vec<&'v str> {
        all.iter()
            .filter(|m| m["parent_id"].as_str() == parent)
            .filter_map(|m| m["id"].as_str())
            .collect()
    }

    /// The end of the newest branch below `mid`.
    fn leaf_of(all: &[Value], mid: &str) -> String {
        let mut cur = mid.to_string();
        while let Some(next) = Self::children(all, Some(&cur)).last() {
            cur = next.to_string();
        }
        cur
    }

    /// Messages from the root down the selected branch (through `head_id`).
    /// One with other versions carries `branch: {index, count, ids}`.
    pub fn branch_messages(&self, cid: &str, head: Option<&str>) -> Vec<Value> {
        let all = self.all_messages(cid);
        let head = head.map(str::to_string).or_else(|| self.tip(cid));
        let Some(head) = head else { return all };
        let mut chain = Self::chain(&all, &head);
        for m in chain.iter_mut() {
            let ids = Self::children(&all, m["parent_id"].as_str());
            if ids.len() > 1 {
                let index = ids.iter().position(|i| m["id"] == *i).unwrap_or(0);
                m["branch"] = json!({ "index": index, "count": ids.len(), "ids": ids });
            }
        }
        chain
    }

    pub fn all_messages(&self, cid: &str) -> Vec<Value> {
        let mut all: Vec<Value> = {
            let conn = self.db.conn.lock();
            let mut stmt = conn
                .prepare("SELECT id, role, content, skill, parent_id, meta, created_at FROM messages WHERE conversation_id = ?1 ORDER BY created_at, rowid")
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
        };
        // Earlier builds stored user messages without a parent: link each to
        // the message before it. A deliberate new root says so in its meta.
        for i in 1..all.len() {
            if all[i]["role"] == "user"
                && all[i]["parent_id"].is_null()
                && all[i]["meta"]["root"] != true
            {
                all[i]["parent_id"] = all[i - 1]["id"].clone();
            }
        }
        // ...and staged changes as {path, content, base}
        for m in all.iter_mut() {
            let Some(changes) = m
                .get_mut("meta")
                .and_then(|v| v.get_mut("changes"))
                .and_then(Value::as_array_mut)
            else {
                continue;
            };
            for c in changes {
                if c.get("after").is_none() {
                    *c = json!({
                        "path": c["path"], "before": c["base"],
                        "after": c["content"], "status": "pending",
                    });
                }
            }
        }
        all
    }

    /// One entry per branch end, in the shape the SPA's branch menu lists.
    pub fn branches(&self, cid: &str) -> Vec<Value> {
        let all = self.all_messages(cid);
        let tip = self.tip(cid);
        let preview = |m: Option<&Value>| {
            m.and_then(|m| m["content"].as_str())
                .map(|s| s.chars().take(60).collect::<String>())
                .unwrap_or_default()
        };
        all.iter()
            .filter_map(|m| m["id"].as_str())
            .filter(|id| Self::children(&all, Some(id)).is_empty())
            .map(|id| {
                let chain = Self::chain(&all, id);
                let last = |role: &str| chain.iter().rev().find(|m| m["role"] == role);
                json!({
                    "head_id": id,
                    "label": preview(last("user")),
                    "reply": preview(last("assistant")),
                    "messages": chain.len(),
                    "updated_at": chain.last().map(|m| m["created_at"].clone()),
                    "current": tip.as_deref() == Some(id),
                })
            })
            .collect()
    }

    pub fn set_meta(&self, mid: &str, meta: &Value) {
        let conn = self.db.conn.lock();
        let _ = conn.execute(
            "UPDATE messages SET meta = ?1 WHERE id = ?2",
            rusqlite::params![meta.to_string(), mid],
        );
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

    /// Delete a message and everything below it; other branches stay.
    pub fn delete_message(&self, cid: &str, mid: &str) -> bool {
        let all = self.all_messages(cid);
        let Some(target) = all.iter().find(|m| m["id"] == mid) else {
            return false;
        };
        let parent = target["parent_id"].as_str();
        let mut ids: Vec<&str> = vec![target["id"].as_str().unwrap_or("")];
        let mut i = 0;
        while i < ids.len() {
            let below = Self::children(&all, Some(ids[i]));
            ids.extend(below);
            i += 1;
        }
        let rest: Vec<Value> = all
            .iter()
            .filter(|m| !ids.iter().any(|id| m["id"] == *id))
            .cloned()
            .collect();
        let tip = self.tip(cid);
        let head = match tip {
            Some(h) if !ids.contains(&h.as_str()) => Some(h),
            _ => parent.map(|p| Self::leaf_of(&rest, p)).or_else(|| {
                rest.last()
                    .and_then(|m| m["id"].as_str().map(str::to_string))
            }),
        };
        let conn = self.db.conn.lock();
        for id in ids {
            let _ = conn.execute("DELETE FROM messages WHERE id = ?1", rusqlite::params![id]);
        }
        let _ = conn.execute(
            "UPDATE conversations SET head_id = ?1, updated_at = ?2 WHERE id = ?3",
            rusqlite::params![head, now(), cid],
        );
        true
    }

    /// Show the version `mid`, down to the end of its newest branch.
    pub fn select_branch(&self, cid: &str, mid: &str) -> Result<Value, String> {
        let all = self.all_messages(cid);
        if !all.iter().any(|m| m["id"] == mid) {
            return Err("no such message in this conversation".into());
        }
        let head = Self::leaf_of(&all, mid);
        let conn = self.db.conn.lock();
        let _ = conn.execute(
            "UPDATE conversations SET head_id = ?1 WHERE id = ?2",
            rusqlite::params![head, cid],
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
        let origin = json!({
            "conversation_id": cid, "title": src["title"], "messages": branch.len(),
        });
        let _ = self.db.conn.lock().execute(
            "UPDATE conversations SET forked_from = ?1 WHERE id = ?2",
            rusqlite::params![origin.to_string(), nid],
        );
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

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(msgs: &[Value]) -> Vec<String> {
        msgs.iter()
            .map(|m| m["content"].as_str().unwrap_or("").to_string())
            .collect()
    }

    #[test]
    fn history_survives_parentless_rows_and_branches() {
        let db = Database::open_memory();
        db.conn
            .lock()
            .execute(
                "INSERT INTO projects (id, name, created_at, updated_at) VALUES ('p','p',?1,?1)",
                rusqlite::params![now()],
            )
            .unwrap();
        let chat = ChatStore { db: &db };
        let cid = chat.create_conversation("p", None, None)["id"]
            .as_str()
            .unwrap()
            .to_string();
        let add = |role: &str, text: &str, parent: Option<&str>| {
            chat.add_message(&cid, role, text, None, parent, None)["id"]
                .as_str()
                .unwrap()
                .to_string()
        };
        // stored by an earlier build: the second question has no parent
        let q1 = add("user", "q1", None);
        let a1 = add("assistant", "a1", Some(&q1));
        let q2 = add("user", "q2", None);
        add("assistant", "a2", Some(&q2));
        assert_eq!(
            ids(&chat.branch_messages(&cid, None)),
            ["q1", "a1", "q2", "a2"]
        );
        // a second version of q2, then back to the first
        let q2b = add("user", "q2b", Some(&a1));
        add("assistant", "a2b", Some(&q2b));
        assert_eq!(chat.branches(&cid).len(), 2);
        chat.select_branch(&cid, &q2).unwrap();
        assert_eq!(
            ids(&chat.branch_messages(&cid, None)),
            ["q1", "a1", "q2", "a2"]
        );
        // deleting one version leaves the other
        assert!(chat.delete_message(&cid, &q2));
        assert_eq!(
            ids(&chat.branch_messages(&cid, None)),
            ["q1", "a1", "q2b", "a2b"]
        );
    }

    #[test]
    fn the_session_list_counts_messages_and_names_forks() {
        let app = crate::App::test_app();
        let db = &app.db;
        db.conn
            .lock()
            .execute(
                "INSERT INTO projects (id, name, created_at, updated_at) VALUES ('p','p',?1,?1)",
                rusqlite::params![now()],
            )
            .unwrap();
        let chat = ChatStore { db };
        let cid = chat.create_conversation("p", Some("t"), None)["id"]
            .as_str()
            .unwrap()
            .to_string();
        let q = chat.add_message(&cid, "user", "why?", None, None, None);
        let q = q["id"].as_str();
        chat.add_message(&cid, "assistant", "one", None, q, None);
        chat.add_message(&cid, "assistant", "two", None, q, None);
        let row = &chat.conversations("p", None)[0];
        assert_eq!(row["message_count"], 3);
        assert_eq!(row["branch_count"], 2);
        assert_eq!(row["preview"], "why?");
        assert!(row["forked_from"].is_null());

        let fork = chat.fork(&cid, None, None, None).unwrap();
        let origin = json!({ "conversation_id": cid, "title": "t", "messages": 2 });
        assert_eq!(fork["forked_from"], origin);
        let rows = chat.conversations("p", Some("fork"));
        assert_eq!(rows[0]["forked_from"], origin);
        assert_eq!(rows[0]["message_count"], 2);
    }
}
