//! Recognises a shell command that only reads, for `agents.auto_allow_read_only`.
//!
//! The check is a conservative allow list, not a shell parser: whatever it does not understand
//! is "not read-only" and goes to the approvals inbox. A command passes only when
//!
//! - it is a pipeline of simple commands joined by `|`, with no `;`, `&`, `&&`, `||`, newline,
//!   redirection (`>`, `<`), command or process substitution (`$(...)`, backticks, `<(...)`),
//!   variable expansion (`$`), subshell, brace or glob characters outside quotes;
//! - every program is on the list below, named by its bare name (no path, no `VAR=value` before it),
//!   and every option it gets is one the program's checker knows;
//! - no argument names a path outside the working directory (absolute, `~`, a drive, a `..`
//!   component) or a file that is secret by name (`.env*`, `*.pem`, `*.key`, `id_rsa*`, ...).
//!
//! Programs: `ls`, `cat`, `head`, `tail`, `wc`, `pwd`, `stat`, `du`; `grep` and `rg` with a known
//! set of options (no `rg --pre`, `--search-zip`, `--hostname-bin`); `find` with a known set of
//! tests and actions (no `-exec`, `-execdir`, `-ok`, `-delete`, `-fprint*`, `-fls`); `sed` with
//! `-n`/`-E`/`-e` and a script made of `p`, `=`, `d`, `q`, `s` (flags `g`, `p`, `i`, a number) and
//! similar commands, without `w`, `e`, `r` or `-i`; `git status`, `log`, `show`, `diff` (without
//! `--output` and `--ext-diff`), `branch` in its listing form, `ls-files`, `rev-parse` and `blame`,
//! with nothing between `git` and the subcommand but `--no-pager`.
//!
//! On Windows the command may also reach `cmd.exe`, whose quoting differs, so any quote,
//! backslash, `%` or `^` makes it not read-only there.

/// Whether `command` only reads files inside the working directory, by the rules above, for the
/// shell of the platform this was built for.
pub fn is_read_only_command(command: &str) -> bool {
    check(command, cfg!(windows))
}

/// [`is_read_only_command`] with the platform given, for tests of both.
pub fn check(command: &str, windows: bool) -> bool {
    let Some(pipeline) = split(command, windows) else { return false };
    pipeline.iter().all(|words| segment(words))
}

/// The pipeline as lists of words, or `None` for anything outside the supported subset.
fn split(command: &str, windows: bool) -> Option<Vec<Vec<String>>> {
    let mut pipeline: Vec<Vec<String>> = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut word: Option<String> = None;
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_control() && c != '\t' {
            return None;
        }
        if windows && matches!(c, '\'' | '"' | '\\' | '%' | '^') {
            return None;
        }
        match c {
            ' ' | '\t' => {
                if let Some(w) = word.take() {
                    words.push(w);
                }
            }
            '|' => {
                if matches!(chars.peek(), Some('|' | '&')) {
                    return None;
                }
                if let Some(w) = word.take() {
                    words.push(w);
                }
                if words.is_empty() {
                    return None;
                }
                pipeline.push(std::mem::take(&mut words));
            }
            '\'' => {
                let w = word.get_or_insert_with(String::new);
                loop {
                    match chars.next()? {
                        '\'' => break,
                        c if c.is_control() => return None,
                        c => w.push(c),
                    }
                }
            }
            '"' => {
                let w = word.get_or_insert_with(String::new);
                loop {
                    match chars.next()? {
                        '"' => break,
                        // Expansions and escapes inside double quotes are not followed.
                        '$' | '`' | '\\' | '!' => return None,
                        c if c.is_control() => return None,
                        c => w.push(c),
                    }
                }
            }
            '\\' => {
                let next = chars.next()?;
                if next.is_control() {
                    return None;
                }
                word.get_or_insert_with(String::new).push(next);
            }
            '$' | '`' | ';' | '&' | '>' | '<' | '(' | ')' | '{' | '}' | '*' | '?' | '[' | ']' => return None,
            '#' | '~' if word.is_none() => return None,
            // Bash expands `~` after `=` or `:` in a word shaped like an assignment.
            '~' if word.as_deref().is_some_and(|w| w.ends_with(['=', ':'])) => return None,
            '!' => {
                // `!` alone (find's negation) is a plain word; inside a word it is left to the
                // shell's history expansion, which is not followed.
                if word.is_some() || !matches!(chars.peek(), None | Some(' ' | '\t')) {
                    return None;
                }
                word = Some("!".into());
            }
            c => word.get_or_insert_with(String::new).push(c),
        }
    }
    if let Some(w) = word.take() {
        words.push(w);
    }
    if words.is_empty() {
        return None;
    }
    pipeline.push(words);
    Some(pipeline)
}

