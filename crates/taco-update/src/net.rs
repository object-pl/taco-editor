//! The HTTP client of the update check: `ureq` with rustls and the bundled roots (so it works on Android, which has no
//! system OpenSSL), https only, with timeouts. It follows the redirect GitHub answers a release download with.

use std::io::{Read, Write};
use std::time::Duration;

use crate::download::Fetch;

pub struct UreqFetch {
    agent: ureq::Agent,
}

impl Default for UreqFetch {
    fn default() -> UreqFetch {
        UreqFetch::new()
    }
}

impl UreqFetch {
    pub fn new() -> UreqFetch {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            // A 404 or a 5xx is an answer to report, not an I/O error with the body lost.
            .http_status_as_error(false)
            // The whole transfer, an APK of some tens of MB over a slow line included.
            .timeout_global(Some(Duration::from_secs(900)))
            .timeout_connect(Some(Duration::from_secs(20)))
            // A redirect must not lead from https to plain http.
            .https_only(true)
            .user_agent(concat!("taco-update/", env!("CARGO_PKG_VERSION")))
            .build()
            .into();
        UreqFetch { agent }
    }
}

impl Fetch for UreqFetch {
    fn get(&self, url: &str, limit: u64, out: &mut dyn Write) -> Result<(), String> {
        let response = self.agent.get(url).call().map_err(|e| e.to_string())?;
        let status = response.status().as_u16();
        if status != 200 {
            return Err(format!("HTTP {status}"));
        }
        let mut body = response.into_body();
        let mut reader = body.as_reader();
        let mut buf = [0u8; 16 * 1024];
        let mut total = 0u64;
        loop {
            let n = reader.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                return Ok(());
            }
            total += n as u64;
            if total > limit {
                return Err(format!("more than {limit} bytes"));
            }
            out.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        }
    }
}
