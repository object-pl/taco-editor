//! The two steps that make the browser scenarios: a node that hosts a session, and a browser that
//! opens it through the relay. Everything else a browser scenario says (open a file, type, press
//! keys, look at the tree) is the library's steps, because the browser adapter answers the same
//! Driver port. Needs `TACO_DRIVER=browser`; see [`crate::browser::WebSettings`].

use cucumber::step::Context;
use futures::future::LocalBoxFuture;
use regex::Regex;

use crate::browser::{BrowserDriver, WebNode, WebSettings};
use crate::project::Project;
use crate::world::{Kind, TacoWorld};

type Run = for<'a> fn(&'a mut TacoWorld, Context) -> LocalBoxFuture<'a, ()>;

fn node_hosts_demo<'a>(w: &'a mut TacoWorld, _ctx: Context) -> LocalBoxFuture<'a, ()> {
    Box::pin(async move {
        assert_eq!(w.settings.kind, Kind::Browser, "this step needs TACO_DRIVER=browser");
        w.driver = None;
        w.web = None;
        let settings = WebSettings::from_env();
        // TACO_WEB_KEEP keeps the project folder too, so a failure can be looked at afterwards.
        let project = match std::env::var_os("TACO_WEB_KEEP") {
            Some(_) => {
                let dir = std::env::temp_dir().join("taco-web-kept-project");
                std::fs::create_dir_all(&dir).expect("a folder for the kept project");
                Project::demo_in(&dir)
            }
            None => Project::demo_in_temp(),
        };
        let node = WebNode::start(&settings, project.dir()).unwrap_or_else(|e| panic!("starting the node: {e}"));
        w.project = Some(project);
        w.web = Some(node);
    })
}

fn opened_in_browser<'a>(w: &'a mut TacoWorld, _ctx: Context) -> LocalBoxFuture<'a, ()> {
    Box::pin(async move {
        let settings = WebSettings::from_env();
        let node =
            w.web.as_ref().expect("a step must start the node first: Given a node hosts a session of the demo project");
        let driver = BrowserDriver::open(&settings, node).unwrap_or_else(|e| panic!("opening the page: {e}"));
        w.driver = Some(Box::new(driver));
        // The session is open when the project's files are in the tree.
        w.eventually("the file tree to list README.md", |t| t.find("tree item", "README.md").map(|_| ()));
    })
}

/// The browser steps, added to the library's collection.
pub fn add(c: cucumber::step::Collection<TacoWorld>) -> cucumber::step::Collection<TacoWorld> {
    let re = |p: &str| Regex::new(p).unwrap_or_else(|e| panic!("{p}: {e}"));
    let c = c.given(None, re(r"^a node hosts a session of the demo project$"), node_hosts_demo as Run);
    c.when(None, re(r"^the session is opened in a browser through the relay$"), opened_in_browser as Run)
}
