//! Home-directory paths, email addresses, and the user's own private word list.

use aho_corasick::AhoCorasick;
use regex::Regex;
use std::path::PathBuf;
use std::sync::LazyLock;

/// Terms this long, or containing punctuation, are distinctive enough to match anywhere.
const SUBSTRING_MIN: usize = 6;

/// Names used in documentation, not real accounts.
const PLACEHOLDERS: &[&str] = &[
    "user",
    "username",
    "you",
    "yourname",
    "me",
    "name",
    "runner",
    "example",
    "someone",
    "alice",
    "bob",
    "shared",
    "public",
    "default",
    "linuxbrew",
];

static HOME_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?:",
        // where home folders get mounted: Fedora, FreeBSD, Solaris and NFS servers
        r"(?:/var|/usr|/export",
        // WSL, Cygwin and Git Bash
        r"|(?:/mnt|/cygdrive)?/[A-Za-z]",
        // other disks on Linux and macOS
        r"|/mnt/[A-Za-z0-9._-]+|(?:/System)?/Volumes/[^/\r\n]+)?",
        r"(?:/home/|/Users/)",
        r"|[A-Za-z]:\\{1,2}Users\\{1,2})",
        r"([A-Za-z0-9_][A-Za-z0-9._-]*)",
    ))
    .unwrap()
});
/// What can touch the front of an absolute path, letter against slash, without being part of it.
static STUCK_ON: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?:",
        // a compiler option such as -I or -L
        r"(?:^|[^A-Za-z0-9_-])-(?:[A-Za-z]|isystem|iquote|idirafter)",
        // an escaped line break or tab in JSON or source code
        r"|\\[nrt]",
        // a terminal colour code, as in saved notebook errors
        r"|\[[0-9;]*m",
        r")$",
    ))
    .unwrap()
});
static EMAIL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b([A-Za-z0-9._%+-]+)@((?:[A-Za-z0-9-]+\.)+[A-Za-z]{2,})\b").unwrap());

/// Is a path starting after `before` only the tail of a web address or a longer path?
fn is_tail(before: &str) -> bool {
    // enough to see a long web address, without rereading a minified file for every match
    let near = &before[before.floor_char_boundary(before.len().saturating_sub(2048))..];
    // `:`, `?` and `=` end an address: what follows them can be a path on someone's disk
    let in_address = |c: char| c.is_alphanumeric() || "-._~%@:/{}$".contains(c);
    if let Some((scheme, address)) = near.rsplit_once("://")
        && !address.is_empty()
        && !address.starts_with('/')
        && !address.ends_with(':')
        && address.chars().all(in_address)
    {
        // straight after the host in file://host, it is a whole path on that computer
        return !scheme.ends_with("file") || address.contains('/');
    }
    near.ends_with(|c: char| c.is_ascii_alphanumeric()) && !STUCK_ON.is_match(near)
}

/// Byte offsets of home paths that name a real-looking account.
pub fn home_paths(text: &str) -> Vec<usize> {
    HOME_PATH
        .captures_iter(text)
        .filter_map(|c| {
            let m = c.get(0).unwrap();
            let name = c[1].trim_end_matches('.').to_ascii_lowercase();
            (!PLACEHOLDERS.contains(&name.as_str()) && !is_tail(&text[..m.start()])).then_some(m.start())
        })
        .collect()
}

/// Byte offsets of email addresses that look personal.
pub fn emails(text: &str) -> Vec<usize> {
    EMAIL
        .captures_iter(text)
        .filter_map(|c| {
            let (local, domain) = (c[1].to_ascii_lowercase(), c[2].to_ascii_lowercase());
            let tld = domain.rsplit('.').next().unwrap_or("");
            let harmless = domain.ends_with("users.noreply.github.com")
                || local == "noreply"
                || local == "git"
                || domain.starts_with("example.")
                || ["png", "jpg", "jpeg", "gif", "svg", "webp", "test", "local", "invalid"].contains(&tld);
            (!harmless).then(|| c.get(0).unwrap().start())
        })
        .collect()
}

#[derive(Default)]
pub struct Private {
    matcher: Option<AhoCorasick>,
    /// (lowercased term, must it stand alone as a word?)
    terms: Vec<(String, bool)>,
}

pub fn list_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("DOXSTOP_LIST") {
        return Some(p.into());
    }
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(config.join("doxstop").join("private.txt"))
}

impl Private {
    /// `list` is the file's text: one term per line, `#` comments, `!term` for names that are public.
    /// `derived` are terms read from the machine, such as the home folder.
    pub fn new(list: &str, derived: &[String]) -> anyhow::Result<Self> {
        let lines = list.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#'));
        let public: Vec<String> = lines.clone().filter_map(|l| l.strip_prefix('!')).map(str::to_lowercase).collect();
        let mut terms: Vec<(String, bool)> = lines
            .filter(|l| !l.starts_with('!'))
            .map(str::to_lowercase)
            .chain(derived.iter().map(|d| d.to_lowercase()))
            .filter(|t| t.chars().count() >= 3 && !public.contains(t))
            .flat_map(case_variants)
            .map(|t| {
                let distinctive = t.chars().any(|c| " @./\\".contains(c)) || t.chars().count() >= SUBSTRING_MIN;
                (t, !distinctive)
            })
            .collect();
        terms.sort();
        terms.dedup();
        let matcher = if terms.is_empty() {
            None
        } else {
            Some(AhoCorasick::builder().ascii_case_insensitive(true).build(terms.iter().map(|t| &t.0))?)
        };
        Ok(Self { matcher, terms })
    }

