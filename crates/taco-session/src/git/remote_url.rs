//! Which remote URLs a session may talk to.
//!
//! A snapshot is the project's files as plain git objects, and the remote's token goes in an
//! `Authorization` header. Neither is encrypted by the session code, so the connection has to be:
//! `https://`, `ssh://` (or `user@host:path`), or a place on this machine. Plain `http://` is
//! allowed to a loopback address only (a local git server, an SSH tunnel's end, the tests).
//! Everything else is refused before a byte is sent: `http://` to another host, `git://`, `ftp://`,
//! and the `ext::` and `helper::` forms, which run a program (the URL of a task comes from another
//! device of the group, so it must not be able to choose a program).

use std::net::IpAddr;

/// `Ok` when `url` names a remote this machine may send snapshots and tokens to, else the reason
/// in a sentence for the user.
pub fn check_remote_url(url: &str) -> Result<(), String> {
    let url = url.trim();
    if url.is_empty() {
        return Err("the session remote is empty".into());
    }
    if let Some((scheme, rest)) = url.split_once("://") {
        return match scheme.to_ascii_lowercase().as_str() {
            "https" | "ssh" | "git+ssh" | "ssh+git" | "file" => Ok(()),
            "http" => {
                let host = host_of(rest);
                if is_loopback(&host) {
                    Ok(())
                } else {
                    Err(format!(
                        "refused: plain http:// to {host} sends the project's files and the token unencrypted; \
                         use https:// or ssh, or an SSH tunnel to a loopback address"
                    ))
                }
            }
            "git" => Err("refused: git:// is not encrypted; use https:// or ssh".into()),
            other => Err(format!("refused: the remote scheme `{other}://` is not one of https, ssh or file")),
        };
    }
    // `ext::command` and `helper::address` run a program or an unknown transport.
    if let Some((head, _)) = url.split_once("::")
        && !head.is_empty()
        && head.chars().all(|c| c.is_ascii_alphanumeric() || "-_+.".contains(c))
    {
        return Err(format!("refused: the transport helper `{head}::` is not allowed for a session remote"));
    }
    // `host:path` and `user@host:path` are SSH; `C:\dir` and paths are local.
    Ok(())
}

/// The host of the part after `http://`: no user info, no port, no brackets of an IPv6 literal.
fn host_of(rest: &str) -> String {
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(""),
        None => authority.rsplit_once(':').map_or(authority, |(h, _)| h),
    };
    host.to_ascii_lowercase()
}

fn is_loopback(host: &str) -> bool {
    let host = host.trim_end_matches('.');
    host == "localhost" || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypted_and_local_remotes_pass() {
        for ok in [
            "https://git.example.com/me/p.git",
            "HTTPS://git.example.com/me/p.git",
            "ssh://git@git.example.com/me/p.git",
            "git@git.example.com:me/p.git",
            "git.example.com:me/p.git",
            "/srv/git/p.git",
            "../p.git",
            r"C:\work\p.git",
            "file:///srv/git/p.git",
            "http://127.0.0.1:8080/repo.git",
            "http://127.9.9.9/repo.git",
            "http://localhost:3000/repo.git",
            "http://[::1]:3000/repo.git",
            "http://me:secret@localhost/repo.git",
        ] {
            assert!(check_remote_url(ok).is_ok(), "{ok}: {:?}", check_remote_url(ok));
        }
    }

    #[test]
    fn unencrypted_remotes_are_refused() {
        for bad in [
            "http://192.0.2.10/repo.git",
            "http://git.example.com/repo.git",
            "http://localhost.example.com/repo.git",
            "http://127.0.0.1.example.com/repo.git",
            "http://me@192.0.2.10:127/repo.git",
            "http://localhost@192.0.2.10/repo.git",
            "http://0.0.0.0:80/repo.git",
            "http://[2001:db8::1]/repo.git",
            "git://git.example.com/repo.git",
            "ftp://git.example.com/repo.git",
            "ext::sh -c touch% /tmp/x",
            "fd::3",
            "",
        ] {
            assert!(check_remote_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_message_names_the_way_out() {
        let msg = check_remote_url("http://192.0.2.10/repo.git").unwrap_err();
        assert!(msg.contains("192.0.2.10") && msg.contains("https") && msg.contains("tunnel"), "{msg}");
    }
}
