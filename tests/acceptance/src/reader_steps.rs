//! The steps of `screen_readers.feature`: what a screen reader sees of the editor and the moves
//! it makes. A move is computed from the accessibility tree the way the Windows and Android
//! adapters do (`taco_automation::reader`) and the request it ends in goes to the application,
//! so the same scenario runs headless, behind the endpoint, in the Windows VM and on the tablet.
//!
//! | Step | Meaning |
//! |------|---------|
//! | `When the screen reader moves to the next line` | next or previous, character, word or line; remembers what it says |
//! | `When the screen reader selects the next word` | the same move with the anchor kept, like Shift held |
//! | `When the screen reader activates the list box option containing "x"` | the accessibility action `click`, as a double tap in TalkBack |
//! | `When I note the live regions` | remembers every live region and its text |
//! | `Then the screen reader says "text"` | what the last move read, without its line break |
//! | `Then the screen reader cannot move to the previous character` | the start or the end of the text |
//! | `Then the multiline text input "x" has 4 text runs` / `has the text "..."` | the runs, one per line |
//! | `Then the multiline text input "x" has the description "..."` | or `containing` |
//! | `Then the multiline text input "x" offers the action "set_text_selection"` | actions in the tree |
//! | `Then the caret of the multiline text input "x" is at column 4` | column in its line |
//! | `Then the selection of the multiline text input "x" is 0 to 3` | chars of the text |
//! | `Then no live region has changed since I noted them` | the caret moving is not announced |
//! | `Then the live region "Announcements" contains "x"` | what is spoken |
//! | `Then every node that can be operated has a name` | the tree audit for controls |
//! | `Then the dialog "x" is modal` | |

use cucumber::step::{Collection, Context};
use futures::future::LocalBoxFuture;
use regex::Regex;
use taco_automation::protocol::NodeInfo;
use taco_automation::{ActionKind, Target, TreeSnapshot, Unit};

use crate::world::TacoWorld;

type Run = for<'a> fn(&'a mut TacoWorld, Context) -> LocalBoxFuture<'a, ()>;

struct Args(Vec<String>);

impl Args {
    fn of(ctx: &Context) -> Args {
        Args(ctx.matches.iter().skip(1).map(|(_, m)| m.replace("\\n", "\n").replace("\\\"", "\"")).collect())
    }
}

impl std::ops::Index<usize> for Args {
    type Output = str;
    fn index(&self, i: usize) -> &str {
        &self.0[i]
    }
}

macro_rules! step {
    ($name:ident, |$w:ident, $a:ident| $body:block) => {
        fn $name<'a>($w: &'a mut TacoWorld, ctx: Context) -> LocalBoxFuture<'a, ()> {
            Box::pin(async move {
                let $a = Args::of(&ctx);
                let _ = &$a;
                $body
            })
        }
    };
}

fn unit_of(word: &str) -> Unit {
    match word {
        "character" => Unit::Character,
        "word" => Unit::Word,
        _ => Unit::Line,
    }
}

/// The nodes under the node at `index`, in the tree's reading order.
fn under(tree: &TreeSnapshot, index: usize) -> Vec<&NodeInfo> {
    let depth = tree.nodes[index].depth;
    tree.nodes[index + 1..].iter().take_while(|n| n.depth > depth).collect()
}

fn index_of(tree: &TreeSnapshot, role: &str, label: &str) -> Option<usize> {
    tree.nodes.iter().position(|n| TreeSnapshot::same_role(&n.role, role) && n.label.as_deref() == Some(label))
}

fn live_regions(tree: &TreeSnapshot) -> Vec<(String, String)> {
    tree.nodes
        .iter()
        .filter(|n| n.live.is_some())
        .map(|n| (n.label.clone().unwrap_or_default(), n.value.clone().unwrap_or_default()))
        .collect()
}

