//! Structured output inside a terminal stream.
//!
//! A task such as `cargo test -- --format json` or `cargo build --message-format=json` writes
//! machine-readable lines to the same terminal as the human ones. [`StructuredStream`] splits the
//! raw bytes of a run into three kinds of [`Item`]: text for a terminal grid (compiler messages
//! are replaced by their rendered form), test events, and diagnostics. The JSON itself never
//! reaches the grid. It works on the announcing side, on whatever bytes arrive, so a remote run
//! and a local one give the same items.

use crate::diagnostics::{self, Diagnostic, PathRewriter};
use crate::testevents::{self, TestEvent};

#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    /// Bytes for the terminal model, escape sequences included.
    Text(Vec<u8>),
    Test(TestEvent),
    Diagnostic(Diagnostic),
}

pub struct StructuredStream {
    pending: Vec<u8>,
    rewriter: PathRewriter,
}

/// Whether the first printable character after any escape sequences is `{`.
fn starts_json(bytes: &[u8]) -> bool {
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            0x1b => {
                i += 1;
                match bytes.get(i) {
                    // CSI: parameters up to a final byte in @..~.
                    Some(b'[') => {
                        i += 1;
                        while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                            i += 1;
                        }
                        i += 1;
                    }
                    // OSC: up to BEL or ST.
                    Some(b']') => {
                        i += 1;
                        while i < bytes.len() && bytes[i] != 0x07 && bytes[i] != 0x1b {
                            i += 1;
                        }
                        i += 1;
                    }
                    Some(_) => i += 1,
                    None => {}
                }
            }
            b' ' | b'\t' | b'\r' | b'\n' => i += 1,
            b'{' => return true,
            _ => return false,
        }
    }
    false
}

impl StructuredStream {
    pub fn new(rewriter: PathRewriter) -> Self {
        Self { pending: Vec::new(), rewriter }
    }

    /// Takes the next bytes of the run and returns what they completed.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<Item> {
        self.pending.extend_from_slice(bytes);
        let mut out = Vec::new();
        loop {
            if let Some(end) = self.pending.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = self.pending.drain(..=end).collect();
                self.line(line, &mut out);
            } else {
                // An unfinished line that cannot be JSON (a progress bar, a prompt) is shown at
                // once; one that may be JSON waits for its newline.
                if !self.pending.is_empty() && !starts_json(&self.pending) {
                    out.push(Item::Text(std::mem::take(&mut self.pending)));
                }
                break;
            }
        }
        out
    }

    /// The end of the run: whatever is left is shown as it is.
    pub fn finish(&mut self) -> Vec<Item> {
        let mut out = Vec::new();
        if !self.pending.is_empty() {
            let line = std::mem::take(&mut self.pending);
            self.line(line, &mut out);
        }
        out
    }

    fn line(&mut self, line: Vec<u8>, out: &mut Vec<Item>) {
        if !starts_json(&line) {
            out.push(Item::Text(line));
            return;
        }
        let text = String::from_utf8_lossy(&line);
        if let Some(event) = testevents::parse_cargo_json_line(&text) {
            out.push(Item::Test(event));
        } else if let Some(d) = diagnostics::parse_cargo_message_line(&text, &self.rewriter) {
            if let Some(rendered) = &d.rendered {
                let mut shown = rendered.trim_end().replace('\n', "\r\n").into_bytes();
                shown.extend_from_slice(b"\r\n");
                out.push(Item::Text(shown));
            }
            out.push(Item::Diagnostic(d));
        } else if let Some(start) = text.find('{')
            && serde_json::from_str::<serde_json::Value>(text[start..].trim()).is_ok_and(|v| v.is_object())
        {
            // Another JSON line of cargo or libtest (artifacts, build scripts): not for people.
        } else {
            out.push(Item::Text(line));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testevents::TestStatus;

    fn texts(items: &[Item]) -> String {
        items
            .iter()
            .filter_map(|i| if let Item::Text(t) = i { Some(String::from_utf8_lossy(t).into_owned()) } else { None })
            .collect()
    }

    #[test]
    fn json_lines_become_events_and_never_reach_the_grid() {
        let mut s = StructuredStream::new(PathRewriter::unrooted());
        let items = s.push(
            b"   Compiling demo v0.1.0\r\n{\"type\":\"suite\",\"event\":\"started\",\"test_count\":2}\r\n\
              {\"type\":\"test\",\"event\":\"started\",\"name\":\"a::ok\"}\r\n\
              {\"type\":\"test\",\"event\":\"failed\",\"name\":\"a::bad\",\"exec_time\":0.5,\"stdout\":\"boom\"}\r\n",
        );
        assert_eq!(texts(&items), "   Compiling demo v0.1.0\r\n");
        let tests: Vec<&TestEvent> =
            items.iter().filter_map(|i| if let Item::Test(t) = i { Some(t) } else { None }).collect();
        assert_eq!(tests.len(), 3);
        assert!(matches!(tests[2], TestEvent::Finished { status: TestStatus::Failed, .. }));
    }

    #[test]
    fn a_json_line_split_across_chunks_waits_and_a_progress_line_does_not() {
        let mut s = StructuredStream::new(PathRewriter::unrooted());
        assert!(s.push(b"{\"type\":\"test\",\"event\":\"sta").is_empty());
        let items = s.push(b"rted\",\"name\":\"x\"}\n");
        assert_eq!(items, vec![Item::Test(TestEvent::Started { name: "x".into() })]);
        // No newline yet: shown at once, so a progress bar moves.
        assert_eq!(s.push(b"Building [==>   ] 3/9"), vec![Item::Text(b"Building [==>   ] 3/9".to_vec())]);
        assert_eq!(texts(&s.push(b"\rBuilding [===> ] 4/9\n")), "\rBuilding [===> ] 4/9\n");
    }

    #[test]
    fn a_compiler_message_shows_its_rendered_text_and_gives_a_diagnostic() {
        let line = "{\"reason\":\"compiler-message\",\"message\":{\"level\":\"error\",\"message\":\"nope\",\"code\":null,\
                    \"spans\":[{\"file_name\":\"src/lib.rs\",\"line_start\":3,\"column_start\":5,\"line_end\":3,\
                    \"column_end\":9,\"is_primary\":true,\"label\":null}],\"rendered\":\"error: nope\\n --> src/lib.rs:3:5\\n\"}}\n";
        let mut s = StructuredStream::new(PathRewriter::unrooted());
        let items = s.push(line.as_bytes());
        assert_eq!(texts(&items), "error: nope\r\n --> src/lib.rs:3:5\r\n");
        let d =
            items.iter().find_map(|i| if let Item::Diagnostic(d) = i { Some(d) } else { None }).expect("a diagnostic");
        assert_eq!((d.spans[0].path.as_str(), d.spans[0].line_start), ("src/lib.rs", 3));
        // Artifact lines are hidden.
        assert!(s.push(b"{\"reason\":\"compiler-artifact\",\"target\":{}}\n").is_empty());
    }

    #[test]
    fn escape_sequences_before_the_brace_do_not_hide_json_and_text_with_braces_stays_text() {
        let mut s = StructuredStream::new(PathRewriter::unrooted());
        let items = s.push(b"\x1b[?25l{\"type\":\"test\",\"event\":\"started\",\"name\":\"y\"}\n");
        assert!(matches!(items.as_slice(), [Item::Test(_)]));
        assert_eq!(texts(&s.push(b"{ not json at all }\n")), "{ not json at all }\n");
        assert_eq!(texts(&s.push(b"tail without newline")), "tail without newline");
        assert!(s.finish().is_empty());
    }
}
