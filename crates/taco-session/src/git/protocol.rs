//! The parts of the git smart protocol the push needs: pkt-lines, the receive-pack
//! advertisement, the command list and the report-status answer.

use super::object::ObjectId;

pub const SERVICE: &str = "git-receive-pack";
pub const FETCH_SERVICE: &str = "git-upload-pack";

pub(crate) fn pkt(out: &mut Vec<u8>, data: &[u8]) {
    out.extend_from_slice(format!("{:04x}", data.len() + 4).as_bytes());
    out.extend_from_slice(data);
}

pub(crate) fn flush(out: &mut Vec<u8>) {
    out.extend_from_slice(b"0000");
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Pkt<'a> {
    Data(&'a [u8]),
    Flush,
}

/// Splits a buffer into pkt-lines. Delim and response-end packets do not occur in v0/v1.
pub(crate) fn parse_pkts(mut buf: &[u8]) -> Result<Vec<Pkt<'_>>, String> {
    let mut out = Vec::new();
    while !buf.is_empty() {
        if buf.len() < 4 {
            return Err("truncated pkt-line header".into());
        }
        let len = std::str::from_utf8(&buf[..4])
            .ok()
            .and_then(|s| usize::from_str_radix(s, 16).ok())
            .ok_or("bad pkt-line length")?;
        match len {
            0 => {
                out.push(Pkt::Flush);
                buf = &buf[4..];
            }
            1..=3 => return Err(format!("unexpected special pkt-line {len:04x}")),
            _ => {
                if buf.len() < len {
                    return Err("truncated pkt-line".into());
                }
                out.push(Pkt::Data(&buf[4..len]));
                buf = &buf[len..];
            }
        }
    }
    Ok(out)
}

/// What a server says before the push: its refs and its capabilities.
#[derive(Debug)]
pub struct Advertisement {
    pub refs: Vec<(String, ObjectId)>,
    pub capabilities: Vec<String>,
}

impl Advertisement {
    pub fn has(&self, capability: &str) -> bool {
        self.capabilities.iter().any(|c| c == capability)
    }

    pub fn find(&self, name: &str) -> Option<ObjectId> {
        self.refs.iter().find(|(n, _)| n == name).map(|(_, id)| *id)
    }
}

/// Parses the body of `GET info/refs?service=git-receive-pack`.
pub fn parse_advertisement(body: &[u8]) -> Result<Advertisement, String> {
    parse_advertisement_for(body, SERVICE)
}

/// Parses the body of `GET info/refs?service=<service>`.
pub fn parse_advertisement_for(body: &[u8], service: &str) -> Result<Advertisement, String> {
    let pkts = parse_pkts(body)?;
    let mut it = pkts.into_iter();
    match it.next() {
        Some(Pkt::Data(d)) if d.starts_with(format!("# service={service}").as_bytes()) => {}
        _ => return Err("not a smart HTTP advertisement (no service header)".into()),
    }
    if it.next() != Some(Pkt::Flush) {
        return Err("no flush after the service header".into());
    }
    let mut refs = Vec::new();
    let mut capabilities = Vec::new();
    let mut first = true;
    let mut terminated = false;
    for p in it {
        let data = match p {
            Pkt::Flush => {
                terminated = true;
                break;
            }
            Pkt::Data(d) => d,
        };
        let data = data.strip_suffix(b"\n").unwrap_or(data);
        if first && data.starts_with(b"version ") {
            continue;
        }
        let (line, caps) = match data.iter().position(|b| *b == 0) {
            Some(i) => (&data[..i], Some(&data[i + 1..])),
            None => (data, None),
        };
        if first {
            let caps = caps.ok_or("first ref line carries no capabilities")?;
            capabilities =
                String::from_utf8_lossy(caps).split(' ').filter(|s| !s.is_empty()).map(String::from).collect();
            first = false;
        }
        let line = std::str::from_utf8(line).map_err(|_| "ref line is not UTF-8")?;
        let (hex, name) = line.split_once(' ').ok_or("malformed ref line")?;
        let id = ObjectId::from_hex(hex).ok_or("malformed object id in the advertisement")?;
        if name.ends_with("^{}") {
            continue;
        }
        refs.push((name.to_string(), id));
    }
    if first {
        return Err("empty advertisement".into());
    }
    if !terminated {
        return Err("advertisement is not terminated by a flush".into());
    }
    Ok(Advertisement { refs, capabilities })
}

/// One command of a push: ref `name` from `old` to `new` (zero id for create and delete).
pub struct Command {
    pub name: String,
    pub old: ObjectId,
    pub new: ObjectId,
}

/// The request body without the pack: commands with capabilities on the first, then a flush.
pub fn encode_commands(commands: &[Command], capabilities: &[&str]) -> Vec<u8> {
    let mut out = Vec::new();
    for (i, c) in commands.iter().enumerate() {
        let mut line = format!("{} {} {}", c.old, c.new, c.name).into_bytes();
        if i == 0 {
            line.push(0);
            line.extend_from_slice(capabilities.join(" ").as_bytes());
        }
        line.push(b'\n');
        pkt(&mut out, &line);
    }
    flush(&mut out);
    out
}

