//! Find in files and the fuzzy matcher of the palette.
//!
//! The search reads files through the [`Workspace`] trait, so it works on a remote workspace
//! too. It is plain text matching (no regular expressions) over the file list the scan made.

use std::path::Path;

use taco_node::Workspace;

/// Files larger than this are skipped.
pub const MAX_FILE_BYTES: usize = 1_000_000;
/// The search stops after this many hits.
pub const MAX_HITS: usize = 2000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub path: String,
    /// Zero-based line and column in chars.
    pub line: usize,
    pub column: usize,
    /// The matching line, trimmed of leading space and cut to a readable length.
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchResults {
    pub query: String,
    pub hits: Vec<Hit>,
    pub files_searched: usize,
    /// The hit limit was reached.
    pub truncated: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SearchOptions {
    pub case_sensitive: bool,
}

/// Searches `files` (node ids) for `query`. Binary files (a NUL byte in the first 8 KiB) and
/// files above [`MAX_FILE_BYTES`] are skipped.
pub fn find_in_files(ws: &dyn Workspace, files: &[String], query: &str, options: SearchOptions) -> SearchResults {
    let mut results = SearchResults { query: query.to_owned(), ..SearchResults::default() };
    if query.is_empty() {
        return results;
    }
    let needle: String = if options.case_sensitive { query.to_owned() } else { query.to_lowercase() };
    'files: for file in files {
        let Ok(bytes) = ws.read(Path::new(file)) else { continue };
        if bytes.len() > MAX_FILE_BYTES || bytes[..bytes.len().min(8192)].contains(&0) {
            continue;
        }
        let Ok(text) = String::from_utf8(bytes) else { continue };
        results.files_searched += 1;
        for (line_no, line) in text.lines().enumerate() {
            let haystack: String = if options.case_sensitive { line.to_owned() } else { line.to_lowercase() };
            let mut from = 0;
            while let Some(found) = haystack[from..].find(&needle) {
                let byte = from + found;
                results.hits.push(Hit {
                    path: file.clone(),
                    line: line_no,
                    column: haystack[..byte].chars().count(),
                    text: shorten(line),
                });
                if results.hits.len() >= MAX_HITS {
                    results.truncated = true;
                    break 'files;
                }
                // One hit per line is enough to find the place; the rest are in the editor.
                from = haystack.len();
            }
        }
    }
    results
}

fn shorten(line: &str) -> String {
    let t = line.trim();
    if t.chars().count() <= 160 { t.to_owned() } else { t.chars().take(160).collect::<String>() + "..." }
}

/// A fuzzy match: every char of `query` appears in `candidate` in order, ignoring case. The
/// score is higher for matches that start at word boundaries and run unbroken, lower for gaps;
/// `None` when the query does not match.
pub fn fuzzy_score(query: &str, candidate: &str) -> Option<i32> {
    if query.is_empty() {
        return Some(0);
    }
    let cand: Vec<char> = candidate.chars().collect();
    let mut score = 0;
    let mut at = 0;
    let mut previous: Option<usize> = None;
    for q in query.chars().flat_map(char::to_lowercase) {
        let found = (at..cand.len()).find(|&i| cand[i].to_lowercase().next() == Some(q))?;
        let boundary = found == 0 || !cand[found - 1].is_alphanumeric();
        score += 1;
        if boundary {
            score += 8;
        }
        if previous.is_some_and(|p| p + 1 == found) {
            score += 5;
        } else if let Some(p) = previous {
            score -= (found - p - 1).min(6) as i32;
        } else {
            score -= found.min(10) as i32;
        }
        previous = Some(found);
        at = found + 1;
    }
    // Shorter candidates win a tie: the match covers more of them.
    Some(score * 4 - (cand.len() as i32).min(60) / 4)
}

/// `items` that match `query`, best first; a stable order for equal scores.
pub fn rank<'a>(query: &str, items: impl IntoIterator<Item = &'a str>) -> Vec<(i32, &'a str)> {
    let mut v: Vec<(i32, &str)> = items.into_iter().filter_map(|s| fuzzy_score(query, s).map(|sc| (sc, s))).collect();
    v.sort_by_key(|a| std::cmp::Reverse(a.0));
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::LocalWorkspace;
    use crate::fs::tests::sample_project;

    #[test]
    fn finds_text_with_line_and_column_and_skips_binary_files() {
        let dir = sample_project("search");
        std::fs::write(dir.0.join("blob.bin"), b"hello\0hello").unwrap();
        let ws = LocalWorkspace::open(&dir.0).unwrap();
        let files: Vec<String> = ["src/main.rs", "src/util/mod.rs", "README.md", "blob.bin"].map(String::from).into();
        let r = find_in_files(&ws, &files, "HELLO", SearchOptions::default());
        assert_eq!(r.hits.len(), 1, "{r:?}");
        assert_eq!(r.hits[0].path, "src/main.rs");
        assert_eq!((r.hits[0].line, r.hits[0].column), (1, 14));
        assert_eq!(r.files_searched, 3);
        let exact = find_in_files(&ws, &files, "HELLO", SearchOptions { case_sensitive: true });
        assert!(exact.hits.is_empty());
        assert!(find_in_files(&ws, &files, "", SearchOptions::default()).hits.is_empty());
    }

    #[test]
    fn fuzzy_matching_prefers_word_starts_and_runs() {
        assert!(fuzzy_score("sf", "Save file").unwrap() > fuzzy_score("sf", "Close all files").unwrap());
        assert!(fuzzy_score("xyz", "Save file").is_none());
        let ranked = rank("main", ["src/domain.rs", "src/main.rs", "README.md"]);
        assert_eq!(ranked.first().map(|r| r.1), Some("src/main.rs"));
        assert_eq!(ranked.len(), 2);
    }

    #[test]
    fn an_empty_query_matches_everything_in_the_given_order() {
        let ranked = rank("", ["b", "a"]);
        assert_eq!(ranked.iter().map(|r| r.1).collect::<Vec<_>>(), ["b", "a"]);
    }
}
