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

    /// Commits what is staged, typing a subject and `line` above the notes Git puts in the editor.
    fn commit_in_editor(&self, line: &str, settings: &[&str], options: &[&str]) -> Output {
        let editor = self.home.path().join("editor.sh");
        let script =
            format!("#!/bin/sh\n{{ printf 'subject\\n{line}\\n'; cat \"$1\"; }} > \"$1.new\"\nmv \"$1.new\" \"$1\"\n");
        fs::write(&editor, script).unwrap();
        fs::set_permissions(&editor, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let editor = format!("core.editor={}", editor.display());
        let mut args = vec!["-c", &editor];
        for setting in settings {
            args.extend(["-c", setting]);
        }
        args.push("commit");
        args.extend(options);
        self.git(&args)
    }
}

fn says(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn printed(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).trim().to_string()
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
    assert_blocked(&repo.git(&["commit", "-qm", "add"]), "home-path");
    repo.stage("a.txt", "hello\n");
    assert_blocked(&repo.git(&["commit", "-qm", "thanks zorkmid"]), "private-word");
    assert!(repo.git(&["commit", "-qm", "add"]).status.success());
}

#[test]
fn commit_dash_a_is_checked() {
    let repo = Repo::new();
    repo.stage("a.txt", "hello\n");
    repo.git(&["commit", "-qm", "add"]);
    repo.doxstop(&["install"]);
    repo.write("a.txt", home_path());
    assert_blocked(&repo.git(&["commit", "-qam", "change"]), "home-path");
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
    let out = repo.git(&["push", "origin", "v1"]);
    assert_blocked(&out, "private-word");
    assert!(says(&out).contains("delete the tag"), "{}", says(&out));
    assert!(!says(&out).contains("stage again"), "{}", says(&out));
}

