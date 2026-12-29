//! Local SQLite store (`chats.db`) for project and ticket chats on this computer.
//! Never synced across machines: each computer has its own workfolders and agent sessions.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use crate::agents::{Agent, AgentMode};

pub const DB_FILE: &str = "chats.db";
pub const LEGACY_JSON: &str = "chats.json";

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS chats (
    id           TEXT PRIMARY KEY,
    board        TEXT NOT NULL,
    project      TEXT NOT NULL,
    task_key     TEXT,
    title        TEXT NOT NULL,
    title_custom INTEGER NOT NULL DEFAULT 0,
    agent        TEXT NOT NULL,
    session_id   TEXT NOT NULL DEFAULT '',
    folder       TEXT NOT NULL,
    model        TEXT NOT NULL DEFAULT '',
    mode         TEXT NOT NULL DEFAULT 'auto',
    archived     INTEGER NOT NULL DEFAULT 0,
    created_at   TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    updated_at   TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
);
CREATE INDEX IF NOT EXISTS chats_by_board_project ON chats(board, project, archived, updated_at DESC);
CREATE INDEX IF NOT EXISTS chats_by_task ON chats(board, task_key);

CREATE TABLE IF NOT EXISTS messages (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    chat_id        TEXT NOT NULL REFERENCES chats(id) ON DELETE CASCADE,
    role           TEXT NOT NULL,
    author         TEXT NOT NULL,
    body           TEXT NOT NULL DEFAULT '',
    images         TEXT NOT NULL DEFAULT '[]',
    steps          TEXT NOT NULL DEFAULT '[]',
    posted_to_task INTEGER NOT NULL DEFAULT 0,
    created_at     TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
);
CREATE INDEX IF NOT EXISTS messages_by_chat ON messages(chat_id, id);
";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepRecord {
    pub id: String,
    pub tool: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageRecord {
    pub id: i64,
    pub chat_id: String,
    pub role: String,
    pub author: String,
    pub body: String,
    pub images: Vec<String>,
    pub steps: Vec<StepRecord>,
    pub posted_to_task: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatRecord {
    pub id: String,
    #[serde(skip)]
    pub board: String,
    pub shared: bool,
    pub project: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_key: Option<String>,
    pub title: String,
    pub title_custom: bool,
    pub agent: Agent,
    pub session_id: String,
    pub folder: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub mode: AgentMode,
    pub archived: bool,
    pub created_at: String,
    pub updated_at: String,
}

pub struct NewChat<'a> {
    pub id: &'a str,
    pub board: &'a str,
    pub project: &'a str,
    pub task_key: Option<&'a str>,
    pub title: &'a str,
    pub title_custom: bool,
    pub agent: Agent,
    pub session_id: &'a str,
    pub folder: &'a Path,
    pub model: Option<&'a str>,
    pub mode: AgentMode,
}

#[derive(Debug, Default, Clone)]
pub struct ChatPatch {
    pub title: Option<String>,
    pub agent: Option<Agent>,
    pub session_id: Option<String>,
    pub folder: Option<PathBuf>,
    pub model: Option<Option<String>>,
    pub mode: Option<AgentMode>,
    pub archived: Option<bool>,
}

#[derive(Deserialize)]
struct LegacyChat {
    session: String,
    folder: PathBuf,
    #[serde(default)]
    at: u64,
}

pub struct ChatStore {
    conn: Connection,
}

