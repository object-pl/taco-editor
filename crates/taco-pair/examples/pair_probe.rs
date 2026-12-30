//! The introducer of a pairing without an editor: the device checks use it to pair the tablet with a
//! group made on this machine.
//!
//!   cargo run -p taco-pair --example pair_probe -- --group-dir DIR --advertise IP [--name NAME] [--seconds 300]
//!
//! Creates the group in DIR when there is none, prints `code: taco-pair:...` and waits until a device
//! has joined (then prints `joined: NAME` and ends) or the code has run out.

use std::net::IpAddr;
use std::time::{Duration, Instant};

use taco_pair::identity::GroupDir;
use taco_pair::pair::PairHost;

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let get = |name: &str| args.windows(2).find(|w| w[0] == format!("--{name}")).map(|w| w[1].clone());
    let dir = GroupDir::new(get("group-dir").ok_or("--group-dir is required")?);
    let advertise: IpAddr =
        get("advertise").ok_or("--advertise is required")?.parse().map_err(|e| format!("--advertise: {e}"))?;
    let seconds: u64 = get("seconds").map_or(Ok(300), |s| s.parse().map_err(|e| format!("--seconds: {e}")))?;
    if !dir.has_group() {
        dir.create_group(&get("name").unwrap_or_else(|| "probe".to_owned())).map_err(|e| e.to_string())?;
    }
    let identity = dir.load().map_err(|e| e.to_string())?;
    let host = PairHost::start(&identity, advertise, 0, seconds).map_err(|e| e.to_string())?;
    println!("code: {}", host.code());
    let end = Instant::now() + Duration::from_secs(seconds);
    while Instant::now() < end {
        if let Some(joined) = host.joined() {
            println!("joined: {}", joined.name);
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Err("the code ran out".to_owned())
}
