//! The adapter without a git binary: smart HTTP, receive-pack, written by hand.

use std::sync::Mutex;
use std::time::Duration;

use super::protocol::{self, Advertisement};
use super::{
    Auth, Fetched, GitSessionStore, Object, ObjectId, build_pack, check_remote_url, commands_for, find_conflict,
    parse_pack,
};
use crate::{RefUpdate, SessionStore, StoreError};

const CAPABILITIES: &[&str] = &["report-status", "atomic", "agent=taco-session"];

pub struct HttpStore {
    url: String,
    auth: Auth,
    agent: ureq::Agent,
    staged: Mutex<Vec<Object>>,
    /// Runs between the list of refs and the request for objects of a fetch, so a test can move
    /// a ref in that window.
    between_list_and_fetch: Option<Box<dyn Fn() + Send + Sync>>,
}

/// How often a fetch starts over when a ref moved between the list and the request.
const FETCH_ATTEMPTS: usize = 3;

fn unavailable(what: &str, e: impl std::fmt::Display) -> StoreError {
    StoreError::Unavailable(format!("{what}: {e}"))
}

impl HttpStore {
    /// `url` is the repository URL, for example `https://github.com/org/repo.git`.
    pub fn new(url: impl Into<String>, auth: Auth) -> Self {
        let url: String = url.into();
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(120)))
            // A redirect from an https remote must not lead to plain http.
            .https_only(url.to_ascii_lowercase().starts_with("https://"))
            .user_agent("taco-session/0")
            .build()
            .into();
        Self {
            url: url.trim_end_matches('/').to_string(),
            auth,
            agent,
            staged: Mutex::new(Vec::new()),
            between_list_and_fetch: None,
        }
    }

    /// Calls `hook` between the list of refs and the request for objects of every fetch.
    pub fn with_fetch_window_hook(mut self, hook: impl Fn() + Send + Sync + 'static) -> Self {
        self.between_list_and_fetch = Some(Box::new(hook));
        self
    }

    fn advertise(&self) -> Result<Advertisement, StoreError> {
        self.advertise_service(protocol::SERVICE)
    }

    fn advertise_service(&self, service: &str) -> Result<Advertisement, StoreError> {
        // Every request starts with an advertisement, so this is the one place that refuses.
        check_remote_url(&self.url).map_err(StoreError::Invalid)?;
        let url = format!("{}/info/refs?service={}", self.url, service);
        let mut req = self.agent.get(&url);
        if let Some(h) = self.auth.header() {
            req = req.header("Authorization", h);
        }
        let mut resp = req.call().map_err(|e| unavailable("advertisement request", e))?;
        let status = resp.status().as_u16();
        if status != 200 {
            return Err(StoreError::Unavailable(format!("advertisement: HTTP {status}")));
        }
        let content_type = resp.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
        if !content_type.starts_with(&format!("application/x-{service}-advertisement")) {
            return Err(StoreError::Unavailable(format!("advertisement: unexpected content type {content_type:?}")));
        }
        let body = resp
            .body_mut()
            .with_config()
            .limit(256 * 1024 * 1024)
            .read_to_vec()
            .map_err(|e| unavailable("advertisement body", e))?;
        protocol::parse_advertisement_for(&body, service).map_err(|e| unavailable("advertisement", e))
    }
}

impl GitSessionStore for HttpStore {
    fn stage(&self, objects: &[Object]) -> Result<(), StoreError> {
        self.staged.lock().expect("staged lock").extend(objects.iter().cloned());
        Ok(())
    }

    fn clear_staged(&self) {
        self.staged.lock().expect("staged lock").clear();
    }

    fn fetch(&self, refs: &[String], have: &[ObjectId]) -> Result<Fetched, StoreError> {
        // The protocol is stateless: the refs are listed in one request and the objects asked for
        // in another. A push in between makes upload-pack refuse the old tip ("not our ref").
        // That is a ref that moved, not a connection that failed: list again and ask again.
        for _ in 1..FETCH_ATTEMPTS {
            match self.fetch_once(refs, have) {
                Err(StoreError::Conflict(_)) => continue,
                other => return other,
            }
        }
        self.fetch_once(refs, have)
    }
}

