//! Talks to the `git` program. Content is read from Git's object store, never from the working folder.

use anyhow::{Context, Result, bail};
use std::io::{BufRead, BufReader, Read, Write};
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

pub fn ok(args: &[&str]) -> bool {
    command().args(args).output().is_ok_and(|o| o.status.success())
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