fn segment(words: &[String]) -> bool {
    let Some((program, args)) = words.split_first() else { return false };
    let exempt = match program.as_str() {
        "ls" | "cat" | "head" | "tail" | "wc" | "pwd" | "stat" | "du" => Some(Vec::new()),
        "grep" => grep(args),
        "rg" => rg(args),
        "find" => find(args),
        "sed" => sed(args),
        "git" => git(args),
        _ => None,
    };
    let Some(exempt) = exempt else { return false };
    args.iter().enumerate().all(|(i, a)| exempt.contains(&i) || safe_word(a))
}

/// Whether an argument names nothing outside the working directory and no secret file. The word
/// itself, the value after a `=` and the value attached to a short option are all checked.
fn safe_word(word: &str) -> bool {
    let mut parts = vec![word];
    if let Some((_, value)) = word.split_once('=') {
        parts.push(value);
    }
    if word.starts_with('-') && !word.starts_with("--") && word.len() > 2 {
        parts.push(&word[2..]);
    }
    parts.iter().all(|p| safe_path(p))
}

fn safe_path(text: &str) -> bool {
    if text.starts_with(['/', '\\', '~']) || text.contains(":/") || text.contains(":\\") {
        return false;
    }
    let bytes = text.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return false;
    }
    text.split(['/', '\\', ':', '=']).all(|component| component != ".." && !secret_name(component))
}

/// File names that hold keys or credentials, as `taco-agent` asks about them before a read.
fn secret_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.starts_with(".env")
        || name.starts_with("id_rsa")
        || name.starts_with("id_ed25519")
        || name.starts_with("id_ecdsa")
        || name.starts_with("id_dsa")
        || name.ends_with(".pem")
        || name.ends_with(".key")
        || name.ends_with(".p12")
        || name.ends_with(".pfx")
        || name == ".netrc"
        || name == ".git-credentials"
}

/// The options a getopt-style program accepts.
struct Options {
    /// Short options without a value.
    flags: &'static str,
    /// Short options with a value, attached (`-A3`) or in the next word.
    valued: &'static str,
    long_flags: &'static [&'static str],
    long_valued: &'static [&'static str],
}

/// An option found in the arguments: its name (`-e` or `--regexp`) and the index of the word that
/// holds its value, if it has one.
struct Found {
    name: String,
    value: Option<usize>,
}