    /// Byte offsets of every private term in `text`.
    pub fn find(&self, text: &str) -> Vec<(usize, usize)> {
        let Some(matcher) = &self.matcher else { return Vec::new() };
        // overlapping: a short term must not hide a longer one that starts at the same place
        matcher
            .find_overlapping_iter(text)
            .filter(|m| !self.terms[m.pattern().as_usize()].1 || stands_alone(text, m.start(), m.end()))
            .map(|m| (m.start(), m.end()))
            .collect::<std::collections::BTreeSet<_>>() // two forms of a name can match one spot
            .into_iter()
            .collect()
    }

    pub fn redact(&self, text: &str) -> String {
        let hits = self.find(text);
        let (mut out, mut at) = (String::new(), 0);
        for (start, end) in hits {
            if start >= at {
                out.push_str(&text[at..start]);
                out.push_str("***");
            }
            at = at.max(end);
        }
        out.push_str(&text[at..]);
        out
    }
}

/// The matcher only ignores case for ASCII, so names such as "ștefan" also need their capitalised forms.
fn case_variants(term: String) -> Vec<String> {
    if term.is_ascii() {
        return vec![term];
    }
    let title = term
        .split_inclusive([' ', '-', '.', '_'])
        .map(|word| {
            let mut chars = word.chars();
            chars.next().map(|c| c.to_uppercase().chain(chars).collect::<String>()).unwrap_or_default()
        })
        .collect();
    vec![term.to_uppercase(), title, term]
}

/// A word boundary that understands identifiers: `ann_config` and `annConfig` contain "ann", `channel` does not.
fn stands_alone(text: &str, start: usize, end: usize) -> bool {
    let boundary = |left: Option<char>, right: Option<char>| match (left, right) {
        (Some(l), Some(r)) => !l.is_alphanumeric() || !r.is_alphanumeric() || (l.is_lowercase() && r.is_uppercase()),
        _ => true,
    };
    boundary(text[..start].chars().next_back(), text[start..].chars().next())
        && boundary(text[..end].chars().next_back(), text[end..].chars().next())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Fake paths are assembled at run time, so this file passes its own scanner.
    fn home(name: &str) -> String {
        format!("/{}/{name}/project", "home")
    }

    #[test]
    fn finds_real_home_paths_and_skips_placeholders() {
        assert_eq!(home_paths(&home("zork")).len(), 1);
        assert_eq!(home_paths(&format!("file://{}", home("zork"))).len(), 1);
        assert!(home_paths(&home("user")).is_empty());
        assert!(home_paths(&format!("https://example.com{}", home("zork"))).is_empty());
    }

    #[test]
    fn finds_home_folders_mounted_elsewhere_but_not_project_folders() {
        for prefix in ["/var", "/usr", "/mnt/c", "/cygdrive/d", "/c"] {
            assert_eq!(home_paths(&format!("cd {prefix}{}", home("zork"))).len(), 1, "{prefix}");
        }
        for prefix in ["pages", "src/var", "https://example.com/var"] {
            assert!(home_paths(&format!("{prefix}{}", home("zork"))).is_empty(), "{prefix}");
        }
    }

    #[test]
    fn finds_home_folders_on_other_disks_and_servers() {
        let mounts = ["/export", "/mnt/backup", "/System/Volumes/Data", "/Volumes/Old Disk"];
        for mount in mounts {
            let path = format!("cd {mount}/{}/zork/project", "Users");
            assert_eq!(home_paths(&path), [3], "{mount}");
        }
    }

    #[test]
    fn finds_home_paths_with_something_stuck_to_the_front() {
        let stuck = ["-I", "cc -L", "-isystem", r"failed:\n", "\u{1b}[0;32m", "${DIR:-", "file://localhost"];
        for front in stuck {
            assert_eq!(home_paths(&format!("{front}{}", home("zork"))), [front.len()], "{front}");
        }
    }

    #[test]
    fn a_path_handed_to_a_web_address_is_not_part_of_it() {
        for front in ["https://example.com/?open=", "https://example.com:"] {
            assert_eq!(home_paths(&format!("{front}{}", home("zork"))).len(), 1, "{front}");
        }
        for front in ["http://localhost:3000", "https://example.com/a_", "https://{host}", "/api/v2"] {
            assert!(home_paths(&format!("{front}{}", home("zork"))).is_empty(), "{front}");
        }
    }

    #[test]
    fn short_terms_need_word_boundaries() {
        let p = Private::new("ann", &[]).unwrap();
        for hit in ["ann", "Ann's", "ann_config", "annConfig", "my-ann-file"] {
            assert_eq!(p.find(hit).len(), 1, "{hit}");
        }
        for miss in ["channel", "announce", "ANNOUNCE"] {
            assert!(p.find(miss).is_empty(), "{miss}");
        }
    }

    #[test]
    fn long_terms_match_anywhere_and_public_names_are_ignored() {
        let p = Private::new("zorkmid\n!quux", &["quux".into()]).unwrap();
        assert_eq!(p.find("xxZorkMidxx").len(), 1);
        assert!(p.find("quux").is_empty());
        assert_eq!(p.redact("docs/zorkmid.txt"), "docs/***.txt");
    }

    #[test]
    fn accented_names_ignore_case() {
        let p = Private::new("ștefan zorkescu", &[]).unwrap();
        for hit in ["ștefan zorkescu", "Ștefan Zorkescu", "ȘTEFAN ZORKESCU"] {
            assert_eq!(p.find(hit).len(), 1, "{hit}");
        }
    }

    #[test]
    fn noreply_and_asset_names_are_not_emails() {
        let at = '@';
        assert!(emails(&format!("1+dev{at}users.noreply.github.com icon{at}2x.png git{at}github.com")).is_empty());
        assert_eq!(emails(&format!("someone.real{at}mailhost.org")).len(), 1);
    }
}
