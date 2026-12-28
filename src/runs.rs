//! Agents that answer on the board: `@claude` or `@gemini` in a comment of the user's, or a task
//! in refinement handed to one, starts it with no window. It reads the project's repo and the
//! task, may change only the task, and its last message becomes its comment. The next mention
//! continues the same chat.
//!
//! Only the page of this computer starts one, right after the user's own comment: an agent's
//! comment never does. One runs at a time, and the others wait.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rmcp::model::{ClientConfig, Implementation};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio_util::sync::CancellationToken;

use crate::agents::{self, Agent, Session};
use crate::home::Home;
use crate::push::{Escalation, Push};
use crate::share::{self, Net};

/// The chat each agent has on each task, in the data folder. The chats are on this computer, so
/// kanzo sync leaves it out.
pub const FILE: &str = "chats.json";

/// An agent still going after this is stopped, so one that got lost doesn't use up the plan.
const LONGEST: Duration = Duration::from_secs(20 * 60);

/// What an agent may call on the board. Not add_comment: its last message is posted for it.
const BOARD_TOOLS: [&str; 5] = ["get_task", "list_tasks", "list_projects", "refine_task", "update_task"];

/// Folders under the user's home that hold keys. Claude can't read outside the repo; Gemini can.
const KEYS: [&str; 6] = [".ssh", ".aws", ".azure", ".gnupg", ".kube", ".config/gh"];

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Why {
    Mention,
    Refine,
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
}