/// Options anywhere in `args` (GNU style, until `--`) and the positional words. `None` when an
/// option is not in `spec` or a value is missing.
fn options(args: &[String], spec: &Options) -> Option<(Vec<Found>, Vec<usize>)> {
    let mut found = Vec::new();
    let mut positional = Vec::new();
    let mut i = 0;
    let mut only_positional = false;
    while i < args.len() {
        let a = &args[i];
        if only_positional || a == "-" || !a.starts_with('-') {
            positional.push(i);
        } else if a == "--" {
            only_positional = true;
        } else if let Some(long) = a.strip_prefix("--") {
            match long.split_once('=') {
                Some((name, _)) => {
                    if !spec.long_valued.contains(&name) && !spec.long_flags.contains(&name) {
                        return None;
                    }
                    found.push(Found { name: format!("--{name}"), value: Some(i) });
                }
                None if spec.long_valued.contains(&long) => {
                    i += 1;
                    if i >= args.len() {
                        return None;
                    }
                    found.push(Found { name: format!("--{long}"), value: Some(i) });
                }
                None if spec.long_flags.contains(&long) => found.push(Found { name: a.clone(), value: None }),
                None => return None,
            }
        } else {
            let letters: Vec<char> = a[1..].chars().collect();
            for (k, &c) in letters.iter().enumerate() {
                if spec.valued.contains(c) {
                    let value = if k + 1 < letters.len() {
                        i
                    } else {
                        i += 1;
                        if i >= args.len() {
                            return None;
                        }
                        i
                    };
                    found.push(Found { name: format!("-{c}"), value: Some(value) });
                    break;
                } else if spec.flags.contains(c) {
                    found.push(Found { name: format!("-{c}"), value: None });
                } else {
                    return None;
                }
            }
        }
        i += 1;
    }
    Some((found, positional))
}

const GREP: Options = Options {
    flags: "abcEFGHhiIlLnoPqrRsTUvVwxyzZ",
    valued: "ABCDdefm",
    long_flags: &[
        "basic-regexp",
        "byte-offset",
        "color",
        "colour",
        "count",
        "dereference-recursive",
        "extended-regexp",
        "files-with-matches",
        "files-without-match",
        "fixed-strings",
        "ignore-case",
        "initial-tab",
        "invert-match",
        "line-buffered",
        "line-number",
        "line-regexp",
        "no-filename",
        "no-ignore-case",
        "no-messages",
        "null",
        "null-data",
        "only-matching",
        "perl-regexp",
        "quiet",
        "recursive",
        "silent",
        "text",
        "with-filename",
        "word-regexp",
    ],
    long_valued: &[
        "after-context",
        "before-context",
        "binary-files",
        "context",
        "devices",
        "directories",
        "exclude",
        "exclude-dir",
        "exclude-from",
        "file",
        "group-separator",
        "include",
        "label",
        "max-count",
        "regexp",
    ],
};

/// `grep`: the pattern (the first positional word, or each `-e` value) is not a path.
fn grep(args: &[String]) -> Option<Vec<usize>> {
    let (found, positional) = options(args, &GREP)?;
    patterns(&found, &positional, &["-e", "--regexp"], &["-f", "--file"])
}

/// The words that are patterns: the values of `pattern_options`, or else the first positional
/// word, unless an option in `no_pattern` says the pattern comes from somewhere else.
fn patterns(
    found: &[Found],
    positional: &[usize],
    pattern_options: &[&str],
    no_pattern: &[&str],
) -> Option<Vec<usize>> {
    let given: Vec<usize> =
        found.iter().filter(|f| pattern_options.contains(&f.name.as_str())).filter_map(|f| f.value).collect();
    if !given.is_empty() || found.iter().any(|f| no_pattern.contains(&f.name.as_str())) {
        return Some(given);
    }
    Some(positional.first().copied().into_iter().collect())
}

const RG: Options = Options {
    flags: "abciFHIlLnNopPqsSuUvVwx0",
    valued: "ABCefgEjmMrtT",
    long_flags: &[
        "binary",
        "block-buffered",
        "byte-offset",
        "case-sensitive",
        "column",
        "count",
        "count-matches",
        "crlf",
        "files",
        "files-with-matches",
        "files-without-match",
        "fixed-strings",
        "follow",
        "glob-case-insensitive",
        "heading",
        "hidden",
        "ignore-case",
        "include-zero",
        "invert-match",
        "json",
        "line-buffered",
        "line-number",
        "line-regexp",
        "max-columns-preview",
        "multiline",
        "multiline-dotall",
        "no-config",
        "no-filename",
        "no-heading",
        "no-hidden",
        "no-ignore",
        "no-ignore-dot",
        "no-ignore-global",
        "no-ignore-parent",
        "no-ignore-vcs",
        "no-line-number",
        "no-messages",
        "no-require-git",
        "null",
        "null-data",
        "one-file-system",
        "only-matching",
        "passthru",
        "pcre2",
        "pretty",
        "quiet",
        "smart-case",
        "sort-files",
        "stats",
        "text",
        "trim",
        "type-list",
        "unrestricted",
        "vimgrep",
        "with-filename",
        "word-regexp",
    ],
    long_valued: &[
        "after-context",
        "before-context",
        "color",
        "colors",
        "context",
        "context-separator",
        "encoding",
        "engine",
        "field-match-separator",
        "file",
        "glob",
        "iglob",
        "max-columns",
        "max-count",
        "max-depth",
        "max-filesize",
        "maxdepth",
        "regexp",
        "replace",
        "sort",
        "sortr",
        "threads",
        "type",
        "type-add",
        "type-clear",
        "type-not",
    ],
};

