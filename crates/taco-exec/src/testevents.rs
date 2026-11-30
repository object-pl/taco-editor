//! Test events from structured output: the JSON lines of
//! `cargo test -- -Z unstable-options --format json` and JUnit XML (spec 8).
//!
//! The JSON parser works line by line on a terminal stream, so it ignores every line that is not
//! a JSON object of a known shape (compiler output, colour codes in front of the object).

use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TestStatus {
    Passed,
    Failed,
    Ignored,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TestEvent {
    SuiteStarted {
        count: u64,
    },
    Started {
        name: String,
    },
    Finished {
        name: String,
        status: TestStatus,
        /// Seconds, when the runner reports it.
        seconds: Option<f64>,
        /// The captured output or the failure message.
        detail: Option<String>,
    },
    SuiteFinished {
        passed: u64,
        failed: u64,
        ignored: u64,
    },
}

/// Parses one line of `cargo test` JSON output. `None` means the line is not a test event.
pub fn parse_cargo_json_line(line: &str) -> Option<TestEvent> {
    let line = line.trim();
    // A terminal may put escape sequences in front of the first object.
    let start = line.find('{')?;
    let value: Value = serde_json::from_str(&line[start..]).ok()?;
    let kind = value.get("type")?.as_str()?;
    let event = value.get("event")?.as_str()?;
    let num = |k: &str| value.get(k).and_then(Value::as_u64).unwrap_or(0);
    match (kind, event) {
        ("suite", "started") => Some(TestEvent::SuiteStarted { count: num("test_count") }),
        ("suite", "ok" | "failed") => {
            Some(TestEvent::SuiteFinished { passed: num("passed"), failed: num("failed"), ignored: num("ignored") })
        }
        ("test", "started") => Some(TestEvent::Started { name: value.get("name")?.as_str()?.to_owned() }),
        ("test", "ok" | "failed" | "ignored" | "timeout") => {
            let status = match event {
                "ok" => TestStatus::Passed,
                "ignored" => TestStatus::Ignored,
                _ => TestStatus::Failed,
            };
            let detail = value.get("stdout").or_else(|| value.get("reason")).and_then(Value::as_str).map(str::to_owned);
            Some(TestEvent::Finished {
                name: value.get("name")?.as_str()?.to_owned(),
                status,
                seconds: value.get("exec_time").and_then(Value::as_f64),
                detail,
            })
        }
        _ => None,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct JunitError(pub String);

impl std::fmt::Display for JunitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "invalid JUnit XML: {}", self.0)
    }
}

impl std::error::Error for JunitError {}

