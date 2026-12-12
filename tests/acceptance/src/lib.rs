//! Acceptance tests of Taco: Gherkin features in `tests/features/` run against the editor
//! through the [`driver::Driver`] port.
//!
//! The runner is the `cucumber` crate (MIT OR Apache-2.0). Which scenarios run depends on the
//! driver: a scenario names the drivers it runs on with tags (`@headless`, `@windows`,
//! `@android`), `@files` needs a driver that can write the project folder, `@pending` scenarios
//! are listed and left out of the run because their steps are not defined yet. The driver is chosen by the
//! environment; see [`world::Settings`] and `docs/testing.md`.

pub mod agents;
pub mod browser;
pub mod browser_steps;
pub mod driver;
pub mod encrypted;
pub mod group_steps;
pub mod headless;
pub mod internet;
pub mod multi;
pub mod ports;
pub mod project;
pub mod reader_steps;
pub mod recovery_steps;
pub mod remote;
pub mod steps;
pub mod tasks_steps;
pub mod world;

use std::path::PathBuf;

use cucumber::{Cucumber, event, gherkin};
use futures::future::LocalBoxFuture;

use crate::world::{Settings, TacoWorld};

/// The tags of a scenario: its own, its rule's and its feature's.
fn tags_of(feature: &gherkin::Feature, rule: Option<&gherkin::Rule>, scenario: &gherkin::Scenario) -> Vec<String> {
    let mut tags = feature.tags.clone();
    if let Some(r) = rule {
        tags.extend(r.tags.iter().cloned());
    }
    tags.extend(scenario.tags.iter().cloned());
    tags
}

/// After a scenario: a screenshot of the final state, and the tree when it failed, in
/// `TACO_REPORT_DIR` when that is set.
fn after_scenario<'a>(
    feature: &'a gherkin::Feature,
    _rule: Option<&'a gherkin::Rule>,
    scenario: &'a gherkin::Scenario,
    finished: &'a event::ScenarioFinished,
    world: Option<&'a mut TacoWorld>,
) -> LocalBoxFuture<'a, ()> {
    Box::pin(async move {
        let Some(world) = world else { return };
        let Some(dir) = world.settings.report_dir.clone() else {
            world.driver = None;
            world.multi = None;
            world.nodes = None;
            world.web = None;
            *world.secure = Default::default();
            world.agents = None;
            return;
        };
        let name = format!("{}--{}", steps::slug(&feature.name), steps::slug(&scenario.name));
        let _ = std::fs::create_dir_all(&dir);
        if let Some(driver) = world.active_driver() {
            if let Ok(png) = driver.screenshot() {
                let _ = std::fs::write(dir.join(format!("{name}.png")), png);
            }
            if matches!(finished, event::ScenarioFinished::StepFailed(..))
                && let Ok(tree) = driver.tree()
            {
                let _ = std::fs::write(dir.join(format!("{name}.tree.txt")), tree.dump());
            }
        }
        world.nodes = None;
        world.driver = None;
        world.multi = None;
        *world.secure = Default::default();
        world.web = None;
        world.agents = None;
    })
}

/// The features folder: `TACO_FEATURES`, or `tests/features` of the repository.
pub fn features_dir() -> PathBuf {
    std::env::var_os("TACO_FEATURES")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("features"))
}

/// Prints the `@pending` scenarios. They are not run: a step without a definition fails in
/// cucumber, so they are listed here and left out of the run.
fn list_pending() {
    let Ok(entries) = std::fs::read_dir(features_dir()) else { return };
    let mut files: Vec<PathBuf> =
        entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "feature")).collect();
    files.sort();
    let mut n = 0;
    for path in files {
        let Ok(feature) = gherkin::Feature::parse_path(&path, gherkin::GherkinEnv::default()) else { continue };
        for scenario in &feature.scenarios {
            let tags: Vec<&String> = feature.tags.iter().chain(&scenario.tags).collect();
            if tags.iter().any(|t| *t == "pending") {
                n += 1;
                eprintln!("pending: {} / {}", feature.name, scenario.name);
            }
        }
    }
    eprintln!("acceptance: {n} pending scenarios listed, not run");
}

/// Runs the features that belong on the configured driver; panics when a step fails.
///
/// The run happens on a thread with a big stack: the main thread of a Windows executable has
/// 1 MiB, and the futures of cucumber and of the steps are large in a debug build.
pub fn run() {
    let runner = std::thread::Builder::new().name("acceptance".into()).stack_size(32 * 1024 * 1024).spawn(run_here);
    if runner.expect("start the acceptance thread").join().is_err() {
        std::process::exit(1);
    }
}

fn run_here() {
    let profile = Settings::from_env().profile();
    eprintln!("acceptance: driver {}", profile.name);
    let cucumber =
        Cucumber::new().steps(steps::collection()).max_concurrent_scenarios(1).after(after_scenario).fail_on_skipped();
    list_pending();
    futures::executor::block_on(cucumber.filter_run_and_exit(features_dir(), move |feature, rule, scenario| {
        let tags = tags_of(feature, rule, scenario);
        // `@unix_host` and `@windows_host` scenarios check what the system the tests run on does.
        let host_only = if cfg!(windows) { "unix_host" } else { "windows_host" };
        !tags.iter().any(|t| t == "pending" || t == host_only) && profile.runs(&tags)
    }));
}