/// `rg`, without the options that start other programs (`--pre`, `--search-zip`,
/// `--hostname-bin`). `--files` and `--type-list` take no pattern.
fn rg(args: &[String]) -> Option<Vec<usize>> {
    let (found, positional) = options(args, &RG)?;
    patterns(&found, &positional, &["-e", "--regexp"], &["-f", "--file", "--files", "--type-list"])
}

/// `find` tests and actions that take no value.
const FIND_FLAGS: &[&str] = &[
    "-a",
    "-and",
    "-depth",
    "-empty",
    "-executable",
    "-false",
    "-follow",
    "-ls",
    "-mount",
    "-nogroup",
    "-not",
    "-nouser",
    "-o",
    "-or",
    "-print",
    "-print0",
    "-prune",
    "-quit",
    "-readable",
    "-true",
    "-writable",
    "-xdev",
    "!",
    "(",
    ")",
    ",",
];

/// `find` tests that take a pattern, a number or a format: the value is not a path.
const FIND_VALUED: &[&str] = &[
    "-amin",
    "-atime",
    "-cmin",
    "-ctime",
    "-gid",
    "-group",
    "-ilname",
    "-iname",
    "-inum",
    "-ipath",
    "-iregex",
    "-iwholename",
    "-links",
    "-lname",
    "-maxdepth",
    "-mindepth",
    "-mmin",
    "-mtime",
    "-name",
    "-path",
    "-perm",
    "-printf",
    "-regex",
    "-regextype",
    "-size",
    "-type",
    "-uid",
    "-used",
    "-user",
    "-wholename",
    "-xtype",
];

/// `find` tests whose value is a file, checked like any other path.
const FIND_FILE_VALUED: &[&str] = &["-anewer", "-cnewer", "-newer", "-samefile"];

/// `find`: start points, then an expression of known tests; no `-exec`, `-execdir`, `-ok`,
/// `-okdir`, `-delete`, `-fprint`, `-fprint0`, `-fprintf`, `-fls` or `-files0-from`.
fn find(args: &[String]) -> Option<Vec<usize>> {
    let mut i = 0;
    while i < args.len() && matches!(args[i].as_str(), "-H" | "-L" | "-P") {
        i += 1;
    }
    while i < args.len() && !args[i].starts_with('-') && !FIND_FLAGS.contains(&args[i].as_str()) {
        i += 1;
    }
    let mut exempt = Vec::new();
    while i < args.len() {
        let a = args[i].as_str();
        if FIND_FLAGS.contains(&a) {
            i += 1;
        } else if FIND_VALUED.contains(&a) || FIND_FILE_VALUED.contains(&a) {
            if i + 1 >= args.len() {
                return None;
            }
            if FIND_VALUED.contains(&a) {
                exempt.push(i + 1);
            }
            i += 2;
        } else {
            return None;
        }
    }
    Some(exempt)
}

const SED: Options = Options {
    flags: "nErsuz",
    valued: "el",
    long_flags: &[
        "debug",
        "null-data",
        "posix",
        "quiet",
        "regexp-extended",
        "sandbox",
        "separate",
        "silent",
        "unbuffered",
    ],
    long_valued: &["expression", "line-length"],
};

