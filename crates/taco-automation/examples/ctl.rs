//! A command line client of the endpoint, for looking at a running Taco by hand.
//!
//!     TACO_AUTOMATION_ADDR=127.0.0.1:7878 TACO_AUTOMATION_TOKEN=... \
//!         cargo run -p taco-automation --example ctl -- tree|key <keys>|type <text>|click <role> <label>|status|shot <file.png>

use taco_automation::{ActionKind, Client, Target};

fn main() {
    let addr = std::env::var("TACO_AUTOMATION_ADDR").expect("TACO_AUTOMATION_ADDR");
    let token = std::env::var("TACO_AUTOMATION_TOKEN").unwrap_or_default();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut c = Client::connect(&addr, &token).expect("connect");
    let arg = |i: usize| args.get(i).unwrap_or_else(|| panic!("missing argument {i}")).as_str();
    match arg(0) {
        "tree" => print!("{}", c.tree().expect("tree").dump()),
        "key" => c.key(arg(1)).expect("key"),
        "type" => c.text(arg(1)).expect("type"),
        "click" => c.act(Target::find(arg(1), arg(2)), ActionKind::Click).expect("click"),
        "status" => {
            for e in c.status(0).expect("status").entries {
                println!("{}: {}", e.seq, e.text);
            }
        }
        "shot" => std::fs::write(arg(1), c.screenshot().expect("screenshot")).expect("write"),
        other => panic!("unknown command {other}"),
    }
}
