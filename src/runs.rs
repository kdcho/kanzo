//! Agents that answer on the board: `@claude` or `@gemini` in a comment of the user's, or a task
//! in refinement handed to one, starts it with no window. It reads the project's repo and the
//! task, may change only the task, and its last message becomes its comment. The next mention
//! continues the same chat.
//!
//! Once a task is out of refinement, they also do the work this way. Claude asks the user on the
//! task about what it may not do by itself. Gemini can't ask while it runs: what it may not do is
//! refused, and it asks in the comment it ends with.
//!
//! Only the page of this computer starts one, right after the user's own comment: an agent's
//! comment never does. One runs at a time, and the others wait.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rmcp::model::{ClientConfig, Implementation};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::agents::{self, Agent, Session};
use crate::changes::{self, Changed, Snapshot};
use crate::home::Home;
use crate::push::{Escalation, Push};
use crate::share::{self, Net};

/// The chat each agent has on each task, in the data folder. The chats are on this computer, so
/// kanzo sync leaves it out.
pub const FILE: &str = "chats.json";

/// An agent still going after this is stopped, so one that got lost doesn't use up the plan.
const LONGEST: Duration = Duration::from_secs(20 * 60);

/// The same for one that does the work, without the time it waits for the user.
const LONGEST_WORK: Duration = Duration::from_secs(90 * 60);

/// The files agents changed on each task, in the data folder. Of this computer, like the chats.
pub const CHANGES: &str = "changes.json";

/// What Claude runs without asking while it works: a project's checks and builds.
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

/// What it always asks about, also where the user's own settings or the mode for edits allow it.
/// Not sed or cp: that mode allows them only in the repo, where Claude may edit anyway.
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

/// The same in Claude's auto mode, where a check decides about the rest: what can't be undone or
/// leaves this computer. One with a `*` is a whole rule, and
/// rmdir is only Bash's: PowerShell's stands for any Remove-Item.
const ASKS_AUTO: [&str; 34] = [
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
    "Remove-Item *-Recurse*",
    "Remove-Item * -r",
    "Remove-Item *-r *",
    "git push",
    "git -C * push*",
    "git -c * push*",
    "git reset",
    "git -C * reset*",
    "git -c * reset*",
    "git clean",
    "git -C * clean*",
    "git -c * clean*",
    "git checkout",
    "git -C * checkout*",
    "git -c * checkout*",
    "git restore",
    "git -C * restore*",
    "git -c * restore*",
    "git stash drop",
    "git stash clear",
    "git branch -D",
];

/// What Gemini is refused in its auto mode, for the same reasons. Its rules match the start of a
/// command unless they are a regex.
const REFUSED: [&str; 3] = [
    r"(?i).*\bgit\s+(-\S+\s+(\S+\s+)?)*(push|reset|clean|checkout|restore|stash\s+(drop|clear))\b.*",
    r".*\bgit\s+(-\S+\s+(\S+\s+)?)*branch\s.*-D\b.*",
    r"(?i).*\b(rm|ri|rd|rmdir|del|erase|Remove-Item)\b.*\s(--?(r|fr)|/s\b).*",
];

/// What an agent may call on the board. Not add_comment: its last message is posted for it.
const BOARD_TOOLS: [&str; 5] = ["get_task", "list_tasks", "list_projects", "refine_task", "update_task"];

