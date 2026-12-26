//! The context budget. The history grows with every tool result, and a model has a window of a
//! fixed size. Before each request the loop calls [`fit`], which shrinks the history in two steps:
//!
//! 1. The output of old tool calls is replaced by one line that says what it was and how long it
//!    was (the oldest first). The model keeps its own calls and its own words, and can read a file
//!    again when it needs it.
//! 2. When that is not enough, the oldest steps (an answer of the model with the tool results that
//!    belong to it) are left out, and the first user message says so.
//!
//! The last [`KEEP_TAIL`] entries are never touched, and neither is the first user message. Sizes are
//! estimated at three bytes per token, which errs on the side of fitting.

use crate::provider::Msg;

pub const KEEP_TAIL: usize = 6;
const BYTES_PER_TOKEN: usize = 3;
const ENTRY_OVERHEAD: usize = 8;
const NOTE: &str = "\n\n[Earlier steps of this conversation were left out to fit the context window.]";

fn bytes(msg: &Msg) -> usize {
    match msg {
        Msg::User(t) => t.len(),
        Msg::Assistant { text, calls } => {
            text.len() + calls.iter().map(|c| c.name.len() + c.arguments.len() + 16).sum::<usize>()
        }
        Msg::ToolResult { text, name, .. } => text.len() + name.len() + 16,
    }
}

/// The estimated size of the history in tokens, plus `fixed` tokens for the system prompt and the tools.
pub fn estimate(history: &[Msg], fixed: usize) -> usize {
    fixed + history.iter().map(|m| bytes(m) / BYTES_PER_TOKEN + ENTRY_OVERHEAD).sum::<usize>()
}

#[derive(Debug, Default, PartialEq)]
pub struct Fitted {
    pub shortened: usize,
    pub dropped: usize,
}

fn stub(name: &str, text: &str) -> String {
    let start: String = text.chars().take(100).collect::<String>().replace('\n', " ");
    format!("[output of {name} removed to save context, {} bytes; it began: {start}]", text.len())
}

/// Shrinks `history` until [`estimate`] is at most `budget`, or nothing more can go.
pub fn fit(history: &mut Vec<Msg>, budget: usize, fixed: usize) -> Fitted {
    let mut fitted = Fitted::default();
    // Step 1: old tool output, the oldest first.
    let protected = history.len().saturating_sub(KEEP_TAIL);
    for i in 0..protected {
        if estimate(history, fixed) <= budget {
            return fitted;
        }
        if let Msg::ToolResult { name, text, .. } = &mut history[i]
            && text.len() > 200
        {
            *text = stub(name, text);
            fitted.shortened += 1;
        }
    }
    // Step 2: whole steps, from just after the first user message.
    while estimate(history, fixed) > budget && history.len() > KEEP_TAIL + 1 {
        history.remove(1);
        while matches!(history.get(1), Some(Msg::ToolResult { .. })) {
            history.remove(1);
        }
        fitted.dropped += 1;
    }
    if fitted.dropped > 0
        && let Some(Msg::User(first)) = history.first_mut()
        && !first.ends_with(NOTE)
    {
        first.push_str(NOTE);
    }
    fitted
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::ToolCall;

    fn step(i: usize, output: usize) -> [Msg; 2] {
        [
            Msg::Assistant {
                text: String::new(),
                calls: vec![ToolCall {
                    id: format!("c{i}"),
                    name: "read_file".into(),
                    arguments: format!("{{\"path\":\"f{i}\"}}"),
                }],
            },
            Msg::ToolResult {
                call_id: format!("c{i}"),
                name: "read_file".into(),
                text: "x".repeat(output),
                error: false,
            },
        ]
    }

    fn history(steps: usize, output: usize) -> Vec<Msg> {
        let mut h = vec![Msg::User("task".into())];
        for i in 0..steps {
            h.extend(step(i, output));
        }
        h
    }

    #[test]
    fn a_history_that_fits_is_left_alone() {
        let mut h = history(3, 100);
        let before = h.clone();
        assert_eq!(fit(&mut h, 10_000, 500), Fitted::default());
        assert_eq!(h, before);
    }

    #[test]
    fn old_tool_output_is_replaced_by_a_line_before_anything_is_dropped() {
        let mut h = history(10, 6000);
        let calls: Vec<_> = h.iter().filter(|m| matches!(m, Msg::Assistant { .. })).cloned().collect();
        let budget = estimate(&h, 500) - 6000;
        let fitted = fit(&mut h, budget, 500);
        assert!(fitted.shortened >= 1 && fitted.dropped == 0, "{fitted:?}");
        assert!(estimate(&h, 500) <= budget);
        let Msg::ToolResult { text, .. } = &h[2] else { panic!("the first result") };
        assert!(text.starts_with("[output of read_file removed") && text.contains("6000 bytes"), "{text}");
        // The model's own calls are all still there, and so is the newest output.
        assert_eq!(h.iter().filter(|m| matches!(m, Msg::Assistant { .. })).count(), calls.len());
        let Some(Msg::ToolResult { text, .. }) = h.last() else { panic!() };
        assert_eq!(text.len(), 6000);
    }

    #[test]
    fn when_shortening_is_not_enough_the_oldest_steps_go_and_the_task_stays() {
        let mut h = history(20, 400);
        let fitted = fit(&mut h, 1200, 100);
        assert!(fitted.dropped > 0);
        let Msg::User(first) = &h[0] else { panic!() };
        assert!(first.starts_with("task") && first.ends_with("left out to fit the context window.]"));
        // No result without the call before it.
        assert!(matches!(h[1], Msg::Assistant { .. }));
        assert!(h.len() > KEEP_TAIL);
        // Asked again, the note is not added twice.
        fit(&mut h, 1200, 100);
        let Msg::User(first) = &h[0] else { panic!() };
        assert_eq!(first.matches("left out to fit").count(), 1);
    }

    #[test]
    fn the_newest_entries_are_never_touched() {
        let mut h = history(3, 50_000);
        fit(&mut h, 10, 0);
        assert_eq!(h.len(), KEEP_TAIL + 1);
        let Some(Msg::ToolResult { text, .. }) = h.last() else { panic!() };
        assert_eq!(text.len(), 50_000);
    }

    #[test]
    fn dropping_a_multi_call_step_at_the_tail_boundary_removes_all_its_results() {
        let call = |id: &str| ToolCall { id: id.into(), name: "read_file".into(), arguments: "{}".into() };
        let res = |id: &str, len: usize| Msg::ToolResult {
            call_id: id.into(),
            name: "read_file".into(),
            text: "x".repeat(len),
            error: false,
        };
        let mut h = vec![
            Msg::User("task".into()),
            Msg::Assistant { text: String::new(), calls: vec![call("c0"), call("c1")] },
            res("c0", 10),
            res("c1", 10),
            Msg::Assistant { text: String::new(), calls: vec![call("c2")] },
            res("c2", 10),
            Msg::Assistant { text: String::new(), calls: vec![call("c3")] },
            res("c3", 50_000),
        ];
        fit(&mut h, 10, 0);
        let mut active_calls: Vec<&str> = Vec::new();
        for msg in &h {
            match msg {
                Msg::User(_) => active_calls.clear(),
                Msg::Assistant { calls, .. } => {
                    active_calls = calls.iter().map(|c| c.id.as_str()).collect();
                }
                Msg::ToolResult { call_id, .. } => {
                    assert!(
                        active_calls.contains(&call_id.as_str()),
                        "orphan tool result {call_id} without matching assistant call in {h:?}"
                    );
                }
            }
        }
    }
}
