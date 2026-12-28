//! "Hand to agent" on a task: opens a terminal on this computer with a coding agent in the
//! project's folder, told which task to take. Only a click starts one, and the user sees and
//! steers it like any session they start themselves.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::connect;
use crate::home::Home;

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Agent {
    Claude,
    Gemini,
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

    /// Its command, and the options that open a session on a first prompt and leave it open.
    /// Gemini comes with Google's Antigravity CLI.
    pub fn cli(self, key: &str) -> (&'static str, Vec<String>) {
        match self {
            Agent::Claude => ("claude", vec!["--name".into(), key.into()]),
            Agent::Gemini => ("agy", vec!["--prompt-interactive".into()]),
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

/// Only the task's key, never its text: the agent reads that through MCP. No `;`, which splits
/// commands in Windows Terminal, and no quotes.
fn prompt(key: &str) -> String {
    format!(
        "I am handing you Kanzo task {key}. Read it with get_task. If it is in refinement, take it with refine_task \
         and only refine it. Otherwise move it to doing and work on it, keeping the card up to date. If another agent \
         already has it, ask me before you continue."
    )
}

/// What the terminal runs: the task as a first prompt, or a chat the agent already had on it.
fn session_args(agent: Agent, key: &str, chat: Option<&str>) -> Vec<String> {
    match (chat, agent) {
        (Some(id), Agent::Claude) => vec!["--resume".into(), id.into()],
        (Some(id), Agent::Gemini) => vec!["--conversation".into(), id.into()],
        (None, _) => agent.cli(key).1.into_iter().chain([prompt(key)]).collect(),
    }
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
    let (cli, _) = agent.cli("");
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
    agents: &'static [Agent],
    folders: BTreeMap<String, PathBuf>,
}

pub fn offer(home: &Home) -> Result<Offer, String> {
    Ok(Offer { agents: available(), folders: home.folders().map_err(|e| format!("{e:#}"))? })
}

/// Remembers the folder the user chose for a project. Quotes come with a path that Explorer copied.
pub fn choose(home: &Home, project: &str, folder: &str) -> Result<PathBuf, String> {
    project_of(&format!("{project}#1")).map_err(|_| format!("{project:?} is not a project"))?;
    let folder = expand(Path::new(folder.trim().trim_matches('"')));
    if !folder.is_absolute() || !folder.is_dir() {
        return Err(format!("{} is not a folder on this computer", folder.display()));
    }
    home.set_folder(project, &folder).map_err(|e| format!("{e:#}"))?;
    Ok(folder)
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

pub fn hand(home: &Home, agent: Agent, key: &str) -> Result<(), String> {
    let folder = folder_of(home, key)?;
    open(agent, &folder, key, &session_args(agent, key, None))
}

/// Opens the chat an agent had on a task, to go on with it there.
pub fn resume(agent: Agent, key: &str, session: &str, folder: &Path) -> Result<(), String> {
    project_of(key)?;
    // It comes from the agent's own output, and goes on a command line.
    if session.is_empty() || !session.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') || session.starts_with('-')
    {
        return Err(format!("{} has no chat on {key} here", agent.name()));
    }
    open(agent, folder, key, &session_args(agent, key, Some(session)))
}

fn open(agent: Agent, folder: &Path, key: &str, args: &[String]) -> Result<(), String> {
    if !available().contains(&agent) {
        return Err("opening an agent in a terminal works on Windows and macOS only".into());
    }
    let mut cmd = if cfg!(target_os = "macos") {
        mac_terminal(agent, folder, key, args).map_err(|e| format!("cannot open a terminal: {e}"))?
    } else {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let (cli, _) = agent.cli(key);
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
            let args = session_args(agent, "api#12", None);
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
    #[cfg(unix)]
    fn the_mac_script_starts_the_agent_in_the_folder_and_deletes_itself() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("it's my api");
        std::fs::create_dir(&folder).unwrap();
        let run = |agent: Agent| {
            let file = dir.path().join("kanzo.command");
            std::fs::write(&file, mac_script(agent, &folder, &session_args(agent, "api#12", None))).unwrap();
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
        assert_eq!(lines[1..], ["--name", "api#12", &prompt("api#12")]);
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
        assert!(hand(&home, Agent::Claude, "api#1").unwrap_err().contains("choose the repo of api"));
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