/// `sed` without `-i` or `-f`, with scripts that `sed_script` accepts. The script is not a path.
fn sed(args: &[String]) -> Option<Vec<usize>> {
    let (found, positional) = options(args, &SED)?;
    let scripts = patterns(&found, &positional, &["-e", "--expression"], &[])?;
    for &i in &scripts {
        let word = args[i].as_str();
        let script = if let Some(rest) = word.strip_prefix("--expression=") {
            rest
        } else if word.starts_with("-") && !word.starts_with("--") {
            // `-e` attached to its script, possibly after other flags (`-ne'p'`).
            &word[word.find('e')? + 1..]
        } else {
            word
        };
        if !sed_script(script) {
            return None;
        }
    }
    if scripts.is_empty() {
        return None;
    }
    Some(scripts)
}

/// A sed script of commands that print, delete from the output, quit or substitute in the
/// pattern space. `w`, `W`, `r`, `R`, `e`, `a`, `i`, `c`, labels and the `s` flags `w` and `e` are
/// refused.
fn sed_script(script: &str) -> bool {
    let c: Vec<char> = script.chars().collect();
    let mut i = 0;
    let space = |i: &mut usize| {
        while *i < c.len() && c[*i] == ' ' {
            *i += 1;
        }
    };
    loop {
        while i < c.len() && matches!(c[i], ' ' | ';') {
            i += 1;
        }
        if i == c.len() {
            return true;
        }
        if c[i] != '}' {
            match address(&c, &mut i) {
                None => return false,
                Some(false) => {}
                Some(true) => {
                    space(&mut i);
                    if i < c.len() && c[i] == ',' {
                        i += 1;
                        space(&mut i);
                        if i < c.len() && matches!(c[i], '+' | '~') {
                            i += 1;
                            if !digits(&c, &mut i) {
                                return false;
                            }
                        } else if address(&c, &mut i) != Some(true) {
                            return false;
                        }
                    }
                }
            }
            space(&mut i);
            if i < c.len() && c[i] == '!' {
                i += 1;
                space(&mut i);
            }
        }
        let Some(&command) = c.get(i) else { return false };
        i += 1;
        match command {
            'p' | 'P' | '=' | 'd' | 'D' | 'l' | 'n' | 'N' | 'g' | 'G' | 'h' | 'H' | 'x' | 'z' | '{' | '}' => {}
            'q' | 'Q' => {
                space(&mut i);
                digits(&c, &mut i);
            }
            's' => {
                let Some(&delimiter) = c.get(i) else { return false };
                if delimiter == '\\' || delimiter == ' ' || delimiter.is_alphanumeric() {
                    return false;
                }
                i += 1;
                if !delimited(&c, &mut i, delimiter) || !delimited(&c, &mut i, delimiter) {
                    return false;
                }
                while i < c.len() && matches!(c[i], 'g' | 'p' | 'i' | 'I' | 'm' | 'M' | '0'..='9') {
                    i += 1;
                }
            }
            'y' => {
                let Some(&delimiter) = c.get(i) else { return false };
                if delimiter == '\\' || delimiter == ' ' || delimiter.is_alphanumeric() {
                    return false;
                }
                i += 1;
                if !delimited(&c, &mut i, delimiter) || !delimited(&c, &mut i, delimiter) {
                    return false;
                }
            }
            _ => return false,
        }
        space(&mut i);
        if i < c.len() && !matches!(c[i], ';' | '}') {
            return false;
        }
    }
}

/// Reads an optional sed address at `i`: `Some(true)` when one was read, `Some(false)` when there
/// is none, `None` when it is malformed (a `\c` custom delimiter counts as malformed).
fn address(c: &[char], i: &mut usize) -> Option<bool> {
    match c.get(*i) {
        Some('0'..='9') => {
            digits(c, i);
            if c.get(*i) == Some(&'~') {
                *i += 1;
                if !digits(c, i) {
                    return None;
                }
            }
            Some(true)
        }
        Some('$') => {
            *i += 1;
            Some(true)
        }
        Some('/') => {
            *i += 1;
            if !delimited(c, i, '/') {
                return None;
            }
            while matches!(c.get(*i), Some('I' | 'M')) {
                *i += 1;
            }
            Some(true)
        }
        Some('\\') => None,
        _ => Some(false),
    }
}

