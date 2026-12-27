mod git;
mod hooks;
mod location;
mod personal;
mod report;
mod scan;
mod secrets;
mod unpack;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::ffi::OsString;
use std::io::Read;
use std::process::ExitCode;

const TEMPLATE: &str = "\
# doxstop private list: one word or phrase per line, matched without regard to case.
# Your real name, personal emails, old handles, employer, street.
# A line starting with ! marks a name that is fine to publish, such as your handle.
# Keep this file out of every repository.
";

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Check what is staged for the next commit
    Scan {
        /// Check every tracked and unignored file instead
        #[arg(long)]
        all: bool,
        /// Also fail when something could not be looked inside
        #[arg(long)]
        strict: bool,
    },
    /// Add the git hooks to this repository
    Install,
    /// Remove the git hooks and restore any that were there before
    Uninstall,
    /// Create your private word list
    Init,
    /// Used by the installed hooks
    #[command(hide = true)]
    Hook {
        name: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<OsString>,
    },
}

fn init() -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let path = personal::list_path().context("cannot tell where your config folder is")?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if path.exists() {
        println!("already there: {}", path.display());
    } else {
        // readable only by you, from the moment it exists
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?
            .write_all(TEMPLATE.as_bytes())?;
        println!("created {}\nAdd your private words to it.", path.display());
    }
    Ok(())
}

fn run(command: Command) -> Result<bool> {
    let env_strict = std::env::var_os("DOXSTOP_STRICT").is_some_and(|v| v == "1");
    match command {
        Command::Install => hooks::install()?,
        Command::Uninstall => hooks::uninstall()?,
        Command::Init => init()?,
        command => {
            let started_in = std::env::current_dir()?;
            // every path in git's output is relative to the top of the repository
            std::env::set_current_dir(git::path(&["rev-parse", "--show-toplevel"])?)?;
            let mut scanner = scan::Scanner::new()?;
            let strict = match command {
                Command::Scan { all, strict } => {
                    if all {
                        scanner.all()?
                    } else {
                        scanner.staged()?
                    }
                    strict || env_strict
                }
                Command::Hook { name, args } => {
                    match name.as_str() {
                        "pre-commit" | "pre-merge-commit" => scanner.staged()?,
                        "commit-msg" => {
                            let file = args.first().context("commit-msg needs a file")?;
                            scanner.message(&started_in.join(file))?;
                        }
                        "pre-push" => {
                            let mut updates = String::new();
                            std::io::stdin().read_to_string(&mut updates)?;
                            let remote = args.first().map_or("origin".into(), |r| r.to_string_lossy());
                            scanner.push(&remote, &updates)?;
                        }
                        other => anyhow::bail!("unknown hook {other}"),
                    }
                    env_strict
                }
                _ => unreachable!("handled above"),
            };
            scanner.report.print(strict, |s| scanner.private.redact(s));
            if scanner.report.findings.is_empty() && scanner.report.skipped.is_empty() {
                eprintln!("doxstop: clean");
            }
            return Ok(!scanner.report.blocked(strict));
        }
    }
    Ok(true)
}

/// Exit codes: 0 clean, 1 something was found, 2 doxstop could not run. Any non-zero code stops git.
fn main() -> ExitCode {
    match run(Cli::parse().command) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("error: doxstop could not finish, so nothing was allowed through: {e:#}");
            ExitCode::from(2)
        }
    }
}
