//! What an agent changed in a repo while it worked in the background, to look at in VS Code. Git
//! stores the files as they were before and after a run, through an index of Kanzo's own: the
//! user's index, branch and files stay as they are.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

/// The files agents changed on a task here.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Changed {
    /// The top folder of the repo.
    pub root: PathBuf,
    /// Each file with what git calls its content before the first change, or none for a new one.
    pub files: BTreeMap<String, Option<String>>,
    /// The same for the project's other repos.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub others: Vec<Changed>,
}

impl Changed {
    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.others.iter().all(Changed::is_empty)
    }

    /// The changes in the repo at `root`, or in the project's own one.
    pub fn of(&self, root: Option<&Path>) -> Option<&Changed> {
        root.map_or(Some(self), |root| self.others.iter().find(|c| c.root == root))
    }
}

/// A repo at one moment.
pub struct Snapshot {
    pub root: PathBuf,
    tree: String,
}

fn command(program: impl AsRef<OsStr>) -> Command {
    let mut cmd = Command::new(program);
    cmd.stdin(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x0800_0000); // CREATE_NO_WINDOW
    cmd
}

fn git(folder: &Path, index: Option<&Path>, args: &[&str]) -> Option<Vec<u8>> {
    let mut cmd = command("git");
    cmd.arg("-C").arg(folder).args(args);
    if let Some(index) = index {
        cmd.env("GIT_INDEX_FILE", index);
    }
    let out = cmd.output().ok()?;
    out.status.success().then_some(out.stdout)
}

fn line(out: Vec<u8>) -> Option<String> {
    Some(String::from_utf8(out).ok()?.trim_end_matches(['\r', '\n']).to_string())
}

/// None outside a git repo. Files that git ignores are left out.
pub fn snapshot(folder: &Path) -> Option<Snapshot> {
    let root = root_of(folder)?;
    let temp = tempfile::tempdir().ok()?;
    let index = temp.path().join("index");
    // A copy knows the files that didn't change, so git needn't read them again.
    if let Some(own) = git(&root, None, &["rev-parse", "--git-path", "index"]).and_then(line) {
        let _ = std::fs::copy(root.join(own), &index);
    }
    git(&root, Some(&index), &["add", "--all", "--ignore-errors", "."])?;
    let tree = line(git(&root, Some(&index), &["write-tree"])?)?;
    Some(Snapshot { root, tree })
}

/// Adds what changed between two snapshots to what changed before.
pub fn add(all: &mut Changed, before: &Snapshot, after: &Snapshot) {
    if all.root != before.root {
        *all = Changed { root: before.root.clone(), others: std::mem::take(&mut all.others), ..Default::default() };
    }
    let args = ["diff-tree", "-r", "-z", "--raw", "--no-abbrev", "--no-renames", &before.tree, &after.tree];
    let out = git(&before.root, None, &args).unwrap_or_default();
    let out = String::from_utf8_lossy(&out);
    let mut parts = out.split('\0');
    // ":100644 100644 <before> <after> M", then the path.
    while let (Some(what), Some(path)) = (parts.next(), parts.next()) {
        let blob = what.split(' ').nth(2).filter(|b| b.contains(|c| c != '0'));
        all.files.entry(path.into()).or_insert(blob.map(String::from));
    }
}

/// The same for another repo of the project.
pub fn add_other(all: &mut Changed, before: &Snapshot, after: &Snapshot) {
    let mut one = match all.others.iter().position(|c| c.root == before.root) {
        Some(at) => all.others.remove(at),
        None => Changed { root: before.root.clone(), ..Default::default() },
    };
    add(&mut one, before, after);
    if !one.is_empty() {
        all.others.push(one);
    }
}

/// The top folder of the repo a folder is in.
pub fn root_of(folder: &Path) -> Option<PathBuf> {
    Some(PathBuf::from(line(git(folder, None, &["rev-parse", "--show-toplevel"])?)?))
}

