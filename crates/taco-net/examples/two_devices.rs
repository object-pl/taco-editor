//! Two devices pair with a code, then exchange signed messages. A removed device is refused.
//!
//! On the first device (creates the group, prints its recovery code once, a pairing code and a
//! QR code, serves):
//!
//!     cargo run -p taco-net --example two_devices -- introduce DIR1
//!
//! On the second device (consumes the code, saves the group):
//!
//!     cargo run -p taco-net --example two_devices -- join DIR2 'taco-pair:1:...'
//!     cargo run -p taco-net --example two_devices -- send DIR2 "hello"
//!
//! The first device reads commands from stdin while it runs: `remove` asks for the recovery code
//! and removes the last device that joined, `list` shows the members. After `remove`, `send` on
//! the second device is refused. The example reads the code as a plain line; `taco-node` and
//! the editor do not echo it.
//!
//! Options of `introduce`: `--relay none` (default, direct connections on the LAN),
//! `--relay public` (the iroh relays) or `--relay https://relay.example.com`.
//! Key files in DIR are plain hex for the sake of the example; a real device keeps them in the
//! platform keystore.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use taco_identity::{DeviceId, DeviceKey, GroupState, Pairing, PairingOffer, RecoveryCode};
use taco_net::join::{PAIR_ALPN, PairingService, join, unix_now};
use taco_net::messages::{MESSAGE_ALPN, MessageClient, MessageService};
use taco_net::{Auto, Compressed, Logged, Membership, NetConfig, NetError, Node, PeerAddr, Reconnecting, RelayChoice};
use tokio::io::{AsyncBufReadExt, BufReader};

type Failure = Box<dyn std::error::Error>;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Result<[u8; 32], Failure> {
    let text = text.trim();
    if text.len() != 64 {
        return Err("key file is not 64 hex characters".into());
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * i..2 * i + 2], 16)?;
    }
    Ok(out)
}

