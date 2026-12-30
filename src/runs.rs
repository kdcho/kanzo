//! Multi-chat streaming agent runner for Kanzo.
//! Manages concurrent per-chat turns for Claude (`claude -p --output-format stream-json`) and
//! Gemini (`agy acp --sandbox`), persists transcripts to `chats.db`, snapshots file changes for
//! VS Code diffing, and posts milestone summaries to tickets on the local or shared board.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use rmcp::model::{ClientConfig, Implementation};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::acp::{self, AcpTurn};
use crate::agents::{self, Agent, AgentMode, Session};
use crate::changes::{self, Changed, Left, Snapshot};
use crate::chats::{self, ChatPatch, ChatRecord, ChatStore, MessageRecord, NewChat, StepRecord};
use crate::home::{Extra, Home};
use crate::push::{Escalation, Push};
use crate::share::{self, Net};

/// Legacy chat mapping file (migrated automatically into `chats.db`; kept for `sync.rs` test exclusions).
#[cfg(test)]
pub const FILE: &str = "chats.json";

/// The files agents changed on each task or chat, in the data folder. Local to this computer.
pub const CHANGES: &str = "changes.json";

/// Read-only / refinement timeout (excluding time waiting on user permission prompts).
const LONGEST: Duration = Duration::from_secs(20 * 60);

/// Work / interactive turn timeout (excluding time waiting on user permission prompts).
const LONGEST_WORK: Duration = Duration::from_secs(90 * 60);

/// What Claude runs without asking in `accept-edits` mode: project checks and builds.
const CHECKS: [&str; 24] = [
    "go test",
    "go build",
    "go vet",
    "go fmt",
    "gofmt",
    "cargo test",
    "cargo build",
    "cargo check",
    "cargo clippy",
    "cargo fmt",
    "npm test",
    "npm run test",
    "npm run build",
    "npm run lint",
    "npm run check",
    "npm run typecheck",
    "pnpm test",
    "yarn test",
    "node --check",
    "npx tsc",
    "pytest",
    "dotnet test",
    "dotnet build",
    "make test",
];

/// Always-ask rules in Claude's `accept-edits` mode.
const ASKS: [&str; 12] = [
    "rm",
    "rmdir",
    "rd",
    "del",
    "erase",
    "ri",
    "Remove-Item",
    "git push",
    "git reset",
    "git clean",
    "git checkout",
    "git restore",
];

/// Always-ask rules in Claude's `auto` mode (irreversible actions & pushes, including `-C` / `-c`).
const ASKS_AUTO: [&str; 32] = [
    "rm -r",
    "rm -rf",
    "rm -fr",
    "rm -R",
    "rm -Rf",
    "rm --recursive",
    "rm * -r",
    "rm * -r *",
    "rm * -rf",
    "rm * -rf *",
    "rm * -fr*",
    "rm *-Recurse*",
    "Bash(rmdir *)",
    "Bash(rd *)",
    "Remove-Item *-Recurse*",
    "Remove-Item * -r",
    "Remove-Item *-r *",
    "git push",
    "git * push",
    "git * push *",
    "git reset",
    "git * reset *",
    "git clean",
    "git * clean *",
    "git checkout",
    "git * checkout *",
    "git restore",
    "git * restore *",
    "git stash drop",
    "git stash clear",
    "git branch -D",
    "git * branch -D *",
];