impl HttpStore {
    fn fetch_once(&self, refs: &[String], have: &[ObjectId]) -> Result<Fetched, StoreError> {
        let advert = self.advertise_service(protocol::FETCH_SERVICE)?;
        let mut tips = Vec::new();
        for name in refs {
            let id = advert
                .find(name)
                .ok_or_else(|| StoreError::Unavailable(format!("ref {name} does not exist on the server")))?;
            tips.push((name.clone(), id));
        }
        let mut wants: Vec<ObjectId> = Vec::new();
        for (_, id) in &tips {
            if !wants.contains(id) {
                wants.push(*id);
            }
        }
        if wants.is_empty() {
            return Ok(Fetched::default());
        }
        if let Some(hook) = &self.between_list_and_fetch {
            hook();
        }
        let body = protocol::encode_fetch(&wants, have);
        let url = format!("{}/{}", self.url, protocol::FETCH_SERVICE);
        let mut req = self
            .agent
            .post(&url)
            .header("Content-Type", "application/x-git-upload-pack-request")
            .header("Accept", "application/x-git-upload-pack-result");
        if let Some(h) = self.auth.header() {
            req = req.header("Authorization", h);
        }
        let mut resp = req.send(&body[..]).map_err(|e| unavailable("upload-pack request", e))?;
        let status = resp.status().as_u16();
        let answer = resp
            .body_mut()
            .with_config()
            .limit(1024 * 1024 * 1024)
            .read_to_vec()
            .map_err(|e| unavailable("upload-pack answer", e))?;
        if status != 200 {
            return Err(StoreError::Unavailable(format!("upload-pack: HTTP {status}")));
        }
        let pack = protocol::fetch_pack_of(&answer).map_err(|e| {
            if e.contains("not our ref") {
                StoreError::Conflict(format!("a ref moved while it was fetched ({e})"))
            } else {
                unavailable("fetch", e)
            }
        })?;
        let objects = parse_pack(pack).map_err(|e| unavailable("fetch pack", e))?;
        Ok(Fetched { tips, objects })
    }
}

impl SessionStore for HttpStore {
    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, StoreError> {
        Ok(self.advertise()?.find(name).map(|id| id.to_vec()))
    }

    fn list(&self, prefix: &str) -> Result<Vec<String>, StoreError> {
        let mut names: Vec<String> =
            self.advertise()?.refs.into_iter().map(|(n, _)| n).filter(|n| n.starts_with(prefix)).collect();
        names.sort();
        Ok(names)
    }

    fn write(&self, updates: &[RefUpdate]) -> Result<(), StoreError> {
        let commands = commands_for(updates)?;
        let advert = self.advertise()?;
        for needed in ["report-status", "atomic"] {
            if !advert.has(needed) {
                return Err(StoreError::Unavailable(format!("the server does not offer {needed}")));
            }
        }
        if commands.iter().any(|c| c.new.is_zero()) && !advert.has("delete-refs") {
            return Err(StoreError::Unavailable("the server does not offer delete-refs".into()));
        }

        let mut body = protocol::encode_commands(&commands, CAPABILITIES);
        // A push that only deletes carries no pack. Any other push does, even an empty one.
        if commands.iter().any(|c| !c.new.is_zero()) {
            let staged = self.staged.lock().expect("staged lock");
            body.extend_from_slice(&build_pack(&staged));
        }

        let url = format!("{}/{}", self.url, protocol::SERVICE);
        let mut req = self
            .agent
            .post(&url)
            .header("Content-Type", "application/x-git-receive-pack-request")
            .header("Accept", "application/x-git-receive-pack-result");
        if let Some(h) = self.auth.header() {
            req = req.header("Authorization", h);
        }
        let mut resp = req.send(&body[..]).map_err(|e| unavailable("receive-pack request", e))?;
        let status = resp.status().as_u16();
        let answer = resp
            .body_mut()
            .with_config()
            .limit(16 * 1024 * 1024)
            .read_to_vec()
            .map_err(|e| unavailable("receive-pack answer", e))?;
        if status != 200 {
            return Err(StoreError::Unavailable(format!("receive-pack: HTTP {status}")));
        }

        let verdict = protocol::parse_report(&answer)
            .map_err(|e| format!("protocol error: {e}"))
            .and_then(|report| protocol::judge(&report, &commands));
        match verdict {
            Ok(()) => {
                self.clear_staged();
                Ok(())
            }
            Err(why) => {
                // Name the ref that did not hold its expected value, if that was the reason.
                // The server has already refused everything, so this only reads.
                // A failed unpack or a protocol error is not a conflict, whatever the refs hold.
                if why.starts_with("ng ")
                    && let Ok(now) = self.advertise()
                    && let Some(name) = find_conflict(updates, |n| now.find(n))
                {
                    return Err(StoreError::Conflict(name));
                }
                Err(StoreError::Unavailable(why))
            }
        }
    }
}
