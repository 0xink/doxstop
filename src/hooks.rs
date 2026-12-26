//! Installs small shell scripts into one repository. An existing hook is kept and runs first.

use crate::git;
use anyhow::{Context, Result, bail};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const HOOKS: [&str; 4] = ["pre-commit", "commit-msg", "pre-merge-commit", "pre-push"];
const MARKER: &str = "# installed by doxstop";
const SAVED: &str = ".before-doxstop";

fn folder() -> Result<PathBuf> {
    Ok(PathBuf::from(git::run(&["rev-parse", "--git-path", "hooks"])?.trim_end()))
}

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

fn script(hook: &str, exe: &str) -> String {
    let (prev, exe) = (format!("\"$(dirname \"$0\")/{hook}{SAVED}\""), quote(exe));
    // only pre-push gets input on stdin, and both hooks need to see it
    let body = if hook == "pre-push" {
        format!(
            "input=$(cat)\nif [ -x {prev} ]; then printf '%s\\n' \"$input\" | {prev} \"$@\" || exit $?; fi\n\
             printf '%s\\n' \"$input\" | {exe} hook {hook} \"$@\"\n"
        )
    } else {
        format!("if [ -x {prev} ]; then {prev} \"$@\" || exit $?; fi\nexec {exe} hook {hook} \"$@\"\n")
    };
    format!("#!/bin/sh\n{MARKER}\n{body}")
}

pub fn install() -> Result<()> {
    let dir = folder()?;
    fs::create_dir_all(&dir)?;
    if git::ok(&["config", "--get", "core.hooksPath"]) {
        println!("note: core.hooksPath is set, so these hooks apply to every repository that shares it");
    }
    let exe = std::env::current_exe()?;
    let exe = exe.to_str().context("the path to doxstop is not valid UTF-8")?;
    let foreign = |path: &Path| fs::read(path).is_ok_and(|old| !String::from_utf8_lossy(&old).contains(MARKER));
    // check every hook before touching any, so a refusal leaves nothing half done
    for hook in HOOKS {
        let saved = dir.join(format!("{hook}{SAVED}"));
        if foreign(&dir.join(hook)) && saved.exists() {
            bail!(
                "{hook} was replaced after doxstop saved your original in {}. Merge or remove one first",
                saved.display()
            );
        }
    }
    for hook in HOOKS {
        let path = dir.join(hook);
        if foreign(&path) {
            fs::rename(&path, dir.join(format!("{hook}{SAVED}")))?;
            println!("kept your existing {hook} hook; it runs before doxstop");
        }
        fs::write(&path, script(hook, exe))?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
    }
    println!("installed {} in {}", HOOKS.join(", "), dir.display());
    Ok(())
}

pub fn uninstall() -> Result<()> {
    let dir = folder()?;
    for hook in HOOKS {
        let (path, saved) = (dir.join(hook), dir.join(format!("{hook}{SAVED}")));
        if fs::read_to_string(&path).is_ok_and(|s| s.contains(MARKER)) {
            fs::remove_file(&path)?;
            if saved.exists() {
                fs::rename(saved, path)?;
            }
        }
    }
    println!("removed doxstop hooks from {}", dir.display());
    Ok(())
}