impl ChatStore {
    pub fn open(home_dir: &Path) -> Result<Self, String> {
        let path = home_dir.join(DB_FILE);
        let conn = Connection::open(&path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
        conn.busy_timeout(Duration::from_secs(5)).map_err(|e| e.to_string())?;
        conn.execute_batch("PRAGMA journal_mode = TRUNCATE; PRAGMA foreign_keys = ON;").map_err(|e| e.to_string())?;
        conn.execute_batch(SCHEMA).map_err(|e| format!("cannot initialize {}: {e}", path.display()))?;
        let mut store = Self { conn };
        store.migrate_legacy_json(home_dir);
        Ok(store)
    }

    fn migrate_legacy_json(&mut self, home_dir: &Path) {
        let done: Option<String> = self
            .conn
            .query_row("SELECT value FROM meta WHERE key = 'migrated_json'", [], |r| r.get(0))
            .optional()
            .ok()
            .flatten();
        if done.is_some() {
            return;
        }
        let legacy_path = home_dir.join(LEGACY_JSON);
        if let Ok(bytes) = std::fs::read(&legacy_path)
            && let Ok(entries) = serde_json::from_slice::<BTreeMap<String, LegacyChat>>(&bytes)
        {
            for (raw_id, entry) in entries {
                let mut parts = raw_id.split(' ');
                let (Some(board), Some(task_key), Some(agent_str)) = (parts.next(), parts.next(), parts.next()) else {
                    continue;
                };
                let Some((project, _)) = task_key.split_once('#') else { continue };
                let Some(agent) = Agent::ALL.into_iter().find(|a| a.id() == agent_str) else { continue };
                let Ok(id) = new_uuid() else { continue };
                let ts = if entry.at > 0 {
                    self.conn
                        .query_row(
                            "SELECT strftime('%Y-%m-%dT%H:%M:%SZ', ?1, 'unixepoch')",
                            params![entry.at as i64],
                            |r| r.get::<_, String>(0),
                        )
                        .ok()
                } else {
                    None
                };
                let _ = self.conn.execute(
                    "INSERT OR IGNORE INTO chats (id, board, project, task_key, title, title_custom, agent, session_id, folder, model, mode, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6, ?7, ?8, '', 'auto', coalesce(?9, strftime('%Y-%m-%dT%H:%M:%SZ', 'now')), coalesce(?9, strftime('%Y-%m-%dT%H:%M:%SZ', 'now')))",
                    params![
                        id,
                        board,
                        project,
                        task_key,
                        task_key,
                        agent.id(),
                        entry.session,
                        entry.folder.to_string_lossy().as_ref(),
                        ts,
                    ],
                );
            }
        }
        let _ = self.conn.execute("INSERT OR REPLACE INTO meta (key, value) VALUES ('migrated_json', '1')", []);
    }

    pub fn list(&self, board: &str, shared: bool, include_archived: bool) -> Result<Vec<ChatRecord>, String> {
        let sql = if include_archived {
            "SELECT id, board, project, task_key, title, title_custom, agent, session_id, folder, model, mode, archived, created_at, updated_at
             FROM chats WHERE board = ?1 ORDER BY updated_at DESC, created_at DESC"
        } else {
            "SELECT id, board, project, task_key, title, title_custom, agent, session_id, folder, model, mode, archived, created_at, updated_at
             FROM chats WHERE board = ?1 AND archived = 0 ORDER BY updated_at DESC, created_at DESC"
        };
        let mut stmt = self.conn.prepare(sql).map_err(|e| e.to_string())?;
        let rows = stmt.query_map(params![board], |r| parse_chat(r, shared)).map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn get(&self, id: &str, current_host: Option<&str>) -> Result<Option<ChatRecord>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, board, project, task_key, title, title_custom, agent, session_id, folder, model, mode, archived, created_at, updated_at
                 FROM chats WHERE id = ?1",
            )
            .map_err(|e| e.to_string())?;
        stmt.query_row(params![id], |r| {
            let b: String = r.get(1)?;
            let shared = current_host.is_some_and(|h| h == b);
            parse_chat(r, shared)
        })
        .optional()
        .map_err(|e| e.to_string())
    }

    pub fn find_for_task(
        &self,
        board: &str,
        shared: bool,
        task_key: &str,
        agent: Option<Agent>,
    ) -> Result<Option<ChatRecord>, String> {
        let (sql, agent_id) = match agent {
            Some(a) => (
                "SELECT id, board, project, task_key, title, title_custom, agent, session_id, folder, model, mode, archived, created_at, updated_at
                 FROM chats WHERE board = ?1 AND task_key = ?2 AND agent = ?3 AND archived = 0
                 ORDER BY updated_at DESC LIMIT 1",
                Some(a.id()),
            ),
            None => (
                "SELECT id, board, project, task_key, title, title_custom, agent, session_id, folder, model, mode, archived, created_at, updated_at
                 FROM chats WHERE board = ?1 AND task_key = ?2 AND archived = 0
                 ORDER BY updated_at DESC LIMIT 1",
                None,
            ),
        };
        let mut stmt = self.conn.prepare(sql).map_err(|e| e.to_string())?;
        let row = match agent_id {
            Some(a) => stmt.query_row(params![board, task_key, a], |r| parse_chat(r, shared)),
            None => stmt.query_row(params![board, task_key], |r| parse_chat(r, shared)),
        };
        row.optional().map_err(|e| e.to_string())
    }

