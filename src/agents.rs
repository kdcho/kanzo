//! "Hand to agent" on a task: opens a terminal on this computer with a coding agent in the
//! project's folder, told which task to take. Only a click starts one, and the user sees and
//! steers it like any session they start themselves.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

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

    fn name(self) -> &'static str {
        match self {
            Agent::Claude => "Claude",
            Agent::Gemini => "Gemini",
        }
    }

    /// Its command, and the options that open a session on a first prompt and leave it open.
    /// Gemini comes with Google's Antigravity CLI.
    fn cli(self, key: &str) -> (&'static str, Vec<String>) {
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

fn windows_terminal(terminal: &Path, agent: Agent, exe: &Path, folder: &Path, key: &str) -> Command {
    let mut cmd = Command::new(terminal);
    cmd.args(["--window", "new", "--startingDirectory"]).arg(folder);
    cmd.args(["--title", key, "--suppressApplicationTitle"]).arg(exe).args(agent.cli(key).1).arg(prompt(key));
    cmd
}

/// macOS's Terminal has no option for a command, but runs a `.command` file, in the user's own
/// login shell, so with the PATH they set there: Kanzo's service has a shorter one. It deletes itself.
fn mac_script(agent: Agent, folder: &Path, key: &str) -> String {
    let quote = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
    let (cli, options) = agent.cli(key);
    let args: Vec<String> = options.iter().chain([&prompt(key)]).map(|a| quote(a)).collect();
    format!(
        "#!/bin/sh\nrm -f -- \"$0\"\ncd -- {} || exit 1\n\
         command -v {cli} >/dev/null 2>&1 || {{ echo '{} needs {cli}, which is not installed.'; exit 1; }}\n\
         exec {cli} {}\n",
        quote(&folder.to_string_lossy()),
        agent.name(),
        args.join(" ")
    )
}

fn mac_terminal(agent: Agent, folder: &Path, key: &str) -> std::io::Result<Command> {
    let file = std::env::temp_dir().join(format!("kanzo-{}.command", key.replace('#', "-")));
    std::fs::write(&file, mac_script(agent, folder, key))?;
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

pub fn hand(home: &Home, agent: Agent, key: &str) -> Result<(), String> {
    let project = project_of(key)?;
    if !available().contains(&agent) {
        return Err("handing a task to an agent works on Windows and macOS only".into());
    }
    let folders = home.folders().map_err(|e| format!("{e:#}"))?;
    let folder = folders
        .get(project)
        .map(|f| expand(f))
        .ok_or_else(|| format!("set the folder of {project} under [folders] in {}", home.config_path().display()))?;
    if !folder.is_absolute() || !folder.is_dir() {
        return Err(format!("{} is not a folder on this computer", folder.display()));
    }
    let mut cmd = if cfg!(target_os = "macos") {
        mac_terminal(agent, &folder, key).map_err(|e| format!("cannot open a terminal: {e}"))?
    } else {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let (cli, _) = agent.cli(key);
        let exe = connect::find(cli, &path)
            .ok_or_else(|| format!("{} needs `{cli}`, which isn't installed", agent.name()))?;
        let terminal = connect::find("wt", &path).ok_or("Windows Terminal isn't installed")?;
        windows_terminal(&terminal, agent, &exe, &folder, key)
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
            let cmd =
                windows_terminal(Path::new("wt"), agent, Path::new("agent.exe"), Path::new("C:/code/my api"), "api#12");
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
            std::fs::write(&file, mac_script(agent, &folder, "api#12")).unwrap();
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
    fn a_project_without_a_folder_says_where_to_set_it() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::open(dir.path().to_path_buf()).unwrap();
        if !available().is_empty() {
            let hint = hand(&home, Agent::Claude, "api#1").unwrap_err();
            assert!(hint.contains("[folders]") && hint.contains("config.toml"), "{hint}");
            // Read at each click, so setting one needs no restart.
            let mut text = std::fs::read_to_string(home.config_path()).unwrap();
            text.push_str("\n[folders]\napi = 'C:\\no\\such folder'\n");
            std::fs::write(home.config_path(), text).unwrap();
            assert!(hand(&home, Agent::Claude, "api#1").unwrap_err().contains("not a folder"));
        } else {
            assert!(hand(&home, Agent::Claude, "api#1").unwrap_err().contains("Windows"));
        }
    }
}
