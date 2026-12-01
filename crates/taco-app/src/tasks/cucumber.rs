//! The text a cucumber run (the Rust `cucumber` crate's basic writer) prints, read back as
//! scenario results:
//!
//! ```text
//! Feature: Command palette
//!   Scenario: Escape closes the palette
//!    ✔> Given the demo project is open
//!    ✔  When I press "escape"
//!    ✘  Then the dialog "Command palette" is not shown
//!       Step failed: ...
//! [Summary]
//! ```
//!
//! The explorer feeds it the lines of a run as they arrive, so a scenario turns green or red
//! when the next one starts, and the last one when the summary comes.

use super::model::{Status, strip_escapes};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScenarioResult {
    pub feature: String,
    pub name: String,
    pub status: Status,
    /// The text of each step as printed (keyword included) and how it went.
    pub steps: Vec<(String, Status)>,
    /// The lines after a failed step: why it failed.
    pub output: String,
}

#[derive(Default)]
pub struct CucumberParser {
    feature: String,
    current: Option<ScenarioResult>,
    failed_step: bool,
    done: bool,
}

fn step_status(mark: char) -> Option<Status> {
    match mark {
        '\u{2714}' => Some(Status::Passed),
        '\u{2718}' => Some(Status::Failed),
        '?' => Some(Status::Ignored),
        _ => None,
    }
}

impl CucumberParser {
    /// Takes one line of output. Returns the scenario that this line finished, if any.
    pub fn push_line(&mut self, raw: &str) -> Option<ScenarioResult> {
        if self.done {
            return None;
        }
        let line = strip_escapes(raw);
        let line = line.trim_end();
        let trimmed = line.trim_start();
        if trimmed.starts_with("[Summary]") {
            self.done = true;
            return self.finish_scenario();
        }
        if let Some(name) = trimmed.strip_prefix("Feature:") {
            let finished = self.finish_scenario();
            self.feature = name.trim().to_owned();
            return finished;
        }
        for key in ["Scenario Outline:", "Scenario Template:", "Scenario:", "Example:"] {
            if let Some(name) = trimmed.strip_prefix(key) {
                let finished = self.finish_scenario();
                self.current = Some(ScenarioResult {
                    feature: self.feature.clone(),
                    name: name.trim().to_owned(),
                    status: Status::NotRun,
                    steps: Vec::new(),
                    output: String::new(),
                });
                self.failed_step = false;
                return finished;
            }
        }
        let current = self.current.as_mut()?;
        let mut chars = trimmed.chars();
        if let Some(mark) = chars.next()
            && let Some(status) = step_status(mark)
        {
            // The first step of a scenario carries a `>` after the mark.
            let rest = chars.as_str().trim_start_matches('>').trim();
            if ["Given", "When", "Then", "And", "But", "*"].iter().any(|k| rest.starts_with(k)) {
                if status == Status::Failed {
                    self.failed_step = true;
                }
                current.steps.push((rest.to_owned(), status));
                return None;
            }
        }
        if self.failed_step && !trimmed.is_empty() {
            current.output.push_str(trimmed);
            current.output.push('\n');
        }
        None
    }

    /// The end of the stream: the scenario that is still open is finished.
    pub fn finish(&mut self) -> Option<ScenarioResult> {
        self.finish_scenario()
    }

    fn finish_scenario(&mut self) -> Option<ScenarioResult> {
        let mut s = self.current.take()?;
        s.status = if s.steps.iter().any(|(_, st)| *st == Status::Failed) {
            Status::Failed
        } else if s.steps.is_empty() || s.steps.iter().any(|(_, st)| *st == Status::Ignored) {
            Status::Ignored
        } else {
            Status::Passed
        };
        Some(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUT: &str = "acceptance: driver headless\nFeature: Command palette\n  Scenario: Open it\n   \u{2714}> Given the demo project is open\n   \u{2714}  When I press \"ctrl-shift-p\"\n  Scenario: Fails\n   \u{2714}> Given the demo project is open\n   \u{2718}  Then the dialog \"X\" is shown\n      Step failed:\n      Defined: tests/steps.rs:36:1\n   ?  And never reached\nFeature: Other\n  Scenario: Third\n   \u{2714}> Given x\n[Summary]\n3 scenarios\n";

    #[test]
    fn scenarios_are_finished_when_the_next_starts_and_at_the_summary() {
        let mut p = CucumberParser::default();
        let mut results = Vec::new();
        for line in OUT.lines() {
            results.extend(p.push_line(line));
        }
        results.extend(p.finish());
        assert_eq!(results.len(), 3);
        assert_eq!(
            (results[0].feature.as_str(), results[0].name.as_str(), results[0].status),
            ("Command palette", "Open it", Status::Passed)
        );
        assert_eq!(results[0].steps.len(), 2);
        assert_eq!(results[1].status, Status::Failed);
        assert!(results[1].output.contains("Defined: tests/steps.rs:36:1"), "{:?}", results[1].output);
        assert_eq!(results[1].steps[2].1, Status::Ignored);
        assert_eq!((results[2].feature.as_str(), results[2].status), ("Other", Status::Passed));
    }

    #[test]
    fn colour_codes_and_carriage_returns_do_not_matter() {
        let mut p = CucumberParser::default();
        assert!(p.push_line("\u{1b}[1mFeature: F\u{1b}[0m\r").is_none());
        assert!(p.push_line("  Scenario: S\r").is_none());
        assert!(p.push_line("   \u{1b}[32m\u{2714}\u{1b}[0m> \u{1b}[1mGiven\u{1b}[0m a thing\r").is_none());
        let s = p.push_line("[Summary]").expect("the open scenario ends at the summary");
        assert_eq!((s.name.as_str(), s.status, s.steps.len()), ("S", Status::Passed, 1));
        assert!(p.push_line("Scenario: after").is_none(), "nothing after the summary");
    }
}
