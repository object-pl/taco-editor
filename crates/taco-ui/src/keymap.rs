//! Keymaps: which key does which action where.
//!
//! A binding names an action and, optionally, the key context it applies in. Elements declare
//! their context (`"Tree"`, `"Input"`) and the handlers of the actions they know. A key press
//! is looked up against the contexts on the focus path, deepest first, and the action goes to
//! the nearest element on the path that handles it (Chain of Responsibility).

use crate::input::Keystroke;

#[derive(Clone, Debug)]
pub struct Binding {
    pub keystroke: Keystroke,
    pub action: &'static str,
    /// The key context this binding is limited to; `None` binds everywhere.
    pub context: Option<&'static str>,
}

#[derive(Clone, Debug, Default)]
pub struct Keymap {
    bindings: Vec<Binding>,
}

impl Keymap {
    pub fn new() -> Keymap {
        Keymap::default()
    }

    /// Binds `keys` (see [`Keystroke::parse`]) to `action` in `context`. A later binding wins
    /// over an earlier one for the same keys and context. Panics on a keystroke that does not
    /// parse: that is a typo in the program.
    pub fn bind(&mut self, keys: &str, action: &'static str, context: Option<&'static str>) -> &mut Keymap {
        let keystroke = Keystroke::parse(keys).unwrap_or_else(|e| panic!("keymap: {e}"));
        self.bindings.push(Binding { keystroke, action, context });
        self
    }

    pub fn extend(&mut self, other: &Keymap) {
        self.bindings.extend(other.bindings.iter().cloned());
    }

    pub fn bindings(&self) -> &[Binding] {
        &self.bindings
    }

    /// Actions bound to `keystroke` given the contexts on the focus path (root first), the most
    /// specific first: a binding for a deeper context beats one for a shallower context, which
    /// beats an unscoped one.
    pub fn resolve(&self, keystroke: &Keystroke, contexts: &[&str]) -> Vec<&'static str> {
        let mut found: Vec<(i32, usize, &'static str)> = Vec::new();
        for (order, b) in self.bindings.iter().enumerate() {
            if b.keystroke != *keystroke {
                continue;
            }
            let depth = match b.context {
                None => -1,
                Some(c) => match contexts.iter().rposition(|x| *x == c) {
                    Some(d) => d as i32,
                    None => continue,
                },
            };
            found.push((depth, order, b.action));
        }
        found.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
        let mut actions: Vec<&'static str> = Vec::new();
        for (_, _, a) in found {
            if !actions.contains(&a) {
                actions.push(a);
            }
        }
        actions
    }

    /// The keys bound to an action in a context, for showing in menus.
    pub fn keys_for(&self, action: &str) -> Option<String> {
        self.bindings.iter().rev().find(|b| b.action == action).map(|b| b.keystroke.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ks(s: &str) -> Keystroke {
        Keystroke::parse(s).unwrap()
    }

    #[test]
    fn deeper_context_wins_and_unscoped_comes_last() {
        let mut m = Keymap::new();
        m.bind("enter", "global::enter", None);
        m.bind("enter", "list::open", Some("List"));
        m.bind("enter", "menu::pick", Some("Menu"));
        // Focus is in a Menu that sits inside a List.
        assert_eq!(m.resolve(&ks("enter"), &["App", "List", "Menu"]), ["menu::pick", "list::open", "global::enter"]);
        assert_eq!(m.resolve(&ks("enter"), &["App", "Menu", "List"]), ["list::open", "menu::pick", "global::enter"]);
        assert_eq!(m.resolve(&ks("enter"), &["App"]), ["global::enter"]);
    }

    #[test]
    fn a_later_binding_for_the_same_context_wins() {
        let mut m = Keymap::new();
        m.bind("ctrl-p", "palette::open", Some("App"));
        m.bind("ctrl-p", "print", Some("App"));
        assert_eq!(m.resolve(&ks("ctrl-p"), &["App"]), ["print", "palette::open"]);
    }

    #[test]
    fn other_keys_do_not_match() {
        let mut m = Keymap::new();
        m.bind("ctrl-p", "palette::open", None);
        assert!(m.resolve(&ks("p"), &[]).is_empty());
    }
}
