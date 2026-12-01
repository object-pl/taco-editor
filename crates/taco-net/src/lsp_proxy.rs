//! The pieces a node needs to proxy a language server for a client that has the project at
//! another path: the `Content-Length` framing of JSON-RPC and the rewriting of `file://` URIs
//! and plain paths between the client's workspace root and the node's worktree.

use serde_json::Value;

/// Cuts a byte stream into the messages of the language server protocol: a header block with
/// `Content-Length`, an empty line and that many bytes of JSON. Bytes may arrive in any pieces.
#[derive(Default)]
pub struct FrameReader {
    buffer: Vec<u8>,
}

/// Largest message accepted; a larger declared length is a broken or hostile stream.
const MAX_FRAME: usize = 64 * 1024 * 1024;

impl FrameReader {
    pub fn push(&mut self, bytes: &[u8]) {
        self.buffer.extend_from_slice(bytes);
    }

    /// The next complete message body, if the buffer holds one. `Err` means the stream is not
    /// the protocol (no length, or an absurd one); the reader cannot recover from it.
    pub fn next_frame(&mut self) -> Result<Option<Vec<u8>>, String> {
        let Some(end) = find(&self.buffer, b"\r\n\r\n") else { return Ok(None) };
        let header = std::str::from_utf8(&self.buffer[..end]).map_err(|_| "header is not text".to_owned())?;
        let length = header
            .lines()
            .find_map(|l| {
                let (name, value) = l.split_once(':')?;
                name.eq_ignore_ascii_case("content-length").then(|| value.trim().parse::<usize>().ok())?
            })
            .ok_or_else(|| "no Content-Length in the header".to_owned())?;
        if length > MAX_FRAME {
            return Err(format!("a message of {length} bytes is refused"));
        }
        let start = end + 4;
        if self.buffer.len() < start + length {
            return Ok(None);
        }
        let body = self.buffer[start..start + length].to_vec();
        self.buffer.drain(..start + length);
        Ok(Some(body))
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// A message with its header, ready to write to a stream.
pub fn frame(body: &[u8]) -> Vec<u8> {
    let mut out = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
    out.extend_from_slice(body);
    out
}

/// `file:///C:/dir` or `file:///dir` for a local path; the form the editor's client sends.
pub fn file_uri(path: &std::path::Path) -> String {
    let p = path.to_string_lossy().replace('\\', "/");
    let p = p.strip_prefix("//?/").unwrap_or(&p);
    let mut out = String::from("file://");
    if !p.starts_with('/') {
        out.push('/');
    }
    for c in p.chars() {
        match c {
            ' ' => out.push_str("%20"),
            '#' => out.push_str("%23"),
            '%' => out.push_str("%25"),
            c => out.push(c),
        }
    }
    out
}

/// The two roots of one project: where the client has it and where the node has it. Messages
/// are rewritten at the root, so everything below it keeps its relative path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathMap {
    client_uri: String,
    node_uri: String,
    client_path: String,
    node_path: String,
}

impl PathMap {
    /// `client_uri` is the root as a `file://` URI, `client_path` the same as the client's own
    /// path (backslashes allowed); the node's root is given the same two ways.
    pub fn new(client_uri: &str, client_path: &str, node_uri: &str, node_path: &str) -> Self {
        Self {
            client_uri: client_uri.trim_end_matches('/').to_owned(),
            node_uri: node_uri.trim_end_matches('/').to_owned(),
            client_path: client_path.trim_end_matches(['/', '\\']).to_owned(),
            node_path: node_path.trim_end_matches(['/', '\\']).to_owned(),
        }
    }

    pub fn node_uri(&self) -> &str {
        &self.node_uri
    }

    /// Rewrites a message from the client so that it names the node's paths.
    pub fn to_node(&self, message: &mut Value) {
        let (from, to) = (&self.client_uri, &self.node_uri);
        walk(message, &mut |s| self.rewrite(s, from, &self.client_path, to, &self.node_path, true));
    }

    /// Rewrites a message from the server so that it names the client's paths.
    pub fn to_client(&self, message: &mut Value) {
        let (from, to) = (&self.node_uri, &self.client_uri);
        walk(message, &mut |s| self.rewrite(s, from, &self.node_path, to, &self.client_path, false));
    }

