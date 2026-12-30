//! "Hand to agent" on a task: opens a terminal on this computer with a coding agent in the
//! project's folder, told which task to take. Only a click starts one, and the user sees and
//! steers it like any session they start themselves.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::connect;
use crate::home::{Extra, Home};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Agent {
    Claude,
    Gemini,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum AgentMode {
    Plan,
    AcceptEdits,
    #[default]
    Auto,
    Default,
}

impl AgentMode {
    pub fn as_str(self) -> &'static str {
        match self {
            AgentMode::Plan => "plan",
            AgentMode::AcceptEdits => "accept-edits",
            AgentMode::Auto => "auto",
            AgentMode::Default => "default",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "plan" => AgentMode::Plan,
            "accept-edits" | "acceptEdits" => AgentMode::AcceptEdits,
            "default" | "manual" | "ask" => AgentMode::Default,
            _ => AgentMode::Auto,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelOption {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AgentPref {
    pub mode: Option<AgentMode>,
    pub model: Option<String>,
}

impl Agent {
    pub const ALL: [Agent; 2] = [Agent::Claude, Agent::Gemini];

    /// As in a mention, and the name on its comments.
    pub fn id(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Gemini => "gemini",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Agent::Claude => "Claude",
            Agent::Gemini => "Gemini",
        }
    }

    /// Its command. Gemini comes with Google's Antigravity CLI.
    pub fn cli(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Gemini => "agy",
        }
    }
}

/// The board shows the button only where it can work.
pub fn available() -> &'static [Agent] {
    if cfg!(any(windows, target_os = "macos")) { &Agent::ALL } else { &[] }
}

/// The project of a key like `api#12`. The key ends up on a command line, so nothing else passes.
fn project_of(key: &str) -> Result<&str, String> {
    let ok = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    match key.split_once('#') {
        Some((project, n)) if ok(project) && !project.starts_with('-') && n.parse::<u32>().is_ok_and(|_| ok(n)) => {
            Ok(project)
        }
        _ => Err(format!("{key:?} is not a task, like api#12")),
    }
}

/// How a chat begun in a terminal starts, which is how `runs` finds Gemini's again.
pub fn opening(key: &str) -> String {
    format!("I am handing you Kanzo task {key}.")
}

/// Only the task's key, never its text: the agent reads that through MCP. No `;`, which splits
/// commands in Windows Terminal, and no quotes.
fn prompt(key: &str) -> String {
    let opening = opening(key);
    format!(
        "{opening} Read it with get_task. If it is in refinement, take it with refine_task \
         and only refine it. Otherwise move it to doing and work on it, keeping the card up to date. If another agent \
         already has it, ask me before you continue."
    )
}

/// The chat a terminal opens on a task, by its id.
#[derive(Clone, Copy)]
pub enum Session<'a> {
    /// A new one on the task. Claude takes the id it gets; Gemini makes its own.
    New(&'a str),
    /// The one that refined or discussed the task, now to do the work.
    Work(&'a str),
    /// The same, left where it was.
    Look(&'a str),
}

/// For a chat that so far ran in the background, where it could only read.
fn approved(key: &str) -> String {
    format!(
        "The user now hands you Kanzo task {key} to do the work. This is a normal session, no longer in the \
         background: you can change files and run commands, and the user is here to answer. Read the task again with \
         get_task, as it may have changed, move it to doing and work on it, keeping the card up to date. If another \
         agent already has it, ask me before you continue."
    )
}

/// `auto` is for Gemini: in a terminal, Claude starts in the mode the user chose in its own settings.
fn session_args(agent: Agent, key: &str, session: Session, auto: bool) -> Vec<String> {
    let (resume, first) = match agent {
        Agent::Claude => ("--resume", None),
        Agent::Gemini => ("--conversation", Some("--prompt-interactive")),
    };
    let args = match (session, agent) {
        (Session::New(id), Agent::Claude) => vec!["--name", key, "--session-id", id],
        (Session::New(_), Agent::Gemini) => vec![],
        (Session::Work(id) | Session::Look(id), _) => vec![resume, id],
    };
    let said = match session {
        Session::New(_) => Some(prompt(key)),
        Session::Work(_) => Some(approved(key)),
        Session::Look(_) => None,
    };
    let said = said.into_iter().flat_map(|said| first.map(String::from).into_iter().chain([said]));
    let mode: &[&str] = if auto && agent == Agent::Gemini { &["--mode", "auto"] } else { &[] };
    mode.iter().copied().chain(args).map(String::from).chain(said).collect()
}

fn windows_terminal(terminal: &Path, exe: &Path, folder: &Path, key: &str, args: &[String]) -> Command {
    let mut cmd = Command::new(terminal);
    cmd.args(["--window", "new", "--startingDirectory"]).arg(folder);
    cmd.args(["--title", key, "--suppressApplicationTitle"]).arg(exe).args(args);
    cmd
}

/// macOS's Terminal has no option for a command, but runs a `.command` file, in the user's own
/// login shell, so with the PATH they set there: Kanzo's service has a shorter one. It deletes itself.
fn mac_script(agent: Agent, folder: &Path, args: &[String]) -> String {
    let quote = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
    let cli = agent.cli();
    let args: Vec<String> = args.iter().map(|a| quote(a)).collect();
    format!(
        "#!/bin/sh\nrm -f -- \"$0\"\ncd -- {} || exit 1\n\
         command -v {cli} >/dev/null 2>&1 || {{ echo '{} needs {cli}, which is not installed.'; exit 1; }}\n\
         exec {cli} {}\n",
        quote(&folder.to_string_lossy()),
        agent.name(),
        args.join(" ")
    )
}

fn mac_terminal(agent: Agent, folder: &Path, key: &str, args: &[String]) -> std::io::Result<Command> {
    let file = std::env::temp_dir().join(format!("kanzo-{}.command", key.replace('#', "-")));
    std::fs::write(&file, mac_script(agent, folder, args))?;
    #[cfg(unix)]
    std::fs::set_permissions(&file, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    let mut cmd = Command::new("open");
    cmd.args(["-a", "Terminal"]).arg(file);
    Ok(cmd)
}

/// `~/code/api` in the config is in the user's home folder.
fn expand(folder: &Path) -> PathBuf {
    match (folder.strip_prefix("~"), dirs::home_dir()) {
        (Ok(rest), Some(home)) => home.join(rest),
        _ => folder.to_path_buf(),
    }
}

/// What the board needs to offer the button: the agents, and the folders already chosen.
#[derive(Serialize)]
pub struct Offer {
    pub agents: &'static [Agent],
    pub folders: BTreeMap<String, PathBuf>,
    /// The other folders agents may use, by project.
    pub extras: BTreeMap<String, Vec<Extra>>,
    /// Whose auto mode is on (kept for compatibility).
    pub auto: Vec<Agent>,
    /// Default mode and model per agent on this computer.
    pub defaults: BTreeMap<Agent, ResolvedPref>,
    /// Known models per agent for the picker.
    pub models: BTreeMap<Agent, Vec<ModelOption>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedPref {
    pub mode: AgentMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

pub fn default_models(agent: Agent) -> Vec<ModelOption> {
    let pair = |id: &str, name: &str| ModelOption { id: id.into(), name: name.into() };
    match agent {
        Agent::Claude => vec![
            pair("", "Claude Default"),
            pair("claude-opus-5-6", "Claude Opus 5.6"),
            pair("claude-sonnet-4-6", "Claude Sonnet 4.6"),
            pair("claude-haiku-4-5", "Claude Haiku 4.5"),
            pair("opus", "Opus (Latest)"),
            pair("sonnet", "Sonnet (Latest)"),
        ],
        Agent::Gemini => vec![
            pair("gemini-4-neon-medium", "Gemini Neon (Medium)"),
            pair("gemini-4-neon-high", "Gemini Neon (High)"),
            pair("gemini-4-neon-xhigh", "Gemini Neon (XHigh)"),
            pair("gemini-4-neon-low", "Gemini Neon (Low)"),
            pair("gemini-4-carbon-medium", "Gemini Carbon (Medium)"),
            pair("gemini-4-carbon-high", "Gemini Carbon (High)"),
            pair("gemini-4-carbon-low", "Gemini Carbon (Low)"),
            pair("gemini-4-hydrogen-medium", "Gemini Hydrogen (Medium)"),
            pair("gemini-4-hydrogen-high", "Gemini Hydrogen (High)"),
            pair("gemini-4-hydrogen-low", "Gemini Hydrogen (Low)"),
            pair("gemini-pro-orchestrator-neon", "Orchestrator (Neon)"),
            pair("gemini-pro-orchestrator", "Orchestrator (Carbon)"),
        ],
    }
}

pub fn offer_with_models(home: &Home, gemini_live: Option<Vec<ModelOption>>) -> Result<Offer, String> {
    let said = |e| format!("{e:#}");
    let mut auto = Vec::new();
    let mut defaults = BTreeMap::new();
    let mut models = BTreeMap::new();
    for agent in Agent::ALL {
        let pref = home.agent_pref(agent).map_err(said)?;
        if pref.mode == AgentMode::Auto {
            auto.push(agent);
        }
        defaults.insert(agent, pref);
        let list = match (agent, gemini_live.as_ref()) {
            (Agent::Gemini, Some(live)) if !live.is_empty() => live.clone(),
            _ => default_models(agent),
        };
        models.insert(agent, list);
    }
    let (folders, extras) = (home.folders().map_err(said)?, home.extra_folders().map_err(said)?);
    Ok(Offer { agents: available(), folders, extras, auto, defaults, models })
}

/// A folder as the user typed it. Quotes come with a path that Explorer copied.
fn folder_here(folder: &str) -> Result<PathBuf, String> {
    let folder = expand(Path::new(folder.trim().trim_matches('"')));
    if !folder.is_absolute() || !folder.is_dir() {
        return Err(format!("{} is not a folder on this computer", folder.display()));
    }
    Ok(folder)
}

/// A folder the user may choose, before there is a project to remember it for.
#[derive(Serialize)]
pub struct Look {
    folder: PathBuf,
    /// The repo of its git remote, as owner/repo.
    repo: Option<String>,
    /// What to link: the repo with its host, but never the user or token a remote can hold,
    /// as the board may be on another computer.
    link: Option<String>,
}

pub fn look(folder: &str) -> Result<Look, String> {
    let folder = folder_here(folder)?;
    let (repos, remotes) = crate::mcp::git_repos(&folder);
    let repo = repos.into_iter().next();
    let link = repo.as_ref().map(|repo| match remotes.first().and_then(|url| crate::store::origin_from_url(url)) {
        Some(host) => format!("{host}/{repo}"),
        None => repo.clone(),
    });
    Ok(Look { folder, repo, link })
}

/// Remembers the folder the user chose for a project.
pub fn choose(home: &Home, project: &str, folder: &str) -> Result<PathBuf, String> {
    project_of(&format!("{project}#1")).map_err(|_| format!("{project:?} is not a project"))?;
    let folder = folder_here(folder)?;
    home.set_folder(project, &folder).map_err(|e| format!("{e:#}"))?;
    Ok(folder)
}

/// Remembers the other folders agents may use for a project, in place of those it had.
pub fn set_extras(home: &Home, project: &str, extras: Vec<Extra>) -> Result<Vec<Extra>, String> {
    project_of(&format!("{project}#1")).map_err(|_| format!("{project:?} is not a project"))?;
    let said = |e| format!("{e:#}");
    let had = home.extra_folders().map_err(said)?.remove(project).unwrap_or_default();
    let own = home.folders().map_err(said)?.get(project).map(|f| expand(f));
    let mut all: Vec<Extra> = Vec::new();
    for Extra { folder, note } in extras {
        // One that is gone by now must not keep the user from changing the others.
        let folder =
            if had.iter().any(|h| h.folder == folder) { folder } else { folder_here(&folder.to_string_lossy())? };
        if own.as_ref() == Some(&expand(&folder)) {
            return Err(format!("{} is already this project's workfolder", folder.display()));
        }
        if all.iter().any(|e| e.folder == folder) {
            return Err(format!("{} is already there", folder.display()));
        }
        let note: String = note.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(500).collect();
        all.push(Extra { folder, note });
    }
    home.set_extra_folders(project, &all).map_err(said)?;
    Ok(all)
}

/// The other folders agents may use for a project, without those that aren't there now.
pub fn extras_of(home: &Home, project: &str) -> Vec<Extra> {
    let extras = home.extra_folders().unwrap_or_default().remove(project).unwrap_or_default();
    let extras = extras.into_iter().map(|e| Extra { folder: expand(&e.folder), ..e });
    extras.filter(|e| e.folder.is_absolute() && e.folder.is_dir()).collect()
}

/// Folders that hold no code of the user's, or that macOS asks for permission to look into.
const SKIP: [&str; 13] = [
    "AppData",
    "Library",
    "node_modules",
    "target",
    "vendor",
    "go",
    "Applications",
    "Desktop",
    "Documents",
    "Downloads",
    "Movies",
    "Music",
    "Pictures",
];

/// Looking around stops here, on a computer with very many folders. The user can still type a path.
const LOOK_FOR: Duration = Duration::from_secs(3);

/// The git repos beside the folders already chosen, and those up to `depth` folders under `root`.
fn repos_under(root: Option<PathBuf>, chosen: &BTreeMap<String, PathBuf>, depth: usize) -> BTreeSet<PathBuf> {
    let started = Instant::now();
    let beside = chosen.values().filter_map(|f| Some((expand(f).parent()?.to_path_buf(), 1)));
    let mut look: VecDeque<(PathBuf, usize)> = beside.chain(root.map(|r| (r, depth))).collect();
    let mut found = BTreeSet::new();
    while let Some((dir, depth)) = look.pop_front() {
        if started.elapsed() > LOOK_FOR {
            break;
        }
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            // A link's type is not a folder, so none can lead in circles.
            if !entry.file_type().is_ok_and(|t| t.is_dir()) || name.starts_with('.') || SKIP.contains(&&*name) {
                continue;
            }
            let path = entry.path();
            if path.join(".git").exists() {
                found.insert(path);
            } else if depth > 1 {
                look.push_back((path, depth - 1));
            }
        }
    }
    found
}

pub fn repos(home: &Home) -> Result<BTreeSet<PathBuf>, String> {
    let chosen = home.folders().map_err(|e| format!("{e:#}"))?;
    Ok(repos_under(dirs::home_dir(), &chosen, 4))
}

/// The folder agents work in for a task, which its project's repo is in.
pub fn folder_of(home: &Home, key: &str) -> Result<PathBuf, String> {
    let project = project_of(key)?;
    let folders = home.folders().map_err(|e| format!("{e:#}"))?;
    let folder = folders
        .get(project)
        .map(|f| expand(f))
        .ok_or_else(|| format!("choose the repo of {project} on this computer first"))?;
    if !folder.is_absolute() || !folder.is_dir() {
        return Err(format!("{} is not a folder on this computer", folder.display()));
    }
    Ok(folder)
}

/// Opens an agent in a terminal on a task.
pub fn start(
    agent: Agent,
    key: &str,
    session: Session,
    folder: &Path,
    extras: &[Extra],
    auto: bool,
) -> Result<(), String> {
    project_of(key)?;
    // It can come from the agent's own output, and goes on a command line.
    let (Session::New(id) | Session::Work(id) | Session::Look(id)) = session;
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') || id.starts_with('-') {
        return Err(format!("{} has no chat on {key} here", agent.name()));
    }
    // Windows Terminal would take what follows a `;` for a command of its own.
    let extras = extras.iter().map(|e| e.folder.to_string_lossy()).filter(|f| !f.contains(';'));
    let mut args: Vec<String> = extras.flat_map(|f| ["--add-dir".into(), f.into_owned()]).collect();
    args.extend(session_args(agent, key, session, auto));
    open(agent, folder, key, &args)
}

fn open(agent: Agent, folder: &Path, key: &str, args: &[String]) -> Result<(), String> {
    if !available().contains(&agent) {
        return Err("opening an agent in a terminal works on Windows and macOS only".into());
    }
    let mut cmd = if cfg!(target_os = "macos") {
        mac_terminal(agent, folder, key, args).map_err(|e| format!("cannot open a terminal: {e}"))?
    } else {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let cli = agent.cli();
        let exe = connect::find(cli, &path)
            .ok_or_else(|| format!("{} needs `{cli}`, which isn't installed", agent.name()))?;
        let terminal = connect::find("wt", &path).ok_or("Windows Terminal isn't installed")?;
        windows_terminal(&terminal, &exe, folder, key, args)
    };
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot open a terminal: {e}"))?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_task_key_reaches_the_command_line() {
        assert_eq!(project_of("my-api#12"), Ok("my-api"));
        for bad in
            ["", "api", "api#", "#1", "api#x", "api#+1", "api#-1", "a;b#1", "a b#1", "api#1 & calc", "-x#1", "a\"#1"]
        {
            assert!(project_of(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn each_agent_opens_in_the_folder_on_the_task() {
        for (agent, option) in [(Agent::Claude, "--name"), (Agent::Gemini, "--prompt-interactive")] {
            let args = session_args(agent, "api#12", Session::New("s1"), false);
            let cmd =
                windows_terminal(Path::new("wt"), Path::new("agent.exe"), Path::new("C:/code/my api"), "api#12", &args);
            let args: Vec<_> = cmd.get_args().map(|a| a.to_str().unwrap()).collect();
            let exe = args.iter().position(|a| *a == "agent.exe").unwrap();
            assert_eq!(args[..4], ["--window", "new", "--startingDirectory", "C:/code/my api"]);
            assert_eq!(args[exe + 1], option);
            let said = args.last().unwrap();
            assert!(said.contains("api#12") && !said.contains([';', '"', '\'']), "{said}");
        }
    }

    #[test]
    fn a_chat_goes_on_with_the_work_or_as_it_was() {
        for (agent, resume) in [(Agent::Claude, "--resume"), (Agent::Gemini, "--conversation")] {
            assert_eq!(session_args(agent, "api#12", Session::Look("s1"), false), [resume, "s1"]);
            let auto = session_args(agent, "api#12", Session::Work("s1"), true);
            assert_eq!(auto.starts_with(&["--mode".into(), "auto".into()]), agent == Agent::Gemini, "{auto:?}");
            let args = session_args(agent, "api#12", Session::Work("s1"), false);
            assert_eq!(args[..2], [resume, "s1"]);
            let said = args.last().unwrap();
            assert!(said.contains("api#12") && !said.contains([';', '"', '\'']), "{said}");
            for bad in ["", "-x", "a b", "a;b"] {
                assert!(start(agent, "api#12", Session::Work(bad), Path::new("."), &[], false).is_err(), "{bad}");
            }
        }
    }

    #[test]
    #[cfg(unix)]
    fn the_mac_script_starts_the_agent_in_the_folder_and_deletes_itself() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("it's my api");
        std::fs::create_dir(&folder).unwrap();
        let run = |agent: Agent| {
            let file = dir.path().join("kanzo.command");
            std::fs::write(
                &file,
                mac_script(agent, &folder, &session_args(agent, "api#12", Session::New("s1"), false)),
            )
            .unwrap();
            let path = format!("{}:/usr/bin:/bin", dir.path().display());
            let out = Command::new("/bin/sh").arg(&file).env("PATH", path).output().unwrap();
            assert!(!file.exists());
            (out.status.success(), String::from_utf8(out.stdout).unwrap())
        };
        assert_eq!(run(Agent::Gemini), (false, "Gemini needs agy, which is not installed.\n".into()));

        let claude = dir.path().join("claude");
        std::fs::write(&claude, "#!/bin/sh\npwd\nprintf '%s\\n' \"$@\"\n").unwrap();
        std::fs::set_permissions(&claude, PermissionsExt::from_mode(0o755)).unwrap();
        let (ok, said) = run(Agent::Claude);
        let lines: Vec<&str> = said.lines().collect();
        assert!(ok && lines[0].ends_with("/it's my api"), "{said}");
        assert_eq!(lines[1..], ["--name", "api#12", "--session-id", "s1", &prompt("api#12")]);
    }

    #[test]
    fn a_folder_can_start_at_home() {
        assert_eq!(expand(Path::new("~/code/api")), dirs::home_dir().unwrap().join("code/api"));
        assert_eq!(expand(Path::new("/code/~api")), Path::new("/code/~api"));
    }

    #[test]
    fn choosing_a_repo_is_remembered_and_keeps_the_rest_of_the_config() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::open(dir.path().join("kanzo")).unwrap();
        assert!(folder_of(&home, "api#1").unwrap_err().contains("choose the repo of api"));
        let before = std::fs::read_to_string(home.config_path()).unwrap();
        let repo = dir.path().join("my 'api'");
        std::fs::create_dir(&repo).unwrap();

        assert!(choose(&home, "api", "no/such").unwrap_err().contains("not a folder"));
        assert!(choose(&home, "a b", repo.to_str().unwrap()).is_err());
        assert_eq!(std::fs::read_to_string(home.config_path()).unwrap(), before, "refused, so not written");

        choose(&home, "api", &format!("\"{}\"", repo.display())).unwrap();
        choose(&home, "web", dir.path().to_str().unwrap()).unwrap();
        choose(&home, "web", repo.to_str().unwrap()).unwrap();
        let after = std::fs::read_to_string(home.config_path()).unwrap();
        assert!(after.starts_with(before.trim_end()), "{after}");
        let folders = Home::open(home.dir.clone()).unwrap().config.folders;
        assert_eq!(folders, BTreeMap::from([("api".into(), repo.clone()), ("web".into(), repo)]));

        assert!(home.auto_mode(Agent::Claude).unwrap() && !home.auto_mode(Agent::Gemini).unwrap());
        for on in [false, true, false] {
            home.set_auto_mode(Agent::Claude, on).unwrap();
            home.set_auto_mode(Agent::Gemini, !on).unwrap();
            assert_eq!(home.auto_mode(Agent::Claude).unwrap(), on);
            assert_eq!(home.auto_mode(Agent::Gemini).unwrap(), !on);
        }
        assert_eq!(home.folders().unwrap(), folders, "the switch is no folder");
        assert!(!Home::open(home.dir.clone()).unwrap().config.auto_mode);
    }

    #[test]
    fn a_project_can_have_more_folders() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::open(dir.path().join("kanzo")).unwrap();
        let make = |name: &str| {
            let folder = dir.path().join(name);
            std::fs::create_dir(&folder).unwrap();
            folder
        };
        let (own, public, docs) = (make("own"), make("the 'public' one"), make("docs"));
        let extra = |folder: &Path, note: &str| Extra { folder: folder.into(), note: note.into() };
        choose(&home, "api", own.to_str().unwrap()).unwrap();

        assert!(set_extras(&home, "a b", vec![]).is_err());
        assert!(set_extras(&home, "api", vec![extra(Path::new("no/such"), "")]).unwrap_err().contains("not a folder"));
        assert!(set_extras(&home, "api", vec![extra(&own, "")]).unwrap_err().contains("workfolder"));
        assert!(set_extras(&home, "api", vec![extra(&docs, ""), extra(&docs, "")]).is_err());
        assert!(extras_of(&home, "api").is_empty());

        let both = vec![extra(&public, " The \"public\"\n repo "), extra(&docs, "")];
        let saved = set_extras(&home, "api", both).unwrap();
        assert_eq!(saved, [extra(&public, "The \"public\" repo"), extra(&docs, "")]);
        assert_eq!(extras_of(&home, "api"), saved);
        assert!(extras_of(&home, "web").is_empty());
        assert_eq!(home.folders().unwrap(), BTreeMap::from([("api".into(), own)]));

        std::fs::remove_dir(&public).unwrap();
        assert_eq!(extras_of(&home, "api"), saved[1..], "only those that are there");
        set_extras(&home, "api", saved.clone()).unwrap();
        set_extras(&home, "api", vec![]).unwrap();
        assert!(Home::open(home.dir.clone()).unwrap().config.extra_folders.is_empty());
    }

    #[test]
    fn a_folder_tells_its_repo_but_not_the_token_in_its_remote() {
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            assert!(Command::new("git").arg("-C").arg(dir.path()).args(args).status().unwrap().success());
        };
        let path = dir.path().to_str().unwrap();
        assert!(look("no/such").is_err_and(|e| e.contains("not a folder")));
        git(&["init", "--quiet"]);
        let bare = look(&format!("\"{path}\"")).unwrap();
        assert_eq!((bare.folder.as_path(), bare.repo, bare.link), (dir.path(), None, None));

        git(&["remote", "add", "fork", "git@github.com:me/api.git"]);
        git(&["remote", "add", "origin", "https://me:s3cret@gitlab.com/Acme/API.git"]);
        let found = look(path).unwrap();
        assert_eq!(found.repo.as_deref(), Some("acme/api"));
        assert_eq!(found.link.as_deref(), Some("https://gitlab.com/acme/api"));

        // An SSH alias has no website to name.
        git(&["remote", "set-url", "origin", "github-work:acme/api"]);
        assert_eq!(look(path).unwrap().link.as_deref(), Some("acme/api"));
    }

    #[test]
    fn finds_the_git_repos_around() {
        let dir = tempfile::tempdir().unwrap();
        let make = |p: &str| std::fs::create_dir_all(dir.path().join(p)).unwrap();
        for p in [
            "home/code/api/.git",
            "home/code/api/sub/.git",
            "home/a/b/c/d/deep/.git",
            "home/node_modules/x/.git",
            "home/.hidden/y/.git",
            "home/plain",
            "other/web/.git",
            "other/app/.git",
        ] {
            make(p);
        }
        let chosen = BTreeMap::from([("web".to_string(), dir.path().join("other/web"))]);
        let found = repos_under(Some(dir.path().join("home")), &chosen, 4);
        let names: Vec<_> = found.iter().map(|p| p.file_name().unwrap().to_str().unwrap()).collect();
        assert_eq!(names, ["api", "app", "web"]);
    }
}
