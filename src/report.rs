//! Findings, and how they are printed. Matched text is never stored or shown.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Level {
    Block,
    Warn,
}

#[derive(Debug)]
pub struct Finding {
    pub level: Level,
    pub rule: String,
    pub place: String,
    pub line: Option<usize>,
    /// The commit it is in, when checking a push.
    pub commit: Option<String>,
}

#[derive(Default)]
pub struct Report {
    /// Set while a commit is being checked, so its findings can name it.
    pub commit: Option<String>,
    pub findings: Vec<Finding>,
    /// Things doxstop could not look inside, with the reason.
    pub skipped: Vec<(String, &'static str)>,
}

impl Report {
    pub fn add(&mut self, level: Level, rule: &str, place: &str, line: Option<usize>) {
        let seen = |f: &Finding| f.rule == rule && f.place == place && f.line == line && f.commit == self.commit;
        if !self.findings.iter().any(seen) {
            let commit = self.commit.clone();
            self.findings.push(Finding { level, rule: rule.into(), place: place.into(), line, commit });
        }
    }

    pub fn blocked(&self, strict: bool) -> bool {
        self.findings.iter().any(|f| f.level == Level::Block) || (strict && !self.skipped.is_empty())
    }

    /// Writes to stderr. `redact` hides private words that appear in file names.
    pub fn print(&self, strict: bool, redact: impl Fn(&str) -> String) {
        let blocking = self.findings.iter().filter(|f| f.level == Level::Block).count();
        if self.blocked(strict) {
            eprintln!("error: doxstop blocked this: {blocking} finding(s), {} not scanned", self.skipped.len());
        } else if !self.findings.is_empty() {
            eprintln!("doxstop: passed with {} warning(s)", self.findings.len());
        }
        for f in &self.findings {
            let level = if f.level == Level::Block { "block" } else { "warn " };
            let line = f.line.map(|l| format!(":{l}")).unwrap_or_default();
            let commit = f.commit.as_ref().map(|c| format!("  (commit {c})")).unwrap_or_default();
            eprintln!("  {level}  {:<24} {}{line}{commit}", f.rule, redact(&f.place));
        }
        for (place, why) in &self.skipped {
            eprintln!("  skip   {:<24} {}", why, redact(place));
        }
        if self.blocked(strict) {
            if self.findings.iter().any(|f| f.commit.is_some()) {
                eprintln!(
                    "\nDeleting it in a new commit is not enough: rewrite the commit named above, then push again."
                );
            } else {
                eprintln!("\nFix and stage again.");
            }
            eprintln!("A false alarm can be allowed in .doxstopallow (see the README).");
        }
    }
}