fn mention() -> Why {
    Why::Mention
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

#[derive(Serialize)]
pub struct Now {
    runs: Vec<Shown>,
    chats: Vec<ChatOf>,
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

    pub fn now(&self) -> Now {
        self.learn();
        let host = joined(&self.home);
        let chats = self.chats().into_iter().filter_map(|(id, chat)| {
            let mut parts = id.split(' ');
            let (board, task, agent) = (parts.next()?, parts.next()?, parts.next()?);
            let shared = host.as_deref() == Some(board);
            let agent = Agent::ALL.into_iter().find(|a| a.id() == agent)?;
            (shared || (host.is_none() && board == OWN)).then(|| ChatOf {
                agent,
                task: task.into(),
                shared,
                at: chat.at,
                resumes: !chat.session.is_empty(),
            })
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
        });
        Now { runs: runs.collect(), chats: chats.collect() }
    }

    /// Queues an agent on a task. One already waiting there will read the newest comment anyway.
    pub fn ask(self: &Arc<Self>, ask: Ask) -> Result<(), String> {
        let folder = agents::folder_of(&self.home, &ask.task)?;
        let host = board_of(&self.home, ask.shared)?;
        let mut inner = self.lock();
        let same = |r: &Run| r.ask.task == ask.task && r.ask.agent == ask.agent && r.host == host;
        inner.runs.retain(|r| !(same(r) && r.state == State::Failed));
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
        let id = chat_id(self.idle(ask)?.as_deref(), &ask.task, ask.agent);
        let had = self.chats().remove(&id).filter(|c| !new && c.folder == folder && !c.session.is_empty());
        let session = match had {
            Some(chat) => {
                agents::start(ask.agent, &ask.task, Session::Work(&chat.session), &folder)?;
                chat.session
            }
            None => {
                let session = uuid()?;
                agents::start(ask.agent, &ask.task, Session::New(&session), &folder)?;
                if ask.agent == Agent::Claude { session } else { String::new() }
            }
        };
        self.keep(&id, Some(Chat::new(session, &folder)));
        Ok(())
    }

    /// Opens the chat an agent has on a task in a terminal, where it was.
    pub fn open(&self, ask: &Ask) -> Result<(), String> {
        let chat = self.chat(ask)?;
        agents::start(ask.agent, &ask.task, Session::Look(&chat.session), &chat.folder)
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
            let outcome = tokio::select! {
                r = tokio::time::timeout(LONGEST, self.run(&job, &mut refining)) =>
                    r.unwrap_or_else(|_| Err(format!("stopped after {} minutes", LONGEST.as_secs() / 60))).map(Some),
                _ = job.stop.cancelled() => Ok(None),
            };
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

    fn doing(&self, id: u64, doing: String) {
        if let Some(r) = self.lock().runs.iter_mut().find(|r| r.id == id) {
            r.doing = doing;
        }
    }

    /// Runs the agent once, or again in a new chat if the one it had is gone. Its last message.
    async fn run(&self, job: &Job, refining: &mut bool) -> Result<String, String> {
        let chat_id = chat_id(job.host.as_deref(), &job.ask.task, job.ask.agent);
        self.learn();
        // A chat belongs to its folder: after "Change repo" a new one starts.
        let had = self
            .chats()
            .remove(&chat_id)
            .filter(|c| c.folder == job.folder && !c.session.is_empty())
            .map(|c| c.session);
        let mut known = false;
        let first = self.once(job, &chat_id, had.as_deref(), &mut known, refining).await;
        if had.is_some() && !known && first.as_ref().is_err_and(|e| no_chat(e)) {
            self.keep(&chat_id, None);
            return self.once(job, &chat_id, None, &mut known, refining).await;
        }
        first
    }

    async fn once(
        &self,
        job: &Job,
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
        let mut said = prompt(&job.ask);
        if agent == Agent::Gemini {
            said += &gemini_reads(&job.ask.task, &job.folder).await;
        }
        let kanzo = std::env::current_exe().map_err(|e| e.to_string())?;
        let mut cmd = Command::new(exe);
        cmd.args(arguments(agent, session, &said, &kanzo, &self.home.dir)).env("PATH", &path);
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
        if agent == Agent::Claude {
            let _ = stdin.write_all(said.as_bytes()).await;
        }
        drop(stdin);
        let mut lines = BufReader::new(stdout);
        let (mut line, mut end) = (Vec::new(), None);
        // Bytes, not lines: one that isn't UTF-8 must not end the reading.
        while lines.read_until(b'\n', &mut line).await.is_ok_and(|n| n > 0) {
            let news = serde_json::from_slice(&line).map(|m| news(agent, &m)).unwrap_or_default();
            line.clear();
            if let Some(session) = news.session.filter(|_| !*known) {
                *known = true;
                self.keep(chat_id, Some(Chat::new(session, &job.folder)));
            }
            *refining |= news.refines;
            if let Some(doing) = news.doing {
                self.doing(job.id, doing);
            }
            end = news.end.or(end);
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
        let id = number(&job.ask.task);
        let title = if let Some(host) = &job.host {
            let task = share::get_json(host, &format!("/api/tasks/{id}")).await.ok();
            task.and_then(|t| Some(t["task"]["title"].as_str()?.to_string()))
        } else {
            let home = self.home.clone();
            tokio::task::spawn_blocking(move || Some(home.store().ok()?.get_task(id).ok()?.title)).await.ok().flatten()
        };
        let (Some(title), Some((project, _))) = (title, job.ask.task.split_once('#')) else { return };
        if !self.push.is_empty() {
            self.push.notify(&[Escalation { id, project: project.into(), title, shared: job.host.is_some() }]);
        }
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

fn chat_id(host: Option<&str>, task: &str, agent: Agent) -> String {
    format!("{} {task} {}", host.unwrap_or(OWN), agent.id())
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
async fn search_path() -> std::ffi::OsString {
    let own = std::env::var_os("PATH").unwrap_or_default();
    if !cfg!(target_os = "macos") {
        return own;
    }
    static ASKED: tokio::sync::OnceCell<Option<std::ffi::OsString>> = tokio::sync::OnceCell::const_new();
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
fn prompt(ask: &Ask) -> String {
    let key = &ask.task;
    let start = match ask.why {
        Why::Mention => format!(
            "The user mentioned you in a comment on Kanzo task {key}. Read the task again with get_task and act on \
             their newest comments, those by `me`. If the task is in refinement and they answered questions or asked \
             for changes to it, take it with refine_task and refine it again with what they said. If they only asked \
             something, answer it and leave the task as it is."
        ),
        Why::Refine => format!("Refine Kanzo task {key}: take it with refine_task and follow what that says."),
    };
    format!(
        "{start} You run in the background with nobody watching: you can read this repo and update this task, but not \
         change files or run commands, so don't try. If they want the work itself done, say that Hand to agent on the \
         task starts it once the task is in todo. Your last message is posted on the task as your comment, so don't \
         comment with a tool, even where refine_task says to: put what you changed and your questions, numbered, in \
         that message. Write it to the user, short, in Markdown."
    )
}

/// Gemini has no tool that lists or searches files: it runs commands for that, which it may not
/// here. So it gets a list of the repo's files to read, in a file, as it can be long. Left to
/// itself it also hands the reading to a subagent, and ends before that one does.
async fn gemini_reads(task: &str, folder: &Path) -> String {
    let mut said = " Do all the reading yourself, now: no subagents and no background work, as this session ends with \
                    your last message."
        .to_string();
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

/// Claude gets its prompt on stdin. Both print one JSON object per line.
fn arguments(agent: Agent, session: Option<&str>, said: &str, kanzo: &Path, dir: &Path) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    let mut add = |more: &[&str]| args.extend(more.iter().map(|a| a.to_string()));
    match agent {
        Agent::Claude => {
            // Only this board, not the user's other MCP servers, and only tools that read.
            let server = json!({ "command": kanzo, "args": ["--home", dir, "mcp"] });
            let allowed: Vec<String> = BOARD_TOOLS.iter().map(|t| format!("mcp__kanzo__{t}")).collect();
            add(&["-p", "--output-format", "stream-json", "--verbose", "--permission-mode", "dontAsk"]);
            add(&["--tools", "Read,Grep,Glob", "--allowedTools", &allowed.join(",")]);
            add(&["--strict-mcp-config", "--mcp-config", &json!({ "mcpServers": { "kanzo": server } }).to_string()]);
            if let Some(session) = session {
                add(&["--resume", session]);
            }
        }
        Agent::Gemini => {
            // It uses the kanzo server in its own settings: it has no option for one.
            let allow: Vec<String> = BOARD_TOOLS.iter().map(|t| format!("mcp(kanzo/{t})")).collect();
            let mut deny: Vec<String> = ["command(*)", "write_file(*)", "read_url(*)"].map(String::from).into();
            let home = dirs::home_dir().into_iter();
            let keys = home.flat_map(|h| KEYS.map(|k| h.join(k).to_string_lossy().replace('\\', "/")));
            deny.extend(keys.map(|k| format!("read_file({k})")));
            let settings = json!({ "permissions": { "allow": allow, "deny": deny } }).to_string();
            add(&["--settings", &settings, "--output-format", "stream-json"]);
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
        other => other.replace('_', " "),
    };
    shorten(&words, 80)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(task: &str, shared: bool) -> Ask {
        Ask { agent: Agent::Claude, task: task.into(), shared, why: Why::Mention }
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
            let args = |s| arguments(agent, s, "the prompt", Path::new("kanzo"), Path::new("data"));
            let all = args(None).join(" ");
            assert!(!all.contains(resume) && args(Some("s1")).windows(2).any(|w| w == [resume, "s1"]), "{all}");
            assert!(!all.contains("delete_task") && !all.contains("add_comment") && !all.contains("bypass"), "{all}");
        }
        let claude = arguments(Agent::Claude, None, "", Path::new("kanzo"), Path::new("data"));
        assert!(claude.windows(2).any(|w| w == ["--tools", "Read,Grep,Glob"]));
        assert!(claude.windows(2).any(|w| w == ["--permission-mode", "dontAsk"]));
        assert!(claude.contains(&"--strict-mcp-config".into()));
        let gemini = arguments(Agent::Gemini, None, "", Path::new("kanzo"), Path::new("data"));
        let settings: Value = serde_json::from_str(&gemini[1]).unwrap();
        let deny = settings["permissions"]["deny"].to_string();
        assert!(deny.contains("command(*)") && deny.contains("write_file(*)") && deny.contains("/.ssh"), "{deny}");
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
