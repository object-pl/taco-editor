//! The endpoint against a small UI on the headless platform: a client thread sends requests, the
//! test thread plays the host loop and answers them between frames.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use taco_automation::host::Hosted;
use taco_automation::{ActionKind, Client, Config, Target};
use taco_platform::headless::{HeadlessPlatform, HeadlessWindow};
use taco_platform::{App, Context, UiShell};
use taco_ui::widgets::{ButtonKind, button};
use taco_ui::{Cx, Id, Theme, ThemeExt, Ui, div};

fn shell(pressed: Rc<Cell<u32>>) -> UiShell {
    let ui = Ui::new(Cx::new(Theme::dark()), taco_ui::Keymap::default(), "Test");
    UiShell::new(ui, move |cx| {
        let pressed = pressed.clone();
        div()
            .col()
            .p(8.0)
            .child(button(cx, Id::new("go"), "Go", ButtonKind::Primary, move |_| pressed.set(pressed.get() + 1)))
    })
}

/// Plays the host until the client thread is done.
fn run_host(app: &mut Hosted, done: &mpsc::Receiver<()>) {
    let (mut platform, mut window) = (HeadlessPlatform::default(), HeadlessWindow::default());
    let start = Instant::now();
    let deadline = start + Duration::from_secs(20);
    while done.try_recv().is_err() {
        assert!(Instant::now() < deadline, "the client did not finish");
        let now = start.elapsed().as_secs_f64();
        if app.needs_frame(now) {
            app.frame(&mut Context { platform: &mut platform, window: &mut window, now });
        } else {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

#[test]
fn a_client_reads_the_tree_and_clicks_a_button() {
    let pressed = Rc::new(Cell::new(0));
    let config = Config { addr: "127.0.0.1:0".into(), token: Some("test-token".into()) };
    let mut app = Hosted::new(shell(pressed.clone()), Some(config));
    let addr = app.server().expect("bound").addr().to_string();
    let (tx, done) = mpsc::channel();
    let client = std::thread::spawn(move || {
        let mut c = Client::connect(&addr, "test-token").unwrap();
        let hello = c.hello().unwrap();
        assert_eq!(hello.program, "taco");
        let tree = c.tree().unwrap();
        assert!(tree.find("button", "Go").is_some(), "{}", tree.dump());
        c.act(Target::find("button", "Go"), ActionKind::Click).unwrap();
        // A node that is not there is an error answer, not a hang.
        let err = c.act(Target::find("button", "Nope"), ActionKind::Click).unwrap_err();
        assert!(err.0.contains("no node matches"), "{err}");
        let err = c.key("not-a-key-at-all-").unwrap_err();
        assert!(err.0.contains("key"), "{err}");
        tx.send(()).unwrap();
    });
    run_host(&mut app, &done);
    client.join().unwrap();
    assert_eq!(pressed.get(), 1);
}

#[test]
fn without_a_config_the_wrapper_is_a_passthrough() {
    let app = Hosted::new(shell(Rc::new(Cell::new(0))), None);
    assert!(app.server().is_none());
    assert!(!app.needs_frame(100.0) || app.shell().ui.needs_frame());
}

/// With the endpoint on and nothing asked, the host wakes the loop to look at the queue but runs
/// no frame. Each frame of a window with a long agent chat costs tens of milliseconds, so a frame
/// per look (every 30 ms) kept a real window near 90% of a core while it sat idle. A request
/// that arrives still gets its frame at the next look.
#[test]
fn an_idle_endpoint_wakes_the_loop_without_running_frames() {
    let config = Config { addr: "127.0.0.1:0".into(), token: Some("test-token".into()) };
    let mut app = Hosted::new(shell(Rc::new(Cell::new(0))), Some(config));
    let (mut platform, mut window) = (HeadlessPlatform::default(), HeadlessWindow::default());
    app.frame(&mut Context { platform: &mut platform, window: &mut window, now: 0.0 });
    let mut frames = 0;
    let mut now = 0.0;
    while now < 2.0 {
        now += 0.005;
        if app.needs_frame(now) {
            frames += 1;
            app.frame(&mut Context { platform: &mut platform, window: &mut window, now });
        }
        let next = app.next_frame_at().expect("the endpoint keeps a wake time");
        assert!(next > now, "the wake time {next} is not after {now}: the loop would spin");
        assert!(next <= now + 0.1, "the queue is looked at at least every 100 ms, next at {next}");
    }
    assert_eq!(frames, 0, "frames ran in 2 s with no request");

    let addr = app.server().expect("bound").addr().to_string();
    let client = std::thread::spawn(move || {
        let mut c = Client::connect(&addr, "test-token").unwrap();
        c.hello().unwrap().program
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    while !client.is_finished() {
        assert!(Instant::now() < deadline, "the request was not answered");
        now += 0.005;
        if app.needs_frame(now) {
            app.frame(&mut Context { platform: &mut platform, window: &mut window, now });
        } else {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    assert_eq!(client.join().unwrap(), "taco");
}