/// The report-status answer, per line.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// `Ok(())` for `unpack ok`, the server's message otherwise.
    pub unpack: Option<Result<(), String>>,
    pub refs: Vec<(String, Result<(), String>)>,
}

pub fn parse_report(body: &[u8]) -> Result<Report, String> {
    let mut report = Report::default();
    let mut terminated = false;
    let mut lines: Vec<&[u8]> = Vec::new();
    for p in parse_pkts(body)? {
        match p {
            Pkt::Flush => {
                terminated = true;
                break;
            }
            // Not requested, but GitHub wraps the report in side-band 1 when the unpack fails.
            // Band 1 carries the report as nested pkt-lines, band 2 is progress, band 3 is fatal.
            Pkt::Data([1, inner @ ..]) => {
                for q in parse_pkts(inner)? {
                    if let Pkt::Data(d) = q {
                        lines.push(d);
                    }
                }
            }
            Pkt::Data([2, ..]) => {}
            Pkt::Data([3, msg @ ..]) => {
                return Err(format!("remote error: {}", String::from_utf8_lossy(msg).trim()));
            }
            Pkt::Data(d) => lines.push(d),
        }
    }
    for data in lines {
        let line = std::str::from_utf8(data).map_err(|_| "report line is not UTF-8")?.trim_end_matches('\n');
        if let Some(rest) = line.strip_prefix("unpack ") {
            report.unpack = Some(if rest == "ok" { Ok(()) } else { Err(rest.to_string()) });
        } else if let Some(name) = line.strip_prefix("ok ") {
            report.refs.push((name.to_string(), Ok(())));
        } else if let Some(rest) = line.strip_prefix("ng ") {
            let (name, reason) = rest.split_once(' ').unwrap_or((rest, ""));
            report.refs.push((name.to_string(), Err(reason.to_string())));
        } else {
            return Err(format!("unexpected line in the push report: {line:?}"));
        }
    }
    if !terminated {
        return Err("push report is not terminated by a flush".into());
    }
    Ok(report)
}

/// Judges the whole push. Success needs `unpack ok`, an `ok` for every command and no `ng`
/// at all. GitHub reports `ok` for a ref it rolled back in an atomic push, so a per-ref `ok`
/// next to an `ng` is not trusted: any `ng` fails everything.
pub fn judge(report: &Report, commands: &[Command]) -> Result<(), String> {
    match &report.unpack {
        Some(Ok(())) => {}
        Some(Err(e)) => return Err(format!("unpack failed: {e}")),
        None => return Err("the push report has no unpack line".into()),
    }
    let ng: Vec<String> =
        report.refs.iter().filter_map(|(n, r)| r.as_ref().err().map(|why| format!("{n}: {why}"))).collect();
    if !ng.is_empty() {
        return Err(format!("ng {}", ng.join("; ")));
    }
    for c in commands {
        if !report.refs.iter().any(|(n, r)| *n == c.name && r.is_ok()) {
            return Err(format!("no ok line for {}", c.name));
        }
    }
    Ok(())
}

/// The request body of a v0 fetch over stateless HTTP: wants, a flush, haves and `done`.
/// No multi_ack and no side-band, so the answer is `NAK` or one `ACK` and then the raw pack.
pub fn encode_fetch(wants: &[ObjectId], haves: &[ObjectId]) -> Vec<u8> {
    let mut out = Vec::new();
    for (i, w) in wants.iter().enumerate() {
        let mut line = format!("want {w}");
        if i == 0 {
            line.push_str(" ofs-delta agent=taco-session");
        }
        line.push('\n');
        pkt(&mut out, line.as_bytes());
    }
    flush(&mut out);
    for h in haves {
        pkt(&mut out, format!("have {h}\n").as_bytes());
    }
    pkt(&mut out, b"done\n");
    out
}