/// Whether a branch is named after a task: `api#12`, or `api#12-add-login`.
fn is_of(branch: &str, task: &str) -> bool {
    branch.strip_prefix(task).is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
}

fn branches(folder: &Path) -> String {
    let all = git(folder, None, &["for-each-ref", "--format=%(refname:short)", "refs/heads/"]).unwrap_or_default();
    String::from_utf8_lossy(&all).into_owned()
}

pub fn has_branch_of(folder: &Path, task: &str) -> bool {
    branches(folder).lines().any(|b| is_of(b, task))
}

/// What is left to do in a repo before the work on a task is really done.
#[derive(Debug, Default, PartialEq, Serialize)]
pub struct Left {
    /// The name of its folder, if it isn't the project's own repo.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// The task's own branch if it has one, named like `api#12-add-login`, or the one checked out.
    pub branch: Option<String>,
    /// How many files on that branch have changes that no commit has.
    pub uncommitted: usize,
    /// Whether the branch has work that none of `bases` has.
    pub unmerged: bool,
    /// The branches work is merged into, as far as this repo has them.
    pub bases: Vec<String>,
    /// Whether `bases` are as the remote has them now.
    pub fresh: bool,
}

/// The branches work is usually merged into: the remote's default one and the common names.
/// On the remote if there is one, as a merged pull request shows only there until a pull.
pub fn bases(folder: &Path) -> Vec<String> {
    let default = git(folder, None, &["symbolic-ref", "--quiet", "--short", "refs/remotes/origin/HEAD"]).and_then(line);
    let default = default.and_then(|d| d.strip_prefix("origin/").map(String::from));
    let mut names: Vec<String> = default.into_iter().collect();
    for name in ["main", "master", "dev", "develop"] {
        if !names.iter().any(|n| n == name) {
            names.push(name.into());
        }
    }
    let there = |prefix: &str| {
        let has = |name: &&String| {
            git(folder, None, &["rev-parse", "--verify", "--quiet", &format!("{prefix}{name}^{{commit}}")]).is_some()
        };
        names.iter().filter(has).map(|n| format!("{prefix}{n}")).collect::<Vec<_>>()
    };
    let remote = there("refs/remotes/origin/");
    if remote.is_empty() { there("refs/heads/") } else { remote }
}

/// None outside a git repo. `task` is a key like `api#12`.
pub fn left(folder: &Path, task: &str, bases: &[String]) -> Option<Left> {
    root_of(folder)?;
    let current = git(folder, None, &["symbolic-ref", "--quiet", "--short", "HEAD"]).and_then(line);
    let all = branches(folder);
    let is_own = |b: &str| is_of(b, task);
    // The one checked out first, if a task has several.
    let own = current.as_deref().filter(|b| is_own(b)).or_else(|| all.lines().find(|b| is_own(b)));
    let branch = own.map(String::from).or_else(|| current.clone());
    // What is uncommitted belongs to the branch that is checked out, maybe another task's.
    let uncommitted = if branch == current {
        let status = git(folder, None, &["status", "--porcelain"]).unwrap_or_default();
        String::from_utf8_lossy(&status).lines().count()
    } else {
        0
    };
    let tip = branch.as_ref().map_or("HEAD".into(), |b| format!("refs/heads/{b}"));
    let has_commit = git(folder, None, &["rev-parse", "--verify", "--quiet", &tip]).is_some();
    // Merging it again would change nothing: true after a merge, a squash and a rebase alike.
    let merged = |base: &String| {
        let tree = git(folder, None, &["rev-parse", &format!("{base}^{{tree}}")]).and_then(line);
        git(folder, None, &["merge-base", "--is-ancestor", &tip, base]).is_some()
            || tree.is_some() && git(folder, None, &["merge-tree", "--write-tree", base, &tip]).and_then(line) == tree
    };
    let unmerged = has_commit && !bases.is_empty() && !bases.iter().any(merged);
    let short = |b: &String| b.trim_start_matches("refs/heads/").trim_start_matches("refs/remotes/").to_string();
    Some(Left { repo: None, branch, uncommitted, unmerged, bases: bases.iter().map(short).collect(), fresh: true })
}

