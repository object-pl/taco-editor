//! The step library. Every step talks to the [`crate::driver::Driver`] through the world, so a
//! step is the same on every adapter. `Then` steps wait: they poll the tree until the
//! expectation holds or the wait time (`TACO_WAIT_SECONDS`, 10 by default) is over, then fail
//! with the whole tree.
//!
//! | Step | Meaning |
//! |------|---------|
//! | `Given the demo project is open` | starts the application on the demo project |
//! | `Given the demo project is open with the fake language server` | adds `src/lib.rs` and the scripted server of `taco-fake-lsp`, which answers completion, hover, definitions, references and diagnostics from the words of a file |
//! | `Given everything in the project is committed to git` | `git init` and a commit in the project folder (`@files`) |
//! | `When I open "src/main.rs" from the file tree` | clicks down the path, expanding folders |
//! | `When I click a list box option containing "x"` | by role and part of the label |
//! | `When I type "text"` / `I press "ctrl-s"` | text as a soft keyboard sends it / a key or chord |
//! | `When I click the tab "x"` / `I focus the tree "x"` | by role and label |
//! | `When the file "x" changes outside the editor to "text"` | writes into the project folder (`@files`) |
//! | `Then the tab "x" is shown` / `is not shown` | a node with that role and label exists |
//! | `Then the tab "x" is selected` / `is focused` / `is toggled on` | state of a node |
//! | `Then the multiline text input "x" has the value "text"` | the value, or `containing` |
//! | `Then the status line contains "text"` | the Status node's value |
//! | `Then there are 2 nodes with the role "tab"` | a count |
//! | `Then no button containing "x" is shown` | no node with that role has a label containing the text |
//! | `Then the project file "x" equals "text"` | the file on disk (`@files`) |
//! | `When I wait 2 seconds` | lets the application run, for checks that something does not happen (auto save of a conflicted file) |
//!
//! Inside quotes `\n` is a line break and `\"` is a quote.

use cucumber::step::{Collection, Context};
use futures::future::LocalBoxFuture;
use regex::Regex;
use taco_automation::{ActionKind, Target};

use crate::world::TacoWorld;

type Run = for<'a> fn(&'a mut TacoWorld, Context) -> LocalBoxFuture<'a, ()>;

/// The captured groups of a step, without the whole match.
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

step!(open_demo, |w, a| {
    w.open_demo_project();
});

step!(open_demo_with_server, |w, a| {
    w.fake_lsp = true;
    w.open_demo_project();
});

step!(open_demo_with_auto_save, |w, a| {
    w.auto_save = true;
    w.open_demo_project();
});

step!(commit_project, |w, a| {
    w.project.as_ref().expect("this step needs @files and a project folder").commit_everything();
});

step!(open_from_tree, |w, a| {
    let parts: Vec<&str> = a[0].split('/').collect();
    for (i, part) in parts.iter().enumerate() {
        let last = i + 1 == parts.len();
        let node = w.eventually(&format!("the tree item {part:?}"), |t| t.find("tree item", part).cloned());
        // A folder that is open stays open; clicking it again would close it.
        if !last && node.expanded == Some(true) {
            continue;
        }
        w.driver().act(&Target::find("tree item", *part), ActionKind::Click).expect("click the tree item");
    }
});

step!(type_text, |w, a| {
    w.driver().text(&a[0]).expect("type text");
});

step!(press, |w, a| {
    w.driver().key(&a[0]).expect("press keys");
});

step!(click, |w, a| {
    w.eventually(&format!("the {} {:?}", &a[0], &a[1]), |t| t.find(&a[0], &a[1]).map(|_| ()));
    w.driver().act(&Target::find(&a[0], &a[1]), ActionKind::Click).expect("click");
});

step!(click_containing, |w, a| {
    let id = w.eventually(&format!("a {} containing {:?}", &a[0], &a[1]), |t| {
        t.by_role(&a[0]).iter().find(|n| n.label.as_deref().is_some_and(|l| l.contains(&a[1]))).map(|n| n.id.clone())
    });
    w.driver().act(&Target::id(id), ActionKind::Click).expect("click");
});

step!(focus, |w, a| {
    w.eventually(&format!("the {} {:?}", &a[0], &a[1]), |t| t.find(&a[0], &a[1]).map(|_| ()));
    w.driver().act(&Target::find(&a[0], &a[1]), ActionKind::Focus).expect("focus");
});

step!(change_outside, |w, a| {
    let project = w.project.as_ref().expect("this step needs @files and a project folder");
    project.write(&a[0], &a[1]);
});

step!(remove_outside, |w, a| {
    let project = w.project.as_ref().expect("this step needs @files and a project folder");
    project.remove(&a[0]);
});

step!(shown, |w, a| {
    w.eventually(&format!("the {} {:?} to be shown", &a[0], &a[1]), |t| t.find(&a[0], &a[1]).map(|_| ()));
});