step!(moves, |w, a| {
    let unit = unit_of(&a[1]);
    let forward = &a[0] == "next";
    let moved = w.driver().traverse(unit, forward, false).unwrap_or_else(|e| {
        let tree = w.tree();
        panic!("the screen reader cannot move to the {} {}: {e}\n{}", &a[0], &a[1], tree.dump())
    });
    w.spoken = Some(moved.spoken);
});

step!(selects, |w, a| {
    let moved = w.driver().traverse(unit_of(&a[1]), &a[0] == "next", true).expect("the selection moves");
    w.spoken = Some(moved.spoken);
});

step!(cannot_move, |w, a| {
    let r = w.driver().traverse(unit_of(&a[1]), &a[0] == "next", false);
    assert!(r.is_err(), "the screen reader moved to the {} {}: {r:?}", &a[0], &a[1]);
});

step!(activates_containing, |w, a| {
    let id = w.eventually(&format!("a {} containing {:?}", &a[0], &a[1]), |t| {
        t.by_role(&a[0]).iter().find(|n| n.label.as_deref().is_some_and(|l| l.contains(&a[1]))).map(|n| n.id.clone())
    });
    w.driver().act(&Target::id(id), ActionKind::Activate).expect("activate");
});

step!(note_live, |w, a| {
    let tree = w.tree();
    w.live_note = Some(live_regions(&tree));
});

step!(says, |w, a| {
    let said = w.spoken.clone().expect("a step must move the screen reader first");
    assert_eq!(said.trim_end_matches(['\r', '\n']), a[0].trim_end_matches(['\r', '\n']), "what the screen reader said");
});

step!(run_count, |w, a| {
    let want: usize = a[2].parse().expect("a number");
    w.eventually(&format!("the {} {:?} to have {want} text runs", &a[0], &a[1]), |t| {
        let i = index_of(t, &a[0], &a[1])?;
        (under(t, i).iter().filter(|n| n.role == "TextRun").count() == want).then_some(())
    });
});

step!(has_text, |w, a| {
    w.eventually(&format!("the {} {:?} to have the text {:?}", &a[0], &a[1], &a[2]), |t| {
        t.find(&a[0], &a[1]).filter(|n| n.text.as_deref() == Some(&a[2])).map(|_| ())
    });
});

step!(has_description, |w, a| {
    w.eventually(&format!("the {} {:?} to have the description {:?}", &a[0], &a[1], &a[2]), |t| {
        t.find(&a[0], &a[1]).filter(|n| n.description.as_deref() == Some(&a[2])).map(|_| ())
    });
});

step!(description_contains, |w, a| {
    w.eventually(&format!("the {} {:?} to have a description containing {:?}", &a[0], &a[1], &a[2]), |t| {
        t.find(&a[0], &a[1]).filter(|n| n.description.as_deref().is_some_and(|d| d.contains(&a[2]))).map(|_| ())
    });
});

step!(offers_action, |w, a| {
    w.eventually(&format!("the {} {:?} to offer {:?}", &a[0], &a[1], &a[2]), |t| {
        t.find(&a[0], &a[1]).filter(|n| n.actions.iter().any(|x| x == &a[2])).map(|_| ())
    });
});

step!(offers_action_containing, |w, a| {
    w.eventually(&format!("a {} containing {:?} to offer {:?}", &a[0], &a[1], &a[2]), |t| {
        t.by_role(&a[0])
            .iter()
            .find(|n| n.label.as_deref().is_some_and(|l| l.contains(&a[1])) && n.actions.iter().any(|x| x == &a[2]))
            .map(|_| ())
    });
});

step!(caret_column, |w, a| {
    let want: usize = a[2].parse().expect("a number");
    w.eventually(&format!("the caret of the {} {:?} to be at column {want}", &a[0], &a[1]), |t| {
        t.find(&a[0], &a[1]).filter(|n| n.column == Some(want)).map(|_| ())
    });
});

