//! `taco-node`: the node process. See `taco-node help`.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use taco_exec::WorkKind;
use taco_net::RelayChoice;
use taco_node::caps::FormFactor;
use taco_node::score::BiddingProfile;
use taco_node_runner::groupdir::GroupDir;
use taco_node_runner::runner::{Announce, RunConfig, run};
use taco_policy::MachineSettings;

const HELP: &str = "\
taco-node: the node process of a Taco group

  taco-node init   --group-dir DIR [--name NAME]      create a group with this device as its first member
  taco-node device --group-dir DIR                    create only a device key and print its id
  taco-node enroll --group-dir DIR --device ID [--name NAME]
                                                      add a device (on the device that created the group),
                                                      then copy DIR/group.state to the new device
  taco-node id     --group-dir DIR                    print this device's id
  taco-node run    --group-dir DIR [options]          host the node

run options:
  --repo DIR              checkout that tasks run in (and the project of the session)
  --name NAME             name of this node in bids (default: the computer name)
  --bind IP:PORT          local address of the endpoint (default 0.0.0.0, random port)
  --relay none|public     relays to use (default public)
  --form-factor KIND      desktop, laptop, server or tablet (default laptop)
  --machine FILE          machine settings (default DIR/machine.toml if present)
  --gossip-ms N           gossip interval in milliseconds (default 1000)
  --session-remote URL    git remote for the session refs; needs --repo
                          (the token, if any, is read from TACO_SESSION_TOKEN)
  --announce \"CMD ARGS\"   announce one task (needs --repo); --kind build|test|format (default build),
                          --project NAME, --pin NODE, --expect N (nodes to wait for, default 2)
  --exit-when-done        leave when the announced task has ended

The peers are read from DIR/peers.txt (one line per peer: <device id> addr=IP:PORT) every two seconds.
`run` writes its own line to DIR/self.addr.
";

struct Args {
    command: String,
    flags: BTreeMap<String, String>,
    switches: Vec<String>,
}

fn parse(args: Vec<String>) -> Result<Args, String> {
    let mut iter = args.into_iter();
    let command = iter.next().unwrap_or_else(|| "help".into());
    let mut flags = BTreeMap::new();
    let mut switches = Vec::new();
    while let Some(arg) = iter.next() {
        let name = arg.strip_prefix("--").ok_or_else(|| format!("unexpected argument `{arg}`"))?;
        if name == "exit-when-done" {
            switches.push(name.to_owned());
        } else {
            let value = iter.next().ok_or_else(|| format!("`--{name}` needs a value"))?;
            flags.insert(name.to_owned(), value);
        }
    }
    Ok(Args { command, flags, switches })
}

impl Args {
    fn get(&self, name: &str) -> Option<&str> {
        self.flags.get(name).map(String::as_str)
    }

    fn need(&self, name: &str) -> Result<&str, String> {
        self.get(name).ok_or_else(|| format!("`--{name}` is required"))
    }

    fn group_dir(&self) -> Result<GroupDir, String> {
        Ok(GroupDir::new(self.need("group-dir")?))
    }
}

fn computer_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "node".into())
        .to_lowercase()
}

fn run_config(args: &Args) -> Result<RunConfig, String> {
    let group_dir = args.group_dir()?;
    let machine_path = args.get("machine").map(PathBuf::from).unwrap_or_else(|| group_dir.machine_settings_path());
    let machine = match std::fs::read_to_string(&machine_path) {
        Ok(text) => MachineSettings::from_toml(&text).map_err(|e| format!("{}: {e}", machine_path.display()))?,
        Err(_) if args.get("machine").is_none() => MachineSettings::default(),
        Err(e) => return Err(format!("{}: {e}", machine_path.display())),
    };
    let form_factor = match args.get("form-factor").unwrap_or("laptop") {
        "desktop" => FormFactor::Desktop,
        "laptop" => FormFactor::Laptop,
        "server" => FormFactor::Server,
        "tablet" => FormFactor::Tablet,
        other => return Err(format!("unknown form factor `{other}`")),
    };
    let relay = match args.get("relay").unwrap_or("public") {
        "none" => RelayChoice::None,
        "public" => RelayChoice::Public,
        other => return Err(format!("unknown relay choice `{other}`")),
    };
    let bind: Option<SocketAddr> =
        args.get("bind").map(|b| b.parse().map_err(|e| format!("--bind: {e}"))).transpose()?;
    let gossip_ms: u64 = args.get("gossip-ms").unwrap_or("1000").parse().map_err(|e| format!("--gossip-ms: {e}"))?;
    let repo = args.get("repo").map(PathBuf::from);

    let announce = match args.get("announce") {
        None => None,
        Some(command) => {
            let mut words = command.split_whitespace().map(str::to_owned);
            let program = words.next().ok_or("--announce needs a command")?;
            let project = args
                .get("project")
                .map(str::to_owned)
                .or_else(|| repo.as_ref().and_then(|r| r.file_name()).map(|n| n.to_string_lossy().into_owned()))
                .unwrap_or_else(|| "project".into());
            Some(Announce {
                program,
                args: words.collect(),
                kind: args.get("kind").unwrap_or("build").parse::<WorkKind>()?,
                project,
                pin: args.get("pin").map(str::to_owned),
                expect_members: args.get("expect").unwrap_or("2").parse().map_err(|e| format!("--expect: {e}"))?,
                profile: BiddingProfile::standard(),
            })
        }
    };
    if announce.is_some() && repo.is_none() {
        return Err("--announce needs --repo".into());
    }
    Ok(RunConfig {
        group_dir,
        repo,
        name: args.get("name").map(str::to_owned).unwrap_or_else(computer_name),
        bind,
        relay,
        form_factor,
        machine,
        gossip_interval: Duration::from_millis(gossip_ms),
        session_remote: args.get("session-remote").map(str::to_owned),
        session_token: std::env::var("TACO_SESSION_TOKEN").ok().filter(|t| !t.is_empty()),
        announce,
        exit_when_done: args.switches.iter().any(|s| s == "exit-when-done"),
    })
}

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
        "run" => {
            let config = run_config(args)?;
            let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().map_err(io)?;
            runtime
                .block_on(run(config, async {
                    let _ = tokio::signal::ctrl_c().await;
                }))
                .map_err(io)
                .and_then(|finished| match finished.and_then(|f| f.report) {
                    Some(report) if report.exit_code != 0 => {
                        Err(format!("the announced task exited with code {}", report.exit_code))
                    }
                    _ => Ok(()),
                })
        }
        other => Err(format!("unknown command `{other}`; try `taco-node help`")),
    }
}