step!(not_shown, |w, a| {
    w.eventually(&format!("the {} {:?} to go", &a[0], &a[1]), |t| t.find(&a[0], &a[1]).is_none().then_some(()));
});

step!(is_selected, |w, a| {
    w.eventually(&format!("the {} {:?} to be selected", &a[0], &a[1]), |t| {
        t.find(&a[0], &a[1]).filter(|n| n.selected == Some(true)).map(|_| ())
    });
});

step!(is_focused, |w, a| {
    w.eventually(&format!("the {} {:?} to be focused", &a[0], &a[1]), |t| {
        t.find(&a[0], &a[1]).filter(|n| n.focused).map(|_| ())
    });
});

step!(is_toggled, |w, a| {
    let want = if &a[2] == "on" { "true" } else { "false" };
    w.eventually(&format!("the {} {:?} to be toggled {}", &a[0], &a[1], &a[2]), |t| {
        t.find(&a[0], &a[1]).filter(|n| n.toggled.as_deref() == Some(want)).map(|_| ())
    });
});

step!(has_value, |w, a| {
    w.eventually(&format!("the {} {:?} to have the value {:?}", &a[0], &a[1], &a[2]), |t| {
        t.find(&a[0], &a[1]).filter(|n| n.value.as_deref() == Some(&a[2])).map(|_| ())
    });
});

step!(value_contains, |w, a| {
    w.eventually(&format!("the {} {:?} to have a value containing {:?}", &a[0], &a[1], &a[2]), |t| {
        t.find(&a[0], &a[1]).filter(|n| n.value.as_deref().is_some_and(|v| v.contains(&a[2]))).map(|_| ())
    });
});

step!(status_contains, |w, a| {
    w.eventually(&format!("the status line to contain {:?}", &a[0]), |t| {
        t.by_role("status").iter().find(|n| n.value.as_deref().is_some_and(|v| v.contains(&a[0]))).map(|_| ())
    });
});

step!(status_lacks, |w, a| {
    w.eventually(&format!("the status line not to contain {:?}", &a[0]), |t| {
        t.by_role("status").iter().all(|n| !n.value.as_deref().unwrap_or("").contains(&a[0])).then_some(())
    });
});

step!(count_nodes, |w, a| {
    let want: usize = a[0].parse().expect("a number");
    w.eventually(&format!("{want} nodes with the role {:?}", &a[1]), |t| {
        (t.by_role(&a[1]).len() == want).then_some(())
    });
});

step!(first_label_starts, |w, a| {
    w.eventually(&format!("the first {} to start with {:?}", &a[0], &a[1]), |t| {
        t.by_role(&a[0]).first().filter(|n| n.label.as_deref().is_some_and(|l| l.starts_with(&a[1]))).map(|_| ())
    });
});

step!(some_label_contains, |w, a| {
    w.eventually(&format!("a {} whose label contains {:?}", &a[0], &a[1]), |t| {
        t.by_role(&a[0]).iter().find(|n| n.label.as_deref().is_some_and(|l| l.contains(&a[1]))).map(|_| ())
    });
});

step!(none_contains, |w, a| {
    w.eventually(&format!("no {} whose label contains {:?}", &a[0], &a[1]), |t| {
        t.by_role(&a[0]).iter().all(|n| !n.label.as_deref().is_some_and(|l| l.contains(&a[1]))).then_some(())
    });
});

step!(terminal_line, |w, a| {
    // The command line itself shows too; the output is a line that is only the text.
    w.eventually(&format!("the terminal to show the line {:?}", &a[0]), |t| {
        t.find("terminal", "Terminal")
            .filter(|n| n.value.as_deref().unwrap_or("").lines().any(|l| l.trim() == &a[0]))
            .map(|_| ())
    });
});

step!(file_equals, |w, a| {
    let want = a[1].to_owned();
    let path = a[0].to_owned();
    let mut last = None;
    let deadline = std::time::Instant::now() + w.settings.wait;
    loop {
        let got = w.project.as_ref().expect("this step needs @files and a project folder").read(&path);
        if got.as_deref() == Some(want.as_str()) {
            return;
        }
        last = got.or(last);
        if std::time::Instant::now() >= deadline {
            panic!("the project file {path:?} is {last:?}, expected {want:?}");
        }
        w.driver().wait(std::time::Duration::from_millis(50));
    }
});

step!(wait_seconds, |w, a| {
    let seconds: u64 = a[0].parse().expect("a number of seconds");
    let until = std::time::Instant::now() + std::time::Duration::from_secs(seconds);
    while std::time::Instant::now() < until {
        w.driver().wait(std::time::Duration::from_millis(50));
    }
});

step!(file_missing, |w, a| {
    let path = a[0].to_owned();
    let deadline = std::time::Instant::now() + w.settings.wait;
    while w.project.as_ref().expect("this step needs @files and a project folder").read(&path).is_some() {
        assert!(std::time::Instant::now() < deadline, "the project file {path:?} still exists");
        w.driver().wait(std::time::Duration::from_millis(50));
    }
});

