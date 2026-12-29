//! Runs every check over files, commit messages and commits.

use crate::git::{self, Change, Objects};
use crate::location::{has_location, has_unread_exif};
use crate::personal::{self, Private};
use crate::report::{Level, Report};
use crate::secrets::Secrets;
use crate::unpack::{Limits, Unpacker};
use anyhow::{Context, Result};
use regex::Regex;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

/// A repository can silence generic rules in `.doxstopallow`, never your private list.
const PRIVATE: &str = "private-word";
const INLINE_ALLOW: &str = "doxstop:allow";

pub struct Scanner {
    secrets: Secrets,
    pub private: Private,
    allow: Vec<(String, Regex)>,
    limits: Limits,
    pub report: Report,
    seen: HashSet<(String, String)>,
}

/// Lines of `rule-id path-pattern`, where `*` matches anything.
fn parse_allow(text: &str) -> Vec<(String, Regex)> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.split_once(char::is_whitespace))
        .filter_map(|(rule, glob)| {
            let pattern = format!("^{}$", regex::escape(glob.trim()).replace(r"\*", ".*"));
            Some((rule.to_string(), Regex::new(&pattern).ok()?))
        })
        .collect()
}

fn load_private() -> Result<Private> {
    let list = match personal::list_path() {
        Some(p) => match std::fs::read_to_string(&p) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            // a list that exists but cannot be read must not be silently skipped
            Err(e) => return Err(e).context("could not read your private list"),
        },
        None => String::new(),
    };
    let mut derived = Vec::new();
    if let Ok(home) = std::env::var("HOME")
        && home.matches('/').count() >= 2
    {
        derived.push(home);
    }
    // a personal address set globally is one you do not want published
    if let Ok(email) = git::run(&["config", "--global", "--get", "user.email"])
        && !personal::emails(&email).is_empty()
    {
        derived.push(email.trim().to_string());
    }
    Private::new(&list, &derived)
}

impl Scanner {
    pub fn new() -> Result<Self> {
        let allow = std::fs::read_to_string(".doxstopallow").map(|t| parse_allow(&t)).unwrap_or_default();
        Ok(Self {
            secrets: Secrets::load()?,
            private: load_private()?,
            allow,
            limits: Limits::default(),
            report: Report::default(),
            seen: HashSet::new(),
        })
    }

    fn flag(&mut self, level: Level, rule: &str, place: &str, line: Option<usize>) {
        let file = place.split('!').next().unwrap_or(place);
        let allowed =
            rule != PRIVATE && self.allow.iter().any(|(r, p)| r == rule && (p.is_match(place) || p.is_match(file)));
        if !allowed {
            self.report.add(level, rule, place, line);
        }
    }

    /// Text checks over one view of a file.
    fn text(&mut self, place: &str, data: &[u8]) {
        let readable = std::str::from_utf8(data).is_ok() && !data.contains(&0);
        let text = String::from_utf8_lossy(data);
        let line_of =
            |bytes: &[u8], at: usize| readable.then(|| bytes[..at].iter().filter(|&&b| b == b'\n').count() + 1);
        let allowed_inline = |at: usize| {
            let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
            text[start..].lines().next().is_some_and(|l| l.contains(INLINE_ALLOW))
        };

        for (at, _) in self.private.find(&text) {
            self.flag(Level::Block, PRIVATE, place, line_of(text.as_bytes(), at));
        }
        for at in personal::home_paths(&text) {
            if !allowed_inline(at) {
                self.flag(Level::Block, "home-path", place, line_of(text.as_bytes(), at));
            }
        }
        if readable {
            for at in personal::emails(&text) {
                if !allowed_inline(at) {
                    self.flag(Level::Warn, "email", place, line_of(text.as_bytes(), at));
                }
            }
        }
        let hits: Vec<(String, usize)> =
            self.secrets.find(data, place).into_iter().map(|(id, at)| (id.to_string(), at)).collect();
        for (id, at) in hits {
            let start = data[..at].iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
            let end = data[at..].iter().position(|&b| b == b'\n').map_or(data.len(), |i| at + i);
            if !String::from_utf8_lossy(&data[start..end]).contains(INLINE_ALLOW) {
                self.flag(Level::Block, &id, place, line_of(data, at));
            }
        }
    }

