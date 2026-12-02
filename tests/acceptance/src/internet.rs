//! Scenarios over the real internet (`tests/features/internet.feature`).
//!
//! They run only with `TACO_DRIVER=internet`, which no CI job sets, and need the environment of
//! `scripts/internet-check.sh` (a VPS with a node, a private git remote and its token). A step
//! runs one check of the script and keeps the `key=value` lines it prints; the `Then` steps read
//! them. The script does the work (`taco-node` processes here and on the VPS, a headless browser);
//! these steps only state what must have happened.
//!
//! | Step | Meaning |
//! |------|---------|
//! | `When I run the internet check "tasks relay"` | `scripts/internet-check.sh tasks relay` |
//! | `Then the result "key" is "value"` | the line `key=value` is there |
//! | `Then the result "key" is below N` / `at least N` | a number |

use std::process::{Command, Stdio};

use cucumber::step::Context;
use futures::future::LocalBoxFuture;

use crate::world::TacoWorld;

fn script() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../scripts/internet-check.sh")
}

fn run_check(w: &mut TacoWorld, ctx: Context) -> LocalBoxFuture<'_, ()> {
    Box::pin(async move {
        let args: Vec<String> = ctx.matches.iter().skip(1).map(|(_, m)| m.to_string()).collect();
        let words: Vec<&str> = args[0].split_whitespace().collect();
        let out = Command::new("bash")
            .arg(script())
            .args(&words)
            .stdin(Stdio::null())
            .stderr(Stdio::inherit())
            .output()
            .expect("run scripts/internet-check.sh (needs bash)");
        let text = String::from_utf8_lossy(&out.stdout);
        w.internet = text
            .lines()
            .filter_map(|l| l.split_once('='))
            .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
            .collect();
        assert!(out.status.success(), "the check `{}` failed; it printed:\n{text}", args[0]);
    })
}

fn result_is(w: &mut TacoWorld, ctx: Context) -> LocalBoxFuture<'_, ()> {
    Box::pin(async move {
        let args: Vec<String> = ctx.matches.iter().skip(1).map(|(_, m)| m.to_string()).collect();
        let got =
            w.internet.get(&args[0]).unwrap_or_else(|| panic!("the check printed no `{}`: {:?}", args[0], w.internet));
        assert_eq!(got, &args[1], "result `{}`", args[0]);
    })
}

fn number(w: &TacoWorld, key: &str) -> f64 {
    let text = w.internet.get(key).unwrap_or_else(|| panic!("the check printed no `{key}`: {:?}", w.internet));
    text.parse().unwrap_or_else(|_| panic!("`{key}` is `{text}`, not a number"))
}

fn result_below(w: &mut TacoWorld, ctx: Context) -> LocalBoxFuture<'_, ()> {
    Box::pin(async move {
        let args: Vec<String> = ctx.matches.iter().skip(1).map(|(_, m)| m.to_string()).collect();
        let (got, limit): (f64, f64) = (number(w, &args[0]), args[1].parse().expect("a number"));
        assert!(got < limit, "`{}` is {got}, the limit is {limit}", args[0]);
    })
}

fn result_at_least(w: &mut TacoWorld, ctx: Context) -> LocalBoxFuture<'_, ()> {
    Box::pin(async move {
        let args: Vec<String> = ctx.matches.iter().skip(1).map(|(_, m)| m.to_string()).collect();
        let (got, limit): (f64, f64) = (number(w, &args[0]), args[1].parse().expect("a number"));
        assert!(got >= limit, "`{}` is {got}, at least {limit} was expected", args[0]);
    })
}

/// The step definitions of the internet feature, added to the collection.
pub fn add(c: cucumber::step::Collection<TacoWorld>) -> cucumber::step::Collection<TacoWorld> {
    use regex::Regex;
    type Run = for<'a> fn(&'a mut TacoWorld, Context) -> LocalBoxFuture<'a, ()>;
    let re = |p: &str| Regex::new(p).unwrap_or_else(|e| panic!("{p}: {e}"));
    let steps: [(&str, Run); 4] = [
        (r#"^I run the internet check "([^"]*)"$"#, run_check),
        (r#"^the result "([^"]*)" is "([^"]*)"$"#, result_is),
        (r#"^the result "([^"]*)" is below (\d+(?:\.\d+)?)$"#, result_below),
        (r#"^the result "([^"]*)" is at least (\d+(?:\.\d+)?)$"#, result_at_least),
    ];
    let mut c = c;
    for (pattern, run) in steps {
        c = c.given(None, re(pattern), run).when(None, re(pattern), run).then(None, re(pattern), run);
    }
    c
}