/// Folders under the user's home that hold keys. Claude can't read outside the repo; Gemini can.
const KEYS: [&str; 6] = [".ssh", ".aws", ".azure", ".gnupg", ".kube", ".config/gh"];

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Why {
    Mention,
    Refine,
    Work,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum State {
    Queued,
    Running,
    Failed,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Ask {
    pub agent: Agent,
    /// Like api#12.
    pub task: String,
    /// On the shared board this computer joined, not on its own.
    #[serde(default)]
    pub shared: bool,
    #[serde(default = "mention")]
    pub why: Why,
    /// In a new chat, even if the agent has one on the task.
    #[serde(default)]
    pub new: bool,
}

fn mention() -> Why {
    Why::Mention
}

/// Something Claude wants to do and may not without the user.
#[derive(Debug, Clone, PartialEq, Serialize)]
struct Question {
    id: String,
    tool: String,
    /// The whole command or file, as that is what the user allows.
    what: String,
    /// Why, in the agent's words.
    about: String,
    /// What "Always allow" would allow in this repo, if it can.
    #[serde(skip_serializing_if = "Option::is_none")]
    always: Option<String>,
    #[serde(skip)]
    input: Value,
    #[serde(skip)]
    rules: Vec<Value>,
}

/// The user's answer to one.
#[derive(Debug, Deserialize)]
pub struct Answer {
    question: String,
    allow: bool,
    #[serde(default)]
    always: bool,
}

struct Run {
    id: u64,
    ask: Ask,
    folder: PathBuf,
    /// The shared board's address, or none for this computer's own.
    host: Option<String>,
    state: State,
    doing: String,
    error: Option<String>,
    started: Instant,
    stop: CancellationToken,
    questions: Vec<Question>,
    /// To the agent's stdin, while it can ask.
    to: Option<mpsc::UnboundedSender<Value>>,
}

#[derive(Serialize)]
pub struct Shown {
    id: u64,
    agent: Agent,
    task: String,
    shared: bool,
    why: Why,
    state: State,
    doing: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    seconds: u64,
    questions: Vec<Question>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Chat {
    /// Empty for a chat Gemini began in a terminal, until `Runs::learn` finds it.
    session: String,
    folder: PathBuf,
    /// When it last started, in seconds since 1970.
    #[serde(default)]
    at: u64,
}

impl Chat {
    fn new(session: String, folder: &Path) -> Self {
        let at = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        Self { session, folder: folder.into(), at }
    }
}

/// A chat the page can open in a terminal.
#[derive(Serialize)]
pub struct ChatOf {
    agent: Agent,
    task: String,
    shared: bool,
    at: u64,
    /// Whether it can go on, not only that the agent had the task.
    resumes: bool,
}

/// A file an agent changed.
#[derive(Serialize)]
struct FileOf {
    path: String,
    /// new, edited or deleted.
    how: &'static str,
}

#[derive(Serialize)]
pub struct ChangesOf {
    task: String,
    shared: bool,
    files: Vec<FileOf>,
}

#[derive(Serialize)]
pub struct Now {
    runs: Vec<Shown>,
    chats: Vec<ChatOf>,
    changes: Vec<ChangesOf>,
}

#[derive(Default)]
struct Inner {
    last: u64,
    runs: Vec<Run>,
    working: bool,
}

pub struct Runs {
    home: Home,
    push: Arc<Push>,
    inner: Mutex<Inner>,
    /// Held while chats.json is read and written back.
    saving: Mutex<()>,
}

/// Everything one run needs, copied out of the list.
struct Job {
    id: u64,
    ask: Ask,
    folder: PathBuf,
    host: Option<String>,
    stop: CancellationToken,
}

impl Runs {
    pub fn new(home: Home, push: Arc<Push>) -> Self {
        Self { home, push, inner: Mutex::default(), saving: Mutex::default() }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn chats(&self) -> BTreeMap<String, Chat> {
        let text = std::fs::read(self.home.dir.join(FILE)).unwrap_or_default();
        serde_json::from_slice(&text).unwrap_or_default()
    }

    fn keep(&self, id: &str, chat: Option<Chat>) {
        self.edit(|chats| {
            match chat {
                Some(chat) => chats.insert(id.into(), chat),
                None => chats.remove(id),
            };
        });
    }

    /// Fills in the chats that Gemini began in a terminal: it makes their ids itself, and lists
    /// them only after they start.
    fn learn(&self) {
        let list = dirs::home_dir().map(|h| h.join(".gemini/antigravity-cli/conversation_summaries.db"));
        let Some(list) = list else { return };
        for (id, chat) in self.chats().into_iter().filter(|(_, c)| c.session.is_empty()) {
            let Some(session) = id.split(' ').nth(1).and_then(|task| gemini_chat(&list, task, chat.at)) else {
                continue;
            };
            self.edit(|chats| {
                // Unless another chat began meanwhile.
                if let Some(c) = chats.get_mut(&id).filter(|c| **c == chat) {
                    c.session = session;
                }
            });
        }
    }

    fn edit(&self, change: impl FnOnce(&mut BTreeMap<String, Chat>)) {
        let _saving = self.saving.lock().unwrap_or_else(PoisonError::into_inner);
        let mut chats = self.chats();
        change(&mut chats);
        let saved = serde_json::to_vec_pretty(&chats).map_err(std::io::Error::other);
        if let Err(e) = saved.and_then(|text| crate::home::write_whole(&self.home.dir.join(FILE), &text)) {
            eprintln!("kanzo: cannot save {FILE}: {e}");
        }
    }

    fn changes(&self) -> BTreeMap<String, Changed> {
        let text = std::fs::read(self.home.dir.join(CHANGES)).unwrap_or_default();
        serde_json::from_slice(&text).unwrap_or_default()
    }

    /// Adds what a run changed since `before` to its task.
    async fn note_changes(self: &Arc<Self>, job: &Job, before: Snapshot) {
        let (runs, folder) = (self.clone(), job.folder.clone());
        let id = task_id(job.host.as_deref(), &job.ask.task);
        let note = move || {
            let Some(after) = changes::snapshot(&folder) else { return };
            let _saving = runs.saving.lock().unwrap_or_else(PoisonError::into_inner);
            let mut all = runs.changes();
            changes::add(all.entry(id).or_default(), &before, &after);
            all.retain(|_, c| !c.files.is_empty());
            let saved = serde_json::to_vec_pretty(&all).map_err(std::io::Error::other);
            if let Err(e) = saved.and_then(|text| crate::home::write_whole(&runs.home.dir.join(CHANGES), &text)) {
                eprintln!("kanzo: cannot save {CHANGES}: {e}");
            }
        };
        let _ = tokio::task::spawn_blocking(note).await;
    }

    /// Opens a task's repo in VS Code, or one file an agent changed there next to how it was.
    pub async fn look(self: Arc<Self>, task: String, shared: bool, file: Option<String>) -> Result<(), String> {
        let path = search_path().await;
        let look = move || {
            let folder = agents::folder_of(&self.home, &task)?;
            let Some(file) = file else { return changes::open_folder(&path, &folder) };
            let id = task_id(board_of(&self.home, shared)?.as_deref(), &task);
            changes::open_file(&path, &self.changes().remove(&id).unwrap_or_default(), &file)
        };
        tokio::task::spawn_blocking(look).await.map_err(|e| e.to_string())?
    }

    /// Passes the user's answer on to the agent that asked.
    pub fn answer(&self, id: u64, answer: &Answer) -> Result<(), String> {
        let mut inner = self.lock();
        let gone = || "the agent no longer waits for this".to_string();
        let run = inner.runs.iter_mut().find(|r| r.id == id).ok_or_else(gone)?;
        let at = run.questions.iter().position(|q| q.id == answer.question).ok_or_else(gone)?;
        let question = run.questions.remove(at);
        run.to.as_ref().ok_or_else(gone)?.send(reply(&question, answer)).map_err(|_| gone())
    }

    pub fn now(&self) -> Now {
        self.learn();
        let host = joined(&self.home);
        let here = |board: &str| {
            let shared = host.as_deref() == Some(board);
            (shared || (host.is_none() && board == OWN)).then_some(shared)
        };
        let changes = self.changes().into_iter().filter_map(|(id, all)| {
            let (board, task) = id.split_once(' ')?;
            let files = all.files.iter().filter_map(|(path, was)| {
                let how = match (was, all.root.join(path).is_file()) {
                    (None, true) => "new",
                    (Some(_), true) => "edited",
                    (Some(_), false) => "deleted",
                    (None, false) => return None,
                };
                Some(FileOf { path: path.clone(), how })
            });
            Some(ChangesOf { shared: here(board)?, task: task.into(), files: files.collect() })
        });
        let changes = changes.collect();
        let chats = self.chats().into_iter().filter_map(|(id, chat)| {
            let mut parts = id.split(' ');
            let (board, task, agent) = (parts.next()?, parts.next()?, parts.next()?);
            let agent = Agent::ALL.into_iter().find(|a| a.id() == agent)?;
            let resumes = !chat.session.is_empty();
            Some(ChatOf { agent, task: task.into(), shared: here(board)?, at: chat.at, resumes })
        });
        let inner = self.lock();
        let runs = inner.runs.iter().map(|r| Shown {
            id: r.id,
            agent: r.ask.agent,
            task: r.ask.task.clone(),
            shared: r.ask.shared,
            why: r.ask.why,
            state: r.state,
            doing: r.doing.clone(),
            error: r.error.clone(),
            seconds: r.started.elapsed().as_secs(),
            questions: r.questions.clone(),
        });
        Now { runs: runs.collect(), chats: chats.collect(), changes }
    }

    /// Queues an agent on a task. One already waiting there will read the newest comment anyway.
    pub fn ask(self: &Arc<Self>, ask: Ask) -> Result<(), String> {
        let folder = agents::folder_of(&self.home, &ask.task)?;
        let host = board_of(&self.home, ask.shared)?;
        let mut inner = self.lock();
        let same = |r: &Run| r.ask.task == ask.task && r.ask.agent == ask.agent && r.host == host;
        inner.runs.retain(|r| !(same(r) && r.state == State::Failed));
        // The work itself is more than an answer, so it takes the place of one that waits.
        if ask.why == Why::Work {
            inner.runs.retain(|r| !(same(r) && r.state == State::Queued));
            if inner.runs.iter().any(|r| same(r) && r.ask.why == Why::Work) {
                return Err(format!("{} is already working on {}", ask.agent.name(), ask.task));
            }
        }
        if inner.runs.iter().any(|r| same(r) && r.state == State::Queued) {
            return Ok(());
        }
        inner.last += 1;
        let run = Run {
            id: inner.last,
            ask,
            folder,
            host,
            state: State::Queued,
            doing: String::new(),
            error: None,
            started: Instant::now(),
            stop: CancellationToken::new(),
            questions: Vec::new(),
            to: None,
        };
        inner.runs.push(run);
        if !std::mem::replace(&mut inner.working, true) {
            tokio::spawn(self.clone().work());
        }
        Ok(())
    }

    /// Stops a run, takes a waiting one off the queue, or clears one that failed.
    pub fn stop(&self, id: u64) {
        let mut inner = self.lock();
        inner.runs.retain(|r| r.id != id || r.state == State::Running);
        if let Some(r) = inner.runs.iter().find(|r| r.id == id) {
            r.stop.cancel();
        }
    }

    /// The board of a task that an agent isn't working on in the background right now.
    fn idle(&self, ask: &Ask) -> Result<Option<String>, String> {
        let host = board_of(&self.home, ask.shared)?;
        if self
            .lock()
            .runs
            .iter()
            .any(|r| r.ask.task == ask.task && r.ask.agent == ask.agent && r.host == host && r.state == State::Running)
        {
            return Err(format!("{} is still working on {}: stop it first", ask.agent.name(), ask.task));
        }
        Ok(host)
    }

    /// Opens an agent on a task in a terminal, to do the work: in the chat it has on it, or in a
    /// new one if it has none or the user wants one.
    pub fn hand(&self, ask: &Ask, new: bool) -> Result<(), String> {
        self.learn();
        let folder = agents::folder_of(&self.home, &ask.task)?;
        let auto = self.home.auto_mode(ask.agent).unwrap_or_default();
        let id = chat_id(self.idle(ask)?.as_deref(), &ask.task, ask.agent);
        let had = self.chats().remove(&id).filter(|c| !new && c.folder == folder && !c.session.is_empty());
        let session = match had {
            Some(chat) => {
                agents::start(ask.agent, &ask.task, Session::Work(&chat.session), &folder, auto)?;
                chat.session
            }
            None => {
                let session = uuid()?;
                agents::start(ask.agent, &ask.task, Session::New(&session), &folder, auto)?;
                if ask.agent == Agent::Claude { session } else { String::new() }
            }
        };
        self.keep(&id, Some(Chat::new(session, &folder)));
        Ok(())
    }

    /// Opens the chat an agent has on a task in a terminal, where it was.
    pub fn open(&self, ask: &Ask) -> Result<(), String> {
        let chat = self.chat(ask)?;
        let auto = self.home.auto_mode(ask.agent).unwrap_or_default();
        agents::start(ask.agent, &ask.task, Session::Look(&chat.session), &chat.folder, auto)
    }

    fn chat(&self, ask: &Ask) -> Result<Chat, String> {
        let host = self.idle(ask)?;
        self.learn();
        let chat = self.chats().remove(&chat_id(host.as_deref(), &ask.task, ask.agent));
        chat.ok_or_else(|| format!("{} has no chat on {} here", ask.agent.name(), ask.task))
    }

    fn next(&self) -> Option<Job> {
        let mut inner = self.lock();
        let Some(r) = inner.runs.iter_mut().find(|r| r.state == State::Queued) else {
            inner.working = false;
            return None;
        };
        r.state = State::Running;
        r.started = Instant::now();
        r.doing = "starting".into();
        Some(Job { id: r.id, ask: r.ask.clone(), folder: r.folder.clone(), host: r.host.clone(), stop: r.stop.clone() })
    }

    async fn work(self: Arc<Self>) {
        while let Some(job) = self.next() {
            let mut refining = false;
            let works = self.works(&job).await;
            let before = match works {
                Ok(true) => {
                    let folder = job.folder.clone();
                    tokio::task::spawn_blocking(move || changes::snapshot(&folder)).await.ok().flatten()
                }
                _ => None,
            };
            let longest = if works == Ok(true) { LONGEST_WORK } else { LONGEST };
            let outcome = match works {
                Err(e) => Err(e),
                Ok(works) => tokio::select! {
                    r = self.run(&job, works, &mut refining) => r.map(Some),
                    _ = self.busy_for(job.id, longest) =>
                        Err(format!("stopped after {} minutes", longest.as_secs() / 60)),
                    _ = job.stop.cancelled() => Ok(None),
                },
            };
            if let Some(r) = self.lock().runs.iter_mut().find(|r| r.id == job.id) {
                (r.to, r.questions) = (None, Vec::new());
            }
            if let Some(before) = before {
                self.note_changes(&job, before).await;
            }
            let outcome = match outcome {
                Ok(Some(said)) => self.comment(&job, &said).await.map_err(|e| format!("cannot post its answer: {e}")),
                Ok(None) => Ok(()),
                Err(e) => Err(e),
            };
            // One that ended before handing the task back would keep every agent off it.
            if refining {
                self.free(&job).await;
            }
            let stopped = job.stop.is_cancelled();
            {
                let mut inner = self.lock();
                match &outcome {
                    Err(e) if !stopped => {
                        if let Some(r) = inner.runs.iter_mut().find(|r| r.id == job.id) {
                            (r.state, r.error) = (State::Failed, Some(shorten(e, 600)));
                        }
                    }
                    _ => inner.runs.retain(|r| r.id != job.id),
                }
            }
            if !stopped {
                self.tell(&job).await;
            }
        }
    }

    /// Ends once a run was at it this long, without the time it waited for the user.
    async fn busy_for(&self, id: u64, longest: Duration) {
        let (tick, mut busy) = (Duration::from_secs(1), Duration::ZERO);
        while busy < longest {
            tokio::time::sleep(tick).await;
            if self.lock().runs.iter().any(|r| r.id == id && r.questions.is_empty()) {
                busy += tick;
            }
        }
    }

    /// Whether the agent may change the repo: only on a task that the user moved out of
    /// refinement. The board says so, not the page.
    async fn works(&self, job: &Job) -> Result<bool, String> {
        if job.ask.why == Why::Refine {
            return Ok(false);
        }
        let task = self.task(job).await?;
        let status = task["status"].as_str().unwrap_or_default();
        let open = ["todo", "doing", "review"].contains(&status) && task["human"] != true;
        if job.ask.why == Why::Work && !open {
            return Err(format!("only works on a task in todo, doing or review, and {} isn't", job.ask.task));
        }
        Ok(open)
    }

    async fn task(&self, job: &Job) -> Result<Value, String> {
        let id = number(&job.ask.task);
        if let Some(host) = &job.host {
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

    /// Takes what Claude asks or takes back. Whether the user should hear of it.
    fn control(&self, id: u64, m: &Value, to: &mpsc::UnboundedSender<Value>) -> bool {
        let request = m["request_id"].as_str().unwrap_or_default();
        let mut inner = self.lock();
        let Some(run) = inner.runs.iter_mut().find(|r| r.id == id) else { return false };
        if m["type"] == "control_cancel_request" {
            run.questions.retain(|q| q.id != request);
            return false;
        }
        if m["request"]["subtype"] != "can_use_tool" {
            let error = json!({ "subtype": "error", "request_id": request, "error": "not supported" });
            let _ = to.send(json!({ "type": "control_response", "response": error }));
            return false;
        }
        run.questions.push(question(request, &m["request"]));
        run.questions.len() == 1
    }

    fn doing(&self, id: u64, doing: String) {
        if let Some(r) = self.lock().runs.iter_mut().find(|r| r.id == id) {
            r.doing = doing;
        }
    }

    /// Runs the agent once, or again in a new chat if the one it had is gone. Its last message.
    async fn run(&self, job: &Job, works: bool, refining: &mut bool) -> Result<String, String> {
        let chat_id = chat_id(job.host.as_deref(), &job.ask.task, job.ask.agent);
        self.learn();
        // A chat belongs to its folder: after "Change repo" a new one starts.
        let had = self
            .chats()
            .remove(&chat_id)
            .filter(|c| c.folder == job.folder && !c.session.is_empty() && !job.ask.new)
            .map(|c| c.session);
        let mut known = false;
        let first = self.once(job, works, &chat_id, had.as_deref(), &mut known, refining).await;
        if had.is_some() && !known && first.as_ref().is_err_and(|e| no_chat(e)) {
            self.keep(&chat_id, None);
            return self.once(job, works, &chat_id, None, &mut known, refining).await;
        }
        first
    }

    async fn once(
        &self,
        job: &Job,
        works: bool,
        chat_id: &str,
        session: Option<&str>,
        known: &mut bool,
        refining: &mut bool,
    ) -> Result<String, String> {
        let agent = job.ask.agent;
        let path = search_path().await;
        let cli = agent.cli();
        let exe = crate::connect::find(cli, &path)
            .ok_or_else(|| format!("{} needs `{cli}`, which isn't installed", agent.name()))?;
        // Read for each run, so the switch in Settings counts from the next one on.
        let auto = works && self.home.auto_mode(agent).unwrap_or_default();
        let mut said = prompt(&job.ask, works, auto);
        if agent == Agent::Gemini {
            said += &gemini_reads(&job.ask.task, &job.folder, !auto).await;
        }
        let kanzo = std::env::current_exe().map_err(|e| e.to_string())?;
        let mut cmd = Command::new(exe);
        cmd.args(arguments(agent, works, auto, session, &said, &kanzo, &self.home.dir)).env("PATH", &path);
        if agent == Agent::Gemini && auto && job.folder.join(".git").is_dir() {
            // Its sandbox keeps commands out of .git, also those that create the task's branch.
            cmd.args(["--add-dir", ".git"]);
        }
        // For the `kanzo mcp` in Gemini's own settings: the same board as this one.
        cmd.env("KANZO_HOME", &self.home.dir);
        cmd.current_dir(&job.folder).kill_on_drop(true);
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        #[cfg(unix)]
        cmd.process_group(0);
        let mut tree = Tree(cmd.spawn().map_err(|e| format!("cannot start `{cli}`: {e}"))?);
        let child = &mut tree.0;
        let (mut stdin, stdout) = (child.stdin.take().expect("piped"), child.stdout.take().expect("piped"));
        let mut stderr = child.stderr.take().expect("piped");
        let complaint = tokio::spawn(async move {
            let mut text = Vec::new();
            let _ = stderr.read_to_end(&mut text).await;
            String::from_utf8_lossy(&text).trim().to_string()
        });
        // One that works gets JSON on stdin, which stays open for the user's answers.
        let asks = works && agent == Agent::Claude;
        let mut to = None;
        if asks {
            let (send, mut lines) = mpsc::unbounded_channel::<Value>();
            let _ = send.send(json!({ "type": "user", "message": { "role": "user", "content": said } }));
            tokio::spawn(async move {
                while let Some(line) = lines.recv().await {
                    if stdin.write_all(format!("{line}\n").as_bytes()).await.is_err() || stdin.flush().await.is_err() {
                        break;
                    }
                }
            });
            if let Some(r) = self.lock().runs.iter_mut().find(|r| r.id == job.id) {
                r.to = Some(send.clone());
            }
            to = Some(send);
        } else if agent == Agent::Claude {
            let _ = stdin.write_all(said.as_bytes()).await;
        }
        let mut lines = BufReader::new(stdout);
        let (mut line, mut end) = (Vec::new(), None);
        // Bytes, not lines: one that isn't UTF-8 must not end the reading.
        while lines.read_until(b'\n', &mut line).await.is_ok_and(|n| n > 0) {
            let m: Value = serde_json::from_slice(&line).unwrap_or_default();
            line.clear();
            if let Some(to) = to.as_ref().filter(|_| m["type"].as_str().is_some_and(|t| t.starts_with("control_"))) {
                if self.control(job.id, &m, to) {
                    self.tell(job).await;
                }
                continue;
            }
            let news = news(agent, &m);
            if let Some(session) = news.session.filter(|_| !*known) {
                *known = true;
                self.keep(chat_id, Some(Chat::new(session, &job.folder)));
            }
            *refining |= news.refines;
            if let Some(doing) = news.doing {
                self.doing(job.id, doing);
            }
            end = news.end.or(end);
            if asks && end.is_some() {
                break;
            }
        }
        if asks && end.is_some() {
            // It ends once its stdin does. Something it started and left running ends with it.
            drop(to);
            if let Some(r) = self.lock().runs.iter_mut().find(|r| r.id == job.id) {
                r.to = None;
            }
            let _ = tokio::time::timeout(Duration::from_secs(10), tree.0.wait()).await;
            return end.unwrap_or_else(|| Err(String::new())).and_then(|said| match said.trim().is_empty() {
                true => Err("ended without an answer".into()),
                false => Ok(said),
            });
        }
        let status = tree.0.wait().await.map_err(|e| e.to_string())?;
        let complaint = complaint.await.unwrap_or_default();
        let nothing = || match complaint.is_empty() {
            true => format!("{} ended without an answer ({status})", agent.name()),
            false => complaint.clone(),
        };
        match end {
            Some(Ok(said)) if !said.trim().is_empty() => Ok(said),
            Some(Err(why)) if !why.trim().is_empty() => Err(why),
            _ => Err(nothing()),
        }
    }

    /// Posts what the agent said, as the agent, on the board the task is on.
    async fn comment(&self, job: &Job, said: &str) -> Result<(), String> {
        let (author, said) = (job.ask.agent.id(), shorten(said, crate::store::HANDOFF_MAX));
        if let Some(host) = &job.host {
            // The shared board signs a comment with the name of the client that sends it.
            let client = ClientConfig::new(Default::default(), Implementation::new(author, env!("CARGO_PKG_VERSION")));
            let args = json!({ "id": job.ask.task, "body": said }).as_object().cloned();
            let mut board = share::Upstream::new(host.clone(), &job.folder, &[], &self.home.images());
            return board.call(client, "add_comment", args).await.map(drop);
        }
        let (home, id) = (self.home.clone(), number(&job.ask.task));
        let post = move || home.store()?.add_comment(id, author, &said, &[]);
        tokio::task::spawn_blocking(post).await.map_err(|e| e.to_string())?.map(drop).map_err(|e| e.to_string())
    }

    /// Gives a task back that the agent took to refine, if it still has it.
    async fn free(&self, job: &Job) {
        let id = number(&job.ask.task);
        if let Some(host) = &job.host {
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

    /// A notification that the agent answered or failed, on this computer's browsers.
    async fn tell(&self, job: &Job) {
        if self.push.is_empty() {
            return;
        }
        let id = number(&job.ask.task);
        let title = self.task(job).await.ok().and_then(|t| Some(t["title"].as_str()?.to_string()));
        let (Some(title), Some((project, _))) = (title, job.ask.task.split_once('#')) else { return };
        self.push.notify(&[Escalation { id, project: project.into(), title, shared: job.host.is_some() }]);
    }
}

/// An agent and what it started, like its shells and MCP servers: all end when a run does.
struct Tree(Child);

impl Drop for Tree {
    fn drop(&mut self) {
        // None once it ended and was waited for.
        let Some(pid) = self.0.id() else { return };
        #[cfg(windows)]
        {
            let mut kill = std::process::Command::new("taskkill");
            kill.args(["/T", "/F", "/PID", &pid.to_string()]).stdout(Stdio::null()).stderr(Stdio::null());
            std::os::windows::process::CommandExt::creation_flags(&mut kill, 0x0800_0000);
            let _ = kill.status();
        }
        #[cfg(unix)]
        // SAFETY: a signal to the process group the child leads; it hasn't been waited for, so the id is still its own.
        unsafe {
            libc::kill(-(pid as i32), libc::SIGKILL);
        }
    }
}

/// Whether an agent failed because it no longer has the chat, and not for a usage limit or the
/// network, after which the chat goes on. Claude says "No conversation found with session ID: …",
/// Gemini "conversation "…" not found".
fn no_chat(error: &str) -> bool {
    let error = error.to_lowercase();
    error.contains("no conversation found") || (error.contains("conversation") && error.contains("not found"))
}

/// The chat Gemini began on a task in a terminal at `since` or later, from the list it keeps for
/// its own menu. The list isn't an API: if it changes, the next message begins a new chat.
fn gemini_chat(list: &Path, task: &str, since: u64) -> Option<String> {
    use rusqlite::{Connection, OpenFlags};
    let db =
        Connection::open_with_flags(list, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX).ok()?;
    let newest = "SELECT conversation_id FROM conversation_summaries
                  WHERE substr(preview, 1, length(?1)) = ?1 AND parent_conversation_id = ''
                    AND unixepoch(substr(last_modified_time, 1, 19)) >= ?2
                  ORDER BY last_modified_time DESC LIMIT 1";
    db.query_row(newest, rusqlite::params![agents::opening(task), since as i64], |r| r.get(0)).ok()
}

/// A random id for a chat, as Claude wants one: a version 4 UUID.
fn uuid() -> Result<String, String> {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).map_err(|e| format!("cannot make an id: {e}"))?;
    (b[6], b[8]) = (b[6] & 0x0f | 0x40, b[8] & 0x3f | 0x80);
    let hex: String = b.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..]))
}

/// This computer's own board, in a chat's id.
const OWN: &str = "own";

fn task_id(host: Option<&str>, task: &str) -> String {
    format!("{} {task}", host.unwrap_or(OWN))
}

fn chat_id(host: Option<&str>, task: &str, agent: Agent) -> String {
    format!("{} {}", task_id(host, task), agent.id())
}

/// What Claude asks, from its "can_use_tool" request.
fn question(id: &str, request: &Value) -> Question {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let (tool, input) = (text(&request["tool_name"]), request["input"].clone());
    let known = ["command", "file_path", "url", "skill"].iter().find_map(|f| input[*f].as_str());
    let what = known.map_or_else(|| input.to_string(), String::from);
    // Only rules for this repo, as a terminal's "don't ask again" adds: other suggestions let it
    // edit without asking or into more folders.
    let suggested = request["permission_suggestions"].as_array().into_iter().flatten();
    let rules: Vec<Value> = suggested
        .filter(|s| s["type"] == "addRules" && s["behavior"] == "allow" && s["destination"] == "localSettings")
        .cloned()
        .collect();
    let named = rules.iter().flat_map(|s| s["rules"].as_array().into_iter().flatten());
    let named: Vec<String> =
        named.map(|r| r["ruleContent"].as_str().map_or_else(|| text(&r["toolName"]), String::from)).collect();
    let always = (!named.is_empty()).then(|| named.join(", "));
    Question { id: id.into(), what, about: text(&input["description"]), always, tool, input, rules }
}

fn reply(question: &Question, answer: &Answer) -> Value {
    let said = if !answer.allow {
        json!({ "behavior": "deny", "message": "The user said no. Don't do it another way: go on without it, or say what is missing." })
    } else if answer.always && !question.rules.is_empty() {
        json!({ "behavior": "allow", "updatedInput": question.input, "updatedPermissions": question.rules })
    } else {
        json!({ "behavior": "allow", "updatedInput": question.input })
    };
    json!({ "type": "control_response",
            "response": { "subtype": "success", "request_id": question.id, "response": said } })
}

fn joined(home: &Home) -> Option<String> {
    match Net::load(home) {
        Net::Joined(host) => Some(host),
        _ => None,
    }
}

/// The board a task is on. An agent's `kanzo mcp` uses the shared board once this computer joined
/// one, where the same key is another task, or none.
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

/// The number of a key like api#12, which `agents::folder_of` checked.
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

/// The PATH to find agents on. macOS starts Kanzo's service with a short one, without what the
/// user's shell adds, so the shell is asked for it.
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

/// Only the task's key, never its text: the agent reads that through MCP.
fn prompt(ask: &Ask, works: bool, auto: bool) -> String {
    let key = &ask.task;
    if works {
        return work_prompt(ask, auto);
    }
    let start = match ask.why {
        Why::Mention => format!(
            "The user mentioned you in a comment on Kanzo task {key}. Read the task again with get_task and act on \
             their newest comments, those by `me`. If the task is in refinement and they answered questions or asked \
             for changes to it, take it with refine_task and refine it again with what they said. If they only asked \
             something, answer it and leave the task as it is."
        ),
        _ => format!("Refine Kanzo task {key}: take it with refine_task and follow what that says."),
    };
    format!(
        "{start} You run in the background with nobody watching: you can read this repo and update this task, but not \
         change files or run commands, so don't try. If they want the work itself done, say that moving the task out of \
         refinement and Hand to agent on it start you on that, in this same chat. Your last message is posted on the task as your comment, so don't \
         comment with a tool, even where refine_task says to: put what you changed and your questions, numbered, in \
         that message. Write it to the user, short, in Markdown."
    )
}

fn work_prompt(ask: &Ask, auto: bool) -> String {
    let key = &ask.task;
    let start = match ask.why {
        Why::Mention => format!(
            "The user mentioned you in a comment on Kanzo task {key}, which is out of refinement. Read the task again \
             with get_task and act on their newest comments, those by `me`. If they only asked something, answer it, \
             change no files and leave the task where it is. If they want something done, move it to doing and do that."
        ),
        _ => format!(
            "The user hands you Kanzo task {key} to do the work. Read it again with get_task, with its newest \
             comments, move it to doing and do it. If another agent than you has it, change nothing and say so."
        ),
    };
    let runs = if ask.agent == Agent::Gemini && !auto {
        "edit files in this repo"
    } else {
        "edit files in this repo and run its tests and builds"
    };
    let rest = if ask.agent == Agent::Gemini {
        gemini_may(auto)
    } else if auto {
        "Stay in this repo unless the task needs more. An automatic check reviews what else you run, and the user is \
         asked on the task before a push, before a folder is deleted and before git throws changes away. Don't look \
         for a way around a no."
    } else {
        "Anything else you call is shown to the user on the task, who allows or denies it, so call it when you need it \
         and don't look for a way around a no."
    };
    format!(
        "{start} You run with no window. From now on you may {runs}, also \
         if you were told before that you can only read. {rest} \
         To keep those questions few and readable, change files with Edit and Write, not with scripts or heredocs, run \
         one short command at a time, and leave temporary files in a folder of the repo that git ignores instead of \
         deleting them. Commit, push or delete \
         only if the task, the repo's instructions or the user say to. When the work is done and checked, or you are \
         stuck, move the task to review with update_task, without its comment: your last message is posted on the task \
         as your comment. Put in it what you changed, what you checked with the result, and what is left or unclear. \
         Write it to the user, short, in Markdown."
    )
}

/// Nobody can answer Gemini while it runs, so it asks at the end.
fn gemini_may(auto: bool) -> &'static str {
    if auto {
        "Stay in this repo unless the task needs more. Pushes, deleting folders and git commands that throw changes \
         away are always refused, and an automatic check may refuse more. Nobody can answer you while you run, so \
         don't look for a way around a no: go on without it, and if you need it or a decision, ask in your last \
         message, with numbered questions. The user answers in a comment and you go on in this chat."
    } else {
        "You can't run commands, so don't try: say in your last message which tests or builds to run. You can't create \
         a branch either: if the repo's instructions want one that isn't checked out, change nothing, and ask the user \
         to create it or to turn on Auto mode for Gemini in Kanzo's settings. Nobody can answer you while you run, so \
         ask what you need in your last message, with numbered questions. The user answers in a comment and you go on \
         in this chat."
    }
}

/// Gemini has no tool that lists or searches files: it runs commands for that, which it may not
/// here. So it gets a list of the repo's files to read, in a file, as it can be long. Left to
/// itself it also hands the reading to a subagent, and ends before that one does.
async fn gemini_reads(task: &str, folder: &Path, list: bool) -> String {
    let mut said = " Do all the reading yourself, now: no subagents and no background work, as this session ends with \
                    your last message."
        .to_string();
    if !list {
        return said;
    }
    let mut git = Command::new("git");
    git.arg("-C").arg(folder).args(["ls-files", "--cached", "--others", "--exclude-standard"]);
    git.stdin(Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    git.creation_flags(0x0800_0000);
    let files = tokio::time::timeout(Duration::from_secs(20), git.output()).await;
    let project = task.split('#').next().unwrap_or_default();
    let list = std::env::temp_dir().join(format!("kanzo-files-{project}.txt"));
    if let Ok(Ok(out)) = files
        && out.status.success()
        && std::fs::write(&list, &out.stdout).is_ok()
    {
        said += &format!(" You can't list folders: {} has the path of each file in the repo.", list.display());
    }
    said
}

/// Claude's rule to read a folder outside the repo, like the images attached to tasks. It writes
/// an absolute path with two slashes, and C:\\ as /c/.
fn may_read(folder: &Path) -> String {
    let path = folder.to_string_lossy().replace('\\', "/");
    let path = path.strip_prefix("//?/").unwrap_or(&path);
    let path = match path.split_once(":/") {
        Some((drive, rest)) => format!("/{}/{rest}", drive.to_lowercase()),
        None => path.into(),
    };
    format!("Read(/{path}/**)")
}

/// Claude gets its prompt on stdin. Both print one JSON object per line.
fn arguments(
    agent: Agent,
    works: bool,
    auto: bool,
    session: Option<&str>,
    said: &str,
    kanzo: &Path,
    dir: &Path,
) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    let mut add = |more: &[&str]| args.extend(more.iter().map(|a| a.to_string()));
    match agent {
        Agent::Claude => {
            // Only this board, not the user's other MCP servers, and only tools that read.
            let server = json!({ "command": kanzo, "args": ["--home", dir, "mcp"] });
            let mut allowed: Vec<String> = BOARD_TOOLS.iter().map(|t| format!("mcp__kanzo__{t}")).collect();
            allowed.push(may_read(&dir.join("images")));
            add(&["-p", "--output-format", "stream-json", "--verbose"]);
            if works {
                let rules = |commands: &[&str]| -> Vec<String> {
                    let both = |c: &&str| {
                        if c.contains('(') {
                            return vec![c.to_string()];
                        }
                        let forms =
                            if c.contains('*') { vec![c.to_string()] } else { vec![c.to_string(), format!("{c} *")] };
                        let of = |shell| forms.iter().map(move |f| format!("{shell}({f})")).collect::<Vec<_>>();
                        [of("Bash"), of("PowerShell")].concat()
                    };
                    commands.iter().flat_map(both).collect()
                };
                allowed.extend(rules(&CHECKS));
                let asks =
                    json!({ "permissions": { "ask": rules(if auto { &ASKS_AUTO } else { &ASKS }) } }).to_string();
                add(&["--input-format", "stream-json", "--permission-mode", if auto { "auto" } else { "acceptEdits" }]);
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
        }
        Agent::Gemini => {
            // It uses the kanzo server in its own settings: it has no option for one.
            let mut allow: Vec<String> = BOARD_TOOLS.iter().map(|t| format!("mcp(kanzo/{t})")).collect();
            if works {
                // It may read outside the repo anyway, but asks about .git, and a question ends the run.
                allow.push("read_file(*)".into());
            }
            let mut deny: Vec<String> = match (works, auto) {
                (false, _) => ["command(*)", "write_file(*)", "read_url(*)"].map(String::from).into(),
                (true, false) => ["command(*)", "read_url(*)"].map(String::from).into(),
                (true, true) => REFUSED.iter().map(|r| format!("command(regex:{r})")).collect(),
            };
            let home = dirs::home_dir().into_iter();
            let keys = home.flat_map(|h| KEYS.map(|k| h.join(k).to_string_lossy().replace('\\', "/")));
            deny.extend(keys.map(|k| format!("read_file({k})")));
            let settings = json!({ "permissions": { "allow": allow, "deny": deny } }).to_string();
            add(&["--settings", &settings, "--output-format", "stream-json"]);
            if works {
                add(&["--mode", if auto { "auto" } else { "accept-edits" }]);
            }
            if let Some(session) = session {
                add(&["--conversation", session]);
            }
            add(&["--print", said]);
        }
    }
    args
}

/// What a line of an agent's output says.
#[derive(Default, Debug, PartialEq)]
struct News {
    session: Option<String>,
    doing: Option<String>,
    refines: bool,
    end: Option<Result<String, String>>,
}

fn news(agent: Agent, m: &Value) -> News {
    let text = |v: &Value| v.as_str().map(String::from);
    let mut news = News::default();
    match agent {
        Agent::Claude => match m["type"].as_str() {
            Some("system") if m["subtype"] == "init" => news.session = text(&m["session_id"]),
            Some("assistant") => {
                for part in m["message"]["content"].as_array().into_iter().flatten().filter(|p| p["type"] == "tool_use")
                {
                    let name = part["name"].as_str().unwrap_or_default();
                    let name = name.strip_prefix("mcp__kanzo__").unwrap_or(name);
                    news.refines |= name == "refine_task";
                    news.doing = Some(doing(name, &part["input"]));
                }
            }
            Some("result") => {
                let said = text(&m["result"]).unwrap_or_default();
                let failed = m["is_error"] == true || m["subtype"] != "success";
                let errors = m["errors"].as_array().into_iter().flatten().filter_map(|e| e.as_str());
                let why = if said.is_empty() { errors.collect::<Vec<_>>().join("\n") } else { said.clone() };
                news.end = Some(if failed { Err(why) } else { Ok(said) });
            }
            _ => {}
        },
        Agent::Gemini => match m["event"].as_str() {
            Some("init") => news.session = text(&m["conversation_id"]),
            Some("step_update") if m["step_update"]["step_type"] == "tool" => {
                let info = &m["step_update"]["tool_info"];
                let (mut name, mut input) = (info["name"].as_str().unwrap_or_default(), &info["parameters"]);
                if name == "call_mcp_tool" {
                    (name, input) = (input["ToolName"].as_str().unwrap_or_default(), &input["Arguments"]);
                }
                news.refines = name == "refine_task";
                news.doing = Some(doing(name, input));
            }
            Some("result") => {
                let result = &m["result"];
                let said = text(&result["response"]).unwrap_or_default();
                let why =
                    || text(&result["error"]).or_else(|| text(&result["error"]["message"])).unwrap_or(said.clone());
                news.end = Some(if result["status"] == "SUCCESS" { Ok(said.clone()) } else { Err(why()) });
            }
            _ => {}
        },
    }
    news
}

/// A few words on a tool call, for the task's panel.
fn doing(tool: &str, input: &Value) -> String {
    let field = |names: &[&str]| names.iter().find_map(|n| input[*n].as_str()).unwrap_or_default();
    let path = field(&["file_path", "Path", "AbsolutePath"]);
    let file = path.rsplit(['/', '\\']).next().unwrap_or_default();
    let words = match tool {
        // Gemini reads a tool's description from a file named after it.
        "Read" | "read_file" | "view_file" if path.contains("antigravity-cli") => "reading the board".into(),
        "Read" | "read_file" | "view_file" if file.starts_with("kanzo-files-") => "looking through the repo".into(),
        "Read" | "read_file" | "view_file" => format!("reading {file}"),
        "Grep" | "Glob" | "grep_search" | "find_by_name" => {
            format!("searching for {}", field(&["pattern", "Pattern", "Query"]))
        }
        "get_task" | "list_tasks" | "list_projects" => "reading the board".into(),
        "refine_task" => "taking the task".into(),
        "update_task" => "updating the task".into(),
        "Edit" | "Write" | "edit_file" | "write_file" => format!("editing {file}"),
        "Bash" | "PowerShell" | "run_command" => {
            format!("running {}", field(&["command", "CommandLine"]).lines().next().unwrap_or_default())
        }
        "Skill" => format!("using {}", field(&["skill"])),
        other => other.replace('_', " "),
    };
    shorten(&words, 80)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(task: &str, shared: bool) -> Ask {
        Ask { agent: Agent::Claude, task: task.into(), shared, why: Why::Mention, new: false }
    }

    #[test]
    fn reads_what_claude_prints() {
        let said = |v: Value| news(Agent::Claude, &v);
        assert_eq!(said(json!({ "type": "system", "subtype": "init", "session_id": "s1" })).session, Some("s1".into()));
        let uses = |name: &str, input: Value| {
            let part = json!({ "type": "tool_use", "name": name, "input": input });
            said(json!({ "type": "assistant", "message": { "content": [part] } }))
        };
        assert_eq!(uses("Read", json!({ "file_path": "C:\\code\\query.go" })).doing, Some("reading query.go".into()));
        let refine = uses("mcp__kanzo__refine_task", json!({ "id": "api#1" }));
        assert!(refine.refines && refine.doing == Some("taking the task".into()));
        let end = |v: Value| said(v).end.unwrap();
        assert_eq!(
            end(json!({ "type": "result", "subtype": "success", "is_error": false, "result": "ok" })),
            Ok("ok".into())
        );
        assert_eq!(
            end(json!({ "type": "result", "subtype": "success", "is_error": true, "result": "limit" })),
            Err("limit".into())
        );
        assert_eq!(
            end(json!({ "type": "result", "subtype": "error_during_execution", "is_error": true, "errors": ["gone"] })),
            Err("gone".into())
        );
        assert_eq!(said(json!({ "type": "rate_limit_event" })), News::default());
    }

    #[test]
    fn reads_what_gemini_prints() {
        let said = |v: Value| news(Agent::Gemini, &v);
        assert_eq!(said(json!({ "event": "init", "conversation_id": "c1", "init": {} })).session, Some("c1".into()));
        let call = json!({ "ServerName": "kanzo", "ToolName": "refine_task", "Arguments": { "id": "api#1" } });
        let tool = json!({ "step_type": "tool", "tool_info": { "name": "call_mcp_tool", "parameters": call } });
        assert!(said(json!({ "event": "step_update", "step_update": tool })).refines);
        let end = |status: &str| {
            said(json!({ "event": "result", "result": { "status": status, "response": "text" } })).end.unwrap()
        };
        assert_eq!((end("SUCCESS"), end("ERROR")), (Ok("text".into()), Err("text".into())));
    }

    #[test]
    fn an_agent_in_the_background_only_reads() {
        for (agent, resume) in [(Agent::Claude, "--resume"), (Agent::Gemini, "--conversation")] {
            let args = |s| arguments(agent, false, true, s, "the prompt", Path::new("kanzo"), Path::new("data"));
            let all = args(None).join(" ");
            assert!(!all.contains(resume) && args(Some("s1")).windows(2).any(|w| w == [resume, "s1"]), "{all}");
            assert!(!all.contains("delete_task") && !all.contains("add_comment") && !all.contains("bypass"), "{all}");
        }
        let claude = arguments(Agent::Claude, false, true, None, "", Path::new("kanzo"), Path::new("data"));
        assert!(claude.windows(2).any(|w| w == ["--tools", "Read,Grep,Glob"]));
        assert!(claude.windows(2).any(|w| w == ["--permission-mode", "dontAsk"]));
        assert!(claude.contains(&"--strict-mcp-config".into()));
        let gemini = arguments(Agent::Gemini, false, true, None, "", Path::new("kanzo"), Path::new("data"));
        let settings: Value = serde_json::from_str(&gemini[1]).unwrap();
        let deny = settings["permissions"]["deny"].to_string();
        assert!(deny.contains("command(*)") && deny.contains("write_file(*)") && deny.contains("/.ssh"), "{deny}");
    }

    #[test]
    fn one_that_works_asks_before_it_deletes_or_pushes() {
        let args = arguments(Agent::Claude, true, false, Some("s1"), "", Path::new("kanzo"), Path::new("data"));
        let after = |flag: &str| args[args.iter().position(|a| a == flag).unwrap() + 1].clone();
        assert_eq!((after("--permission-prompt-tool"), after("--resume")), ("stdio".into(), "s1".into()));
        for rule in ["Bash(rm *)", "PowerShell(Remove-Item *)", "Bash(git push)", "Bash(git push *)"] {
            assert!(after("--settings").contains(rule), "{rule}");
        }
        assert!(!after("--settings").contains("sed"), "reading part of a file is no question");
        let allowed = after("--allowedTools");
        assert!(allowed.contains("Bash(go test *)") && !allowed.contains("git") && !allowed.contains("delete_task"));
        assert!(!args.join(" ").contains("bypass"));
    }

    #[test]
    fn in_auto_mode_it_still_asks_about_what_cannot_be_undone() {
        let args = arguments(Agent::Claude, true, true, None, "", Path::new("kanzo"), Path::new("data"));
        assert!(args.windows(2).any(|w| w == ["--permission-mode", "auto"]));
        let settings = &args[args.iter().position(|a| a == "--settings").unwrap() + 1];
        for rule in ["Bash(git push *)", "Bash(rm -rf *)", "PowerShell(Remove-Item *-Recurse*)", "Bash(git -C * push*)"]
        {
            assert!(settings.contains(rule), "{rule}");
        }
        assert!(settings.contains("Bash(rmdir *)") && !settings.contains("PowerShell(rmdir"), "{settings}");
        assert!(!settings.contains("Bash(rm *)"), "one file is for the check to decide");
    }

    #[test]
    fn claude_may_read_the_images_on_a_task() {
        assert_eq!(may_read(Path::new("C:\\Users\\me\\kanzo\\images")), "Read(//c/Users/me/kanzo/images/**)");
        assert_eq!(may_read(Path::new("\\\\?\\C:\\kanzo\\images")), "Read(//c/kanzo/images/**)");
        assert_eq!(may_read(Path::new("/home/me/kanzo/images")), "Read(//home/me/kanzo/images/**)");
        for works in [true, false] {
            let args = arguments(Agent::Claude, works, true, None, "", Path::new("kanzo"), Path::new("/data"));
            assert!(args.iter().any(|a| a.contains("Read(//data/images/**)")), "{args:?}");
        }
    }

    #[test]
    fn a_question_goes_to_the_user_and_the_answer_back() {
        let rule = json!({ "type": "addRules", "behavior": "allow", "destination": "localSettings",
                           "rules": [{ "toolName": "Bash", "ruleContent": "curl x" }] });
        let mode = json!({ "type": "setMode", "mode": "acceptEdits", "destination": "session" });
        let input = json!({ "command": "curl x", "description": "Fetch x" });
        let q = question("r1", &json!({ "tool_name": "Bash", "input": input, "permission_suggestions": [rule, mode] }));
        assert_eq!((q.what.as_str(), q.about.as_str(), q.always.as_deref()), ("curl x", "Fetch x", Some("curl x")));
        let said = |allow, always| {
            let r = reply(&q, &Answer { question: "r1".into(), allow, always });
            assert_eq!(r["response"]["request_id"], "r1");
            r["response"]["response"].clone()
        };
        assert_eq!(said(true, true)["updatedPermissions"], json!([rule]), "never the change of mode");
        assert_eq!(said(true, false), json!({ "behavior": "allow", "updatedInput": input }));
        assert_eq!(said(false, true)["behavior"], "deny");
        let q = question("r2", &json!({ "tool_name": "Bash", "input": { "command": "rm x" } }));
        assert_eq!(q.always, None);
    }

    #[test]
    fn gemini_works_without_asking_but_not_without_limits() {
        let args = |auto| arguments(Agent::Gemini, true, auto, None, "", Path::new("kanzo"), Path::new("data"));
        let deny = |args: &[String]| {
            let settings: Value = serde_json::from_str(&args[1]).unwrap();
            settings["permissions"]["deny"].to_string()
        };
        let (edits, auto) = (args(false), args(true));
        assert!(edits.windows(2).any(|w| w == ["--mode", "accept-edits"]) && deny(&edits).contains("command(*)"));
        assert!(auto.windows(2).any(|w| w == ["--mode", "auto"]) && !deny(&auto).contains("command(*)"));
        for args in [&edits, &auto] {
            assert!(deny(args).contains("/.ssh") && !args.join(" ").contains("dangerously"));
        }
        assert!(deny(&auto).contains("push") && deny(&auto).contains("Remove-Item"));
        assert_eq!(doing("run_command", &json!({ "CommandLine": "go test ./..." })), "running go test ./...");
        assert_eq!(doing("edit_file", &json!({ "Path": "C:\\code\\a.go" })), "editing a.go");
    }

    #[test]
    fn only_a_task_on_the_board_agents_use_is_asked_about() {
        let tmp = tempfile::tempdir().unwrap();
        let home = Home::open(tmp.path().join("kanzo")).unwrap();
        let runs = Arc::new(Runs::new(home.clone(), Arc::new(Push::load(&home))));
        assert!(runs.ask(ask("api#1; calc", false)).unwrap_err().contains("is not a task"));
        assert!(runs.ask(ask("api#1", false)).unwrap_err().contains("choose the repo of api"));
        assert_eq!(board_of(&home, false), Ok(None));
        assert!(board_of(&home, true).is_err());
        std::fs::write(home.dir.join(share::FILE), "join pi:4242\n").unwrap();
        assert_eq!(board_of(&home, true), Ok(Some("pi:4242".into())));
        assert!(board_of(&home, false).unwrap_err().contains("shared board at pi:4242"));
        assert!(runs.lock().runs.is_empty());
    }

    #[test]
    fn a_chat_is_remembered_for_its_board() {
        let tmp = tempfile::tempdir().unwrap();
        let home = Home::open(tmp.path().join("kanzo")).unwrap();
        let runs = Runs::new(home.clone(), Arc::new(Push::load(&home)));
        let chat = Chat::new("s1".into(), tmp.path());
        runs.keep(&chat_id(None, "api#1", Agent::Claude), Some(chat.clone()));
        runs.keep(&chat_id(Some("pi:4242"), "api#2", Agent::Claude), Some(chat));
        let shown = |runs: &Runs| runs.now().chats.iter().map(|c| c.task.clone()).collect::<Vec<_>>();
        assert_eq!(shown(&runs), ["api#1"]);
        assert_eq!(runs.chat(&ask("api#1", false)).unwrap().session, "s1");
        assert!(runs.chat(&ask("api#2", false)).unwrap_err().contains("no chat"));
        std::fs::write(home.dir.join(share::FILE), "join pi:4242\n").unwrap();
        assert_eq!(shown(&runs), ["api#2"]);
    }

    #[test]
    fn only_a_lost_chat_starts_over() {
        assert!(no_chat("No conversation found with session ID: 1") && no_chat("conversation \"1\" not found"));
        assert!(!no_chat("You've hit your usage limit") && !no_chat("model not found"));
    }

    #[test]
    fn a_chats_id_is_a_uuid() {
        let id = uuid().unwrap();
        let parts: Vec<usize> = id.split('-').map(str::len).collect();
        assert_eq!((parts, &id[14..15]), (vec![8, 4, 4, 4, 12], "4"));
        assert_ne!(id, uuid().unwrap());
    }

    #[test]
    fn finds_the_chat_gemini_began_in_a_terminal() {
        let tmp = tempfile::tempdir().unwrap();
        let list = tmp.path().join("list.db");
        assert_eq!(gemini_chat(&list, "api#1", 0), None);
        let db = rusqlite::Connection::open(&list).unwrap();
        db.execute_batch(
            "CREATE TABLE conversation_summaries (conversation_id text, preview text, last_modified_time datetime,
                                                  parent_conversation_id text);
             INSERT INTO conversation_summaries VALUES
               ('old', 'I am handing you Kanzo task api#1. Read', '2026-01-01 10:00:00.5+00:00', ''),
               ('new', 'I am handing you Kanzo task api#1. Read', '2026-01-02 10:00:00.5+00:00', ''),
               ('helper', 'I am handing you Kanzo task api#1. Read', '2026-01-03 10:00:00.5+00:00', 'new'),
               ('other', 'I am handing you Kanzo task api#12. Read', '2026-01-03 10:00:00.5+00:00', '');",
        )
        .unwrap();
        assert_eq!(gemini_chat(&list, "api#1", 0), Some("new".into()));
        assert_eq!(gemini_chat(&list, "api#12", 0), Some("other".into()));
        assert_eq!(gemini_chat(&list, "api#1", 1_767_434_400), None, "it began before this one was started");
    }

    #[test]
    fn a_long_answer_is_cut_between_characters() {
        assert_eq!(shorten(" short ", 10), "short");
        assert_eq!(shorten("ééééé", 8), "éé…");
    }
}