    /// A file as it would be committed: its name, its bytes and everything packed inside it.
    pub fn file(&mut self, path: &str, data: Vec<u8>) {
        if !self.private.find(path).is_empty() {
            self.flag(Level::Block, PRIVATE, path, None);
        }
        let mut unpacker = Unpacker::new(&self.limits);
        unpacker.add(path.to_string(), data, 0);
        let (views, skipped) = (unpacker.views, unpacker.skipped);
        self.report.skipped.extend(skipped);
        for view in views {
            if view.place != path && !self.private.find(&view.place).is_empty() {
                self.flag(Level::Block, PRIVATE, &view.place, None);
            }
            if has_location(&view.data) {
                self.flag(Level::Block, "photo-location", &view.place, None);
            } else if has_unread_exif(&view.data) {
                self.report.skipped.push((view.place.clone(), "photo metadata not read"));
            }
            let by_path: Vec<String> = self.secrets.find_by_path(&view.place).into_iter().map(String::from).collect();
            for rule in by_path {
                self.flag(Level::Block, &rule, &view.place, None);
            }
            self.text(&view.place, &view.data);
        }
    }

    fn changes(&mut self, objects: &mut Objects, changes: Vec<Change>) -> Result<()> {
        for change in changes {
            if change.submodule {
                self.report.skipped.push((change.path, "submodule"));
                continue;
            }
            if !self.seen.insert((change.path.clone(), change.oid.clone())) {
                continue;
            }
            match objects.read(&change.oid)?.1 {
                Some(data) => self.file(&change.path, data),
                None => self.report.skipped.push((change.path, "file too large")),
            }
        }
        Ok(())
    }

    pub fn staged(&mut self) -> Result<()> {
        let mut objects = Objects::open()?;
        self.changes(&mut objects, git::staged()?)?;
        // the author and committer are published with every commit
        for who in ["GIT_AUTHOR_IDENT", "GIT_COMMITTER_IDENT"] {
            if let Ok(ident) = git::run(&["var", who]) {
                self.text("commit identity", ident.as_bytes());
            }
        }
        Ok(())
    }

    /// Every file Git tracks or would track, as it is on disk now.
    pub fn all(&mut self) -> Result<()> {
        let list = git::run_bytes(&["ls-files", "-z", "--cached", "--others", "--exclude-standard"])?;
        for name in list.split(|&b| b == 0).filter(|p| !p.is_empty()) {
            // the exact bytes open the file; the readable form is only a label
            let file = Path::new(OsStr::from_bytes(name));
            let label = String::from_utf8_lossy(name);
            let path = label.as_ref();
            let meta = match std::fs::symlink_metadata(file) {
                Ok(meta) => meta,
                // tracked, but deleted from the folder
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => {
                    self.report.skipped.push((path.into(), "could not be read"));
                    continue;
                }
            };
            if meta.is_symlink() {
                let target = std::fs::read_link(file)?;
                self.file(path, target.to_string_lossy().into_owned().into_bytes());
            } else if meta.len() > git::MAX_BLOB {
                self.report.skipped.push((path.into(), "file too large"));
            } else if meta.is_file() {
                self.file(path, std::fs::read(file)?);
            } else {
                let why = if meta.is_dir() { "submodule" } else { "not a regular file" };
                self.report.skipped.push((path.into(), why));
            }
        }
        Ok(())
    }