    fn rewrite(
        &self,
        s: &str,
        from_uri: &str,
        from_path: &str,
        to_uri: &str,
        to_path: &str,
        toward_node: bool,
    ) -> Option<String> {
        let mut changed = false;
        // URIs may sit anywhere in a string (a diagnostic message can quote one).
        let mut out = s.to_owned();
        for variant in uri_variants(from_uri) {
            let replaced = replace_at_boundary(&out, &variant, to_uri);
            if replaced != out {
                out = replaced;
                changed = true;
            }
        }
        // A plain path is a path only when it is the whole string, as in `rootPath`.
        if !changed && let Some(rest) = strip_root(s, from_path) {
            let rest = if toward_node { rest.replace('\\', "/") } else { rest.to_owned() };
            let rest = if !toward_node && to_path.contains('\\') { rest.replace('/', "\\") } else { rest };
            return Some(format!("{to_path}{rest}"));
        }
        changed.then_some(out)
    }
}

/// The root as a client may spell it: as given, with the drive colon escaped, and with a
/// lower-case drive letter. Servers on the other side echo what they were given, so only the
/// client's spellings matter.
fn uri_variants(uri: &str) -> Vec<String> {
    let mut v = vec![uri.to_owned()];
    if let Some(rest) = uri.strip_prefix("file:///")
        && rest.len() > 2
        && rest.as_bytes()[1] == b':'
        && rest.as_bytes()[0].is_ascii_alphabetic()
    {
        let (drive, tail) = rest.split_at(2);
        let letter = &drive[..1];
        for l in [letter.to_ascii_lowercase(), letter.to_ascii_uppercase()] {
            for colon in [":", "%3A", "%3a"] {
                let candidate = format!("file:///{l}{colon}{tail}");
                if !v.contains(&candidate) {
                    v.push(candidate);
                }
            }
        }
    }
    v
}

fn strip_root<'a>(s: &'a str, root: &str) -> Option<&'a str> {
    let rest = s.strip_prefix(root)?;
    (rest.is_empty() || rest.starts_with('/') || rest.starts_with('\\')).then_some(rest)
}

