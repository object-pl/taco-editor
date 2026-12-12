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

/// `taco-node group list` and `taco-node group remove NAME|ID [--yes]`.
fn group(args: &Args) -> Result<(), String> {
    let io = |e: std::io::Error| e.to_string();
    let dir = args.group_dir()?;
    match args.words.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["list"] => {
            for line in dir.member_lines().map_err(io)? {
                println!("{line}");
            }
            Ok(())
        }
        ["remove", query] => {
            let entry = dir.removable(query).map_err(io)?;
            println!(
                "Remove {} ({}) from the group? It loses access to the sessions, the agents and the tasks of the \
                 group and to the address list on the remote; a node running here closes its connections and gives \
                 the new list to the other devices. The group key is replaced in the same step and the other \
                 devices take the new one over by themselves. To come back it pairs again with a new code.",
                entry.name,
                entry.id.short()
            );
            if !args.switches.iter().any(|s| s == "yes") {
                print!("Type yes to remove it: ");
                use std::io::Write as _;
                let _ = std::io::stdout().flush();
                let mut answer = String::new();
                std::io::stdin().read_line(&mut answer).map_err(io)?;
                if answer.trim() != "yes" {
                    return Err("nothing was removed".to_owned());
                }
            }
            let removed = dir.remove(&entry.id.to_hex()).map_err(io)?;
            println!("{} ({}) is removed from the group", removed.name, removed.id.short());
            Ok(())
        }
        _ => Err("use `taco-node group list` or `taco-node group remove NAME|ID`".to_owned()),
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
        "group" => group(args),
        "run" => run_headless(args),
        other => Err(format!("unknown command `{other}`; try `taco-node help`")),
    }
}
