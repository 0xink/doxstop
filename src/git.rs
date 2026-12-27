//! Talks to the `git` program. Content is read from Git's object store, never from the working folder.

use anyhow::{Context, Result, bail};
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

/// Bigger blobs are reported as not scanned.
pub const MAX_BLOB: u64 = 50 << 20;

fn command() -> Command {
    let mut c = Command::new("git");
    // "replace refs" can make git show different content from what a push actually sends
    c.env("GIT_NO_REPLACE_OBJECTS", "1");
    c
}

pub fn run(args: &[&str]) -> Result<String> {
    Ok(String::from_utf8_lossy(&run_bytes(args)?).into_owned())
}

pub fn run_bytes(args: &[&str]) -> Result<Vec<u8>> {
    let out = command().args(args).output().context("could not run git")?;
    if !out.status.success() {
        bail!("git {} failed: {}", args[0], String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(out.stdout)
}

/// For a command that prints one path, which need not be valid UTF-8.
pub fn path(args: &[&str]) -> Result<PathBuf> {
    let mut out = run_bytes(args)?;
    if out.last() == Some(&b'\n') {
        out.pop();
    }
    Ok(OsString::from_vec(out).into())
}

pub fn ok(args: &[&str]) -> bool {
    command().args(args).output().is_ok_and(|o| o.status.success())
}

/// Git writes its comment prefix, then this, above the diff that `commit -v` shows.
pub const SCISSORS: &str = " ------------------------ >8 ------------------------";

/// What starts a comment line in a commit message being edited.
pub fn comment_prefix(message: &str) -> String {
    // two names for one setting: the last one set wins
    let set = run(&["config", "--get-regexp", r"^core\.comment(char|string)$"]).unwrap_or_default();
    let prefix = set.lines().last().and_then(|l| l.split_once(' ')).map_or("#", |(_, value)| value);
    if prefix != "auto" {
        return prefix.to_string();
    }
    // Git picked a character without saying which, but its own notes come last and start with it
    let notes = message.lines().find(|l| l.ends_with(SCISSORS)).or(message.lines().rfind(|l| !l.is_empty()));
    let picked = notes.and_then(|l| l.chars().next()).filter(|&c| "#;@!$%^&|:".contains(c));
    picked.unwrap_or('#').to_string()
}

/// How the Git command that started this hook will tidy the message.
pub fn cleanup_mode() -> String {
    // `--cleanup` is not passed on to hooks, so read it from that command itself (Linux only)
    let command = format!("/proc/{}/cmdline", std::os::unix::process::parent_id());
    let command = std::fs::read(command).unwrap_or_default();
    let command = String::from_utf8_lossy(&command);
    cleanup_option(command.split('\0'))
        .unwrap_or_else(|| run(&["config", "--get", "commit.cleanup"]).unwrap_or_default().trim().to_string())
}

/// The last `--cleanup=mode` or `--cleanup mode`. Git also accepts the option cut short, down to `--cl`.
fn cleanup_option<'a>(args: impl Iterator<Item = &'a str>) -> Option<String> {
    let mut args = args.take_while(|&a| a != "--");
    let mut found = None;
    while let Some(arg) = args.next() {
        let (name, value) = arg.split_once('=').map_or((arg, None), |(name, value)| (name, Some(value)));
        if name.starts_with("--cl") && "--cleanup".starts_with(name) {
            found = value.or_else(|| args.next()).map(str::to_string);
        }
    }
    found
}

pub struct Change {
    pub path: String,
    pub oid: String,
    pub submodule: bool,
}

/// Parses the `-z` raw diff format: `:oldmode newmode oldid newid status NUL path NUL`.
fn changes(raw: &str) -> Vec<Change> {
    let mut parts = raw.split('\0');
    let mut found = Vec::new();
    while let Some(meta) = parts.next() {
        let Some(meta) = meta.strip_prefix(':') else { continue };
        let fields: Vec<&str> = meta.split(' ').collect();
        let (Some(path), Some(mode), Some(oid)) = (parts.next(), fields.get(1), fields.get(3)) else { break };
        found.push(Change { path: path.into(), oid: (*oid).into(), submodule: *mode == "160000" });
    }
    found
}

/// What the next commit will contain.
pub fn staged() -> Result<Vec<Change>> {
    let base = if ok(&["rev-parse", "-q", "--verify", "HEAD"]) {
        "HEAD".to_string()
    } else {
        // the first commit has no parent, so compare against the empty tree
        run(&["hash-object", "-t", "tree", "/dev/null"])?.trim().to_string()
    };
    Ok(changes(&run(&[
        "diff-index",
        "--cached",
        "--raw",
        "-z",
        "--no-abbrev",
        "--no-renames",
        "--diff-filter=d",
        &base,
    ])?))
}

/// What one commit added or changed. Merges are compared with their first parent.
pub fn in_commit(commit: &str) -> Result<Vec<Change>> {
    Ok(changes(&run(&[
        "diff-tree",
        "-r",
        "-z",
        "--root",
        "--no-commit-id",
        "--no-renames",
        "--diff-filter=d",
        "--diff-merges=first-parent",
        "--no-abbrev",
        commit,
    ])?))
}

/// One long-lived `git cat-file --batch`, far faster than a process per file.
pub struct Objects {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Objects {
    pub fn open() -> Result<Self> {
        let mut child = command().args(["cat-file", "--batch"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
        let input = child.stdin.take().context("no stdin")?;
        let output = BufReader::new(child.stdout.take().context("no stdout")?);
        Ok(Self { child, input, output })
    }

    /// Returns the object's type and content, or `None` for the content if it is over the size limit.
    pub fn read(&mut self, oid: &str) -> Result<(String, Option<Vec<u8>>)> {
        writeln!(self.input, "{oid}")?;
        self.input.flush()?;
        let mut header = String::new();
        self.output.read_line(&mut header)?;
        let mut fields = header.split_whitespace().skip(1);
        let (Some(kind), Some(size)) = (fields.next(), fields.next()) else { bail!("git has no object {oid}") };
        let size: u64 = size.parse()?;
        let mut body = (&mut self.output).take(size);
        let data = if size <= MAX_BLOB {
            let mut data = Vec::new();
            body.read_to_end(&mut data)?;
            Some(data)
        } else {
            std::io::copy(&mut body, &mut std::io::sink())?;
            None
        };
        self.output.read_exact(&mut [0])?;
        Ok((kind.to_string(), data))
    }
}

impl Drop for Objects {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