    pub fn message(&mut self, file: &Path) -> Result<()> {
        // not always UTF-8: i18n.commitEncoding lets people write messages in another encoding
        let bytes = std::fs::read(file).context("could not read the commit message")?;
        let text = String::from_utf8_lossy(&bytes);
        // Git strips comment lines, and `commit -v`'s diff below the scissors line, only from a message written
        // in an editor. It sets GIT_EDITOR=: for hooks when no editor was opened, as with `commit -m`.
        let edited = std::env::var_os("GIT_EDITOR").is_none_or(|e| e != ":");
        if !edited {
            self.text("commit message", text.as_bytes());
            return Ok(());
        }
        let comment = git::comment_prefix(&text);
        let scissors = format!("{comment}{}", git::SCISSORS);
        let keeps_comments = matches!(git::cleanup_mode().as_str(), "verbatim" | "whitespace" | "scissors");
        let kept: Vec<&str> = text
            .lines()
            .take_while(|l| *l != scissors)
            .filter(|l| keeps_comments || !l.starts_with(&comment))
            .collect();
        self.text("commit message", kept.join("\n").as_bytes());
        Ok(())
    }

    /// `updates` is what git feeds a pre-push hook: `local_ref local_id remote_ref remote_id` per line.
    pub fn push(&mut self, remote: &str, updates: &str) -> Result<()> {
        self.report.push = true;
        let mut objects = Objects::open()?;
        for update in updates.lines() {
            let [_, local, remote_ref, remote_id] = update.split_whitespace().collect::<Vec<_>>()[..] else { continue };
            if local.bytes().all(|b| b == b'0') {
                continue; // deleting a branch publishes nothing
            }
            self.text("branch or tag name", remote_ref.as_bytes());

            // annotated tags carry their own message and tagger
            let mut tip = local.to_string();
            while let (kind, Some(body)) = objects.read(&tip)?
                && kind == "tag"
            {
                self.text(&format!("tag {remote_ref}"), &body);
                tip = String::from_utf8_lossy(&body)
                    .lines()
                    .next()
                    .and_then(|l| l.strip_prefix("object "))
                    .context("bad tag")?
                    .into();
            }
            match objects.read(&tip)? {
                (kind, Some(body)) if kind == "blob" => self.file(remote_ref, body),
                (kind, _) if kind == "commit" => {
                    let skip_remote = format!("--remotes={remote}");
                    // oldest first: `seen` skips repeats, so a file has to be met in the commit that added it
                    // before the merge that brought it in
                    let mut args = vec!["rev-list", "--topo-order", "--reverse"];
                    args.extend([tip.as_str(), "--not", skip_remote.as_str()]);
                    if git::ok(&["cat-file", "-e", &format!("{remote_id}^{{commit}}")]) {
                        args.push(remote_id);
                    }
                    for commit in git::run(&args)?.lines() {
                        self.commit(&mut objects, commit)?;
                    }
                }
                _ => self.report.skipped.push((remote_ref.into(), "not a commit")),
            }
        }
        Ok(())
    }

    fn commit(&mut self, objects: &mut Objects, id: &str) -> Result<()> {
        self.report.commit = Some(id[..id.len().min(8)].to_string());
        if let Some(body) = objects.read(id)?.1 {
            let body = String::from_utf8_lossy(&body);
            let mut in_headers = true;
            let mut signature = false;
            let kept: Vec<&str> = body
                .lines()
                .filter(|l| {
                    // the first empty line ends the headers, and a message line may look like one
                    in_headers &= !l.is_empty();
                    if !in_headers {
                        return true;
                    }
                    // signature blocks are long base64 and say nothing new
                    signature = l.starts_with("gpgsig") || (signature && l.starts_with(' '));
                    !signature && !l.starts_with("tree ") && !l.starts_with("parent ")
                })
                .collect();
            self.text("commit message", kept.join("\n").as_bytes());
        }
        self.changes(objects, git::in_commit(id)?)?;
        self.report.commit = None;
        Ok(())
    }
}