fn digits(c: &[char], i: &mut usize) -> bool {
    let start = *i;
    while *i < c.len() && c[*i].is_ascii_digit() {
        *i += 1;
    }
    *i > start
}

/// Skips to just after the next `delimiter` that a backslash does not escape.
fn delimited(c: &[char], i: &mut usize, delimiter: char) -> bool {
    while *i < c.len() {
        if c[*i] == '\\' {
            *i += 2;
            continue;
        }
        if c[*i] == delimiter {
            *i += 1;
            return true;
        }
        *i += 1;
    }
    false
}

/// Long options of `git log`, `show` and `diff` that write a file or start a program, with every
/// abbreviation git would accept for them.
fn git_writes(name: &str) -> bool {
    ["output", "ext-diff"].iter().any(|bad| bad.starts_with(name) || name.starts_with(bad))
}

const BRANCH: Options = Options {
    flags: "ailrv",
    valued: "",
    long_flags: &[
        "all",
        "color",
        "ignore-case",
        "list",
        "no-color",
        "no-column",
        "omit-empty",
        "remotes",
        "show-current",
        "verbose",
    ],
    long_valued: &["abbrev", "contains", "format", "merged", "no-contains", "no-merged", "points-at", "sort"],
};

/// `git` with a subcommand that reads. Nothing may come between `git` and the subcommand except
/// `--no-pager`, so `-c`, `-C`, `--git-dir`, `--work-tree` and `--exec-path` are refused.
fn git(args: &[String]) -> Option<Vec<usize>> {
    let mut rest = args;
    while rest.first().is_some_and(|a| a == "--no-pager") {
        rest = &rest[1..];
    }
    let (sub, sub_args) = rest.split_first()?;
    match sub.as_str() {
        "status" | "ls-files" | "rev-parse" | "blame" => {}
        "log" | "show" | "diff" => {
            let mut only_paths = false;
            for a in sub_args {
                if a == "--" {
                    only_paths = true;
                }
                if !only_paths
                    && let Some(long) = a.strip_prefix("--")
                    && git_writes(long.split('=').next().unwrap_or(long))
                {
                    return None;
                }
            }
        }
        "branch" => {
            let (found, positional) = options(sub_args, &BRANCH)?;
            let listing = found.iter().any(|f| {
                matches!(
                    f.name.as_str(),
                    "-l" | "--list" | "--contains" | "--no-contains" | "--merged" | "--no-merged" | "--points-at"
                )
            });
            // Without a listing option, a name creates a branch.
            if !positional.is_empty() && !listing {
                return None;
            }
        }
        _ => return None,
    }
    Some(Vec::new())
}

#[cfg(test)]
mod tests {
    use super::check;

    fn yes(command: &str) {
        assert!(check(command, false), "should be read-only: {command}");
    }

    fn no(command: &str) {
        assert!(!check(command, false), "should go to the inbox: {command}");
    }

