//! Versions as the feed writes them (`MAJOR.MINOR.PATCH[-pre.release]`, `tools/taco-feed`) and the order between them.
//!
//! The order is semver's: the core numbers first, a version with a pre-release part is older than the same core
//! without one, and pre-release identifiers compare one by one (numbers as numbers, and below words). So
//! `0.1.1-preview.20261203.19` is older than `0.1.1-preview.20261204.2` (the date decides, not the text order of
//! the run number) and older than `0.1.1`.

use std::cmp::Ordering;
use std::fmt;

/// Which feed a running build follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    Stable,
    Preview,
}

impl Channel {
    /// The word of the feed file and of the installer's `--channel`.
    pub fn name(self) -> &'static str {
        match self {
            Channel::Stable => "stable",
            Channel::Preview => "preview",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Ident {
    // The variant order is the order of comparison: numbers are below words.
    Number(u64),
    Word(String),
}

/// A parsed version. It keeps its text, which is what is shown.
#[derive(Clone, Debug)]
pub struct Version {
    text: String,
    core: [u64; 3],
    pre: Vec<Ident>,
}

impl Version {
    /// `None` for anything the feed would not write: other than three numbers without leading zeros, or a
    /// pre-release part with an empty or non-alphanumeric identifier.
    pub fn parse(text: &str) -> Option<Version> {
        let (core, pre) = match text.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (text, None),
        };
        let number = |s: &str| {
            let plain = !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) && (s == "0" || !s.starts_with('0'));
            if plain { s.parse::<u64>().ok() } else { None }
        };
        let parts: Vec<&str> = core.split('.').collect();
        let [a, b, c] = parts.as_slice() else { return None };
        let core = [number(a)?, number(b)?, number(c)?];
        let mut idents = Vec::new();
        if let Some(pre) = pre {
            for id in pre.split('.') {
                if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                    return None;
                }
                let all_digits = id.bytes().all(|b| b.is_ascii_digit());
                idents.push(match id.parse::<u64>() {
                    Ok(n) if all_digits => Ident::Number(n),
                    _ => Ident::Word(id.to_owned()),
                });
            }
        }
        Some(Version { text: text.to_owned(), core, pre: idents })
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    pub fn is_prerelease(&self) -> bool {
        !self.pre.is_empty()
    }

    /// The channel a build of this version updates from: `preview` when the pre-release part starts with that word
    /// (`0.1.1-preview.20261203.19`), `stable` otherwise.
    pub fn channel(&self) -> Channel {
        match self.pre.first() {
            Some(Ident::Word(w)) if w == "preview" => Channel::Preview,
            _ => Channel::Stable,
        }
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

impl PartialEq for Version {
    fn eq(&self, other: &Version) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Version {}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Version) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Version) -> Ordering {
        self.core.cmp(&other.core).then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
            (true, true) => Ordering::Equal,
            // No pre-release part: the release itself, which is newer.
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            // `Vec`'s order is the identifier-by-identifier order of semver, a shorter list being the lower one
            // when all of its identifiers are equal.
            (false, false) => self.pre.cmp(&other.pre),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap_or_else(|| panic!("{text} should parse"))
    }

    #[test]
    fn the_core_numbers_compare_as_numbers() {
        assert!(v("0.1.10") > v("0.1.9"));
        assert!(v("0.2.0") > v("0.1.99"));
        assert!(v("1.0.0") > v("0.99.99"));
        assert_eq!(v("0.1.0"), v("0.1.0"));
    }

    #[test]
    fn a_release_is_newer_than_its_own_previews() {
        assert!(v("0.1.1") > v("0.1.1-preview.20261203.19"));
        assert!(v("0.1.1-preview.20261203.19") < v("0.1.1"));
        // A preview of the next patch is newer than the last stable release.
        assert!(v("0.1.1-preview.20261203.19") > v("0.1.0"));
    }

    #[test]
    fn previews_compare_by_date_then_by_run_number_as_numbers() {
        assert!(v("0.1.1-preview.20261204.2") > v("0.1.1-preview.20261203.19"));
        assert!(v("0.1.1-preview.20261203.100") > v("0.1.1-preview.20261203.99"));
        assert!(v("0.1.1-preview.20261203.19") == v("0.1.1-preview.20261203.19"));
    }

    #[test]
    fn numbers_are_below_words_and_a_longer_list_is_higher() {
        assert!(v("1.0.0-alpha") < v("1.0.0-alpha.1"));
        assert!(v("1.0.0-alpha.1") < v("1.0.0-alpha.beta"));
        assert!(v("1.0.0-alpha.beta") < v("1.0.0-beta"));
        assert!(v("1.0.0-rc.1") < v("1.0.0"));
    }

    #[test]
    fn text_the_feed_would_not_write_is_refused() {
        for bad in [
            "",
            "1",
            "1.2",
            "1.2.3.4",
            "01.2.3",
            "1.02.3",
            "1.2.x",
            "1.2.3-",
            "1.2.3-a..b",
            "1.2.3-a_b",
            "v1.2.3",
            "1.2.3+build",
        ] {
            assert!(Version::parse(bad).is_none(), "{bad:?} should be refused");
        }
    }

    #[test]
    fn the_channel_follows_the_pre_release_word() {
        assert_eq!(v("0.1.0").channel(), Channel::Stable);
        assert_eq!(v("0.1.1-preview.20261203.19").channel(), Channel::Preview);
        assert_eq!(v("0.2.0-rc.1").channel(), Channel::Stable);
        assert_eq!(Channel::Preview.name(), "preview");
        assert_eq!(Channel::Stable.name(), "stable");
    }

    #[test]
    fn a_version_shows_its_text() {
        assert_eq!(v("0.1.1-preview.20261203.19").to_string(), "0.1.1-preview.20261203.19");
        assert!(v("0.1.1-preview.1").is_prerelease());
        assert!(!v("0.1.1").is_prerelease());
    }
}