    pub fn create(&self, new: NewChat<'_>, shared: bool) -> Result<ChatRecord, String> {
        self.conn
            .execute(
                "INSERT INTO chats (id, board, project, task_key, title, title_custom, agent, session_id, folder, model, mode)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    new.id,
                    new.board,
                    new.project,
                    new.task_key,
                    new.title,
                    i32::from(new.title_custom),
                    new.agent.id(),
                    new.session_id,
                    new.folder.to_string_lossy().as_ref(),
                    new.model.unwrap_or(""),
                    new.mode.as_str(),
                ],
            )
            .map_err(|e| e.to_string())?;
        let host = shared.then_some(new.board);
        self.get(new.id, host)?.ok_or_else(|| "created chat is missing".into())
    }

    pub fn update(&self, id: &str, patch: &ChatPatch, current_host: Option<&str>) -> Result<ChatRecord, String> {
        let mut chat = self.get(id, current_host)?.ok_or_else(|| "chat not found".to_string())?;
        if let Some(title) = &patch.title {
            let trimmed = title.trim();
            if !trimmed.is_empty() {
                chat.title = trimmed.to_string();
                chat.title_custom = true;
            }
        }
        if let Some(agent) = patch.agent
            && agent != chat.agent
        {
            chat.agent = agent;
            chat.session_id.clear();
        }
        if let Some(session_id) = &patch.session_id {
            chat.session_id = session_id.clone();
        }
        if let Some(folder) = &patch.folder
            && *folder != chat.folder
        {
            chat.folder = folder.clone();
            chat.session_id.clear();
        }
        if let Some(model) = &patch.model {
            chat.model = model.clone().filter(|m| !m.trim().is_empty());
        }
        if let Some(mode) = patch.mode {
            chat.mode = mode;
        }
        if let Some(archived) = patch.archived {
            chat.archived = archived;
        }
        self.conn
            .execute(
                "UPDATE chats
                 SET title = ?2, title_custom = ?3, agent = ?4, session_id = ?5, folder = ?6,
                     model = ?7, mode = ?8, archived = ?9, updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
                 WHERE id = ?1",
                params![
                    id,
                    chat.title,
                    i32::from(chat.title_custom),
                    chat.agent.id(),
                    chat.session_id,
                    chat.folder.to_string_lossy().as_ref(),
                    chat.model.as_deref().unwrap_or(""),
                    chat.mode.as_str(),
                    i32::from(chat.archived),
                ],
            )
            .map_err(|e| e.to_string())?;
        self.get(id, current_host)?.ok_or_else(|| "chat not found".into())
    }

    /// Updates a chat's title automatically (from ticket rename or first prompt) unless manually renamed.
    pub fn sync_auto_title(&self, id: &str, title: &str) -> Result<(), String> {
        let trimmed = title.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        self.conn
            .execute(
                "UPDATE chats SET title = ?2 WHERE id = ?1 AND title_custom = 0 AND title != ?2",
                params![id, trimmed],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Syncs titles for all non-custom ticket chats on a board when task titles are known.
    pub fn sync_task_titles(&self, board: &str, task_key: &str, title: &str) -> Result<(), String> {
        let trimmed = title.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        self.conn
            .execute(
                "UPDATE chats SET title = ?3 WHERE board = ?1 AND task_key = ?2 AND title_custom = 0 AND title != ?3",
                params![board, task_key, trimmed],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn touch(&self, id: &str) -> Result<(), String> {
        self.conn
            .execute("UPDATE chats SET updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now') WHERE id = ?1", params![id])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn delete(&self, id: &str) -> Result<bool, String> {
        let n = self.conn.execute("DELETE FROM chats WHERE id = ?1", params![id]).map_err(|e| e.to_string())?;
        Ok(n > 0)
    }

    pub fn messages(&self, chat_id: &str) -> Result<Vec<MessageRecord>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, chat_id, role, author, body, images, steps, posted_to_task, created_at
                 FROM messages WHERE chat_id = ?1 ORDER BY id ASC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt.query_map(params![chat_id], parse_message).map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn get_message(&self, message_id: i64) -> Result<Option<MessageRecord>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, chat_id, role, author, body, images, steps, posted_to_task, created_at
                 FROM messages WHERE id = ?1",
            )
            .map_err(|e| e.to_string())?;
        stmt.query_row(params![message_id], parse_message).optional().map_err(|e| e.to_string())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn add_message(
        &self,
        chat_id: &str,
        role: &str,
        author: &str,
        body: &str,
        images: &[String],
        steps: &[StepRecord],
        posted_to_task: bool,
    ) -> Result<MessageRecord, String> {
        let images_json = serde_json::to_string(images).unwrap_or_else(|_| "[]".into());
        let steps_json = serde_json::to_string(steps).unwrap_or_else(|_| "[]".into());
        self.conn
            .execute(
                "INSERT INTO messages (chat_id, role, author, body, images, steps, posted_to_task)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![chat_id, role, author, body, images_json, steps_json, i32::from(posted_to_task)],
            )
            .map_err(|e| e.to_string())?;
        let id = self.conn.last_insert_rowid();
        let _ = self.touch(chat_id);
        self.get_message(id)?.ok_or_else(|| "inserted message is missing".into())
    }

    pub fn mark_message_posted(&self, message_id: i64) -> Result<(), String> {
        self.conn
            .execute("UPDATE messages SET posted_to_task = 1 WHERE id = ?1", params![message_id])
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

fn parse_chat(r: &Row<'_>, shared: bool) -> rusqlite::Result<ChatRecord> {
    let agent_str: String = r.get(6)?;
    let agent = if agent_str == "gemini" { Agent::Gemini } else { Agent::Claude };
    let folder: String = r.get(8)?;
    let model: String = r.get(9)?;
    let mode_str: String = r.get(10)?;
    Ok(ChatRecord {
        id: r.get(0)?,
        board: r.get(1)?,
        shared,
        project: r.get(2)?,
        task_key: r.get(3)?,
        title: r.get(4)?,
        title_custom: r.get::<_, i32>(5)? != 0,
        agent,
        session_id: r.get(7)?,
        folder: PathBuf::from(folder),
        model: (!model.trim().is_empty()).then_some(model),
        mode: AgentMode::from_str_lossy(&mode_str),
        archived: r.get::<_, i32>(11)? != 0,
        created_at: r.get(12)?,
        updated_at: r.get(13)?,
    })
}

fn parse_message(r: &Row<'_>) -> rusqlite::Result<MessageRecord> {
    let images_raw: String = r.get(5)?;
    let steps_raw: String = r.get(6)?;
    Ok(MessageRecord {
        id: r.get(0)?,
        chat_id: r.get(1)?,
        role: r.get(2)?,
        author: r.get(3)?,
        body: r.get(4)?,
        images: serde_json::from_str(&images_raw).unwrap_or_default(),
        steps: serde_json::from_str(&steps_raw).unwrap_or_default(),
        posted_to_task: r.get::<_, i32>(7)? != 0,
        created_at: r.get(8)?,
    })
}

pub fn new_uuid() -> Result<String, String> {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).map_err(|e| format!("cannot make an id: {e}"))?;
    (b[6], b[8]) = (b[6] & 0x0f | 0x40, b[8] & 0x3f | 0x80);
    let hex: String = b.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stores_chats_messages_and_migrates_legacy_json() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(LEGACY_JSON),
            r#"{"own api#12 claude":{"session":"s-old","folder":"C:/code/api","at":1700000000}}"#,
        )
        .unwrap();
        let store = ChatStore::open(dir.path()).unwrap();
        let migrated = store.list("own", false, false).unwrap();
        assert_eq!(migrated.len(), 1);
        assert_eq!(migrated[0].task_key.as_deref(), Some("api#12"));
        assert_eq!(migrated[0].session_id, "s-old");

        // Syncing ticket title updates non-custom chats, but leaves custom-renamed chats alone.
        store.sync_task_titles("own", "api#12", "Add login page").unwrap();
        let found = store.find_for_task("own", false, "api#12", Some(Agent::Claude)).unwrap().unwrap();
        assert_eq!(found.title, "Add login page");

        let free_id = new_uuid().unwrap();
        let free = store
            .create(
                NewChat {
                    id: &free_id,
                    board: "own",
                    project: "api",
                    task_key: None,
                    title: "New chat",
                    title_custom: false,
                    agent: Agent::Gemini,
                    session_id: "",
                    folder: Path::new("C:/code/api"),
                    model: Some("gemini-4-neon-medium"),
                    mode: AgentMode::Auto,
                },
                false,
            )
            .unwrap();
        assert_eq!(free.model.as_deref(), Some("gemini-4-neon-medium"));
        let msg = store
            .add_message(
                &free.id,
                "assistant",
                "gemini",
                "Done!",
                &[],
                &[StepRecord {
                    id: "1".into(),
                    tool: "read_file".into(),
                    label: "reading main.rs".into(),
                    detail: None,
                    status: "completed".into(),
                }],
                false,
            )
            .unwrap();
        assert_eq!(store.messages(&free.id).unwrap().len(), 1);
        store.mark_message_posted(msg.id).unwrap();
        assert!(store.get_message(msg.id).unwrap().unwrap().posted_to_task);
    }
}