    #[test]
    fn plain_reads_inside_the_worktree_pass() {
        for c in [
            "ls",
            "ls -la src",
            "cat Cargo.toml",
            "head -n 20 src/main.rs",
            "tail -5 README.md",
            "wc -l src/lib.rs",
            "pwd",
            "du -sh crates",
            "stat Cargo.lock",
            "grep -rn 'fn main' src",
            "grep -rn TODO '--include=*.rs' .",
            "grep -e foo -e bar src/a.rs",
            "grep -A3 -B 2 pattern file.txt",
            "rg -n 'impl Foo' crates",
            "rg --files src",
            "rg -t rust -g '!target' foo",
            "find . -name '*.rs' -type f",
            "find src -maxdepth 2 -path '*/tests/*' -prune -o -print",
            "find . ! -name '*.lock'",
            "find . -newer Cargo.toml",
            "sed -n '1,20p' src/main.rs",
            "sed -n '/fn main/,/^}/p' src/main.rs",
            "sed 's/foo/bar/g' a.txt",
            "sed -E -e 's|a/b|c|2' -e '$=' a.txt",
            "git status",
            "git status --porcelain -b",
            "git --no-pager log --oneline -20",
            "git log --format='%h %s' -- src",
            "git log HEAD~3..HEAD",
            "git diff --stat main...HEAD",
            "git show HEAD:src/main.rs",
            "git branch",
            "git branch -a -vv",
            "git branch --list 'agent/*'",
            "git branch --contains HEAD",
            "git ls-files src",
            "git rev-parse --show-toplevel",
            "git log --oneline | head -5",
            "grep -rn foo src | grep -v test | wc -l",
            "cat a.txt | sed -n 2p",
        ] {
            yes(c);
        }
    }

    #[test]
    fn shell_syntax_beyond_a_pipeline_goes_to_the_inbox() {
        for c in [
            "",
            "   ",
            "ls; rm -rf .",
            "ls && rm x",
            "ls || rm x",
            "ls & rm x",
            "ls\nrm x",
            "ls\rrm x",
            "cat a > b",
            "cat a >> b",
            "cat < a",
            "ls 2>/dev/null",
            "cat $(echo a)",
            "cat `echo a`",
            "cat \"$(echo a)\"",
            "cat \"`echo a`\"",
            "cat $HOME",
            "cat \"$HOME/x\"",
            "cat ${X}",
            "cat <(rm x)",
            "(rm x)",
            "{ rm x; }",
            "ls *",
            "cat src/*.rs",
            "cat a?",
            "cat [ab]",
            "cat a{b,c}",
            "ls ~",
            "ls ~/x",
            "cat x=~/.ssh/config",
            "cat x=a:~/y",
            "ls |& cat",
            "ls |",
            "| ls",
            "cat 'unterminated",
            "cat \"unterminated",
            "cat a\\",
            "ls # comment",
            "cat a!b",
            "cat \"a\\\"b\"",
        ] {
            no(c);
        }
    }

    #[test]
    fn programs_off_the_list_or_named_otherwise_go_to_the_inbox() {
        for c in [
            "rm -rf target",
            "cargo test",
            "echo hi",
            "bash -c ls",
            "sh -c 'ls'",
            "env ls",
            "FOO=1 ls",
            "PATH=. ls",
            "/bin/ls",
            "./ls",
            "xargs cat",
            "sort -o out a",
            "tee out",
            "less a",
            "ls | sh",
            "ls | xargs rm",
            "cat a | tee b",
            "git status | bash",
            "sudo cat a",
            "nice cat a",
        ] {
            no(c);
        }
    }

    #[test]
    fn paths_outside_the_worktree_and_secrets_go_to_the_inbox() {
        for c in [
            "cat /etc/passwd",
            "cat ../other/file",
            "cat src/../../x",
            "ls ..",
            "cat '~/x'",
            "cat C:/Windows/win.ini",
            "cat c:x",
            "head --lines=3 /etc/hosts",
            "wc --files0-from=/tmp/list",
            "grep -f/etc/passwd x",
            "grep foo /etc/passwd",
            "grep -r foo ..",
            "rg foo /",
            "rg -e foo /etc",
            "find / -name x",
            "find .. -name x",
            "find . -newer /etc/passwd",
            "sed -n 1p /etc/passwd",
            "sed -e p /etc/passwd",
            "git diff --no-index /etc/passwd a",
            "git log -- ../x",
            "cat .env",
            "cat .env.local",
            "cat config/.ENV",
            "cat certs/server.pem",
            "cat deploy.key",
            "cat id_rsa",
            "git show HEAD:.env",
            "grep -r secret .env",
            "cat .netrc",
        ] {
            no(c);
        }
    }