/// Board tools allowed for in-app runs (`delete_task` is also blocked in `mcp.rs` via `KANZO_NO_DELETE`).
pub const BOARD_TOOLS: [&str; 7] =
    ["get_task", "list_tasks", "list_projects", "refine_task", "update_task", "create_task", "next_task"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Why {
    #[default]
    Chat,
    Mention,
    Refine,
    Work,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Running,
    Failed,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Ask {
    pub agent: Agent,
    /// Like `api#12`.
    pub task: String,
    #[serde(default)]
    pub shared: bool,
    #[serde(default = "default_mention")]
    pub why: Why,
    #[serde(default)]
    pub new: bool,
}

fn default_mention() -> Why {
    Why::Mention
}

#[derive(Debug, Clone, Copy)]
pub struct PermissionDecision {
    pub allow: bool,
    pub always: bool,
}

/// Something an agent wants to run or edit that requires user approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Question {
    pub id: String,
    pub tool: String,
    pub what: String,
    pub about: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub always: Option<String>,
}

struct PendingQuestion {
    question: Question,
    respond: Option<oneshot::Sender<PermissionDecision>>,
}

/// The user's answer to a permission prompt.
#[derive(Debug, Deserialize)]
pub struct Answer {
    pub question: String,
    pub allow: bool,
    #[serde(default)]
    pub always: bool,
}

pub enum DriverEvent {
    SessionId(String),
    AutoTitle(String),
    ModelsUpdated,
    TextDelta(String),
    Step(StepRecord),
    Refining,
    MovedToReview,
    AskPermission { question: Question, respond: oneshot::Sender<PermissionDecision> },
}

struct Run {
    id: u64,
    chat_id: String,
    project: String,
    task: Option<String>,
    agent: Agent,
    shared: bool,
    why: Why,
    state: State,
    doing: String,
    streaming_body: String,
    streaming_steps: Vec<StepRecord>,
    error: Option<String>,
    started: Instant,
    stop: CancellationToken,
    questions: Vec<PendingQuestion>,
}

#[derive(Clone, Serialize)]
pub struct Shown {
    pub id: u64,
    pub chat_id: String,
    pub project: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    pub agent: Agent,
    pub shared: bool,
    pub why: Why,
    pub state: State,
    pub doing: String,
    pub streaming_body: String,
    pub streaming_steps: Vec<StepRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub seconds: u64,
    pub questions: Vec<Question>,
}

#[derive(Serialize)]
pub struct ChatOf {
    pub id: String,
    pub agent: Agent,
    pub task: String,
    pub shared: bool,
    pub at: u64,
    pub resumes: bool,
}

#[derive(Clone, Serialize)]
pub struct FileOf {
    pub path: String,
    /// The top folder of its repo, if it isn't the project's own.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<PathBuf>,
    /// `new`, `edited`, or `deleted`.
    pub how: &'static str,
}

#[derive(Clone, Serialize)]
pub struct ChangesOf {
    pub task: String,
    pub shared: bool,
    pub files: Vec<FileOf>,
}

#[derive(Serialize)]
pub struct Now {
    pub runs: Vec<Shown>,
    pub chats: Vec<ChatOf>,
    pub changes: Vec<ChangesOf>,
}

#[derive(Serialize)]
pub struct ChatOverview {
    #[serde(flatten)]
    pub chat: ChatRecord,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run: Option<Shown>,
    pub changed_files: usize,
}

#[derive(Serialize)]
pub struct ChatDetail {
    pub chat: ChatRecord,
    pub messages: Vec<MessageRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run: Option<Shown>,
    pub changes: Vec<FileOf>,
}

#[derive(Debug, Deserialize)]
pub struct CreateChatReq {
    pub project: String,
    #[serde(default)]
    pub shared: bool,
    pub task_key: Option<String>,
    pub title: Option<String>,
    pub agent: Option<Agent>,
    pub model: Option<String>,
    pub mode: Option<AgentMode>,
    #[serde(default)]
    pub new: bool,
    /// Optional immediate action (`refine`, `work`) or initial user prompt.
    pub why: Option<Why>,
    pub message: Option<String>,
    #[serde(default)]
    pub images: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct PatchChatReq {
    pub title: Option<String>,
    pub agent: Option<Agent>,
    pub model: Option<String>,
    pub mode: Option<AgentMode>,
    pub archived: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct SendMessageReq {
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub images: Vec<String>,
    pub model: Option<String>,
    pub mode: Option<AgentMode>,
    /// The user reviewed the task and asks for changes: the agent hands it back to review after.
    #[serde(default)]
    pub changes: bool,
}

#[derive(Default)]
struct Inner {
    last: u64,
    runs: Vec<Run>,
}

pub struct Runs {
    home: Home,
    push: Arc<Push>,
    inner: Mutex<Inner>,
    saving: Mutex<()>,
    events: broadcast::Sender<String>,
}

struct TurnSpec {
    run_id: u64,
    chat: ChatRecord,
    host: Option<String>,
    why: Why,
    user_text: Option<String>,
    images: Vec<String>,
    changes: bool,
    stop: CancellationToken,
}

impl Runs {
    pub fn new(home: Home, push: Arc<Push>) -> Self {
        let _ = ChatStore::open(&home.dir);
        let (events, _) = broadcast::channel(512);
        Self { home, push, inner: Mutex::default(), saving: Mutex::default(), events }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<String> {
        self.events.subscribe()
    }

    fn emit(&self, payload: Value) {
        let _ = self.events.send(payload.to_string());
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn store(&self) -> Result<ChatStore, String> {
        ChatStore::open(&self.home.dir)
    }

    fn shown_of(r: &Run) -> Shown {
        Shown {
            id: r.id,
            chat_id: r.chat_id.clone(),
            project: r.project.clone(),
            task: r.task.clone(),
            agent: r.agent,
            shared: r.shared,
            why: r.why,
            state: r.state,
            doing: r.doing.clone(),
            streaming_body: r.streaming_body.clone(),
            streaming_steps: r.streaming_steps.clone(),
            error: r.error.clone(),
            seconds: r.started.elapsed().as_secs(),
            questions: r.questions.iter().map(|p| p.question.clone()).collect(),
        }
    }

    fn changes_map(&self) -> BTreeMap<String, Changed> {
        let text = std::fs::read(self.home.dir.join(CHANGES)).unwrap_or_default();
        serde_json::from_slice(&text).unwrap_or_default()
    }

    fn files_of(all: &Changed) -> Vec<FileOf> {
        let own = Self::files_in(all, None);
        own.into_iter().chain(all.others.iter().flat_map(|c| Self::files_in(c, Some(&c.root)))).collect()
    }

    fn files_in(all: &Changed, repo: Option<&PathBuf>) -> Vec<FileOf> {
        all.files
            .iter()
            .filter_map(|(path, was)| {
                let how = match (was, all.root.join(path).is_file()) {
                    (None, true) => "new",
                    (Some(_), true) => "edited",
                    (Some(_), false) => "deleted",
                    (None, false) => return None,
                };
                Some(FileOf { path: path.clone(), repo: repo.cloned(), how })
            })
            .collect()
    }

    fn change_key_for(host: Option<&str>, chat: &ChatRecord) -> String {
        match &chat.task_key {
            Some(task) => task_id(host, task),
            None => task_id(host, &format!("chat:{}", chat.id)),
        }
    }

    /// `before` has the project's own repo first, or none in its place.
    async fn note_changes(self: &Arc<Self>, host: Option<&str>, chat: &ChatRecord, before: Vec<Option<Snapshot>>) {
        let runs = self.clone();
        let id = Self::change_key_for(host, chat);
        let note = move || {
            let pairs: Vec<_> = before
                .into_iter()
                .map(|before| before.and_then(|b| changes::snapshot(&b.root).map(|after| (b, after))))
                .collect();
            let _saving = runs.saving.lock().unwrap_or_else(PoisonError::into_inner);
            let mut all = runs.changes_map();
            let task = all.entry(id).or_default();
            for (at, (before, after)) in pairs.iter().enumerate().filter_map(|(at, p)| Some((at, p.as_ref()?))) {
                if at == 0 {
                    changes::add(task, before, after);
                } else {
                    changes::add_other(task, before, after);
                }
            }
            all.retain(|_, c| !c.is_empty());
            let saved = serde_json::to_vec_pretty(&all).map_err(std::io::Error::other);
            if let Err(e) = saved.and_then(|text| crate::home::write_whole(&runs.home.dir.join(CHANGES), &text)) {
                eprintln!("kanzo: cannot save {CHANGES}: {e}");
            }
        };
        let _ = tokio::task::spawn_blocking(note).await;
    }

    /// Opens a task's or chat's repo in VS Code, or compares one changed file via `code --diff`.
    /// `repo` is the top folder of the file's repo, if it isn't the project's own.
    pub async fn look(
        self: Arc<Self>,
        target: String,
        shared: bool,
        file: Option<String>,
        repo: Option<PathBuf>,
    ) -> Result<(), String> {
        let path = search_path().await;
        let look = move || {
            let host = board_of(&self.home, shared)?;
            let folder = if let Some(chat_id) = target.strip_prefix("chat:") {
                let store = self.store()?;
                store.get(chat_id, host.as_deref())?.map(|c| c.folder).ok_or_else(|| "chat not found".to_string())?
            } else {
                agents::folder_of(&self.home, &target)?
            };
            let Some(file) = file else { return changes::open_folder(&path, &folder) };
            let id = task_id(host.as_deref(), &target);
            let all = self.changes_map().remove(&id).unwrap_or_default();
            let changed = all.of(repo.as_deref()).ok_or_else(|| format!("no agent changed {file} here"))?;
            changes::open_file(&path, changed, &file)
        };
        tokio::task::spawn_blocking(look).await.map_err(|e| e.to_string())?
    }

    /// Lists all chats for the requested board (`local` or `shared`), enriched with live run & diff counts.
    pub fn list_chats(&self, shared: bool, include_archived: bool) -> Result<Vec<ChatOverview>, String> {
        let host = board_of(&self.home, shared)?;
        let board_name = host.as_deref().unwrap_or(OWN);
        let store = self.store()?;
        // Sync local ticket titles passively when viewing local board.
        if host.is_none()
            && let Ok(db) = self.home.store()
            && let Ok((tasks, _)) = db.list_tasks_keeping_done(None, None, None)
        {
            for t in tasks {
                let _ = store.sync_task_titles(OWN, &t.key(), &t.title);
            }
        }
        let records = store.list(board_name, shared, include_archived)?;
        let changes = self.changes_map();
        let inner = self.lock();
        Ok(records
            .into_iter()
            .map(|chat| {
                let run = inner.runs.iter().find(|r| r.chat_id == chat.id).map(Self::shown_of);
                let ckey = Self::change_key_for(host.as_deref(), &chat);
                let changed_files = changes.get(&ckey).map_or(0, |c| Self::files_of(c).len());
                ChatOverview { chat, run, changed_files }
            })
            .collect())
    }

    pub fn get_chat_detail(&self, chat_id: &str) -> Result<ChatDetail, String> {
        let host = joined(&self.home);
        let store = self.store()?;
        let chat = store.get(chat_id, host.as_deref())?.ok_or_else(|| "chat not found".to_string())?;
        let messages = store.messages(chat_id)?;
        let run = self.lock().runs.iter().find(|r| r.chat_id == chat_id).map(Self::shown_of);
        let board_host = chat.shared.then_some(chat.board.as_str());
        let ckey = Self::change_key_for(board_host, &chat);
        let changes = self.changes_map().get(&ckey).map(Self::files_of).unwrap_or_default();
        Ok(ChatDetail { chat, messages, run, changes })
    }

    /// What is left in a ticket chat's repos before the ticket is really done: in the project's own
    /// one, and in each other one that has work on the ticket.
    pub async fn left(&self, chat_id: &str) -> Result<Vec<Left>, String> {
        let chat = self.store()?.get(chat_id, joined(&self.home).as_deref())?.ok_or("chat not found")?;
        let task = chat.task_key.clone().ok_or("this chat has no ticket")?;
        let changed = self.changes_map().remove(&Self::change_key_for(chat.shared.then_some(&chat.board), &chat));
        let changed = changed.unwrap_or_default();
        let (home, ticket) = (self.home.clone(), task.clone());
        let folders = move || {
            let mut folders = vec![(None, chat.folder.clone())];
            for (folder, root) in other_repos(&home, &chat) {
                if changed.of(Some(&root)).is_some() || changes::has_branch_of(&folder, &ticket) {
                    let name = folder.file_name().unwrap_or(folder.as_os_str()).to_string_lossy().into_owned();
                    folders.push((Some(name), folder));
                }
            }
            folders
        };
        let folders = tokio::task::spawn_blocking(folders).await.map_err(|e| e.to_string())?;
        let looks: Vec<_> = folders
            .into_iter()
            .map(|(repo, folder)| {
                let task = task.clone();
                tokio::spawn(async move { Some(Left { repo, ..left_in(folder, task).await? }) })
            })
            .collect();
        let mut all = Vec::new();
        for look in looks {
            all.extend(look.await.map_err(|e| e.to_string())?);
        }
        Ok(all)
    }

    pub fn patch_chat(&self, chat_id: &str, req: PatchChatReq) -> Result<ChatRecord, String> {
        let host = joined(&self.home);
        let store = self.store()?;
        let patch = ChatPatch {
            title: req.title,
            agent: req.agent,
            model: req.model.map(|m| (!m.trim().is_empty()).then_some(m)),
            mode: req.mode,
            archived: req.archived,
            ..Default::default()
        };
        let updated = store.update(chat_id, &patch, host.as_deref())?;
        self.emit(json!({ "type": "chat_updated", "chat_id": chat_id }));
        Ok(updated)
    }

    pub fn delete_chat(&self, chat_id: &str) -> Result<(), String> {
        self.stop_chat(chat_id);
        let store = self.store()?;
        store.delete(chat_id)?;
        self.emit(json!({ "type": "chat_deleted", "chat_id": chat_id }));
        Ok(())
    }

    /// Syncs known task titles from the frontend or board into non-custom ticket chats.
    pub fn sync_titles(&self, shared: bool, titles: BTreeMap<String, String>) -> Result<(), String> {
        let host = board_of(&self.home, shared)?;
        let board_name = host.as_deref().unwrap_or(OWN);
        let store = self.store()?;
        for (task_key, title) in titles {
            let _ = store.sync_task_titles(board_name, &task_key, &title);
        }
        Ok(())
    }

    /// Creates or opens a ticket chat or freeform project chat, and optionally starts a turn.
    pub async fn create_or_open_chat(self: &Arc<Self>, req: CreateChatReq) -> Result<ChatDetail, String> {
        let host = board_of(&self.home, req.shared)?;
        let board_name = host.as_deref().unwrap_or(OWN);
        let folder = agents::folder_of(&self.home, &format!("{}#1", req.project))?;
        let agent = req.agent.unwrap_or(Agent::Gemini);
        let pref = self.home.agent_pref(agent).map_err(|e| format!("{e:#}"))?;
        let mode = req.mode.unwrap_or(pref.mode);
        let model = req.model.or(pref.model);

        let task_title = match &req.task_key {
            Some(task_key) => {
                // Validate key format strictly.
                let _ = agents::folder_of(&self.home, task_key)?;
                self.fetch_task(host.as_deref(), task_key)
                    .await
                    .ok()
                    .and_then(|t| t["title"].as_str().map(String::from))
            }
            None => None,
        };

        let chat = {
            let store = self.store()?;
            let reused = match (&req.task_key, req.new) {
                (Some(tk), false) => store.find_for_task(board_name, req.shared, tk, req.agent)?,
                _ => None,
            };
            match reused {
                Some(existing) => {
                    if let Some(t) = &task_title {
                        let _ = store.sync_auto_title(&existing.id, t);
                    }
                    let mut patch = ChatPatch::default();
                    let mut dirty = false;
                    if existing.folder != folder {
                        patch.folder = Some(folder.clone());
                        dirty = true;
                    }
                    if let Some(a) = req.agent
                        && a != existing.agent
                    {
                        patch.agent = Some(a);
                        dirty = true;
                    }
                    if req.mode.is_some() {
                        patch.mode = req.mode;
                        dirty = true;
                    }
                    if dirty {
                        store.update(&existing.id, &patch, host.as_deref())?
                    } else {
                        store.get(&existing.id, host.as_deref())?.unwrap_or(existing)
                    }
                }
                None => {
                    let id = chats::new_uuid()?;
                    let (title, custom) = match (&req.title, &task_title, &req.task_key) {
                        (Some(t), _, _) if !t.trim().is_empty() => (t.trim().to_string(), req.task_key.is_none()),
                        (_, Some(t), _) if !t.trim().is_empty() => (t.trim().to_string(), false),
                        (_, _, Some(tk)) => (tk.clone(), false),
                        _ => ("New chat".to_string(), false),
                    };
                    store.create(
                        NewChat {
                            id: &id,
                            board: board_name,
                            project: &req.project,
                            task_key: req.task_key.as_deref(),
                            title: &title,
                            title_custom: custom,
                            agent,
                            session_id: "",
                            folder: &folder,
                            model: model.as_deref(),
                            mode,
                        },
                        req.shared,
                    )?
                }
            }
        };

        self.emit(json!({ "type": "chat_created", "chat_id": chat.id }));

        // Trigger initial turn if requested (`why: Refine | Work` or initial `message`).
        if let Some(msg) = req.message.filter(|m| !m.trim().is_empty() || !req.images.is_empty()) {
            let _ = self
                .send_message(
                    &chat.id,
                    SendMessageReq { body: msg, images: req.images, model: None, mode: None, changes: false },
                )
                .await?;
        } else if let Some(why @ (Why::Refine | Why::Work | Why::Mention)) = req.why {
            self.start_turn(chat.clone(), host, why, None, Vec::new(), false)?;
        }

        self.get_chat_detail(&chat.id)
    }

    /// Sends a user message inside an existing chat and launches the agent's streaming turn.
    pub async fn send_message(self: &Arc<Self>, chat_id: &str, req: SendMessageReq) -> Result<ChatDetail, String> {
        let body = req.body.trim().to_string();
        if body.is_empty() && req.images.is_empty() {
            return Err("message cannot be empty".into());
        }
        let joined_host = joined(&self.home);
        let mut chat = {
            let store = self.store()?;
            let mut chat = store.get(chat_id, joined_host.as_deref())?.ok_or_else(|| "chat not found".to_string())?;
            if req.model.is_some() || req.mode.is_some() {
                chat = store.update(
                    chat_id,
                    &ChatPatch {
                        model: req.model.map(|m| (!m.trim().is_empty()).then_some(m)),
                        mode: req.mode,
                        ..Default::default()
                    },
                    joined_host.as_deref(),
                )?;
            }
            if chat.task_key.is_none()
                && !chat.title_custom
                && (chat.title == "New chat" || chat.title.is_empty())
                && !body.is_empty()
            {
                let first_line = body.lines().next().unwrap_or(&body);
                let auto = shorten(first_line, 52);
                let _ = store.sync_auto_title(chat_id, &auto);
                chat.title = auto;
            }
            store.add_message(chat_id, "user", "me", &body, &req.images, &[], false)?;
            chat
        };
        let host = board_of(&self.home, chat.shared)?;
        if let Some(tk) = &chat.task_key
            && !chat.title_custom
            && let Ok(t) = self.fetch_task(host.as_deref(), tk).await
            && let Some(title) = t["title"].as_str()
        {
            let _ = self.store()?.sync_auto_title(chat_id, title);
            chat.title = title.to_string();
        }
        self.start_turn(chat.clone(), host, Why::Chat, Some(body), req.images, req.changes)?;
        self.get_chat_detail(&chat.id)
    }

    fn start_turn(
        self: &Arc<Self>,
        chat: ChatRecord,
        host: Option<String>,
        why: Why,
        user_text: Option<String>,
        images: Vec<String>,
        changes: bool,
    ) -> Result<u64, String> {
        let stop = CancellationToken::new();
        let run_id = {
            let mut inner = self.lock();
            inner.runs.retain(|r| !(r.chat_id == chat.id && r.state == State::Failed));
            if inner.runs.iter().any(|r| r.chat_id == chat.id && r.state == State::Running) {
                return Err(format!("{} is already running in this chat: stop it first", chat.agent.name()));
            }
            inner.last += 1;
            let id = inner.last;
            inner.runs.push(Run {
                id,
                chat_id: chat.id.clone(),
                project: chat.project.clone(),
                task: chat.task_key.clone(),
                agent: chat.agent,
                shared: chat.shared,
                why,
                state: State::Running,
                doing: "starting".into(),
                streaming_body: String::new(),
                streaming_steps: Vec::new(),
                error: None,
                started: Instant::now(),
                stop: stop.clone(),
                questions: Vec::new(),
            });
            id
        };

        self.emit(json!({ "type": "run_started", "chat_id": chat.id, "run_id": run_id }));

        let spec = TurnSpec { run_id, chat, host, why, user_text, images, changes, stop };
        tokio::spawn(self.clone().execute_turn(spec));
        Ok(run_id)
    }

    async fn execute_turn(self: Arc<Self>, spec: TurnSpec) {
        let mut saw_refining = spec.why == Why::Refine;
        let mut saw_moved_to_review = false;

        // Check task board state before turn (gates read-only refinement and tracks review transitions).
        let (read_only, status_before) = match &spec.chat.task_key {
            Some(task_key) => match self.fetch_task(spec.host.as_deref(), task_key).await {
                Ok(task) => {
                    let status = task["status"].as_str().unwrap_or_default().to_string();
                    let human = task["human"] == true;
                    if let Some(title) = task["title"].as_str()
                        && let Ok(store) = self.store()
                    {
                        let _ = store.sync_auto_title(&spec.chat.id, title);
                    }
                    let ro =
                        spec.why == Why::Refine || spec.chat.mode == AgentMode::Plan || status == "refinement" || human;
                    (ro, Some(status))
                }
                Err(_) => (spec.why == Why::Refine || spec.chat.mode == AgentMode::Plan, None),
            },
            None => (spec.chat.mode == AgentMode::Plan, None),
        };

        // Record a context message in the transcript when triggered from a board action with no user bubble yet.
        if spec.user_text.is_none()
            && let Ok(store) = self.store()
        {
            let note = match (spec.why, spec.chat.task_key.as_deref()) {
                (Why::Refine, Some(tk)) => format!("Refine ticket **{tk}**"),
                (Why::Work, Some(tk)) => format!("Start working on **{tk}**"),
                (Why::Mention, Some(tk)) => format!("Respond to mention on **{tk}**"),
                _ => "Continue".into(),
            };
            let _ = store.add_message(&spec.chat.id, "system", "me", &note, &[], &[], false);
        }

        let before = if !read_only {
            let (home, chat) = (self.home.clone(), spec.chat.clone());
            let look = move || {
                let others = other_repos(&home, &chat).into_iter().map(|(folder, _)| folder);
                std::iter::once(chat.folder.clone()).chain(others).map(|f| changes::snapshot(&f)).collect()
            };
            tokio::task::spawn_blocking(look).await.unwrap_or_default()
        } else {
            Vec::new()
        };

        let longest = if read_only { LONGEST } else { LONGEST_WORK };
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<DriverEvent>();

        // Event consumer task updating live `Run`, `chats.db`, and SSE listeners in real time.
        let runner = self.clone();
        let chat_id = spec.chat.id.clone();
        let is_freeform = spec.chat.task_key.is_none();
        let host_for_ev = spec.host.clone();
        let run_id = spec.run_id;
        let collector = tokio::spawn(async move {
            let mut steps: Vec<StepRecord> = Vec::new();
            let mut refining = false;
            let mut moved_review = false;
            while let Some(ev) = ev_rx.recv().await {
                match ev {
                    DriverEvent::SessionId(sid) => {
                        if let Ok(store) = runner.store() {
                            let _ = store.update(
                                &chat_id,
                                &ChatPatch { session_id: Some(sid), ..Default::default() },
                                host_for_ev.as_deref(),
                            );
                        }
                    }
                    DriverEvent::AutoTitle(title) => {
                        if is_freeform {
                            if let Ok(store) = runner.store() {
                                let _ = store.sync_auto_title(&chat_id, &title);
                            }
                            runner.emit(json!({ "type": "title", "chat_id": chat_id, "title": title }));
                        }
                    }
                    DriverEvent::ModelsUpdated => {
                        runner.emit(json!({ "type": "models_updated" }));
                    }
                    DriverEvent::TextDelta(delta) => {
                        if let Some(r) = runner.lock().runs.iter_mut().find(|r| r.id == run_id) {
                            r.streaming_body.push_str(&delta);
                        }
                        runner.emit(json!({ "type": "delta", "chat_id": chat_id, "text": delta }));
                    }
                    DriverEvent::Step(step) => {
                        if let Some(existing) = steps.iter_mut().find(|s| s.id == step.id) {
                            *existing = step.clone();
                        } else {
                            steps.push(step.clone());
                        }
                        if let Some(r) = runner.lock().runs.iter_mut().find(|r| r.id == run_id) {
                            r.doing = step.label.clone();
                            if let Some(ex) = r.streaming_steps.iter_mut().find(|s| s.id == step.id) {
                                *ex = step.clone();
                            } else {
                                r.streaming_steps.push(step.clone());
                            }
                        }
                        runner.emit(json!({ "type": "step", "chat_id": chat_id, "step": step }));
                    }
                    DriverEvent::Refining => refining = true,
                    DriverEvent::MovedToReview => moved_review = true,
                    DriverEvent::AskPermission { question, respond } => {
                        let first_q = {
                            let mut inner = runner.lock();
                            if let Some(r) = inner.runs.iter_mut().find(|r| r.id == run_id) {
                                r.questions
                                    .push(PendingQuestion { question: question.clone(), respond: Some(respond) });
                                r.questions.len() == 1
                            } else {
                                false
                            }
                        };
                        runner.emit(json!({ "type": "question", "chat_id": chat_id, "question": question }));
                        if first_q {
                            runner.notify_task(&chat_id, host_for_ev.as_deref()).await;
                        }
                    }
                }
            }
            (steps, refining, moved_review)
        });

        let turn_result = tokio::select! {
            r = self.invoke_driver(&spec, read_only, ev_tx) => r.map(Some),
            _ = self.busy_for(spec.run_id, longest) =>
                Err(format!("stopped after {} minutes", longest.as_secs() / 60)),
            _ = spec.stop.cancelled() => Ok(None),
        };

        let (mut steps, ev_refining, ev_review) = collector.await.unwrap_or_default();
        for s in &mut steps {
            if s.status == "in_progress" {
                s.status = if turn_result.is_ok() { "completed".into() } else { "failed".into() };
            }
        }
        saw_refining |= ev_refining;
        saw_moved_to_review |= ev_review;

        if !before.is_empty() {
            self.note_changes(spec.host.as_deref(), &spec.chat, before).await;
        }

        // Check if the task moved to `review` on the board during this turn.
        if !saw_moved_to_review
            && let Some(task_key) = &spec.chat.task_key
            && status_before.as_deref() != Some("review")
            && let Ok(after_task) = self.fetch_task(spec.host.as_deref(), task_key).await
            && after_task["status"].as_str() == Some("review")
        {
            saw_moved_to_review = true;
        }

        let should_post_milestone = spec.chat.task_key.is_some()
            && (spec.why == Why::Refine || spec.why == Why::Mention || saw_refining || saw_moved_to_review);

        let final_outcome = match turn_result {
            Ok(Some(said)) => {
                let mut posted = false;
                if should_post_milestone && let Some(task_key) = &spec.chat.task_key {
                    posted =
                        self.post_comment_to_board(spec.host.as_deref(), &spec.chat, task_key, &said).await.is_ok();
                }
                if let Ok(store) = self.store() {
                    let _ =
                        store.add_message(&spec.chat.id, "assistant", spec.chat.agent.id(), &said, &[], &steps, posted);
                }
                Ok(())
            }
            Ok(None) => {
                // User pressed Stop: save partial streamed text if non-empty so work isn't lost.
                let partial = self
                    .lock()
                    .runs
                    .iter()
                    .find(|r| r.id == spec.run_id)
                    .map(|r| r.streaming_body.clone())
                    .unwrap_or_default();
                if !partial.trim().is_empty()
                    && let Ok(store) = self.store()
                {
                    let _ = store.add_message(
                        &spec.chat.id,
                        "assistant",
                        spec.chat.agent.id(),
                        &format!("{}\n\n*(stopped)*", partial.trim_end()),
                        &[],
                        &steps,
                        false,
                    );
                }
                Ok(())
            }
            Err(e) => Err(e),
        };

        if saw_refining && let Some(task_key) = &spec.chat.task_key {
            self.free_refinement(spec.host.as_deref(), task_key).await;
        }

        let stopped = spec.stop.is_cancelled();
        {
            let mut inner = self.lock();
            match &final_outcome {
                Err(e) if !stopped => {
                    if let Some(r) = inner.runs.iter_mut().find(|r| r.id == spec.run_id) {
                        r.questions.clear();
                        r.state = State::Failed;
                        r.error = Some(shorten(e, 600));
                    }
                    self.emit(json!({ "type": "error", "chat_id": spec.chat.id, "error": shorten(e, 600) }));
                }
                _ => {
                    inner.runs.retain(|r| r.id != spec.run_id);
                    self.emit(json!({ "type": "done", "chat_id": spec.chat.id }));
                }
            }
        }

        if !stopped {
            self.notify_task(&spec.chat.id, spec.host.as_deref()).await;
        }
    }

    async fn invoke_driver(
        &self,
        spec: &TurnSpec,
        read_only: bool,
        events: mpsc::UnboundedSender<DriverEvent>,
    ) -> Result<String, String> {
        let path_env = search_path().await;
        let cli = spec.chat.agent.cli();
        let exe = crate::connect::find(cli, &path_env)
            .ok_or_else(|| format!("{} needs `{cli}`, which isn't installed", spec.chat.agent.name()))?;
        let kanzo_exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let has_session = !spec.chat.session_id.is_empty();
        let mut extras = agents::extras_of(&self.home, &spec.chat.project);
        extras.retain(|e| e.folder != spec.chat.folder);
        // With each turn, as a chat can be older than the folders. A command like `/compact` would
        // take it for its own words.
        let is_command = spec.user_text.as_ref().is_some_and(|t| t.starts_with('/'));
        let about_extras = if is_command { String::new() } else { extras_note(&extras, read_only) };
        let mut prompt_text = build_prompt(spec, read_only, has_session) + &about_extras;
        if spec.chat.agent == Agent::Gemini && (read_only || spec.chat.mode != AgentMode::Auto) {
            let (images, project) = (self.home.images(), &spec.chat.project);
            prompt_text.push_str(&repo_files_hint(&spec.chat.folder, &images, project).await);
            for (n, extra) in extras.iter().enumerate() {
                let hint = repo_files_hint(&extra.folder, &images, &format!("{project}-{}", n + 2)).await;
                if !hint.is_empty() {
                    prompt_text.push_str(&format!("\n\nFor `{}`:{hint}", extra.folder.display()));
                }
            }
        }

        match spec.chat.agent {
            Agent::Gemini => {
                acp::run_turn(AcpTurn {
                    exe: &exe,
                    path_env: &path_env,
                    kanzo_exe: &kanzo_exe,
                    home_dir: &self.home.dir,
                    images_dir: &self.home.images(),
                    folder: &spec.chat.folder,
                    extras: &extras,
                    session_id: has_session.then_some(spec.chat.session_id.as_str()),
                    mode: spec.chat.mode,
                    model: spec.chat.model.as_deref(),
                    allow_git_dir: !read_only && spec.chat.mode != AgentMode::Plan,
                    prompt: &prompt_text,
                    images: &spec.images,
                    events,
                    stop: spec.stop.clone(),
                })
                .await
            }
            Agent::Claude => {
                let first = self
                    .run_claude_once(
                        &exe,
                        &path_env,
                        &kanzo_exe,
                        spec,
                        &extras,
                        read_only,
                        has_session.then_some(spec.chat.session_id.as_str()),
                        &prompt_text,
                        events.clone(),
                    )
                    .await;
                if has_session && first.as_ref().is_err_and(|e| no_chat(e)) {
                    let retry_prompt = build_prompt(spec, read_only, false) + &about_extras;
                    return self
                        .run_claude_once(
                            &exe,
                            &path_env,
                            &kanzo_exe,
                            spec,
                            &extras,
                            read_only,
                            None,
                            &retry_prompt,
                            events,
                        )
                        .await;
                }
                first
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_claude_once(
        &self,
        exe: &Path,
        path_env: &OsString,
        kanzo_exe: &Path,
        spec: &TurnSpec,
        extras: &[Extra],
        read_only: bool,
        session: Option<&str>,
        prompt_text: &str,
        events: mpsc::UnboundedSender<DriverEvent>,
    ) -> Result<String, String> {
        let mut full_prompt = prompt_text.to_string();
        if !spec.images.is_empty() {
            let paths: Vec<String> =
                spec.images.iter().map(|f| self.home.images().join(f).display().to_string()).collect();
            full_prompt.push_str("\n\nAttached image files (read with Read): ");
            full_prompt.push_str(&paths.join(", "));
        }

        let args = claude_arguments(
            read_only,
            spec.chat.mode,
            spec.chat.model.as_deref(),
            &spec.chat.title,
            session,
            kanzo_exe,
            &self.home.dir,
        );

        let mut cmd = Command::new(exe);
        // First, as it takes every value up to the next option.
        for extra in extras {
            cmd.arg("--add-dir").arg(&extra.folder);
        }
        cmd.args(&args).env("PATH", path_env);
        cmd.env("KANZO_HOME", &self.home.dir);
        cmd.env("KANZO_NO_DELETE", "1");
        cmd.current_dir(&spec.chat.folder).kill_on_drop(true);
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000);
        #[cfg(unix)]
        cmd.process_group(0);

        let mut tree = Tree(cmd.spawn().map_err(|e| format!("cannot start `claude`: {e}"))?);
        let (mut stdin, stdout) = (tree.0.stdin.take().expect("piped"), tree.0.stdout.take().expect("piped"));
        let mut stderr = tree.0.stderr.take().expect("piped");
        let complaint = tokio::spawn(async move {
            let mut text = Vec::new();
            let _ = stderr.read_to_end(&mut text).await;
            String::from_utf8_lossy(&text).trim().to_string()
        });

        let interactive = !read_only;
        let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
        if interactive {
            let _ = tx.send(json!({ "type": "user", "message": { "role": "user", "content": full_prompt } }));
            tokio::spawn(async move {
                while let Some(msg) = rx.recv().await {
                    if stdin.write_all(format!("{msg}\n").as_bytes()).await.is_err() || stdin.flush().await.is_err() {
                        break;
                    }
                }
            });
        } else {
            let _ = stdin.write_all(full_prompt.as_bytes()).await;
            drop(stdin);
        }

        let mut reader = BufReader::new(stdout);
        let mut line = Vec::new();
        let mut streamed = String::new();
        let mut saw_partial_delta = false;
        let mut saw_tool_since_text = false;
        let mut end: Option<Result<String, String>> = None;
        let mut step_seq: u64 = 0;

        loop {
            line.clear();
            let n = tokio::select! {
                _ = spec.stop.cancelled() => return Err("stopped".into()),
                read = reader.read_until(b'\n', &mut line) => read.map_err(|e| e.to_string())?,
            };
            if n == 0 {
                break;
            }
            let Ok(m) = serde_json::from_slice::<Value>(&line) else { continue };
            let mtype = m["type"].as_str().unwrap_or_default();

            if interactive && mtype.starts_with("control_") {
                handle_claude_control(&m, &events, tx.clone(), spec.stop.clone());
                continue;
            }

            match mtype {
                "system" if m["subtype"] == "init" => {
                    if let Some(sid) = m["session_id"].as_str() {
                        let _ = events.send(DriverEvent::SessionId(sid.to_string()));
                    }
                }
                "stream_event" => {
                    let ev = &m["event"];
                    if ev["type"] == "content_block_delta"
                        && ev["delta"]["type"] == "text_delta"
                        && let Some(chunk) = ev["delta"]["text"].as_str().filter(|s| !s.is_empty())
                    {
                        saw_partial_delta = true;
                        let mut piece = String::new();
                        if saw_tool_since_text && !streamed.is_empty() && !streamed.ends_with('\n') {
                            piece.push_str("\n\n");
                        }
                        saw_tool_since_text = false;
                        piece.push_str(chunk);
                        streamed.push_str(&piece);
                        let _ = events.send(DriverEvent::TextDelta(piece));
                    }
                }
                "assistant" => {
                    for part in m["message"]["content"].as_array().into_iter().flatten() {
                        if part["type"] == "tool_use" {
                            saw_tool_since_text = true;
                            let raw_name = part["name"].as_str().unwrap_or_default();
                            let (name, input) = normalize_tool(raw_name, &part["input"]);
                            if name == "refine_task" {
                                let _ = events.send(DriverEvent::Refining);
                            }
                            if name == "update_task" && input["status"].as_str() == Some("review") {
                                let _ = events.send(DriverEvent::MovedToReview);
                            }
                            step_seq += 1;
                            let id = part["id"]
                                .as_str()
                                .filter(|s| !s.is_empty())
                                .map(String::from)
                                .unwrap_or_else(|| format!("claude-{step_seq}"));
                            let label = doing(name, input);
                            let _ = events.send(DriverEvent::Step(StepRecord {
                                id,
                                tool: name.to_string(),
                                label,
                                detail: None,
                                status: "completed".into(),
                            }));
                        } else if !saw_partial_delta
                            && part["type"] == "text"
                            && let Some(txt) = part["text"].as_str().filter(|s| !s.is_empty())
                        {
                            let mut piece = String::new();
                            if !streamed.is_empty() && !streamed.ends_with('\n') {
                                piece.push_str("\n\n");
                            }
                            piece.push_str(txt);
                            streamed.push_str(&piece);
                            let _ = events.send(DriverEvent::TextDelta(piece));
                        }
                    }
                }
                "result" => {
                    let result_text = m["result"].as_str().unwrap_or_default().to_string();
                    let failed = m["is_error"] == true || m["subtype"] != "success";
                    let errors = m["errors"].as_array().into_iter().flatten().filter_map(|e| e.as_str());
                    let why = if result_text.is_empty() {
                        errors.collect::<Vec<_>>().join("\n")
                    } else {
                        result_text.clone()
                    };
                    let final_body = if !streamed.trim().is_empty() { streamed.clone() } else { result_text };
                    end = Some(if failed { Err(why) } else { Ok(final_body) });
                    if interactive {
                        break;
                    }
                }
                _ => {}
            }
        }

        drop(tx);
        if interactive {
            let _ = tokio::time::timeout(Duration::from_secs(10), tree.0.wait()).await;
        } else {
            let _ = tree.0.wait().await;
        }
        let err_out = complaint.await.unwrap_or_default();
        match end {
            Some(Ok(said)) if !said.trim().is_empty() => Ok(said),
            Some(Err(why)) if !why.trim().is_empty() => Err(why),
            _ if !streamed.trim().is_empty() => Ok(streamed),
            _ if !err_out.is_empty() => Err(err_out),
            _ => Err("Claude ended without an answer".into()),
        }
    }

    async fn busy_for(&self, run_id: u64, longest: Duration) {
        let (tick, mut busy) = (Duration::from_secs(1), Duration::ZERO);
        while busy < longest {
            tokio::time::sleep(tick).await;
            if self.lock().runs.iter().any(|r| r.id == run_id && r.questions.is_empty()) {
                busy += tick;
            }
        }
    }

    /// Answers a pending permission question by run ID or chat ID.
    pub fn answer(&self, id: u64, answer: &Answer) -> Result<(), String> {
        let respond = {
            let mut inner = self.lock();
            let gone = || "the agent no longer waits for this".to_string();
            let run = inner.runs.iter_mut().find(|r| r.id == id).ok_or_else(gone)?;
            let at = run.questions.iter().position(|p| p.question.id == answer.question).ok_or_else(gone)?;
            let mut pending = run.questions.remove(at);
            pending.respond.take().ok_or_else(gone)?
        };
        respond
            .send(PermissionDecision { allow: answer.allow, always: answer.always })
            .map_err(|_| "the agent no longer waits for this".to_string())
    }

    pub fn answer_chat(&self, chat_id: &str, answer: &Answer) -> Result<(), String> {
        let run_id = self
            .lock()
            .runs
            .iter()
            .find(|r| r.chat_id == chat_id)
            .map(|r| r.id)
            .ok_or_else(|| "the agent no longer waits for this".to_string())?;
        self.answer(run_id, answer)
    }

    pub fn stop(&self, id: u64) {
        let mut chat_id = None;
        {
            let mut inner = self.lock();
            if let Some(r) = inner.runs.iter().find(|r| r.id == id) {
                chat_id = Some(r.chat_id.clone());
                r.stop.cancel();
            }
            inner.runs.retain(|r| r.id != id || r.state == State::Running);
        }
        if let Some(cid) = chat_id {
            self.emit(json!({ "type": "stopped", "chat_id": cid }));
        }
    }

    pub fn stop_chat(&self, chat_id: &str) {
        let ids: Vec<u64> = self.lock().runs.iter().filter(|r| r.chat_id == chat_id).map(|r| r.id).collect();
        for id in ids {
            self.stop(id);
        }
    }

    /// Manually posts an assistant message from a ticket chat to the linked board ticket.
    pub async fn post_message_to_task(&self, chat_id: &str, message_id: i64) -> Result<(), String> {
        let joined_host = joined(&self.home);
        let (chat, msg) = {
            let store = self.store()?;
            let chat = store.get(chat_id, joined_host.as_deref())?.ok_or_else(|| "chat not found".to_string())?;
            let msg = store.get_message(message_id)?.ok_or_else(|| "message not found".to_string())?;
            if msg.chat_id != chat_id {
                return Err("message does not belong to this chat".into());
            }
            (chat, msg)
        };
        let task_key = chat.task_key.as_deref().ok_or_else(|| "this chat is not linked to a ticket".to_string())?;
        let host = board_of(&self.home, chat.shared)?;
        self.post_comment_to_board(host.as_deref(), &chat, task_key, &msg.body).await?;
        self.store()?.mark_message_posted(message_id)?;
        self.emit(json!({ "type": "message_posted", "chat_id": chat_id, "message_id": message_id }));
        Ok(())
    }

    // --- Board & Legacy Compatibility Endpoints (`/api/agents/runs`, `/api/agents`, `/api/agents/chat`) ---

    pub fn now(&self) -> Now {
        let host = joined(&self.home);
        let here = |board: &str| {
            let shared = host.as_deref() == Some(board);
            (shared || (host.is_none() && board == OWN)).then_some(shared)
        };
        let changes = self
            .changes_map()
            .into_iter()
            .filter_map(|(id, all)| {
                let (board, task) = id.split_once(' ')?;
                Some(ChangesOf { shared: here(board)?, task: task.into(), files: Self::files_of(&all) })
            })
            .collect();

        let chats = match self.store() {
            Ok(store) => {
                let board_name = host.as_deref().unwrap_or(OWN);
                store
                    .list(board_name, host.is_some(), false)
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|c| {
                        let task = c.task_key?;
                        Some(ChatOf {
                            id: c.id,
                            agent: c.agent,
                            task,
                            shared: c.shared,
                            at: 0,
                            resumes: !c.session_id.is_empty(),
                        })
                    })
                    .collect()
            }
            Err(_) => Vec::new(),
        };

        let inner = self.lock();
        let runs = inner.runs.iter().map(Self::shown_of).collect();
        Now { runs, chats, changes }
    }

    /// Triggered by `@claude` / `@gemini` in a ticket comment, or legacy `POST /api/agents/runs`.
    pub async fn ask(self: &Arc<Self>, ask: Ask) -> Result<ChatDetail, String> {
        let project = ask
            .task
            .split_once('#')
            .map(|(p, _)| p.to_string())
            .ok_or_else(|| format!("{:?} is not a task, like api#12", ask.task))?;
        self.create_or_open_chat(CreateChatReq {
            project,
            shared: ask.shared,
            task_key: Some(ask.task),
            title: None,
            agent: Some(ask.agent),
            model: None,
            mode: None,
            new: ask.new,
            why: Some(ask.why),
            message: None,
            images: Vec::new(),
        })
        .await
    }

    /// Opens a terminal session for a ticket (when explicitly requested via "in a terminal").
    pub fn hand(&self, ask: &Ask, new: bool) -> Result<(), String> {
        let folder = agents::folder_of(&self.home, &ask.task)?;
        let auto = self.home.auto_mode(ask.agent).unwrap_or_default();
        let extras = agents::extras_of(&self.home, ask.task.split('#').next().unwrap_or_default());
        let host = board_of(&self.home, ask.shared)?;
        let board_name = host.as_deref().unwrap_or(OWN);
        let store = self.store()?;
        let existing =
            if new { None } else { store.find_for_task(board_name, ask.shared, &ask.task, Some(ask.agent))? };
        match existing.filter(|c| !c.session_id.is_empty() && c.folder == folder) {
            Some(chat) => agents::start(ask.agent, &ask.task, Session::Work(&chat.session_id), &folder, &extras, auto),
            None => {
                let session = chats::new_uuid()?;
                agents::start(ask.agent, &ask.task, Session::New(&session), &folder, &extras, auto)?;
                let project = ask.task.split('#').next().unwrap_or_default();
                let pref = self
                    .home
                    .agent_pref(ask.agent)
                    .unwrap_or(agents::ResolvedPref { mode: AgentMode::Auto, model: None });
                let id = chats::new_uuid()?;
                let _ = store.create(
                    NewChat {
                        id: &id,
                        board: board_name,
                        project,
                        task_key: Some(&ask.task),
                        title: &ask.task,
                        title_custom: false,
                        agent: ask.agent,
                        session_id: if ask.agent == Agent::Claude { &session } else { "" },
                        folder: &folder,
                        model: pref.model.as_deref(),
                        mode: pref.mode,
                    },
                    ask.shared,
                );
                Ok(())
            }
        }
    }

    pub fn open(&self, ask: &Ask) -> Result<(), String> {
        let host = board_of(&self.home, ask.shared)?;
        let board_name = host.as_deref().unwrap_or(OWN);
        let chat = self
            .store()?
            .find_for_task(board_name, ask.shared, &ask.task, Some(ask.agent))?
            .filter(|c| !c.session_id.is_empty())
            .ok_or_else(|| format!("{} has no terminal chat on {} here", ask.agent.name(), ask.task))?;
        let auto = self.home.auto_mode(ask.agent).unwrap_or_default();
        let extras = agents::extras_of(&self.home, &chat.project);
        agents::start(ask.agent, &ask.task, Session::Look(&chat.session_id), &chat.folder, &extras, auto)
    }

    async fn fetch_task(&self, host: Option<&str>, task_key: &str) -> Result<Value, String> {
        let id = number(task_key);
        if let Some(host) = host {
            let got = share::get_json(host, &format!("/api/tasks/{id}")).await;
            return Ok(got.map_err(|e| format!("cannot read the task: {e}"))?["task"].take());
        }
        let home = self.home.clone();
        let read = move || {
            let task = home.store().map_err(|e| e.to_string())?.get_task(id).map_err(|e| e.to_string())?;
            serde_json::to_value(task).map_err(|e| e.to_string())
        };
        tokio::task::spawn_blocking(read).await.map_err(|e| e.to_string())?
    }

    async fn post_comment_to_board(
        &self,
        host: Option<&str>,
        chat: &ChatRecord,
        task_key: &str,
        said: &str,
    ) -> Result<(), String> {
        let (author, said) = (chat.agent.id(), shorten(said, crate::store::HANDOFF_MAX));
        if let Some(host) = host {
            let client = ClientConfig::new(Default::default(), Implementation::new(author, env!("CARGO_PKG_VERSION")));
            let args = json!({ "id": task_key, "body": said }).as_object().cloned();
            let mut board = share::Upstream::new(host.to_string(), &chat.folder, &[], &self.home.images());
            return board.call(client, "add_comment", args).await.map(drop);
        }
        let (home, id) = (self.home.clone(), number(task_key));
        let post = move || home.store()?.add_comment(id, author, &said, &[]);
        tokio::task::spawn_blocking(post).await.map_err(|e| e.to_string())?.map(drop).map_err(|e| e.to_string())
    }

    async fn free_refinement(&self, host: Option<&str>, task_key: &str) {
        let id = number(task_key);
        if let Some(host) = host {
            let path = format!("/api/tasks/{id}");
            if share::get_json(host, &path).await.is_ok_and(|t| t["task"]["taken_by"].is_string()) {
                let _ = share::post(host, &format!("{path}/refine")).await;
            }
            return;
        }
        let home = self.home.clone();
        let free = move || {
            let store = home.store().ok()?;
            store.get_task(id).ok()?.taken_by?;
            store.refine_again(id).ok()
        };
        let _ = tokio::task::spawn_blocking(free).await;
    }

    async fn notify_task(&self, chat_id: &str, host: Option<&str>) {
        if self.push.is_empty() {
            return;
        }
        let Some(chat) = self.store().ok().and_then(|s| s.get(chat_id, host).ok().flatten()) else { return };
        let Some(task_key) = chat.task_key else { return };
        let id = number(&task_key);
        let title = self
            .fetch_task(host, &task_key)
            .await
            .ok()
            .and_then(|t| t["title"].as_str().map(String::from))
            .unwrap_or(chat.title);
        let Some((project, _)) = task_key.split_once('#') else { return };
        self.push.notify(&[Escalation { id, project: project.into(), title, shared: host.is_some() }]);
    }
}

/// Child process tree guard: terminates child shells and MCP helpers when dropped.
pub struct Tree(pub Child);

impl Drop for Tree {
    fn drop(&mut self) {
        let Some(pid) = self.0.id() else { return };
        #[cfg(windows)]
        {
            let mut kill = std::process::Command::new("taskkill");
            kill.args(["/T", "/F", "/PID", &pid.to_string()]).stdout(Stdio::null()).stderr(Stdio::null());
            std::os::windows::process::CommandExt::creation_flags(&mut kill, 0x0800_0000);
            let _ = kill.status();
        }
        #[cfg(unix)]
        unsafe {
            libc::kill(-(pid as i32), libc::SIGKILL);
        }
    }
}

fn handle_claude_control(
    m: &Value,
    events: &mpsc::UnboundedSender<DriverEvent>,
    tx: mpsc::UnboundedSender<Value>,
    stop: CancellationToken,
) {
    let request_id = m["request_id"].as_str().unwrap_or_default().to_string();
    if m["type"] == "control_cancel_request" {
        return;
    }
    if m["request"]["subtype"] != "can_use_tool" {
        let error = json!({ "subtype": "error", "request_id": request_id, "error": "not supported" });
        let _ = tx.send(json!({ "type": "control_response", "response": error }));
        return;
    }
    let req = &m["request"];
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let (raw_tool, input) = (text(&req["tool_name"]), req["input"].clone());
    let (tool, norm_in) = normalize_tool(&raw_tool, &input);
    let known =
        ["command", "CommandLine", "file_path", "Path", "url", "skill"].iter().find_map(|f| norm_in[*f].as_str());
    let what = known.map_or_else(|| norm_in.to_string(), String::from);
    let suggested = req["permission_suggestions"].as_array().into_iter().flatten();
    let rules: Vec<Value> = suggested
        .filter(|s| s["type"] == "addRules" && s["behavior"] == "allow" && s["destination"] == "localSettings")
        .cloned()
        .collect();
    let named = rules.iter().flat_map(|s| s["rules"].as_array().into_iter().flatten());
    let named: Vec<String> =
        named.map(|r| r["ruleContent"].as_str().map_or_else(|| text(&r["toolName"]), String::from)).collect();
    let always = (!named.is_empty()).then(|| named.join(", "));
    let question =
        Question { id: request_id.clone(), tool: tool.to_string(), what, about: text(&norm_in["description"]), always };

    let (respond, rx) = oneshot::channel::<PermissionDecision>();
    let _ = events.send(DriverEvent::AskPermission { question, respond });

    tokio::spawn(async move {
        let decision = tokio::select! {
            _ = stop.cancelled() => return,
            ans = rx => ans.unwrap_or(PermissionDecision { allow: false, always: false }),
        };
        let said = if !decision.allow {
            json!({
                "behavior": "deny",
                "message": "The user denied this action. Do not try to work around it: continue without it or ask in chat."
            })
        } else if decision.always && !rules.is_empty() {
            json!({ "behavior": "allow", "updatedInput": input, "updatedPermissions": rules })
        } else {
            json!({ "behavior": "allow", "updatedInput": input })
        };
        let _ = tx.send(json!({
            "type": "control_response",
            "response": { "subtype": "success", "request_id": request_id, "response": said }
        }));
    });
}

fn claude_arguments(
    read_only: bool,
    mode: AgentMode,
    model: Option<&str>,
    title: &str,
    session: Option<&str>,
    kanzo: &Path,
    dir: &Path,
) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    let mut add = |more: &[&str]| args.extend(more.iter().map(|a| a.to_string()));
    let server = json!({
        "command": kanzo,
        "args": ["--home", dir, "mcp"],
        "env": { "KANZO_NO_DELETE": "1" }
    });
    let mut allowed: Vec<String> = BOARD_TOOLS.iter().map(|t| format!("mcp__kanzo__{t}")).collect();
    allowed.push(may_read(&dir.join("images")));

    add(&["-p", "--output-format", "stream-json", "--verbose", "--include-partial-messages"]);
    if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) {
        add(&["--model", m]);
    }
    if session.is_none() && !title.trim().is_empty() {
        add(&["--name", title.trim()]);
    }
    if !read_only {
        let rules = |commands: &[&str]| -> Vec<String> {
            let both = |c: &&str| {
                if c.contains('(') {
                    return vec![c.to_string()];
                }
                let forms = if c.contains('*') { vec![c.to_string()] } else { vec![c.to_string(), format!("{c} *")] };
                let of = |shell| forms.iter().map(move |f| format!("{shell}({f})")).collect::<Vec<_>>();
                [of("Bash"), of("PowerShell")].concat()
            };
            commands.iter().flat_map(both).collect()
        };
        if mode != AgentMode::Default {
            allowed.extend(rules(&CHECKS));
        }
        let claude_mode = match mode {
            AgentMode::Plan => "plan",
            AgentMode::AcceptEdits => "acceptEdits",
            AgentMode::Auto => "auto",
            AgentMode::Default => "manual",
        };
        let asks_list: &[&str] = if mode == AgentMode::Auto { &ASKS_AUTO } else { &ASKS };
        let asks = json!({ "permissions": { "ask": rules(asks_list) } }).to_string();
        add(&["--input-format", "stream-json", "--permission-mode", claude_mode]);
        add(&["--permission-prompt-tool", "stdio", "--settings", &asks]);
        add(&["--tools", "Read,Grep,Glob,Edit,Write,Bash,PowerShell,Skill"]);
    } else {
        add(&["--permission-mode", "dontAsk", "--tools", "Read,Grep,Glob"]);
    }
    add(&["--allowedTools", &allowed.join(",")]);
    add(&["--strict-mcp-config", "--mcp-config", &json!({ "mcpServers": { "kanzo": server } }).to_string()]);
    if let Some(session) = session {
        add(&["--resume", session]);
    }
    args
}

fn build_prompt(spec: &TurnSpec, read_only: bool, has_session: bool) -> String {
    // 1. Direct message typed by the user in the Full Chat View
    if let Some(user_msg) = &spec.user_text {
        return match (&spec.chat.task_key, has_session) {
            (Some(key), _) if spec.changes => format!(
                "[Context: The user reviewed the work on Kanzo ticket {key} and asks for the changes below. The \
                 ticket is back in doing{}. Make the changes and verify them, then move the ticket to review with \
                 update_task. Do not call add_comment: your final message is posted to the ticket.]\n\n{user_msg}",
                if has_session { "" } else { ": read it with get_task first" }
            ),
            (Some(key), false) => format!(
                "[Context: This chat is linked to Kanzo ticket {key}. Read it with get_task if you need its details. \
                 Do not call add_comment — reply directly here in chat.]\n\n{user_msg}"
            ),
            _ => user_msg.clone(),
        };
    }

    // 2. Board-initiated actions (Refine, Hand to agent Work, or @mention in ticket comments)
    let key = spec.chat.task_key.as_deref().unwrap_or_default();
    if read_only || spec.why == Why::Refine {
        let start = match spec.why {
            Why::Mention => format!(
                "The user mentioned you in a comment on Kanzo task {key}. Read the task with get_task and act on \
                 their newest comments (by `me`). If the task is in refinement and they answered questions or asked \
                 for changes, take it with refine_task and refine it again. If they only asked a question, answer it."
            ),
            _ => format!("Refine Kanzo task {key}: take it with refine_task and follow what that says."),
        };
        return format!(
            "{start} You are in read-only / planning mode: read the repo and update the task card as needed, \
             but do not edit repo files or run mutating commands. Do not call add_comment — your final response is \
             shown in Kanzo's chat and posted to the task automatically. Keep it clear and concise in Markdown."
        );
    }

    let start = match spec.why {
        Why::Mention => format!(
            "The user mentioned you in a comment on Kanzo task {key}. Read the task again with get_task and act on \
             their newest comments (by `me`). If they only asked a question, answer it without changing files. \
             If they asked for changes, move the task to doing and carry them out."
        ),
        _ => format!(
            "The user handed you Kanzo task {key}. Read it with get_task (including its newest comments), \
             move it to doing with update_task, and implement it. If another agent already has it in doing, \
             stop and ask before changing anything."
        ),
    };

    format!(
        "{start} You are running inside Kanzo's integrated chat in this project's workfolder. \
         Any action needing permission will prompt the user directly in the chat UI — if denied, do not bypass it. \
         Commit, push, or delete folders only when explicitly instructed. When the work is verified and ready for \
         review (or if you need a decision from the user), move the task to review with update_task (without calling \
         add_comment): your final message is shown in chat and milestone summaries are posted to the ticket \
         automatically. Summarize what changed, what checks ran, and any open questions in concise Markdown."
    )
}

/// Tells an agent about the project's other folders.
fn extras_note(extras: &[Extra], read_only: bool) -> String {
    if extras.is_empty() {
        return String::new();
    }
    let list: Vec<String> = extras
        .iter()
        .map(|e| match e.note.as_str() {
            "" => format!("- `{}`", e.folder.display()),
            note => format!("- `{}`: {note}", e.folder.display()),
        })
        .collect();
    let may = if read_only {
        "You can read them, but do not change anything there now."
    } else {
        "You can change them when the work needs it. Always ask the user before you push or publish anything from \
         them, even if they told you to push the workfolder."
    };
    format!(
        "\n\n[Context from Kanzo: besides its workfolder, this project has these folders on this computer:\n{}\n\
         {may} Before you work in one, read its own AGENTS.md or CLAUDE.md if it has one.]",
        list.join("\n")
    )
}

/// Gives Gemini an upfront index of tracked/unignored files in the repo so it can inspect files
/// directly with `read_file` without needing shell directory-listing commands first.
async fn repo_files_hint(folder: &Path, allowed_dir: &Path, project: &str) -> String {
    let mut git = Command::new("git");
    git.arg("-C").arg(folder).args(["ls-files", "--cached", "--others", "--exclude-standard"]);
    git.stdin(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    git.creation_flags(0x0800_0000);
    let Ok(Ok(out)) = tokio::time::timeout(Duration::from_secs(10), git.output()).await else {
        return String::new();
    };
    if !out.status.success() || out.stdout.is_empty() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let count = text.lines().count();
    if count <= 250 {
        return format!(
            "\n\nRepository file list (use `read_file` directly instead of running shell listing commands):\n```\n{}\n```",
            text.trim_end()
        );
    }
    let _ = std::fs::create_dir_all(allowed_dir);
    let list_file = allowed_dir.join(format!("repo-files-{project}.txt"));
    if std::fs::write(&list_file, &out.stdout).is_ok() {
        return format!(
            "\n\nThe full list of repository files is saved at `{}` — read it with `read_file` instead of running shell listing commands.",
            list_file.display()
        );
    }
    String::new()
}

fn may_read(folder: &Path) -> String {
    let path = folder.to_string_lossy().replace('\\', "/");
    let path = path.strip_prefix("//?/").unwrap_or(&path);
    let path = match path.split_once(":/") {
        Some((drive, rest)) => format!("/{}/{rest}", drive.to_lowercase()),
        None => path.into(),
    };
    format!("Read(/{path}/**)")
}

fn no_chat(error: &str) -> bool {
    let error = error.to_lowercase();
    error.contains("no conversation found") || (error.contains("conversation") && error.contains("not found"))
}

/// The project's other folders that are repos of their own, each with the repo's top folder.
fn other_repos(home: &Home, chat: &ChatRecord) -> Vec<(PathBuf, PathBuf)> {
    let mut seen: Vec<PathBuf> = changes::root_of(&chat.folder).into_iter().collect();
    let mut found = Vec::new();
    for extra in agents::extras_of(home, &chat.project) {
        if let Some(root) = changes::root_of(&extra.folder).filter(|r| !seen.contains(r)) {
            seen.push(root.clone());
            found.push((extra.folder, root));
        }
    }
    found
}

/// What is left in one repo, with its bases as the remote has them now. None outside a git repo.
async fn left_in(folder: PathBuf, task: String) -> Option<Left> {
    let at = folder.clone();
    let bases = tokio::task::spawn_blocking(move || changes::bases(&at)).await.ok()?;
    let asked = tokio::time::timeout(Duration::from_secs(20), fetch_bases(&folder, &bases)).await;
    let (bases, fresh) = asked.ok().flatten().map_or((bases, false), |there| (there, true));
    let look = move || changes::left(&folder, &task, &bases).map(|l| Left { fresh, ..l });
    tokio::task::spawn_blocking(look).await.ok()?
}

/// Brings `bases` up to date and answers with those that are still there, or None if the remote
/// can't be reached. This repo may remember a branch the remote deleted, and a fetch that names
/// one of those brings nothing at all.
async fn fetch_bases(folder: &Path, bases: &[String]) -> Option<Vec<String>> {
    const REMOTE: &str = "refs/remotes/origin/";
    if !bases.iter().any(|b| b.starts_with(REMOTE)) {
        return Some(bases.to_vec());
    }
    let git = async |args: &[&str]| {
        let mut git = Command::new("git");
        // Nobody is there to type a password, so what needs one fails.
        git.arg("-C").arg(folder).args(args).env("GIT_TERMINAL_PROMPT", "0").env("GCM_INTERACTIVE", "never");
        git.stdin(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
        #[cfg(windows)]
        git.creation_flags(0x0800_0000);
        let out = git.output().await.ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    };
    let heads = git(&["ls-remote", "--heads", "origin"]).await?;
    let heads: Vec<&str> = heads.lines().filter_map(|l| l.split_once("\trefs/heads/")).map(|(_, name)| name).collect();
    let there: Vec<&str> = bases.iter().filter_map(|b| b.strip_prefix(REMOTE)).filter(|b| heads.contains(b)).collect();
    if !there.is_empty() {
        git(&[&["fetch", "--quiet", "--no-tags", "origin"], &there[..]].concat()).await?;
    }
    Some(there.iter().map(|b| format!("{REMOTE}{b}")).collect())
}

const OWN: &str = "own";

fn task_id(host: Option<&str>, task: &str) -> String {
    format!("{} {task}", host.unwrap_or(OWN))
}

fn joined(home: &Home) -> Option<String> {
    match Net::load(home) {
        Net::Joined(host) => Some(host),
        _ => None,
    }
}

fn board_of(home: &Home, shared: bool) -> Result<Option<String>, String> {
    match (joined(home), shared) {
        (Some(host), true) => Ok(Some(host)),
        (None, false) => Ok(None),
        (Some(host), false) => {
            Err(format!("agents here use the shared board at {host}, so move the task there to ask them"))
        }
        (None, true) => Err("this computer no longer uses a shared board".into()),
    }
}

fn number(key: &str) -> i64 {
    key.rsplit('#').next().and_then(|n| n.parse().ok()).unwrap_or_default()
}

fn shorten(text: &str, most: usize) -> String {
    let text = text.trim();
    if text.len() <= most {
        return text.into();
    }
    let mut end = most - '…'.len_utf8();
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

async fn search_path() -> OsString {
    let own = std::env::var_os("PATH").unwrap_or_default();
    if !cfg!(target_os = "macos") {
        return own;
    }
    static ASKED: tokio::sync::OnceCell<Option<OsString>> = tokio::sync::OnceCell::const_new();
    let asked = ASKED.get_or_init(|| async {
        let mut cmd = Command::new(std::env::var_os("SHELL").unwrap_or_else(|| "/bin/zsh".into()));
        cmd.args(["-ilc", "printf '\\n%s' \"kanzo-path:$PATH\""]).stdin(Stdio::null()).kill_on_drop(true);
        let out = tokio::time::timeout(Duration::from_secs(10), cmd.output()).await.ok()?.ok()?;
        let out = String::from_utf8_lossy(&out.stdout).into_owned();
        Some(out.lines().find_map(|l| l.strip_prefix("kanzo-path:"))?.into())
    });
    asked.await.clone().unwrap_or(own)
}

pub fn normalize_tool<'a>(name: &'a str, input: &'a Value) -> (&'a str, &'a Value) {
    if name == "call_mcp_tool"
        && let Some(inner) = input["ToolName"].as_str()
    {
        return (inner, &input["Arguments"]);
    }
    let stripped = name
        .strip_prefix("mcp__kanzo__")
        .or_else(|| name.strip_prefix("kanzo/"))
        .or_else(|| name.strip_prefix("kanzo:"))
        .unwrap_or(name);
    (stripped, input)
}

pub fn doing(tool: &str, input: &Value) -> String {
    let field = |names: &[&str]| names.iter().find_map(|n| input[*n].as_str()).unwrap_or_default();
    let path = field(&["file_path", "Path", "AbsolutePath"]);
    let file = path.rsplit(['/', '\\']).next().unwrap_or_default();
    let words = match tool {
        "Read" | "read_file" | "view_file" if path.contains("antigravity") => "reading tool schema".into(),
        "Read" | "read_file" | "view_file" if !file.is_empty() => format!("reading {file}"),
        "Read" | "read_file" | "view_file" => "reading file".into(),
        "Grep" | "Glob" | "grep_search" | "find_by_name" => {
            format!("searching for {}", field(&["pattern", "Pattern", "Query"]))
        }
        "get_task" | "list_tasks" | "list_projects" | "next_task" => "reading the board".into(),
        "refine_task" => "taking the task".into(),
        "update_task" => "updating the task".into(),
        "create_task" => "creating a task".into(),
        "Edit" | "Write" | "edit_file" | "write_file" if !file.is_empty() => format!("editing {file}"),
        "Edit" | "Write" | "edit_file" | "write_file" => "editing file".into(),
        "Bash" | "PowerShell" | "run_command" => {
            let cmd = field(&["command", "CommandLine"]).lines().next().unwrap_or_default();
            format!("running {cmd}")
        }
        "Skill" => format!("using {}", field(&["skill"])),
        other => other.replace('_', " "),
    };
    shorten(&words, 80)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_args_respect_mode_model_and_safety_rules() {
        let args = claude_arguments(
            false,
            AgentMode::Auto,
            Some("claude-opus-5-6"),
            "First start setup",
            None,
            Path::new("kanzo"),
            Path::new("/data"),
        );
        assert!(args.windows(2).any(|w| w == ["--model", "claude-opus-5-6"]));
        assert!(args.windows(2).any(|w| w == ["--name", "First start setup"]));
        assert!(args.windows(2).any(|w| w == ["--permission-mode", "auto"]));
        assert!(args.contains(&"--include-partial-messages".to_string()));
        let settings = &args[args.iter().position(|a| a == "--settings").unwrap() + 1];
        assert!(settings.contains("Bash(git * push *)") && settings.contains("Bash(rmdir *)"));
        assert!(args.iter().any(|a| a.contains("Read(//data/images/**)")));

        let plan = claude_arguments(false, AgentMode::Plan, None, "Plan", Some("s1"), Path::new("k"), Path::new("/d"));
        assert!(plan.windows(2).any(|w| w == ["--permission-mode", "plan"]));
        assert!(plan.windows(2).any(|w| w == ["--resume", "s1"]));
        assert!(!plan.contains(&"--name".to_string()));
    }

    #[test]
    fn asking_for_changes_says_to_hand_the_ticket_back() {
        let home = tempfile::tempdir().unwrap();
        let store = ChatStore::open(home.path()).unwrap();
        let new = NewChat {
            id: "c1",
            board: OWN,
            project: "api",
            task_key: Some("api#1"),
            title: "Login",
            title_custom: false,
            agent: Agent::Claude,
            session_id: "",
            folder: home.path(),
            model: None,
            mode: AgentMode::Auto,
        };
        let chat = store.create(new, false).unwrap();
        let spec = |changes| TurnSpec {
            run_id: 1,
            chat: chat.clone(),
            host: None,
            why: Why::Chat,
            user_text: Some("Rename it".into()),
            images: vec![],
            changes,
            stop: CancellationToken::new(),
        };
        let asked = build_prompt(&spec(true), false, true);
        assert!(asked.contains("move the ticket to review") && asked.ends_with("\n\nRename it"));
        assert!(build_prompt(&spec(true), false, false).contains("read it with get_task first"));
        assert_eq!(build_prompt(&spec(false), false, true), "Rename it");
    }

    #[test]
    fn an_agent_hears_of_the_other_folders() {
        assert_eq!(extras_note(&[], false), "");
        let extra = |folder: &str, note: &str| Extra { folder: folder.into(), note: note.into() };
        let extras = [extra("/code/public", "The public repo"), extra("/code/docs", "")];
        let work = extras_note(&extras, false);
        assert!(work.contains("- `/code/public`: The public repo\n- `/code/docs`\n"), "{work}");
        assert!(work.contains("ask the user before you push"));
        assert!(extras_note(&extras, true).contains("do not change anything there"));
    }

    #[test]
    fn a_base_deleted_on_the_remote_does_not_hide_a_merge() {
        let tmp = tempfile::tempdir().unwrap();
        let (remote, repo) = (tmp.path().join("remote"), tmp.path().join("repo"));
        let git = |folder: &Path, args: &[&str]| {
            let own = ["-c", "user.name=t", "-c", "user.email=t@localhost", "-c", "commit.gpgsign=false"];
            let out = std::process::Command::new("git").arg("-C").arg(folder).args(own).args(args).output().unwrap();
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        std::fs::create_dir(&remote).unwrap();
        git(&remote, &["init", "-q", "-b", "main"]);
        git(&remote, &["commit", "-q", "--allow-empty", "-m", "first"]);
        git(&remote, &["branch", "dev"]);
        git(tmp.path(), &["clone", "-q", "remote", "repo"]);
        git(&repo, &["switch", "-qc", "api#1-login"]);
        std::fs::write(repo.join("a"), "a").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "a"]);
        git(&repo, &["push", "-q", "origin", "api#1-login"]);
        git(&remote, &["merge", "-q", "--no-ff", "--no-edit", "api#1-login"]);
        git(&remote, &["branch", "-qD", "dev"]);

        let bases = changes::bases(&repo);
        assert_eq!(bases, ["refs/remotes/origin/main", "refs/remotes/origin/dev"]);
        assert!(changes::left(&repo, "api#1", &bases).unwrap().unmerged, "not fetched yet");
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let there = runtime.block_on(fetch_bases(&repo, &bases)).unwrap();
        assert_eq!(there, ["refs/remotes/origin/main"]);
        assert!(!changes::left(&repo, "api#1", &there).unwrap().unmerged);

        std::fs::rename(&remote, tmp.path().join("gone")).unwrap();
        assert!(runtime.block_on(fetch_bases(&repo, &bases)).is_none());
    }

    #[test]
    fn normalizes_mcp_tool_names_across_claude_and_gemini() {
        let call = json!({ "ServerName": "kanzo", "ToolName": "refine_task", "Arguments": { "id": "api#1" } });
        let (name, args) = normalize_tool("call_mcp_tool", &call);
        assert_eq!((name, args["id"].as_str()), ("refine_task", Some("api#1")));
        assert_eq!(normalize_tool("mcp__kanzo__update_task", &json!({})).0, "update_task");
        assert_eq!(normalize_tool("kanzo/get_task", &json!({})).0, "get_task");
    }

    #[test]
    fn may_read_formats_windows_and_unix_paths() {
        assert_eq!(may_read(Path::new("C:\\Users\\me\\kanzo\\images")), "Read(//c/Users/me/kanzo/images/**)");
        assert_eq!(may_read(Path::new("/home/me/kanzo/images")), "Read(//home/me/kanzo/images/**)");
    }

    #[test]
    fn shorten_cuts_on_utf8_boundaries() {
        assert_eq!(shorten(" short ", 10), "short");
        assert_eq!(shorten("ééééé", 8), "éé…");
    }
}