fn write_secret(path: &Path, text: &str) -> Result<(), Failure> {
    fs::write(path, text)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

struct Saved {
    dir: PathBuf,
    device: DeviceKey,
    state: GroupState,
}

impl Saved {
    fn load(dir: &Path) -> Result<Self, Failure> {
        Ok(Self {
            dir: dir.to_owned(),
            device: DeviceKey::from_secret_bytes(unhex(&fs::read_to_string(dir.join("device.key"))?)?),
            state: GroupState::from_bytes(&fs::read(dir.join("group.state"))?)?,
        })
    }

    fn save(&self) -> Result<(), Failure> {
        fs::create_dir_all(&self.dir)?;
        write_secret(&self.dir.join("device.key"), &hex(&self.device.secret_bytes()))?;
        fs::write(self.dir.join("group.state"), self.state.to_bytes()?)?;
        Ok(())
    }
}

fn parse_relay(args: &[String]) -> Result<RelayChoice, Failure> {
    match args.iter().position(|a| a == "--relay").map(|i| args.get(i + 1)) {
        None => Ok(RelayChoice::None),
        Some(Some(v)) if v == "none" => Ok(RelayChoice::None),
        Some(Some(v)) if v == "public" => Ok(RelayChoice::Public),
        Some(Some(url)) => Ok(RelayChoice::Own(vec![url.clone()])),
        Some(None) => Err("--relay needs a value".into()),
    }
}

async fn introduce(dir: &Path, relay: RelayChoice) -> Result<(), Failure> {
    let mut saved = match Saved::load(dir) {
        Ok(saved) => saved,
        Err(_) => {
            let device = DeviceKey::generate();
            let code = RecoveryCode::generate();
            let state = GroupState::create(&code.key(), &device, "first device", unix_now())?;
            let saved = Saved { dir: dir.to_owned(), device, state };
            saved.save()?;
            println!("created a new group {}", saved.state.group().short());
            println!("recovery code, shown once; it is needed to remove a device:\n\n  {}\n", code.to_text().as_str());
            saved
        }
    };
    let membership = Membership::new(saved.state.clone());
    let node = Node::bind(&saved.device, &NetConfig::default().with_relay(relay)).await?;
    let addr = node.addr().await;

    let pairing = Pairing::start(saved.state.group(), saved.device.id(), addr.to_hints(), unix_now(), 300);
    let code = pairing.offer().encode();
    println!("\nDevice {}  listening on {} address(es)", saved.device.id().short(), addr.direct.len());
    println!("Pairing code (valid 5 minutes, works once):\n\n{code}\n");
    println!("{}", pairing.offer().to_qr()?.to_terminal(true));

    let introducer = Arc::new(DeviceKey::from_secret_bytes(saved.device.secret_bytes()));
    let (pair_service, mut joined) = PairingService::new(introducer, membership.clone(), pairing);
    let (message_service, mut inbox) =
        MessageService::new(DeviceKey::from_secret_bytes(saved.device.secret_bytes()), membership.clone());
    let _server = node
        .serve(membership.clone())
        .open_service(PAIR_ALPN, pair_service)
        .service(MESSAGE_ALPN, Compressed(Logged::new("message", message_service)))
        .spawn();

    println!("Commands: remove, list. Ctrl-C quits.");
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut last_joined: Option<DeviceId> = None;
    let mut removing: Option<DeviceId> = None;
    loop {
        tokio::select! {
            Some(device) = joined.recv() => {
                println!("device {} joined", device.short());
                last_joined = Some(device);
                saved.state = membership.snapshot();
                saved.save()?;
            }
            Some((from, message)) = inbox.recv() => {
                println!("signed message from {}: {}", from.short(), String::from_utf8_lossy(&message.body));
            }
            line = lines.next_line() => {
                match line? {
                    None => { tokio::signal::ctrl_c().await.ok(); break; }
                    Some(text) if removing.is_some() => {
                        let target = removing.take().expect("checked");
                        match RecoveryCode::parse_for(&text, &saved.state.group()) {
                            Ok(key) => {
                                membership.update(|s| s.remove_with_code(&key, &[target], unix_now()))?;
                                saved.state = membership.snapshot();
                                saved.save()?;
                                println!("device {} removed", target.short());
                            }
                            Err(e) => println!("{e}"),
                        }
                    }
                    Some(cmd) if cmd.trim() == "list" => {
                        for member in membership.snapshot().members()? {
                            println!("  {}  {}", member.id.short(), member.name);
                        }
                    }
                    Some(cmd) if cmd.trim() == "remove" => match last_joined {
                        Some(target) => {
                            removing = Some(target);
                            println!("type the recovery code of the group:");
                        }
                        None => println!("no device has joined yet"),
                    },
                    Some(_) => println!("commands: remove, list"),
                }
            }
            _ = tokio::signal::ctrl_c() => break,
        }
    }
    node.close().await;
    Ok(())
}

async fn join_group(dir: &Path, code: &str, relay: RelayChoice) -> Result<(), Failure> {
    let offer = PairingOffer::decode(code)?;
    let device = DeviceKey::generate();
    let node = Node::bind(&device, &NetConfig::default().with_relay(relay)).await?;
    let transport = node.transport(PAIR_ALPN, Auto);
    let name = format!("device {}", device.id().short());
    let state = join(&transport, &offer, &device, &name).await?;
    Saved { dir: dir.to_owned(), device, state }.save()?;
    fs::write(dir.join("introducer.txt"), format!("{}\n{}\n", offer.introducer, offer.hints.join("\n")))?;
    println!("joined group {}; introducer is {}", offer.group.short(), offer.introducer.short());
    node.close().await;
    Ok(())
}

async fn send(dir: &Path, text: &str, relay: RelayChoice) -> Result<(), Failure> {
    let saved = Saved::load(dir)?;
    let file = fs::read_to_string(dir.join("introducer.txt"))?;
    let mut lines = file.lines();
    let id: DeviceId = lines.next().ok_or("empty introducer.txt")?.parse()?;
    let hints: Vec<String> = lines.map(str::to_owned).collect();
    let peer = PeerAddr::from_hints(id, &hints);

    let membership = Membership::new(saved.state.clone());
    let node = Node::bind(&saved.device, &NetConfig::default().with_relay(relay)).await?;
    let client = MessageClient::new(
        DeviceKey::from_secret_bytes(saved.device.secret_bytes()),
        Reconnecting::new(
            Compressed(Logged::new("message", node.transport(MESSAGE_ALPN, Auto))),
            3,
            Duration::from_millis(300),
        ),
        membership,
    );
    match client.send(&peer, text.as_bytes(), unix_now()).await {
        Ok(ack) => {
            println!("signed answer from {}: {}", id.short(), String::from_utf8_lossy(&ack.body));
            node.close().await;
            Ok(())
        }
        Err(NetError::Refused(why)) => {
            println!("refused by {}: {why}", id.short());
            node.close().await;
            std::process::exit(3);
        }
        Err(e) => Err(e.into()),
    }
}

#[tokio::main]
async fn main() -> Result<(), Failure> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["introduce", dir, ..] => introduce(Path::new(dir), parse_relay(&args)?).await,
        ["join", dir, code, ..] => join_group(Path::new(dir), code, parse_relay(&args)?).await,
        ["send", dir, text, ..] => send(Path::new(dir), text, parse_relay(&args)?).await,
        _ => {
            eprintln!("usage: two_devices introduce DIR [--relay none|public|URL]");
            eprintln!("       two_devices join DIR CODE");
            eprintln!("       two_devices send DIR TEXT");
            std::process::exit(2);
        }
    }
}
