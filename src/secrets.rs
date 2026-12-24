//! API keys and tokens, using the rule set from gitleaks (MIT, see vendor/).

use aho_corasick::AhoCorasick;
use regex::bytes::{Regex, RegexBuilder};
use serde::Deserialize;
use std::sync::OnceLock;

const RULES: &str = include_str!("../vendor/gitleaks.toml");

#[derive(Deserialize)]
struct Config {
    allowlist: RawAllow,
    rules: Vec<RawRule>,
}

#[derive(Deserialize)]
struct RawRule {
    id: String,
    regex: Option<String>,
    path: Option<String>,
    entropy: Option<f64>,
    #[serde(default)]
    keywords: Vec<String>,
    #[serde(default, rename = "secretGroup")]
    secret_group: usize,
    #[serde(default)]
    allowlists: Vec<RawAllow>,
}

#[derive(Deserialize, Default)]
struct RawAllow {
    #[serde(default)]
    regexes: Vec<String>,
    #[serde(default, rename = "regexTarget")]
    target: String,
    #[serde(default)]
    stopwords: Vec<String>,
    #[serde(default)]
    paths: Vec<String>,
    #[serde(default)]
    condition: String,
}

struct Allow {
    regexes: Vec<Regex>,
    target: String,
    stopwords: Vec<String>,
    paths: Vec<Regex>,
    all: bool,
}

struct Rule {
    id: String,
    pattern: String,
    /// Compiled the first time a file contains one of the rule's keywords.
    regex: OnceLock<Regex>,
    path: Option<String>,
    entropy: Option<f64>,
    secret_group: usize,
    allow: Vec<RawAllow>,
    compiled_allow: OnceLock<Vec<Allow>>,
}

pub struct Secrets {
    rules: Vec<Rule>,
    keywords: AhoCorasick,
    keyword_owner: Vec<usize>,
    always: Vec<usize>,
    global: Allow,
}

/// gitleaks writes Go regexes. Go accepts a lone `{` as a literal; Rust wants it escaped.
fn compile(pattern: &str) -> Result<Regex, regex::Error> {
    let build = |p: &str| RegexBuilder::new(p).unicode(false).size_limit(64 << 20).build();
    build(pattern).or_else(|first| build(&escape_lone_braces(pattern)).map_err(|_| first))
}

/// Escapes every `{` that does not start a repetition count such as `{3}`.
fn escape_lone_braces(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len());
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                out.push(c);
                out.extend(chars.next());
            }
            '{' if !chars.peek().is_some_and(char::is_ascii_digit) => out.push_str("\\{"),
            _ => out.push(c),
        }
    }
    out
}

fn compile_allow(raw: &RawAllow) -> Allow {
    Allow {
        regexes: raw.regexes.iter().filter_map(|r| compile(r).ok()).collect(),
        target: raw.target.clone(),
        stopwords: raw.stopwords.iter().map(|s| s.to_lowercase()).collect(),
        paths: raw.paths.iter().filter_map(|r| compile(r).ok()).collect(),
        all: raw.condition == "AND",
    }
}

impl Allow {
    fn allows(&self, secret: &[u8], whole: &[u8], line: &[u8], path: &str) -> bool {
        let target = match self.target.as_str() {
            "match" => whole,
            "line" => line,
            _ => secret,
        };
        let lower = String::from_utf8_lossy(secret).to_lowercase();
        let checks = [
            (!self.regexes.is_empty()).then(|| self.regexes.iter().any(|r| r.is_match(target))),
            (!self.stopwords.is_empty()).then(|| self.stopwords.iter().any(|s| lower.contains(s))),
            (!self.paths.is_empty()).then(|| self.paths.iter().any(|r| r.is_match(path.as_bytes()))),
        ];
        let mut present = checks.iter().flatten().peekable();
        if present.peek().is_none() {
            return false;
        }
        if self.all { present.all(|&b| b) } else { present.any(|&b| b) }
    }
}

/// Shannon entropy in bits per byte: how random a string looks.
fn entropy(data: &[u8]) -> f64 {
    let mut counts = [0usize; 256];
    data.iter().for_each(|&b| counts[b as usize] += 1);
    let n = data.len() as f64;
    counts.iter().filter(|&&c| c > 0).map(|&c| -(c as f64 / n) * (c as f64 / n).log2()).sum()
}

