//! Drives the real binary against real repositories in temporary folders.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

struct Repo {
    home: TempDir,
}

impl Repo {
    fn new() -> Self {
        let repo = Self { home: TempDir::new().unwrap() };
        fs::create_dir(repo.path()).unwrap();
        fs::write(repo.home.path().join("private.txt"), "zorkmid\n").unwrap();
        repo.git(&["init", "-q", "-b", "main"]);
        repo
    }

    fn path(&self) -> std::path::PathBuf {
        self.home.path().join("repo")
    }

    /// Nothing from the real machine leaks into a test: own HOME, own config, own private list.
    fn command(&self, program: &str) -> Command {
        let mut c = Command::new(program);
        c.current_dir(self.path())
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", self.home.path())
            .env("DOXSTOP_LIST", self.home.path().join("private.txt"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "dev")
            .env("GIT_AUTHOR_EMAIL", "1+dev@users.noreply.github.com")
            .env("GIT_COMMITTER_NAME", "dev")
            .env("GIT_COMMITTER_EMAIL", "1+dev@users.noreply.github.com");
        c
    }

    fn git(&self, args: &[&str]) -> Output {
        self.command("git").args(args).output().unwrap()
    }

    fn doxstop(&self, args: &[&str]) -> Output {
        self.command(env!("CARGO_BIN_EXE_doxstop")).args(args).output().unwrap()
    }

    fn write(&self, name: &str, data: impl AsRef<[u8]>) {
        let path = self.path().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }

    fn stage(&self, name: &str, data: impl AsRef<[u8]>) {
        self.write(name, data);
        self.git(&["add", name]);
    }
}

fn says(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Assembled at run time so this file contains no home path of its own.
fn home_path() -> String {
    format!("/{}/quux/notes\n", "home")
}

fn assert_blocked(output: &Output, rule: &str) {
    assert_eq!(output.status.code(), Some(1), "{}", says(output));
    assert!(says(output).contains(rule), "{}", says(output));
}

#[test]
fn clean_files_pass() {
    let repo = Repo::new();
    repo.stage("a.txt", "hello\n");
    assert!(repo.doxstop(&["scan"]).status.success());
}

#[test]
fn reads_what_is_staged_not_what_is_on_disk() {
    let repo = Repo::new();
    repo.stage("a.txt", home_path());
    repo.write("a.txt", "cleaned up, but never staged\n");
    assert_blocked(&repo.doxstop(&["scan"]), "home-path");
}

#[test]
fn private_words_are_blocked_and_never_printed() {
    let repo = Repo::new();
    repo.stage("notes/zorkmid.txt", "call zorkmid\n");
    let out = repo.doxstop(&["scan"]);
    assert_blocked(&out, "private-word");
    assert!(!says(&out).to_lowercase().contains("zorkmid"), "{}", says(&out));
}

#[test]
fn hooks_stop_a_commit_and_a_bad_message() {
    let repo = Repo::new();
    assert!(repo.doxstop(&["install"]).status.success());
    repo.stage("a.txt", home_path());
    assert!(!repo.git(&["commit", "-qm", "add"]).status.success());
    repo.stage("a.txt", "hello\n");
    assert!(!repo.git(&["commit", "-qm", "thanks zorkmid"]).status.success());
    assert!(repo.git(&["commit", "-qm", "add"]).status.success());
}

#[test]
fn commit_dash_a_is_checked() {
    let repo = Repo::new();
    repo.stage("a.txt", "hello\n");
    repo.git(&["commit", "-qm", "add"]);
    repo.doxstop(&["install"]);
    repo.write("a.txt", home_path());
    assert!(!repo.git(&["commit", "-qam", "change"]).status.success());
}

#[test]
fn an_existing_hook_still_runs_and_comes_back() {
    let repo = Repo::new();
    let hook = repo.path().join(".git/hooks/pre-commit");
    fs::write(&hook, "#!/bin/sh\ntouch ran-the-old-hook\n").unwrap();
    fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    repo.doxstop(&["install"]);
    repo.doxstop(&["install"]); // twice must be harmless
    repo.stage("a.txt", "hello\n");
    assert!(repo.git(&["commit", "-qm", "add"]).status.success());
    assert!(Path::new(&repo.path()).join("ran-the-old-hook").exists());
    repo.doxstop(&["uninstall"]);
    assert!(fs::read_to_string(&hook).unwrap().contains("ran-the-old-hook"));
}

#[test]
fn push_catches_what_was_added_then_deleted() {
    let repo = Repo::new();
    let remote = repo.home.path().join("remote.git");
    repo.git(&["init", "-q", "--bare", remote.to_str().unwrap()]);
    repo.git(&["remote", "add", "origin", remote.to_str().unwrap()]);
    repo.stage("a.txt", home_path());
    repo.git(&["commit", "-qm", "add"]);
    repo.git(&["rm", "-q", "a.txt"]);
    repo.git(&["commit", "-qm", "remove"]);
    repo.doxstop(&["install"]);
    let out = repo.git(&["push", "origin", "main"]);
    assert!(!out.status.success(), "{}", says(&out));
    assert!(says(&out).contains("home-path"), "{}", says(&out));
}

#[test]
fn push_of_clean_history_and_a_tag_passes_then_a_bad_tag_is_stopped() {
    let repo = Repo::new();
    let remote = repo.home.path().join("remote.git");
    repo.git(&["init", "-q", "--bare", remote.to_str().unwrap()]);
    repo.git(&["remote", "add", "origin", remote.to_str().unwrap()]);
    repo.doxstop(&["install"]);
    repo.stage("a.txt", "hello\n");
    repo.git(&["commit", "-qm", "add"]);
    let out = repo.git(&["push", "origin", "main"]);
    assert!(out.status.success(), "{}", says(&out));
    repo.git(&["tag", "-a", "v1", "-m", "for zorkmid"]);
    assert!(!repo.git(&["push", "origin", "v1"]).status.success());
}

#[test]
fn an_allow_line_silences_generic_rules_but_not_the_private_list() {
    let repo = Repo::new();
    repo.write(".doxstopallow", "home-path docs/*\nprivate-word docs/*\n");
    repo.stage("docs/a.txt", home_path());
    assert!(repo.doxstop(&["scan"]).status.success());
    repo.stage("docs/b.txt", "zorkmid\n");
    assert_blocked(&repo.doxstop(&["scan"]), "private-word");
}

/// A minimal EXIF block holding one GPS latitude tag.
fn gps_exif() -> Vec<u8> {
    [
        &b"II*\0"[..],
        &8u32.to_le_bytes(),
        // first directory: one pointer to the GPS directory at byte 26
        &1u16.to_le_bytes(),
        &0x8825u16.to_le_bytes(),
        &4u16.to_le_bytes(),
        &1u32.to_le_bytes(),
        &26u32.to_le_bytes(),
        &0u32.to_le_bytes(),
        // GPS directory: latitude, three rationals stored at byte 44
        &1u16.to_le_bytes(),
        &2u16.to_le_bytes(),
        &5u16.to_le_bytes(),
        &3u32.to_le_bytes(),
        &44u32.to_le_bytes(),
        &0u32.to_le_bytes(),
        &[1u8, 0, 0, 0].repeat(6),
    ]
    .concat()
}

#[test]
fn location_in_jpeg_png_and_webp_is_blocked() {
    let exif = gps_exif();
    let jpeg =
        [&[0xff, 0xd8, 0xff, 0xe1][..], &(exif.len() as u16 + 8).to_be_bytes(), b"Exif\0\0", &exif, &[0xff, 0xd9]]
            .concat();
    // a PNG chunk is length, type, body, checksum; the reader does not verify the checksum
    let chunk = |kind: &[u8], body: &[u8]| [&(body.len() as u32).to_be_bytes()[..], kind, body, &[0; 4]].concat();
    let png = [b"\x89PNG\r\n\x1a\n".to_vec(), chunk(b"eXIf", &exif), chunk(b"IEND", b"")].concat();
    let riff = [&b"WEBPEXIF"[..], &(exif.len() as u32).to_le_bytes(), &exif].concat();
    let webp = [&b"RIFF"[..], &(riff.len() as u32).to_le_bytes(), &riff].concat();

    for (name, data) in [("a.jpg", jpeg), ("a.png", png), ("a.webp", webp)] {
        let repo = Repo::new();
        repo.stage(name, data);
        assert_blocked(&repo.doxstop(&["scan"]), "photo-location");
    }
}

#[test]
fn outside_a_repository_is_an_error_not_a_pass() {
    let repo = Repo::new();
    fs::remove_dir_all(repo.path().join(".git")).unwrap();
    assert_eq!(repo.doxstop(&["scan"]).status.code(), Some(2));
}

fn with_remote(repo: &Repo) {
    let remote = repo.home.path().join("remote.git");
    repo.git(&["init", "-q", "--bare", remote.to_str().unwrap()]);
    repo.git(&["remote", "add", "origin", remote.to_str().unwrap()]);
}

#[test]
fn a_hash_line_from_dash_m_is_checked_but_editor_comments_are_not() {
    let repo = Repo::new();
    repo.doxstop(&["install"]);
    repo.stage("a.txt", "hello\n");
    assert!(!repo.git(&["commit", "-qm", "fix", "-m", "#12 for zorkmid"]).status.success());
    // in an editor, git throws comment lines away, so they are not worth blocking
    let editor = repo.home.path().join("editor.sh");
    fs::write(&editor, "#!/bin/sh\nprintf 'add\\n# zorkmid\\n' > \"$1\"\n").unwrap();
    fs::set_permissions(&editor, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let out = repo.git(&["-c", &format!("core.editor={}", editor.display()), "commit", "-q"]);
    assert!(out.status.success(), "{}", says(&out));
}

#[test]
fn a_commit_that_is_not_utf8_is_still_read_and_named() {
    let repo = Repo::new();
    with_remote(&repo);
    repo.stage("a.txt", "hello\n");
    repo.write(".git/message", b"caf\xe9 for zorkmid\n");
    repo.git(&["-c", "i18n.commitencoding=latin1", "commit", "-q", "-F", ".git/message"]);
    repo.doxstop(&["install"]);
    let out = repo.git(&["push", "origin", "main"]);
    assert!(!out.status.success(), "{}", says(&out));
    assert!(says(&out).contains("(commit "), "{}", says(&out));
    assert!(says(&out).contains("rewrite the commit"), "{}", says(&out));
}

#[test]
fn a_file_name_that_is_not_utf8_is_still_scanned() {
    use std::os::unix::ffi::OsStrExt;
    let repo = Repo::new();
    fs::write(repo.path().join(std::ffi::OsStr::from_bytes(b"caf\xe9.txt")), home_path()).unwrap();
    assert_blocked(&repo.doxstop(&["scan", "--all"]), "home-path");
}

#[test]
fn install_never_overwrites_a_saved_hook() {
    let repo = Repo::new();
    let hooks = repo.path().join(".git/hooks");
    fs::write(hooks.join("pre-commit"), "#!/bin/sh\n# first\n").unwrap();
    repo.doxstop(&["install"]);
    fs::write(hooks.join("pre-commit"), "#!/bin/sh\n# second\n").unwrap();
    assert_eq!(repo.doxstop(&["install"]).status.code(), Some(2));
    assert!(fs::read_to_string(hooks.join("pre-commit.before-doxstop")).unwrap().contains("first"));
    assert!(fs::read_to_string(hooks.join("pre-commit")).unwrap().contains("second"));
}
