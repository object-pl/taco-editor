//! `taco-node`: the node process. See `taco-node help`.

use std::process::ExitCode;

use taco_node_runner::cli::{Args, HELP, parse, run_headless};
use taco_node_runner::secret_input;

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

fn switch(args: &Args, name: &str) -> bool {
    args.switches.iter().any(|s| s == name)
}

/// `taco-node group list` and `taco-node group remove NAME|ID [--only] [--yes] [--recovery-code-stdin]`.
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
            // The question and the code would read the same input: the answer would be a line of the
            // code, kept in a plain string.
            if switch(args, "recovery-code-stdin") && !switch(args, "yes") {
                return Err("--recovery-code-stdin reads standard input, where the question \"Type yes\" would \
                            read its answer too; give --yes with it"
                    .to_owned());
            }
            let plan = dir.plan_removal(query, switch(args, "only")).map_err(io)?;
            println!("These devices leave the group:");
            for (i, (id, name)) in plan.targets.iter().enumerate() {
                let why = if i == 0 { "" } else { "  (added only by a device that leaves)" };
                println!("  [x] {name}  {}{why}", id.short());
            }
            if plan.this_device_stays {
                println!(
                    "This device was added only by a device that leaves. It stays, and so do the devices it \
                     paired: a device leaves the group itself (Leave this group in the editor), or the recovery \
                     code removes it on another device."
                );
            }
            if !plan.added_since.is_empty() {
                println!("Added since the last list signed with the recovery code, and staying:");
                for (id, name) in &plan.added_since {
                    println!("  [ ] {name}  {}", id.short());
                }
                println!("If you do not know one of them, remove it as well.");
            }
            if let Some(behind) = &plan.behind {
                println!(
                    "{behind} A list signed now may miss devices added elsewhere since; start the node on this \
                     directory and let it reach the group first, or go on."
                );
            }
            println!(
                "They lose access to the sessions, the agents and the tasks of the group and to the address list \
                 on the remote. To come back a device pairs again."
            );
            if !switch(args, "yes") {
                print!("Type yes to remove them: ");
                use std::io::Write as _;
                let _ = std::io::stdout().flush();
                // Read past std's buffer of standard input, as the code after it is (secret_input).
                let answer = secret_input::read_line_stdin().map_err(io)?;
                if answer.trim() != "yes" {
                    return Err("nothing was removed".to_owned());
                }
            }
            let text = if switch(args, "recovery-code-stdin") {
                secret_input::read_code_stdin()
            } else {
                secret_input::read_hidden("Recovery code (12 words, not shown): ")
            }
            .map_err(io)?;
            let group = dir.read_state().map_err(io)?.group();
            let key = taco_identity::RecoveryCode::parse_for(&text, &group).map_err(|e| e.to_string())?;
            drop(text);
            let targets: Vec<_> = plan.targets.iter().map(|(id, _)| *id).collect();
            let removed = dir.remove_with(key, &targets).map_err(io)?;
            for (id, name) in removed.devices {
                println!("{name} ({}) is removed from the group", id.short());
            }
            Ok(())
        }
        _ => Err("use `taco-node group list` or `taco-node group remove NAME|ID`".to_owned()),
    }
}

/// `taco-node init`: the code is shown once on a terminal, or written to a new private file.
fn init(args: &Args) -> Result<(), String> {
    let io = |e: std::io::Error| e.to_string();
    let file = args.get("recovery-code-file").map(std::path::PathBuf::from);
    if file.is_none() && !secret_input::stdout_is_terminal() {
        return Err("the recovery code is shown only on a terminal, so that it stays out of logs and pipes; \
                    run init on a terminal or give --recovery-code-file FILE"
            .to_owned());
    }
    if let Some(path) = &file
        && (path.exists() || path.is_symlink())
    {
        return Err(format!("{} exists; the recovery code is written only to a new file", path.display()));
    }
    let dir = args.group_dir()?;
    // The file is made before the group: a file that cannot be made leaves no group behind.
    let mut opened = match &file {
        Some(path) => Some(secret_input::create_code_file(path).map_err(io)?),
        None => None,
    };
    let (id, code) = match dir.init_with_code(args.get("name").unwrap_or("first")) {
        Ok(made) => made,
        Err(e) => {
            if let (Some(path), Some(f)) = (&file, opened.take()) {
                drop(f);
                let _ = std::fs::remove_file(path);
            }
            return Err(e.to_string());
        }
    };
    println!("group created, device id {id}");
    match file {
        Some(path) => {
            let mut f = opened.take().ok_or("the code file is not open")?;
            secret_input::write_code(&mut f, &code).map_err(|e| {
                format!(
                    "the group is made, but the recovery code was not written to {}: {e}; create the group again",
                    path.display()
                )
            })?;
            println!(
                "The recovery code is in {}. Write the 12 words down, keep them away from the devices of the \
                 group, then delete the file. Only the code removes a device; it is shown nowhere else.",
                path.display()
            );
        }
        None => {
            println!(
                "Recovery code. Write the 12 words down and keep them away from the devices of the group. Only \
                 the code removes a device, and it is not shown again:\n"
            );
            print!("{}", secret_input::show(&code).as_str());
            println!();
        }
    }
    Ok(())
}

fn execute(args: &Args) -> Result<(), String> {
    let io = |e: std::io::Error| e.to_string();
    match args.command.as_str() {
        "help" | "--help" | "-h" => {
            print!("{HELP}");
            Ok(())
        }
        "--version" => {
            println!("taco-node {}", taco_node_runner::ipc::build_version());
            Ok(())
        }
        "init" => init(args),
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