/// Parses JUnit XML (`<testsuites>` or one `<testsuite>`) into one `Started` and one `Finished`
/// event per test case, wrapped in the suite events. Names are `classname::name` when a class
/// name is present.
pub fn parse_junit(xml: &str) -> Result<Vec<TestEvent>, JunitError> {
    struct Case {
        name: String,
        seconds: Option<f64>,
        status: TestStatus,
        detail: Option<String>,
    }

    fn attr(e: &BytesStart<'_>, key: &str) -> Option<String> {
        e.attributes()
            .flatten()
            .find(|a| a.key.as_ref() == key.as_bytes())
            .and_then(|a| a.normalized_value(quick_xml::XmlVersion::Implicit1_0).ok())
            .map(|v| v.into_owned())
    }

    let mut reader = Reader::from_str(xml);
    let mut cases: Vec<Case> = Vec::new();
    let mut current: Option<Case> = None;
    let mut in_detail = false;
    let mut saw_suite = false;

    let open_case = |e: &BytesStart<'_>| -> Case {
        let name = attr(e, "name").unwrap_or_default();
        let name = match attr(e, "classname").filter(|c| !c.is_empty()) {
            Some(c) => format!("{c}::{name}"),
            None => name,
        };
        Case { name, seconds: attr(e, "time").and_then(|t| t.parse().ok()), status: TestStatus::Passed, detail: None }
    };

    loop {
        match reader.read_event().map_err(|e| JunitError(e.to_string()))? {
            Event::Start(e) => match e.name().as_ref() {
                b"testsuite" => saw_suite = true,
                b"testcase" => current = Some(open_case(&e)),
                b"failure" | b"error" | b"skipped" => {
                    if let Some(c) = current.as_mut() {
                        c.status =
                            if e.name().as_ref() == b"skipped" { TestStatus::Ignored } else { TestStatus::Failed };
                        c.detail = attr(&e, "message");
                        in_detail = true;
                    }
                }
                _ => {}
            },
            Event::Empty(e) => match e.name().as_ref() {
                b"testsuite" => saw_suite = true,
                b"testcase" => cases.push(open_case(&e)),
                b"failure" | b"error" | b"skipped" => {
                    if let Some(c) = current.as_mut() {
                        c.status =
                            if e.name().as_ref() == b"skipped" { TestStatus::Ignored } else { TestStatus::Failed };
                        c.detail = attr(&e, "message");
                    }
                }
                _ => {}
            },
            Event::Text(t) if in_detail => {
                if let Some(c) = current.as_mut() {
                    let text = t.decode().map_err(|e| JunitError(e.to_string()))?;
                    let text = text.trim();
                    if !text.is_empty() && c.detail.is_none() {
                        c.detail = Some(text.to_owned());
                    }
                }
            }
            Event::End(e) => match e.name().as_ref() {
                b"testcase" => cases.extend(current.take()),
                b"failure" | b"error" | b"skipped" => in_detail = false,
                _ => {}
            },
            Event::Eof => break,
            _ => {}
        }
    }
    if !saw_suite {
        return Err(JunitError("no <testsuite> element".into()));
    }

    let count = |s: TestStatus| cases.iter().filter(|c| c.status == s).count() as u64;
    let (passed, failed, ignored) = (count(TestStatus::Passed), count(TestStatus::Failed), count(TestStatus::Ignored));
    let mut events = vec![TestEvent::SuiteStarted { count: cases.len() as u64 }];
    for c in cases {
        events.push(TestEvent::Started { name: c.name.clone() });
        events.push(TestEvent::Finished { name: c.name, status: c.status, seconds: c.seconds, detail: c.detail });
    }
    events.push(TestEvent::SuiteFinished { passed, failed, ignored });
    Ok(events)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CARGO_JSON: &str = include_str!("../tests/fixtures/cargo-test.jsonl");
    const JUNIT: &str = include_str!("../tests/fixtures/junit.xml");

    #[test]
    fn cargo_json_fixture_gives_events_and_skips_other_lines() {
        let events: Vec<_> = CARGO_JSON.lines().filter_map(parse_cargo_json_line).collect();
        assert_eq!(events[0], TestEvent::SuiteStarted { count: 3 });
        assert!(events.contains(&TestEvent::Started { name: "tests::adds".into() }));
        assert!(events.contains(&TestEvent::Finished {
            name: "tests::adds".into(),
            status: TestStatus::Passed,
            seconds: Some(0.01),
            detail: None,
        }));
        let failed = events
            .iter()
            .find_map(|e| match e {
                TestEvent::Finished { name, status: TestStatus::Failed, detail, .. } => {
                    Some((name.clone(), detail.clone()))
                }
                _ => None,
            })
            .unwrap();
        assert_eq!(failed.0, "tests::divides");
        assert!(failed.1.unwrap().contains("attempt to divide by zero"));
        assert!(events.iter().any(|e| matches!(
            e,
            TestEvent::Finished { name, status: TestStatus::Ignored, .. } if name == "tests::slow"
        )));
        assert_eq!(events.last(), Some(&TestEvent::SuiteFinished { passed: 1, failed: 1, ignored: 1 }));
        // 1 suite start, 3 starts, 3 results, 1 suite end; the compiler lines are skipped.
        assert_eq!(events.len(), 8);
    }

    #[test]
    fn terminal_prefix_and_garbage_are_tolerated() {
        let line = "\u{1b}[?25l{ \"type\": \"test\", \"event\": \"started\", \"name\": \"a\" }";
        assert_eq!(parse_cargo_json_line(line), Some(TestEvent::Started { name: "a".into() }));
        let line = "\u{1b}[?25l{\"type\":\"test\",\"event\":\"started\",\"name\":\"a\"}\r";
        assert_eq!(parse_cargo_json_line(line), Some(TestEvent::Started { name: "a".into() }));
        assert_eq!(parse_cargo_json_line("{\"type\":\"bench\",\"event\":\"x\"}"), None);
        assert_eq!(parse_cargo_json_line("{\"broken\": "), None);
        assert_eq!(parse_cargo_json_line("running 3 tests"), None);
    }

    #[test]
    fn junit_fixture_gives_pass_fail_skip() {
        let events = parse_junit(JUNIT).unwrap();
        assert_eq!(events.first(), Some(&TestEvent::SuiteStarted { count: 5 }));
        assert_eq!(events.last(), Some(&TestEvent::SuiteFinished { passed: 2, failed: 2, ignored: 1 }));
        assert!(events.contains(&TestEvent::Finished {
            name: "app.math::adds".into(),
            status: TestStatus::Passed,
            seconds: Some(0.002),
            detail: None,
        }));
        assert!(events.contains(&TestEvent::Finished {
            name: "app.math::divides".into(),
            status: TestStatus::Failed,
            seconds: Some(0.5),
            detail: Some("expected 2 but got 3".into()),
        }));
        assert!(events.iter().any(|e| matches!(
            e,
            TestEvent::Finished { name, status: TestStatus::Ignored, .. } if name == "app.math::slow"
        )));
        // A failure whose text is only in the body, not in `message`.
        assert!(events.iter().any(|e| matches!(
            e,
            TestEvent::Finished { name, status: TestStatus::Failed, detail: Some(d), .. }
                if name == "crash" && d.contains("stack overflow")
        )));
    }

    #[test]
    fn junit_without_a_suite_is_an_error() {
        assert!(parse_junit("<html></html>").is_err());
        assert!(parse_junit("<testsuite><testcase></testsuite>").is_err());
    }
}