/// VS Code's command, which isn't on the PATH of every Mac that has it.
fn vs_code(path: &OsStr) -> Result<PathBuf, String> {
    let known = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(|d| Path::new(&d).join("Programs/Microsoft VS Code/bin/code.cmd"))
    } else {
        Some("/Applications/Visual Studio Code.app/Contents/Resources/app/bin/code".into())
    };
    crate::connect::find("code", path)
        .or(known.filter(|c| c.is_file()))
        .ok_or_else(|| "cannot find VS Code on this computer: its `code` command must be on the PATH".into())
}

fn start(path: &OsStr, args: &[&OsStr]) -> Result<(), String> {
    let mut cmd = command(vs_code(path)?);
    let mut child = cmd.args(args).stdout(Stdio::null()).spawn().map_err(|e| format!("cannot start VS Code: {e}"))?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

pub fn open_folder(path: &OsStr, folder: &Path) -> Result<(), String> {
    start(path, &[folder.as_os_str()])
}

/// Opens a file next to how it was before the agent's first change.
pub fn open_file(path: &OsStr, all: &Changed, file: &str) -> Result<(), String> {
    let blob = all.files.get(file).ok_or_else(|| format!("no agent changed {file} here"))?;
    let now = all.root.join(file);
    let Some(blob) = blob else {
        if !now.is_file() {
            return Err(format!("{file} is no longer there"));
        }
        return start(path, &["--goto".as_ref(), now.as_os_str()]);
    };
    // As git would write it to the folder, with its line endings.
    let filtered = git(&all.root, None, &["cat-file", "--filters", &format!("--path={file}"), blob]);
    let was = filtered.ok_or_else(|| format!("git no longer has {file} as it was: look at the repo in VS Code"))?;
    let name = Path::new(file).file_name().unwrap_or_default();
    let save = |kind: &str, content: &[u8]| {
        let dir = std::env::temp_dir().join("kanzo-changes").join(blob).join(kind);
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let copy = dir.join(name);
        std::fs::write(&copy, content).map_err(|e| e.to_string())?;
        Ok::<_, String>(copy)
    };
    let before = save("before", &was)?;
    let after = if now.is_file() { now } else { save("deleted", b"")? };
    start(path, &["--diff".as_ref(), before.as_os_str(), after.as_os_str()])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_only_what_changed_between_two_moments() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path();
        assert!(snapshot(&repo.join("missing")).is_none());
        git(repo, None, &["init", "-q"]).unwrap();
        let write = |file: &str, text: &str| std::fs::write(repo.join(file), text).unwrap();
        write(".gitignore", "secret\n");
        write("theirs.txt", "the user's own work\n");
        write("edited.txt", "one\n");
        write("deleted.txt", "one\n");
        let before = snapshot(repo).unwrap();
        write("edited.txt", "two\n");
        write("new.txt", "new\n");
        write("secret", "ignored\n");
        std::fs::remove_file(repo.join("deleted.txt")).unwrap();
        let after = snapshot(repo).unwrap();
        let mut all = Changed::default();
        add(&mut all, &before, &after);
        assert_eq!(all.files.keys().collect::<Vec<_>>(), ["deleted.txt", "edited.txt", "new.txt"]);
        assert!(all.files["new.txt"].is_none());
        let first = all.files["edited.txt"].clone().unwrap();
        assert_eq!(git(repo, None, &["cat-file", "blob", &first]).unwrap(), b"one\n");
        write("edited.txt", "three\n");
        add(&mut all, &after, &snapshot(repo).unwrap());
        assert_eq!(all.files["edited.txt"], Some(first), "the first version stays the one to compare with");
        let staged = git(repo, None, &["diff", "--cached", "--name-only"]).unwrap();
        assert!(staged.is_empty(), "the user's index is untouched");
        assert!(open_file(OsStr::new(""), &all, "theirs.txt").unwrap_err().contains("no agent changed"));
    }

    #[test]
    fn changes_in_other_repos_are_kept_apart() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = |name: &str| {
            let folder = tmp.path().join(name);
            std::fs::create_dir(&folder).unwrap();
            git(&folder, None, &["init", "-q"]).unwrap();
            folder
        };
        let (own, public) = (repo("own"), repo("public"));
        let change = |folder: &Path, file: &str| {
            let before = snapshot(folder).unwrap();
            std::fs::write(folder.join(file), file).unwrap();
            (before, snapshot(folder).unwrap())
        };
        let mut all = Changed::default();
        let same = snapshot(&public).unwrap();
        add_other(&mut all, &same, &same);
        assert!(all.is_empty() && all.others.is_empty());
        for file in ["README.md", "LICENSE"] {
            let (before, after) = change(&public, file);
            add_other(&mut all, &before, &after);
        }
        let (before, after) = change(&own, "README.md");
        add(&mut all, &before, &after);
        assert_eq!(all.files.keys().collect::<Vec<_>>(), ["README.md"]);
        let there = all.of(Some(&before.root)).is_none().then(|| all.of(Some(&same.root)).unwrap()).unwrap();
        assert_eq!(there.files.keys().collect::<Vec<_>>(), ["LICENSE", "README.md"]);

        // As older versions saved it.
        let old: Changed = serde_json::from_str(r#"{ "root": "/api", "files": { "a": null } }"#).unwrap();
        assert!(old.others.is_empty() && !old.is_empty());
    }

    #[test]
    fn knows_what_is_left_before_a_task_is_done() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path();
        assert!(left(&repo.join("missing"), "api#1", &[]).is_none());
        let run = |args: &[&str]| {
            let own = ["-c", "user.name=t", "-c", "user.email=t@localhost", "-c", "commit.gpgsign=false"];
            git(repo, None, &[&own[..], args].concat()).unwrap_or_else(|| panic!("git {args:?}"))
        };
        let commit = |file: &str| {
            std::fs::write(repo.join(file), file).unwrap();
            run(&["add", "."]);
            run(&["commit", "-qm", file]);
        };
        let now = |task: &str| {
            let l = left(repo, task, &bases(repo)).unwrap();
            (l.branch.unwrap(), l.uncommitted, l.unmerged)
        };
        run(&["init", "-q", "-b", "main"]);
        commit("first");
        run(&["switch", "-qc", "api#1-login"]);
        std::fs::write(repo.join("a"), "a").unwrap();
        assert_eq!(now("api#1"), ("api#1-login".into(), 1, false));
        commit("a");
        commit("b");
        assert_eq!(now("api#1"), ("api#1-login".into(), 0, true));

        // Another task's branch, checked out with its own changes, says nothing about this one.
        run(&["switch", "-qc", "api#12-other", "main"]);
        std::fs::write(repo.join("c"), "c").unwrap();
        assert_eq!(now("api#1"), ("api#1-login".into(), 0, true));
        assert_eq!(now("api#12"), ("api#12-other".into(), 1, false));
        assert_eq!(now("api#7"), ("api#12-other".into(), 1, false), "no branch of its own");
        commit("c");

        // A squash leaves the branch's own commits out of main, and main may go on.
        run(&["switch", "-q", "main"]);
        run(&["merge", "-q", "--squash", "api#1-login"]);
        run(&["commit", "-qm", "squashed"]);
        commit("later");
        assert_eq!(now("api#1"), ("api#1-login".into(), 0, false));
        assert_eq!(now("api#12"), ("api#12-other".into(), 0, true));
        run(&["merge", "-q", "--no-edit", "api#12-other"]);
        assert_eq!(now("api#12"), ("api#12-other".into(), 0, false));
    }
}