#[test]
fn push_advice_follows_what_blocked_it() {
    let repo = Repo::new();
    with_remote(&repo);
    // an address that only warns, in a commit whose branch name blocks
    repo.stage("a.txt", format!("someone.real{}mailhost.org\n", '@'));
    repo.git(&["commit", "-qm", "add"]);
    repo.doxstop(&["install"]);
    let out = repo.git(&["push", "origin", "main:for-zorkmid"]);
    assert_blocked(&out, "private-word");
    assert!(says(&out).contains("Rename the branch"), "{}", says(&out));
    assert!(!says(&out).contains("rewrite the commit"), "{}", says(&out));

    repo.stage("b.7z", b"7z\xbc\xaf\x27\x1cxxxx");
    repo.git(&["commit", "-qm", "pack"]);
    let out = repo.command("git").env("DOXSTOP_STRICT", "1").args(["push", "origin", "main"]).output().unwrap();
    assert_blocked(&out, "7z is not supported");
    assert!(says(&out).contains("Strict mode stopped this push"), "{}", says(&out));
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

#[test]
fn a_key_file_is_blocked_by_its_name_once_until_allowed() {
    let repo = Repo::new();
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    zip.start_file("inner/b.pfx", zip::write::SimpleFileOptions::default()).unwrap();
    let zip = zip.finish().unwrap().into_inner();
    // binary, with a zero byte and nothing any other rule would match
    repo.stage("certs/a.p12", b"\x30\x82\0\xff\n\x30\x82");
    repo.stage("backup.zip", zip);
    let output = repo.doxstop(&["scan"]);
    assert_blocked(&output, "pkcs12-file");
    assert_eq!(says(&output).matches("certs/a.p12").count(), 1, "{}", says(&output));
    assert_eq!(says(&output).matches("backup.zip!inner/b.pfx").count(), 1, "{}", says(&output));

    repo.write(".doxstopallow", "pkcs12-file certs/*\npkcs12-file backup.zip\n");
    let output = repo.doxstop(&["scan"]);
    assert!(output.status.success(), "{}", says(&output));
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
fn unreadable_photo_metadata_is_listed_and_fails_only_in_strict_mode() {
    let repo = Repo::new();
    repo.stage("plain.jpg", b"\xff\xd8\xff\xd9");
    let output = repo.doxstop(&["scan", "--strict"]);
    assert!(output.status.success(), "{}", says(&output));

    repo.stage("broken.jpg", b"\xff\xd8\xff\xe1\0\x10Exif\0\0not exif\xff\xd9");
    let output = repo.doxstop(&["scan"]);
    assert!(output.status.success(), "{}", says(&output));
    assert!(says(&output).contains("photo metadata not read"), "{}", says(&output));
    assert_eq!(repo.doxstop(&["scan", "--strict"]).status.code(), Some(1));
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
    let out = repo.git(&["commit", "-qm", "fix", "-m", "#12 for zorkmid"]);
    assert_blocked(&out, "private-word");
    // in an editor, git throws comment lines away, so they are not worth blocking
    let out = repo.commit_in_editor("# zorkmid", &[], &[]);
    assert!(out.status.success(), "{}", says(&out));
}

#[test]
fn comment_lines_git_keeps_from_an_editor_are_checked() {
    // (typed line, settings, commit options)
    let kept: [(&str, &[&str], &[&str]); 5] = [
        ("# zorkmid", &["core.commentChar=;"], &[]),
        // two names for one setting, and the last one wins
        ("// zorkmid", &["core.commentString=//", "core.commentChar=;"], &[]),
        ("# zorkmid", &["commit.cleanup=whitespace"], &[]),
        ("# zorkmid", &[], &["--cleanup=verbatim"]),
        ("# zorkmid", &["commit.cleanup=strip"], &["--clean", "whitespace"]),
    ];
    for (line, settings, options) in kept {
        let repo = Repo::new();
        repo.doxstop(&["install"]);
        repo.stage("a.txt", "hello\n");
        let out = repo.commit_in_editor(line, settings, options);
        assert_eq!(out.status.code(), Some(1), "{settings:?} {options:?}: {}", says(&out));
        assert!(says(&out).contains("private-word"), "{settings:?} {options:?}: {}", says(&out));
    }
}

#[test]
fn comment_lines_git_drops_are_ignored_whatever_starts_them() {
    let dropped: [(&str, &[&str], &[&str]); 4] = [
        ("; zorkmid", &["core.commentChar=;"], &[]),
        ("// zorkmid", &["core.commentChar=;", "core.commentString=//"], &[]),
        ("# zorkmid", &["commit.cleanup=verbatim"], &["--cleanup=strip"]),
        // the template's "#12" makes git start its notes, which name the untracked file, with something else
        ("add", &["core.commentChar=auto", "commit.template=.git/template"], &[]),
    ];
    for (line, settings, options) in dropped {
        let repo = Repo::new();
        repo.doxstop(&["install"]);
        repo.stage("a.txt", "hello\n");
        repo.write("zorkmid.txt", "not staged\n");
        repo.write(".git/template", "#12\n");
        let out = repo.commit_in_editor(line, settings, options);
        assert!(out.status.success(), "{settings:?} {options:?}: {}", says(&out));
        let stored = repo.git(&["log", "--format=%B"]).stdout;
        assert!(!String::from_utf8_lossy(&stored).contains("zorkmid"), "{settings:?} {options:?}");
    }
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

#[test]
fn the_diff_shown_by_commit_dash_v_is_not_part_of_the_message() {
    for setting in ["core.commentChar=#", "core.commentChar=;", "core.commentChar=auto"] {
        let repo = Repo::new();
        repo.stage("a.txt", "zorkmid\n");
        repo.git(&["commit", "-qm", "add"]);
        repo.doxstop(&["install"]);
        repo.stage("a.txt", "taken out\n");
        // with "#12" in the template, "auto" has to pick something other than #
        repo.write(".git/template", "#12\n");
        let out = repo.commit_in_editor("clean up", &[setting, "commit.template=.git/template"], &["-v"]);
        assert!(out.status.success(), "{setting}: {}", says(&out));
    }
}

#[test]
fn scan_all_reports_a_submodule_it_does_not_look_inside() {
    let repo = Repo::new();
    let inner = repo.path().join("lib");
    repo.git(&["init", "-q", inner.to_str().unwrap()]);
    repo.git(&["-C", "lib", "commit", "-q", "--allow-empty", "-m", "start"]);
    repo.git(&["add", "lib"]);
    let out = repo.doxstop(&["scan", "--all"]);
    assert!(out.status.success(), "{}", says(&out));
    assert!(says(&out).contains("submodule"), "{}", says(&out));
    assert_blocked(&repo.doxstop(&["scan", "--all", "--strict"]), "submodule");
}

#[test]
fn a_repository_whose_path_is_not_utf8_is_checked() {
    use std::os::unix::ffi::OsStrExt;
    let repo = Repo::new();
    let odd = repo.home.path().join(std::ffi::OsStr::from_bytes(b"caf\xe9"));
    fs::rename(repo.path(), &odd).unwrap();
    let git = |args: &[&str]| repo.command("git").current_dir(&odd).args(args).output().unwrap();
    git(&["commit", "-q", "--allow-empty", "-m", "start"]);
    git(&["worktree", "add", "-q", "linked"]);

    // from a linked worktree, git gives full paths for the hooks folder and the message
    let linked = odd.join("linked");
    let mut install = repo.command(env!("CARGO_BIN_EXE_doxstop"));
    assert!(install.current_dir(&linked).arg("install").status().unwrap().success());
    for folder in [".", "linked"] {
        let commit = |message| git(&["-C", folder, "commit", "-q", "--allow-empty", "-m", message]);
        assert_blocked(&commit("for zorkmid"), "private-word");
        let out = commit("add");
        assert!(out.status.success(), "{folder}: {}", says(&out));
    }
}

#[test]
fn only_header_lines_of_a_commit_can_escape_the_check() {
    let person = "dev <1+dev@users.noreply.github.com> 1700000000 +0000";
    let named = "zorkmid <1+dev@users.noreply.github.com> 1700000000 +0000";
    let author = format!("author {person}\ncommitter {person}\n");
    // Git starts each further line of a header with a space, so a blank one is not the end of the headers
    let signature = "gpgsig -----BEGIN PGP SIGNATURE-----\n \n zorkmid\n -----END PGP SIGNATURE-----\n";
    let merged_tag = "mergetag object 0\n type commit\n tag v1\n \n for zorkmid\n";
    // (headers after the tree, message, whether the push is stopped)
    let commits = [
        (format!("{author}{signature}"), "add", false),
        (format!("{author}{signature}"), "add\n\nfor zorkmid", true),
        (author.clone(), "add\n\nparent company is zorkmid", true),
        (author.clone(), "add\n\ntree planted by zorkmid", true),
        (author.clone(), "add\n\ngpgsig broke for\n zorkmid", true),
        (format!("{author}{merged_tag}"), "add", true),
        (format!("author {named}\ncommitter {person}\n"), "add", true),
        (format!("author {person}\ncommitter {named}\n"), "add", true),
    ];
    for (headers, message, stopped) in commits {
        let repo = Repo::new();
        with_remote(&repo);
        repo.doxstop(&["install"]);
        let tree = printed(&repo.git(&["write-tree"]));
        repo.write(".git/raw", format!("tree {tree}\n{headers}\n{message}\n"));
        let commit = printed(&repo.git(&["hash-object", "-t", "commit", "-w", ".git/raw"]));
        let out = repo.git(&["push", "origin", &format!("{commit}:refs/heads/main")]);
        assert_eq!(!out.status.success(), stopped, "{headers}\n{message}\n{}", says(&out));
        assert_eq!(says(&out).contains("private-word"), stopped, "{headers}\n{message}\n{}", says(&out));
    }
}

#[test]
fn push_names_the_commit_that_added_a_file_not_the_merge_that_brought_it_in() {
    let repo = Repo::new();
    with_remote(&repo);
    repo.git(&["commit", "-q", "--allow-empty", "-m", "start"]);
    repo.git(&["switch", "-qc", "side"]);
    repo.stage("side.txt", home_path());
    repo.git(&["commit", "-qm", "add"]);
    let side = printed(&repo.git(&["rev-parse", "HEAD"]));
    repo.git(&["switch", "-q", "main"]);
    repo.git(&["merge", "-q", "--no-ff", "--no-commit", "side"]);
    // in neither parent, so only the merge itself can be named for it
    repo.stage("merge.txt", home_path());
    repo.git(&["commit", "-qm", "merge"]);
    let merge = printed(&repo.git(&["rev-parse", "HEAD"]));
    repo.doxstop(&["install"]);

    let out = repo.git(&["push", "origin", "main"]);
    assert!(!out.status.success(), "{}", says(&out));
    for (file, commit) in [("side.txt", side), ("merge.txt", merge)] {
        let report = says(&out);
        let lines: Vec<&str> = report.lines().filter(|l| l.contains(file)).collect();
        assert_eq!(lines.len(), 1, "{report}");
        assert!(lines[0].contains(&format!("(commit {})", &commit[..8])), "{file} {commit}: {report}");
    }
}

#[test]
fn a_message_that_is_not_utf8_can_be_committed_but_is_still_checked() {
    let repo = Repo::new();
    repo.doxstop(&["install"]);
    repo.stage("a.txt", "hello\n");
    let commit = ["-c", "i18n.commitEncoding=latin1", "commit", "-q", "-F", ".git/message"];
    repo.write(".git/message", b"caf\xe9 for zorkmid\n");
    assert_blocked(&repo.git(&commit), "private-word");
    repo.write(".git/message", b"caf\xe9\n");
    let out = repo.git(&commit);
    assert!(out.status.success(), "{}", says(&out));
}