step!(selection_is, |w, a| {
    let want = [a[2].parse::<usize>().expect("a number"), a[3].parse::<usize>().expect("a number")];
    w.eventually(&format!("the selection of the {} {:?} to be {want:?}", &a[0], &a[1]), |t| {
        t.find(&a[0], &a[1]).filter(|n| n.selection == Some(want)).map(|_| ())
    });
});

step!(live_unchanged, |w, a| {
    let before = w.live_note.clone().expect("a step must note the live regions first");
    let now = live_regions(&w.tree());
    assert_eq!(before, now, "a live region changed, so a screen reader would have spoken");
});

step!(live_contains, |w, a| {
    w.eventually(&format!("the live region {:?} to contain {:?}", &a[0], &a[1]), |t| {
        t.nodes
            .iter()
            .find(|n| {
                n.live.is_some()
                    && n.label.as_deref() == Some(&a[0])
                    && n.value.as_deref().is_some_and(|v| v.contains(&a[1]))
            })
            .map(|_| ())
    });
});

step!(operable_have_names, |w, a| {
    let tree = w.tree();
    let nameless: Vec<String> = tree
        .nodes
        .iter()
        .filter(|n| n.role != "TextRun" && !n.actions.is_empty())
        .filter(|n| n.label.as_deref().is_none_or(str::is_empty) && n.value.is_none() && n.text.is_none())
        .map(|n| format!("{} [{}] with the actions {:?}", n.role, n.id, n.actions))
        .collect();
    assert!(nameless.is_empty(), "controls without a name:\n{}\n{}", nameless.join("\n"), tree.dump());
});

step!(dialog_modal, |w, a| {
    w.eventually(&format!("the dialog {:?} to be modal", &a[0]), |t| {
        t.find("dialog", &a[0]).filter(|n| n.modal).map(|_| ())
    });
});

/// The screen reader steps, added to the library's collection.
pub fn add(mut c: Collection<TacoWorld>) -> Collection<TacoWorld> {
    let re = |p: &str| Regex::new(p).unwrap_or_else(|e| panic!("{p}: {e}"));
    let q = r#""((?:[^"\\]|\\.)*)""#;
    let units = "(next|previous) (character|word|line)";
    let actions: Vec<(String, Run)> = vec![
        (format!("^the screen reader moves to the {units}$"), moves),
        (format!("^the screen reader selects the {units}$"), selects),
        (format!(r#"^the screen reader activates the (.+?) containing {q}$"#), activates_containing),
        ("^I note the live regions$".to_owned(), note_live),
    ];
    for (pattern, run) in actions {
        c = c.given(None, re(&pattern), run).when(None, re(&pattern), run);
    }
    let checks: Vec<(String, Run)> = vec![
        (format!("^the screen reader cannot move to the {units}$"), cannot_move),
        (format!("^the screen reader says {q}$"), says),
        (format!(r#"^the (.+?) {q} has (\d+) text runs$"#), run_count),
        (format!(r#"^the (.+?) {q} has the text {q}$"#), has_text),
        (format!(r#"^the (.+?) {q} has the description {q}$"#), has_description),
        (format!(r#"^the (.+?) {q} has a description containing {q}$"#), description_contains),
        (format!(r#"^the (.+?) {q} offers the action {q}$"#), offers_action),
        (format!(r#"^a (.+?) containing {q} offers the action {q}$"#), offers_action_containing),
        (format!(r#"^the caret of the (.+?) {q} is at column (\d+)$"#), caret_column),
        (format!(r#"^the selection of the (.+?) {q} is (\d+) to (\d+)$"#), selection_is),
        ("^no live region has changed since I noted them$".to_owned(), live_unchanged),
        (format!(r#"^the live region {q} contains {q}$"#), live_contains),
        ("^every node that can be operated has a name$".to_owned(), operable_have_names),
        (format!(r#"^the dialog {q} is modal$"#), dialog_modal),
    ];
    for (pattern, run) in checks {
        c = c.then(None, re(&pattern), run);
    }
    c
}