step!(screenshot, |w, a| {
    if let Some(dir) = w.settings.report_dir.clone() {
        let png = w.driver().screenshot().unwrap_or_else(|e| panic!("screenshot: {e}"));
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join(format!("{}.png", slug(&a[0]))), png).expect("write the screenshot");
    }
});

pub fn slug(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect()
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|e| panic!("{pattern}: {e}"))
}

/// Every step definition. Actions are Given and When steps, assertions are Then steps, so `And`
/// reads naturally after either. A scenario step that matches none of these is skipped, which
/// is how `@pending` scenarios are listed and not run.
pub fn collection() -> Collection<TacoWorld> {
    let mut c = Collection::new()
        .given(None, re(r#"^the demo project is open$"#), open_demo as Run)
        .given(None, re(r#"^the demo project is open with the fake language server$"#), open_demo_with_server as Run)
        .given(None, re(r#"^the demo project is open with auto save on$"#), open_demo_with_auto_save as Run)
        .given(None, re(r#"^everything in the project is committed to git$"#), commit_project as Run);
    let actions: [(&str, Run); 8] = [
        (r#"^I open "((?:[^"\\]|\\.)*)" from the file tree$"#, open_from_tree),
        (r#"^I type "((?:[^"\\]|\\.)*)"$"#, type_text),
        (r#"^I press "((?:[^"\\]|\\.)*)"$"#, press),
        (r#"^I click the (.+?) "((?:[^"\\]|\\.)*)"$"#, click),
        (r#"^I click a (.+?) containing "((?:[^"\\]|\\.)*)"$"#, click_containing),
        (r#"^I focus the (.+?) "((?:[^"\\]|\\.)*)"$"#, focus),
        (r#"^the file "((?:[^"\\]|\\.)*)" changes outside the editor to "((?:[^"\\]|\\.)*)"$"#, change_outside),
        (r#"^the file "((?:[^"\\]|\\.)*)" is removed outside the editor$"#, remove_outside),
    ];
    for (pattern, run) in actions {
        c = c.given(None, re(pattern), run).when(None, re(pattern), run);
    }
    // After a Then step an "And" is a Then, so the step is defined for each keyword.
    let shot = re(r#"^I take a screenshot "((?:[^"\\]|\\.)*)"$"#);
    c = c.given(None, shot.clone(), screenshot as Run);
    c = c.when(None, shot.clone(), screenshot as Run);
    c = c.then(None, shot, screenshot as Run);
    c = c.when(None, re(r#"^I wait (\d+) seconds?$"#), wait_seconds as Run);
    let checks: [(&str, Run); 16] = [
        (r#"^the (.+?) "((?:[^"\\]|\\.)*)" is shown$"#, shown),
        (r#"^the (.+?) "((?:[^"\\]|\\.)*)" is not shown$"#, not_shown),
        (r#"^the (.+?) "((?:[^"\\]|\\.)*)" is selected$"#, is_selected),
        (r#"^the (.+?) "((?:[^"\\]|\\.)*)" is focused$"#, is_focused),
        (r#"^the (.+?) "((?:[^"\\]|\\.)*)" is toggled (on|off)$"#, is_toggled),
        (r#"^the (.+?) "((?:[^"\\]|\\.)*)" has the value "((?:[^"\\]|\\.)*)"$"#, has_value),
        (r#"^the (.+?) "((?:[^"\\]|\\.)*)" has a value containing "((?:[^"\\]|\\.)*)"$"#, value_contains),
        (r#"^the status line contains "((?:[^"\\]|\\.)*)"$"#, status_contains),
        (r#"^the status line does not contain "((?:[^"\\]|\\.)*)"$"#, status_lacks),
        (r#"^there (?:is|are) (\d+) nodes? with the role "((?:[^"\\]|\\.)*)"$"#, count_nodes),
        (r#"^the first (.+?) starts with "((?:[^"\\]|\\.)*)"$"#, first_label_starts),
        (r#"^a (.+?) containing "((?:[^"\\]|\\.)*)" is shown$"#, some_label_contains),
        (r#"^no (.+?) containing "((?:[^"\\]|\\.)*)" is shown$"#, none_contains),
        (r#"^the terminal shows the line "((?:[^"\\]|\\.)*)"$"#, terminal_line),
        (r#"^the project file "((?:[^"\\]|\\.)*)" equals "((?:[^"\\]|\\.)*)"$"#, file_equals),
        (r#"^the project file "((?:[^"\\]|\\.)*)" is missing$"#, file_missing),
    ];
    for (pattern, run) in checks {
        c = c.then(None, re(pattern), run);
    }
    crate::recovery_steps::add(crate::internet::add(crate::group_steps::add(crate::encrypted::add(
        crate::reader_steps::add(crate::agents::add(crate::tasks_steps::add(crate::browser_steps::add(
            crate::multi::add(c),
        )))),
    ))))
}