    #[test]
    fn find_actions_that_write_or_run_go_to_the_inbox() {
        for c in [
            "find . -exec rm {} ;",
            "find . -exec cat x",
            "find . -execdir cat x",
            "find . -ok cat x",
            "find . -okdir cat x",
            "find . -delete",
            "find . -fprint out",
            "find . -fprint0 out",
            "find . -fprintf out %p",
            "find . -fls out",
            "find . -files0-from list",
            "find -D tree .",
            "find . -name",
            "find . -name x -unknown",
        ] {
            no(c);
        }
    }

    #[test]
    fn sed_that_writes_or_runs_goes_to_the_inbox() {
        for c in [
            "sed -i s/a/b/ f",
            "sed -i.bak s/a/b/ f",
            "sed --in-place s/a/b/ f",
            "sed --in-pl s/a/b/ f",
            "sed -ni p f",
            "sed -f script.sed f",
            "sed 's/a/b/w out' f",
            "sed 's/a/b/e' f",
            "sed 's/a/b/gw out' f",
            "sed 'w out' f",
            "sed '1w out' f",
            "sed 'W out' f",
            "sed 'r /etc/passwd' f",
            "sed 'R x' f",
            "sed e f",
            "sed '1e rm x' f",
            "sed 'a text' f",
            "sed 'i text' f",
            "sed 'c text' f",
            "sed ':a;ba' f",
            "sed '\\,x,p' f",
            "sed 's,a,b,w out' f",
            "sed -n '/a/w out' f",
            "sed -n 'p;w out' f",
            "sed -n '1{p;w out}' f",
            "sed 's/a\\/b/c/w x' f",
            "sed -s",
            "sed",
        ] {
            no(c);
        }
    }

    #[test]
    fn grep_and_rg_options_that_run_programs_or_are_unknown_go_to_the_inbox() {
        for c in [
            "rg --pre cat foo",
            "rg --pre=sh foo",
            "rg --pre-glob '*' --pre cat foo",
            "rg -z foo",
            "rg --search-zip foo",
            "rg --hostname-bin=sh foo",
            "rg --files /etc",
            "rg --type-list /etc",
            "grep -f pats /etc/passwd",
            "grep --unknown foo",
            "grep -Q foo",
            "grep -e",
        ] {
            no(c);
        }
    }

    #[test]
    fn git_that_writes_or_is_redirected_goes_to_the_inbox() {
        for c in [
            "git -c core.pager=sh log",
            "git -c alias.x=!sh x",
            "git -C /etc status",
            "git -C .. status",
            "git --git-dir=.git status",
            "git --work-tree=/ status",
            "git --exec-path=. status",
            "git -p log",
            "git commit -m x",
            "git push",
            "git checkout main",
            "git reset --hard",
            "git stash",
            "git config core.pager sh",
            "git log --output=out",
            "git log --output out",
            "git log --outp=out",
            "git diff --output=x",
            "git show --output=x HEAD",
            "git diff --ext-diff",
            "git diff --ext",
            "git branch new-branch",
            "git branch -d old",
            "git branch -D old",
            "git branch -m a b",
            "git branch -M a b",
            "git branch -c a b",
            "git branch -f main HEAD",
            "git branch --set-upstream-to=origin/x",
            "git branch -u origin/x",
            "git branch --unset-upstream",
            "git branch --edit-description",
            "git branch --track x origin/x",
            "git branch --delete old",
            "git",
            "git --no-pager",
        ] {
            no(c);
        }
    }

    #[test]
    fn windows_refuses_quotes_escapes_and_cmd_expansions() {
        assert!(check("git status", true));
        assert!(check("grep -rn foo src | head -5", true));
        for c in [
            "grep 'a & del x' src",
            "grep \"a & del x\" src",
            "cat %USERPROFILE%",
            "cat a^&del",
            "cat src\\main.rs",
            "git log --format=%h",
        ] {
            assert!(!check(c, true), "should go to the inbox on Windows: {c}");
        }
    }
}
