//! `taco-node`: the node process. See `taco-node help`.

use std::process::ExitCode;

use taco_node_runner::cli::{Args, HELP, parse, run_headless};

fn main() -> ExitCode {
    let args = match parse(std::env::args().skip(1).collect()) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("taco-node: {e}\n\n{HELP}");
            return ExitCode::from(2);
        }
    };
    match execute(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("taco-node: {e}");
            ExitCode::FAILURE
        }
    }
}

fn execute(args: &Args) -> Result<(), String> {
    let io = |e: std::io::Error| e.to_string();
    match args.command.as_str() {
        "help" | "--help" | "-h" => {
            print!("{HELP}");
            Ok(())
        }
        "init" => {
            let id = args.group_dir()?.init(args.get("name").unwrap_or("first")).map_err(io)?;
            println!("group created, device id {id}");
            Ok(())
        }
        "device" => {
            let id = args.group_dir()?.new_device().map_err(io)?;
            println!("device id {id}");
            Ok(())
        }
        "id" => {
            println!("{}", args.group_dir()?.device_id().map_err(io)?);
            Ok(())
        }
        "enroll" => {
            let device = args.need("device")?.parse().map_err(|e: taco_identity::IdentityError| e.to_string())?;
            args.group_dir()?.enroll(device, args.get("name").unwrap_or("device")).map_err(io)?;
            println!("device enrolled; copy group.state from the group directory to the new device");
            Ok(())
        }
        "run" => run_headless(args),
        other => Err(format!("unknown command `{other}`; try `taco-node help`")),
    }
}