/// Replaces `from` by `to` where it ends at the end of the string or before a character that
/// cannot continue a path segment name (`/` or anything that is not a name character).
fn replace_at_boundary(s: &str, from: &str, to: &str) -> String {
    if from.is_empty() || !s.contains(from) {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find(from) {
        let after = &rest[i + from.len()..];
        let boundary =
            after.chars().next().is_none_or(|c| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '%')));
        out.push_str(&rest[..i]);
        out.push_str(if boundary { to } else { from });
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Applies `f` to every string value and every object key; `f` returns the replacement.
fn walk(value: &mut Value, f: &mut dyn FnMut(&str) -> Option<String>) {
    match value {
        Value::String(s) => {
            if let Some(new) = f(s) {
                *s = new;
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|v| walk(v, f)),
        Value::Object(map) => {
            let keys: Vec<String> = map.keys().filter(|k| f(k).is_some()).cloned().collect();
            for key in keys {
                if let Some(v) = map.remove(&key) {
                    map.insert(f(&key).unwrap_or(key), v);
                }
            }
            map.values_mut().for_each(|v| walk(v, f));
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn windows_to_linux() -> PathMap {
        PathMap::new(
            "file:///C:/Users/me/proj",
            "C:\\Users\\me\\proj",
            "file:///home/node/work/proj",
            "/home/node/work/proj",
        )
    }

    #[test]
    fn frames_come_out_whole_whatever_the_pieces() {
        let mut stream = frame(b"{\"a\":1}");
        stream.extend(frame(b"{\"b\":22}"));
        let mut reader = FrameReader::default();
        let mut got = Vec::new();
        for piece in stream.chunks(5) {
            reader.push(piece);
            while let Some(f) = reader.next_frame().unwrap() {
                got.push(f);
            }
        }
        assert_eq!(got, vec![b"{\"a\":1}".to_vec(), b"{\"b\":22}".to_vec()]);
    }

    #[test]
    fn a_stream_without_length_or_with_an_absurd_one_is_an_error() {
        let mut r = FrameReader::default();
        r.push(b"X-Other: 1\r\n\r\n");
        assert!(r.next_frame().is_err());
        let mut r = FrameReader::default();
        r.push(b"Content-Length: 99999999999\r\n\r\n");
        assert!(r.next_frame().is_err());
    }

    #[test]
    fn a_header_in_another_case_and_with_a_content_type_is_read() {
        let mut r = FrameReader::default();
        r.push(b"content-length: 2\r\nContent-Type: application/vscode-jsonrpc; charset=utf-8\r\n\r\n{}");
        assert_eq!(r.next_frame().unwrap().unwrap(), b"{}");
    }

    #[test]
    fn uris_and_root_paths_are_rewritten_toward_the_node() {
        let map = windows_to_linux();
        let mut m = json!({
            "method": "initialize",
            "params": {
                "rootUri": "file:///C:/Users/me/proj",
                "rootPath": "C:\\Users\\me\\proj",
                "workspaceFolders": [{ "uri": "file:///C:/Users/me/proj", "name": "proj" }],
                "textDocument": { "uri": "file:///C:/Users/me/proj/src/main.rs" },
                "other": "file:///C:/Users/me/projector/x.rs"
            }
        });
        map.to_node(&mut m);
        assert_eq!(m["params"]["rootUri"], "file:///home/node/work/proj");
        assert_eq!(m["params"]["rootPath"], "/home/node/work/proj");
        assert_eq!(m["params"]["workspaceFolders"][0]["uri"], "file:///home/node/work/proj");
        assert_eq!(m["params"]["textDocument"]["uri"], "file:///home/node/work/proj/src/main.rs");
        assert_eq!(m["params"]["other"], "file:///C:/Users/me/projector/x.rs", "a longer folder name is not the root");
    }

    #[test]
    fn the_escaped_colon_and_a_lower_case_drive_of_the_client_are_the_same_root() {
        let map = windows_to_linux();
        for uri in
            ["file:///c%3A/Users/me/proj/a.rs", "file:///c:/Users/me/proj/a.rs", "file:///C%3a/Users/me/proj/a.rs"]
        {
            let mut m = json!({ "uri": uri });
            map.to_node(&mut m);
            assert_eq!(m["uri"], "file:///home/node/work/proj/a.rs", "{uri}");
        }
    }

    #[test]
    fn diagnostics_and_edits_come_back_with_the_clients_paths_including_map_keys() {
        let map = windows_to_linux();
        let mut m = json!({
            "method": "textDocument/publishDiagnostics",
            "params": {
                "uri": "file:///home/node/work/proj/src/lib.rs",
                "diagnostics": [{ "message": "see file:///home/node/work/proj/src/a.rs for the other use" }]
            },
            "result": { "changes": { "file:///home/node/work/proj/src/lib.rs": [] } },
            "path": "/home/node/work/proj/src/lib.rs"
        });
        map.to_client(&mut m);
        assert_eq!(m["params"]["uri"], "file:///C:/Users/me/proj/src/lib.rs");
        assert_eq!(m["params"]["diagnostics"][0]["message"], "see file:///C:/Users/me/proj/src/a.rs for the other use");
        assert!(m["result"]["changes"].get("file:///C:/Users/me/proj/src/lib.rs").is_some());
        assert_eq!(m["path"], "C:\\Users\\me\\proj\\src\\lib.rs");
    }

    #[test]
    fn the_same_root_on_both_sides_changes_nothing() {
        let map = PathMap::new("file:///w/p", "/w/p", "file:///w/p", "/w/p");
        let mut m = json!({ "uri": "file:///w/p/a.rs", "p": "/w/p/a.rs" });
        let before = m.clone();
        map.to_node(&mut m);
        map.to_client(&mut m);
        assert_eq!(m, before);
    }

    #[test]
    fn file_uri_escapes_spaces_and_adds_the_drive_slash() {
        assert_eq!(file_uri(std::path::Path::new("C:\\My Dir\\p#1")), "file:///C:/My%20Dir/p%231");
        assert_eq!(file_uri(std::path::Path::new("/home/a b")), "file:///home/a%20b");
    }
}
