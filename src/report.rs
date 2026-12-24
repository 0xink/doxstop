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
}

#[derive(Default)]
pub struct Report {
    pub findings: Vec<Finding>,
    /// Things doxstop could not look inside, with the reason.
    pub skipped: Vec<(String, &'static str)>,
}

impl Report {
    pub fn add(&mut self, level: Level, rule: &str, place: &str, line: Option<usize>) {
        let seen = |f: &Finding| f.rule == rule && f.place == place && f.line == line;
        if !self.findings.iter().any(seen) {
            self.findings.push(Finding { level, rule: rule.into(), place: place.into(), line });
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
            eprintln!("  {level}  {:<24} {}{line}", f.rule, redact(&f.place));
        }
        for (place, why) in &self.skipped {
            eprintln!("  skip   {:<24} {}", why, redact(place));
        }
        if self.blocked(strict) {
            eprintln!("\nFix and stage again. A false alarm can be allowed in .doxstopallow (see the README).");
        }
    }
}
