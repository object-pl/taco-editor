//! What earlier runs of a project took, as the announcer remembers it, so that the estimate in
//! an announcement rests on measurements and not on a constant (spec 7.1).
//!
//! Every finished task adds a sample: how long it took, whether the node had a warm `target/`
//! and how many cores it had. The elapsed time is normalised to the reference machine of the
//! bidding (8 cores), because a node scales the baseline back by its own free cores. The warm
//! baseline is the median of the warm samples; the cold factor is the median of the cold samples
//! over it. With only one kind of sample the other is derived from the default factor, and with
//! none the announcer keeps its defaults.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use taco_exec::WorkKind;

/// Samples kept per project and kind of work.
pub const MAX_SAMPLES: usize = 20;

/// Cores of the reference machine; see `bid.rs`.
const REFERENCE_CORES: f64 = 8.0;
/// Used to derive one half of the estimate from the other when only one was measured.
const DEFAULT_COLD_FACTOR: f64 = 2.5;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Sample {
    warm: bool,
    /// Seconds on the reference machine.
    secs: f64,
}

/// What the history says about one project and kind of work.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Estimate {
    /// Seconds on a warm reference machine.
    pub baseline_secs: f64,
    /// How many times longer a cold node takes.
    pub cold_factor: f64,
    pub samples: usize,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct History {
    samples: BTreeMap<(String, WorkKind), Vec<Sample>>,
}

fn median(mut values: Vec<f64>) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(f64::total_cmp);
    let mid = values.len() / 2;
    Some(if values.len() % 2 == 1 { values[mid] } else { (values[mid - 1] + values[mid]) / 2.0 })
}

impl History {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a finished run. A cancelled or failed run says nothing about the cost, so the caller
    /// records only runs that completed.
    pub fn record(&mut self, project: &str, kind: WorkKind, warm: bool, cores: u32, elapsed_secs: f64) {
        if !elapsed_secs.is_finite() || elapsed_secs <= 0.0 {
            return;
        }
        let secs = elapsed_secs * f64::from(cores.max(1)).min(REFERENCE_CORES * 8.0) / REFERENCE_CORES;
        let list = self.samples.entry((project.to_owned(), kind)).or_default();
        list.push(Sample { warm, secs });
        if list.len() > MAX_SAMPLES {
            list.remove(0);
        }
    }

    pub fn estimate(&self, project: &str, kind: WorkKind) -> Option<Estimate> {
        let list = self.samples.get(&(project.to_owned(), kind))?;
        let pick = |warm: bool| median(list.iter().filter(|s| s.warm == warm).map(|s| s.secs).collect());
        let (warm, cold) = (pick(true), pick(false));
        let (baseline_secs, cold_factor) = match (warm, cold) {
            (Some(w), Some(c)) => (w, (c / w).clamp(1.0, 10.0)),
            (Some(w), None) => (w, DEFAULT_COLD_FACTOR),
            (None, Some(c)) => (c / DEFAULT_COLD_FACTOR, DEFAULT_COLD_FACTOR),
            (None, None) => return None,
        };
        Some(Estimate { baseline_secs, cold_factor, samples: list.len() })
    }

    /// One sample per line: `project kind warm|cold seconds`. Project names with spaces are
    /// written with `%20`.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        for ((project, kind), list) in &self.samples {
            for s in list {
                let _ = writeln!(
                    out,
                    "{} {} {} {:.3}",
                    project.replace('%', "%25").replace(' ', "%20"),
                    kind,
                    if s.warm { "warm" } else { "cold" },
                    s.secs
                );
            }
        }
        out
    }

    /// Reads what [`to_text`](Self::to_text) wrote. A line that does not parse is skipped, so a
    /// damaged file loses samples and nothing else.
    pub fn from_text(text: &str) -> Self {
        let mut history = History::new();
        for line in text.lines() {
            let mut parts = line.split_whitespace();
            let (Some(project), Some(kind), Some(temp), Some(secs)) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let (Ok(kind), Ok(secs)) = (kind.parse::<WorkKind>(), secs.parse::<f64>()) else { continue };
            if !secs.is_finite() || secs <= 0.0 || !matches!(temp, "warm" | "cold") {
                continue;
            }
            let project = project.replace("%20", " ").replace("%25", "%");
            let list = history.samples.entry((project, kind)).or_default();
            list.push(Sample { warm: temp == "warm", secs });
            if list.len() > MAX_SAMPLES {
                list.remove(0);
            }
        }
        history
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_known_before_the_first_run() {
        assert_eq!(History::new().estimate("demo", WorkKind::Test), None);
    }

    #[test]
    fn warm_and_cold_runs_give_the_baseline_and_the_measured_factor() {
        let mut h = History::new();
        for secs in [10.0, 12.0, 11.0] {
            h.record("demo", WorkKind::Test, true, 8, secs);
        }
        for secs in [40.0, 44.0] {
            h.record("demo", WorkKind::Test, false, 8, secs);
        }
        let e = h.estimate("demo", WorkKind::Test).unwrap();
        assert!((e.baseline_secs - 11.0).abs() < 1e-9);
        assert!((e.cold_factor - 42.0 / 11.0).abs() < 1e-9);
        assert_eq!(e.samples, 5);
        assert_eq!(h.estimate("demo", WorkKind::Build), None, "kinds are kept apart");
        assert_eq!(h.estimate("other", WorkKind::Test), None, "projects are kept apart");
    }

    #[test]
    fn time_is_normalised_to_the_reference_machine() {
        let mut h = History::new();
        // 4 cores took 20 s: an 8-core machine takes about half of that.
        h.record("demo", WorkKind::Build, true, 4, 20.0);
        assert!((h.estimate("demo", WorkKind::Build).unwrap().baseline_secs - 10.0).abs() < 1e-9);
    }

    #[test]
    fn one_kind_of_sample_borrows_the_default_factor() {
        let mut h = History::new();
        h.record("demo", WorkKind::Build, false, 8, 100.0);
        let e = h.estimate("demo", WorkKind::Build).unwrap();
        assert!((e.baseline_secs - 40.0).abs() < 1e-9 && (e.cold_factor - 2.5).abs() < 1e-9);
    }

    #[test]
    fn only_the_latest_samples_count_and_text_round_trips() {
        let mut h = History::new();
        for i in 0..30 {
            h.record("my demo", WorkKind::Test, true, 8, f64::from(i + 1));
        }
        assert_eq!(h.estimate("my demo", WorkKind::Test).unwrap().samples, MAX_SAMPLES);
        let again = History::from_text(&h.to_text());
        assert_eq!(again, h);
        let damaged = History::from_text("nonsense\nx test warm abc\nx test lukewarm 1\nx test warm 5\n");
        assert_eq!(damaged.estimate("x", WorkKind::Test).unwrap().baseline_secs, 5.0);
    }
}
