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
}

/// A repo at one moment.
pub struct Snapshot {
    root: PathBuf,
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
    let root = PathBuf::from(line(git(folder, None, &["rev-parse", "--show-toplevel"])?)?);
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
        *all = Changed { root: before.root.clone(), ..Default::default() };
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
}
