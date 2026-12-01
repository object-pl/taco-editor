//! `cargo test -p taco-acceptance` runs the Gherkin features with the driver `TACO_DRIVER`
//! names (headless by default). The harness is cucumber's own, so extra arguments after `--`
//! are cucumber's (`--name`, `--tags`).

fn main() {
    taco_acceptance::run();
}