impl Secrets {
    pub fn load() -> anyhow::Result<Self> {
        let mut config: Config = toml::from_str(RULES)?;
        // Upstream skips images and documents by name. doxstop looks inside those, so it keeps them.
        config.allowlist.paths.retain(|p| !p.contains("jpe?g") && !p.contains("docx?"));
        let (mut rules, mut words, mut keyword_owner, mut always) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for raw in config.rules {
            let Some(pattern) = raw.regex else { continue };
            if raw.keywords.is_empty() {
                always.push(rules.len());
            }
            for k in raw.keywords {
                words.push(k);
                keyword_owner.push(rules.len());
            }
            rules.push(Rule {
                id: raw.id,
                pattern,
                regex: OnceLock::new(),
                path: raw.path,
                entropy: raw.entropy,
                secret_group: raw.secret_group,
                allow: raw.allowlists,
                compiled_allow: OnceLock::new(),
            });
        }
        Ok(Self {
            keywords: AhoCorasick::builder().ascii_case_insensitive(true).build(&words)?,
            keyword_owner,
            always,
            rules,
            global: compile_allow(&config.allowlist),
        })
    }

    /// Returns (rule id, byte offset) for each secret found.
    pub fn find(&self, data: &[u8], path: &str) -> Vec<(&str, usize)> {
        let mut wanted = vec![false; self.rules.len()];
        self.always.iter().for_each(|&i| wanted[i] = true);
        for m in self.keywords.find_overlapping_iter(data) {
            wanted[self.keyword_owner[m.pattern().as_usize()]] = true;
        }
        let mut found = Vec::new();
        for (rule, _) in self.rules.iter().zip(&wanted).filter(|(_, w)| **w) {
            if let Some(p) = &rule.path
                && !compile(p).is_ok_and(|r| r.is_match(path.as_bytes()))
            {
                continue;
            }
            let regex = rule.regex.get_or_init(|| compile(&rule.pattern).expect("vendored rules compile (tested)"));
            for c in regex.captures_iter(data) {
                let whole = c.get(0).unwrap();
                let secret = match rule.secret_group {
                    0 => c.iter().skip(1).flatten().find(|g| !g.is_empty()).unwrap_or(whole),
                    n => c.get(n).unwrap_or(whole),
                };
                if rule.entropy.is_some_and(|min| entropy(secret.as_bytes()) <= min) {
                    continue;
                }
                let start = data[..secret.start()].iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
                let end =
                    data[secret.start()..].iter().position(|&b| b == b'\n').map_or(data.len(), |i| secret.start() + i);
                let line = &data[start..end];
                let allow = rule.compiled_allow.get_or_init(|| rule.allow.iter().map(compile_allow).collect());
                let ok = |a: &Allow| a.allows(secret.as_bytes(), whole.as_bytes(), line, path);
                if !ok(&self.global) && !allow.iter().any(ok) {
                    found.push((rule.id.as_str(), secret.start()));
                }
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_vendored_rule_compiles() {
        let config: Config = toml::from_str(RULES).unwrap();
        for rule in &config.rules {
            if let Some(r) = &rule.regex {
                compile(r).unwrap_or_else(|e| panic!("{}: {e}", rule.id));
            }
            for a in &rule.allowlists {
                a.regexes.iter().for_each(|r| drop(compile(r).unwrap_or_else(|e| panic!("{}: {e}", rule.id))));
            }
        }
    }

    #[test]
    fn finds_a_token_assembled_at_run_time() {
        // split so that no scanner, including this one, sees a token in the source
        let token = ["gh", "p_", "x7Kq2mNv9LpR4sTw1YbZ8cDf3GhJ6aQe5UoI"].concat();
        let secrets = Secrets::load().unwrap();
        let hits = secrets.find(format!("token = \"{token}\"").as_bytes(), "a.py");
        assert!(hits.iter().any(|h| h.0 == "github-pat"), "{hits:?}");
        assert!(secrets.find(b"nothing to see here", "a.py").is_empty());
    }
}