/// Splits the answer to a fetch into its pack: skips `NAK` and `ACK` lines, fails on `ERR`.
pub fn fetch_pack_of(mut body: &[u8]) -> Result<&[u8], String> {
    loop {
        if body.starts_with(b"PACK") {
            return Ok(body);
        }
        if body.len() < 4 {
            return Err("the answer holds no pack".into());
        }
        let len = std::str::from_utf8(&body[..4])
            .ok()
            .and_then(|s| usize::from_str_radix(s, 16).ok())
            .ok_or("bad pkt-line length in the fetch answer")?;
        if len < 4 || body.len() < len {
            return Err("truncated fetch answer".into());
        }
        let line = &body[4..len];
        if line.starts_with(b"ERR ") {
            return Err(format!("remote error: {}", String::from_utf8_lossy(&line[4..]).trim()));
        }
        if !(line.starts_with(b"NAK") || line.starts_with(b"ACK")) {
            return Err(format!("unexpected line in the fetch answer: {:?}", String::from_utf8_lossy(line).trim()));
        }
        body = &body[len..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pk(s: &str) -> Vec<u8> {
        let mut v = Vec::new();
        pkt(&mut v, s.as_bytes());
        v
    }

    #[test]
    fn advertisement() {
        let mut b = pk("# service=git-receive-pack\n");
        flush(&mut b);
        b.extend(pk(
            "1111111111111111111111111111111111111111 refs/heads/main\0report-status atomic delete-refs agent=git/2\n",
        ));
        b.extend(pk("2222222222222222222222222222222222222222 refs/taco/g/lease\n"));
        flush(&mut b);
        let a = parse_advertisement(&b).unwrap();
        assert!(a.has("atomic") && a.has("report-status") && !a.has("push-options"));
        assert_eq!(a.refs.len(), 2);
        assert_eq!(a.find("refs/taco/g/lease").unwrap().to_hex(), "2".repeat(40));
    }

    #[test]
    fn empty_repository_advertisement() {
        let mut b = pk("# service=git-receive-pack\n");
        flush(&mut b);
        b.extend(pk(&format!("{} capabilities^{{}}\0report-status atomic\n", "0".repeat(40))));
        flush(&mut b);
        let a = parse_advertisement(&b).unwrap();
        assert!(a.refs.is_empty() && a.has("atomic"));
    }

    #[test]
    fn dumb_server_is_refused() {
        assert!(parse_advertisement(b"1111111111111111111111111111111111111111\trefs/heads/main\n").is_err());
        assert!(parse_advertisement(b"").is_err());
    }

    fn commands() -> Vec<Command> {
        ["refs/taco/g/lease", "refs/taco/g/wip"]
            .iter()
            .map(|n| Command { name: n.to_string(), old: ObjectId::ZERO, new: ObjectId::ZERO })
            .collect()
    }

    #[test]
    fn github_ok_next_to_ng_is_a_failure() {
        // The answer GitHub gave in the ref test: ng for the stale ref, ok for the innocent one.
        let mut b = pk("unpack ok\n");
        b.extend(pk("ng refs/taco/g/lease cannot lock ref 'refs/taco/g/lease': is at e8dff37 but expected 9b361f9\n"));
        b.extend(pk("ok refs/taco/g/wip\n"));
        flush(&mut b);
        let r = parse_report(&b).unwrap();
        let err = judge(&r, &commands()).unwrap_err();
        assert!(err.contains("cannot lock ref"), "{err}");
    }

    #[test]
    fn all_ok_and_missing_lines() {
        let mut b = pk("unpack ok\n");
        b.extend(pk("ok refs/taco/g/lease\n"));
        b.extend(pk("ok refs/taco/g/wip\n"));
        flush(&mut b);
        assert!(judge(&parse_report(&b).unwrap(), &commands()).is_ok());

        let mut b = pk("unpack ok\n");
        b.extend(pk("ok refs/taco/g/lease\n"));
        flush(&mut b);
        assert!(judge(&parse_report(&b).unwrap(), &commands()).unwrap_err().contains("no ok line"));

        let mut b = pk("unpack index-pack abnormal exit\n");
        flush(&mut b);
        assert!(judge(&parse_report(&b).unwrap(), &commands()).unwrap_err().contains("unpack failed"));
    }

    #[test]
    fn sideband_wrapped_report_is_read() {
        let mut inner = pk("unpack index-pack failed\n");
        inner.extend(pk("ng refs/taco/g/lease unpacker error\n"));
        let mut outer = Vec::new();
        let mut band1 = vec![1u8];
        band1.extend(&inner);
        pkt(&mut outer, &band1);
        pkt(&mut outer, b"\x02Counting objects\n");
        flush(&mut outer);
        let r = parse_report(&outer).unwrap();
        assert_eq!(r.unpack, Some(Err("index-pack failed".to_string())));
        assert_eq!(r.refs.len(), 1);
        let mut fatal = Vec::new();
        pkt(&mut fatal, b"\x03denied\n");
        flush(&mut fatal);
        assert!(parse_report(&fatal).unwrap_err().contains("denied"));
    }

    #[test]
    fn report_without_flush_or_with_garbage_is_a_protocol_error() {
        assert!(parse_report(&pk("unpack ok\n")).is_err());
        let mut b = pk("what is this\n");
        flush(&mut b);
        assert!(parse_report(&b).is_err());
        assert!(parse_report(b"00").is_err());
    }

    #[test]
    fn commands_carry_capabilities_once() {
        let body = encode_commands(&commands(), &["report-status", "atomic"]);
        let text = String::from_utf8_lossy(&body);
        assert_eq!(text.matches("report-status").count(), 1);
        assert!(text.ends_with("0000"));
    }
}
