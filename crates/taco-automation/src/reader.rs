//! A screen reader's moves through a text field, computed the way the platform adapters do.
//!
//! The Windows adapter (UI Automation text ranges) and the Android adapter (TalkBack's reading
//! granularities) both stand on `accesskit_consumer`: positions and ranges over the text runs of
//! the tree, and a `SetTextSelection` request back to the application. This module does the
//! same walk against the tree of a [`Ui`]: [`traverse`] is the code of
//! `accesskit_android::Adapter::traverse_text` for characters, words and lines, and the request
//! it sends is the one both adapters send. A scenario that says "the screen reader moves to the
//! next word" therefore exercises the tree (runs, word starts, line links, selection) and the
//! application's handling of the request, on any platform the application runs on, without a
//! screen reader.

use crate::protocol::{Traversal, Unit};
use accesskit::{Action, ActionData, ActionRequest, TextSelection};
use accesskit_consumer::Tree;
use taco_ui::Ui;

/// Moves the selection of the focused text field by one `unit`, forward or backward, the way
/// TalkBack does (`extend` keeps the anchor, like holding Shift). Fails where TalkBack would not
/// move: the focus is not a text field, or the text has no more to read in that direction.
pub fn traverse(ui: &mut Ui, unit: Unit, forward: bool, extend: bool) -> Result<Traversal, String> {
    let tree = Tree::new(ui.accessibility_update(), true);
    let state = tree.state();
    let node = state.focus_in_tree();
    if !node.supports_text_ranges() {
        return Err(format!("the focus is on a {:?}, which has no text ranges", node.role()));
    }
    let current = node.text_selection_focus().ok_or("the text field has no selection")?;
    if (forward && current.is_document_end()) || (!forward && current.is_document_start()) {
        return Err(if forward { "end of text" } else { "start of text" }.into());
    }
    let current = if forward { current.biased_to_start() } else { current.biased_to_end() };
    let (start, end) = match unit {
        Unit::Character => {
            if forward {
                (current, current.forward_to_character_end())
            } else {
                (current.backward_to_character_start(), current)
            }
        }
        Unit::Word => {
            if forward {
                let start = if current.is_word_start() {
                    current
                } else {
                    let start = current.forward_to_word_start();
                    if start.is_document_end() {
                        return Err("end of text".into());
                    }
                    start
                };
                (start, start.forward_to_word_end())
            } else {
                let end = if current.is_line_end() || current.is_word_start() {
                    current
                } else {
                    let end = current.backward_to_word_start().biased_to_end();
                    if end.is_document_start() {
                        return Err("start of text".into());
                    }
                    end
                };
                (end.backward_to_word_start(), end)
            }
        }
        Unit::Line => {
            if forward {
                let start = if current.is_line_start() {
                    current
                } else {
                    let start = current.forward_to_line_start();
                    if start.is_document_end() {
                        return Err("end of text".into());
                    }
                    start
                };
                (start, start.forward_to_line_end())
            } else {
                let end = if current.is_line_end() {
                    current
                } else {
                    let end = current.backward_to_line_start().biased_to_end();
                    if end.is_document_start() {
                        return Err("start of text".into());
                    }
                    end
                };
                (end.backward_to_line_start(), end)
            }
        }
    };
    if start == end {
        return Err("nothing to read".into());
    }
    let focus = if forward { end } else { start };
    let anchor = if extend { node.text_selection_anchor().unwrap_or(if forward { start } else { end }) } else { focus };
    let spoken = {
        let mut range = start.to_degenerate_range();
        range.set_end(end);
        range.text()
    };
    let selection = [anchor.to_global_usv_index(), focus.to_global_usv_index()];
    let (target_node, target_tree) = state.locate_node(node.id()).ok_or("the focused node is not in the tree")?;
    let request = ActionRequest {
        action: Action::SetTextSelection,
        target_tree,
        target_node,
        data: Some(ActionData::SetTextSelection(TextSelection { anchor: anchor.to_raw(), focus: focus.to_raw() })),
    };
    if !ui.accessibility_action(&request) {
        return Err("the application did not take the selection".into());
    }
    Ok(Traversal { spoken, selection })
}
