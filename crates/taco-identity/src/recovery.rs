//! The recovery key of a group and its first form, the recovery code (docs/security.md, "Keys").
//!
//! The code is 12 words of the English BIP-39 list: 128 random bits and a 4-bit checksum, the first
//! four bits of SHA-256 of the random bits, as BIP-39 encodes them. The signing key is HKDF-SHA256
//! with the salt [`SALT`], the 16 random bytes as input key material and the info [`INFO`]. This
//! is not the BIP-39 seed: there is no PBKDF2 and no passphrase.
//!
//! No device stores the code or the key. The key is derived when the person types the code, signs
//! one member list and is dropped, which overwrites it (`ed25519-dalek` with `zeroize`).

use std::fmt;

use ed25519_dalek::SigningKey;
use hkdf::Hkdf;
use rand::RngCore;
use rand::rngs::OsRng;
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, Zeroizing};

use crate::keys::GroupId;
use crate::signed::Signer;

/// The HKDF salt of the recovery key.
pub const SALT: &[u8] = b"taco/recovery-key/1";
/// The HKDF info of the recovery key.
pub const INFO: &[u8] = b"ed25519 signing key";
/// Words in a code.
pub const WORDS: usize = 12;

fn word_list() -> &'static [&'static str; 2048] {
    bip39::Language::English.word_list()
}

/// What is wrong with a typed code, in the order the person meets it.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CodeError {
    /// Word `n` (counted from 1) is not on the list.
    #[error("word {0} is not on the list")]
    UnknownWord(usize),
    #[error("the code has {0} words; it has 12")]
    WordCount(usize),
    #[error("a word is wrong: the code does not check out")]
    Checksum,
    #[error("this code belongs to another group")]
    OtherGroup,
    /// The number before word `n` (counted from 1) is not `n.`: a word is missing, doubled or
    /// moved.
    #[error("the number before word {0} is not {0}")]
    Numbering(usize),
}

/// A recovery code: its 16 random bytes, overwritten when dropped.
pub struct RecoveryCode(Zeroizing<[u8; 16]>);

impl RecoveryCode {
    pub fn generate() -> Self {
        let mut bytes = Zeroizing::new([0u8; 16]);
        OsRng.fill_bytes(bytes.as_mut());
        Self(bytes)
    }

    /// A code from its 16 bytes (tests and the word parser).
    pub fn from_entropy(bytes: [u8; 16]) -> Self {
        Self(Zeroizing::new(bytes))
    }

    /// The 12 words, in order.
    pub fn words(&self) -> [&'static str; WORDS] {
        let checksum = Sha256::digest(&self.0[..])[0] >> 4;
        let mut words = [""; WORDS];
        for (i, word) in words.iter_mut().enumerate() {
            let mut index = 0usize;
            for bit in 0..11 {
                let at = i * 11 + bit;
                let set = if at < 128 { self.0[at / 8] >> (7 - at % 8) & 1 } else { checksum >> (3 - (at - 128)) & 1 };
                index = index << 1 | set as usize;
            }
            *word = word_list()[index];
        }
        words
    }

    /// The words separated by single spaces, overwritten when dropped.
    pub fn to_text(&self) -> Zeroizing<String> {
        Zeroizing::new(self.words().join(" "))
    }

    /// Reads a typed code. Words are separated by white space, compared without regard to case,
    /// and a word may be cut after its first four letters (which fix it on the list).
    ///
    /// A number with a dot before a word ("1.", "12.") is a mark, as the code is shown numbered by
    /// `taco-node init` and the window of a new code; it is left out when it is the number of the
    /// word after it, and is [`CodeError::Numbering`] otherwise. A number without a dot is a word,
    /// and not one of the list.
    pub fn parse(text: &str) -> Result<Self, CodeError> {
        let mut indices = Zeroizing::new([0u16; WORDS]);
        let mut count = 0usize;
        for typed in text.split_whitespace() {
            if let Some(number) = mark(typed) {
                if number != count + 1 || number > WORDS {
                    return Err(CodeError::Numbering(count + 1));
                }
                continue;
            }
            let index = find_word(typed).ok_or(CodeError::UnknownWord(count + 1))?;
            if count < WORDS {
                indices[count] = index;
            }
            count += 1;
        }
        if count != WORDS {
            return Err(CodeError::WordCount(count));
        }
        let mut bits = Zeroizing::new([0u8; 17]);
        for (i, index) in indices.iter().enumerate() {
            for bit in 0..11 {
                let at = i * 11 + bit;
                if index >> (10 - bit) & 1 == 1 {
                    bits[at / 8] |= 1 << (7 - at % 8);
                }
            }
        }
        indices.zeroize();
        let mut entropy = [0u8; 16];
        entropy.copy_from_slice(&bits[..16]);
        let code = Self::from_entropy(entropy);
        entropy.zeroize();
        if Sha256::digest(&code.0[..])[0] >> 4 != bits[16] >> 4 {
            return Err(CodeError::Checksum);
        }
        Ok(code)
    }

    /// Reads a typed code and checks that it is the code of `group`.
    pub fn parse_for(text: &str, group: &GroupId) -> Result<RecoveryKey, CodeError> {
        let key = Self::parse(text)?.key();
        if &key.id() != group {
            return Err(CodeError::OtherGroup);
        }
        Ok(key)
    }

    /// How far a code being typed is: the number of words so far and the first problem, if any. A
    /// code with fewer than 12 words and no unknown word has no problem yet.
    /// Marks of numbering ("1.") are left out as in [`parse`](Self::parse), and do not count as
    /// words.
    pub fn check_partial(text: &str, group: &GroupId) -> (usize, Option<CodeError>) {
        // No list of the words: the text is walked twice instead, so nothing is allocated.
        let tokens = text.split_whitespace().count();
        let open = !text.ends_with(char::is_whitespace);
        let mut count = 0usize;
        let mut problem = None;
        for (t, token) in text.split_whitespace().enumerate() {
            // The token being typed (the last, with no space after it) may still become a word or
            // a mark.
            let last_open = open && t + 1 == tokens;
            if let Some(number) = mark(token) {
                if problem.is_none() && (number != count + 1 || number > WORDS) {
                    problem = Some(CodeError::Numbering(count + 1));
                }
                continue;
            }
            if last_open && token.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            if problem.is_none() && find_word(token).is_none() && !(last_open && is_prefix_of_a_word(token)) {
                problem = Some(CodeError::UnknownWord(count + 1));
            }
            count += 1;
        }
        if problem.is_some() || count < WORDS {
            return (count, problem);
        }
        (count, Self::parse_for(text, group).err())
    }

    /// The recovery key this code stands for.
    pub fn key(&self) -> RecoveryKey {
        let hk = Hkdf::<Sha256>::new(Some(SALT), &self.0[..]);
        let mut okm = Zeroizing::new([0u8; 32]);
        hk.expand(INFO, okm.as_mut()).expect("32 bytes is a valid HKDF-SHA256 length");
        RecoveryKey(SigningKey::from_bytes(&okm))
    }
}

impl fmt::Debug for RecoveryCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RecoveryCode(..)")
    }
}

// The words of the list are lower-case ASCII. A typed word is compared with them byte by byte with
// ASCII letters folded, so that reading a code makes no lower-case copy of its words: a copy on
// the heap would be freed without being overwritten. A letter outside ASCII matches no word.

/// The number of a mark of numbering: one to three digits and a dot ("1.", "12."). Read without
/// an allocation, like the words.
fn mark(token: &str) -> Option<usize> {
    let digits = token.strip_suffix('.')?;
    if digits.is_empty() || digits.len() > 3 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(digits.bytes().fold(0usize, |n, b| n * 10 + usize::from(b - b'0')))
}

/// Whether `word` (from the list) starts with `typed`, ASCII case folded.
fn starts_with_folded(word: &str, typed: &str) -> bool {
    word.len() >= typed.len() && word.as_bytes()[..typed.len()].eq_ignore_ascii_case(typed.as_bytes())
}

fn find_word(typed: &str) -> Option<u16> {
    let list = word_list();
    let folded = || typed.bytes().map(|b| b.to_ascii_lowercase());
    if let Ok(i) = list.binary_search_by(|w| w.bytes().cmp(folded())) {
        return Some(i as u16);
    }
    if typed.len() < 4 {
        return None;
    }
    let mut found = list.iter().enumerate().filter(|(_, w)| starts_with_folded(w, typed));
    let first = found.next()?;
    found.next().is_none().then_some(first.0 as u16)
}

fn is_prefix_of_a_word(typed: &str) -> bool {
    word_list().iter().any(|w| starts_with_folded(w, typed))
}

/// The key that signs the member lists. Its public key is the group id. Overwritten when dropped.
pub struct RecoveryKey(SigningKey);

impl RecoveryKey {
    /// A key from a fresh code that is thrown away: for tests and for groups made by tests.
    pub fn generate() -> Self {
        RecoveryCode::generate().key()
    }

    pub fn id(&self) -> GroupId {
        GroupId::from_bytes(self.0.verifying_key().to_bytes()).expect("an ed25519 public key")
    }
}

impl fmt::Debug for RecoveryKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RecoveryKey({})", self.id().short())
    }
}

impl Signer for RecoveryKey {
    fn public_bytes(&self) -> [u8; 32] {
        self.0.verifying_key().to_bytes()
    }

    fn sign_bytes(&self, message: &[u8]) -> [u8; 64] {
        use ed25519_dalek::Signer as _;
        self.0.sign(message).to_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from_hex(hex: &str) -> [u8; 16] {
        let mut out = [0u8; 16];
        for (i, b) in out.iter_mut().enumerate() {
            *b = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap();
        }
        out
    }

    /// The 128-bit vectors of BIP-39 (the words only; Taco derives no BIP-39 seed).
    #[test]
    fn the_words_are_those_of_bip39() {
        let vectors = [
            (
                "00000000000000000000000000000000",
                "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about",
            ),
            (
                "7f7f7f7f7f7f7f7f7f7f7f7f7f7f7f7f",
                "legal winner thank year wave sausage worth useful legal winner thank yellow",
            ),
            (
                "80808080808080808080808080808080",
                "letter advice cage absurd amount doctor acoustic avoid letter advice cage above",
            ),
            ("ffffffffffffffffffffffffffffffff", "zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo wrong"),
        ];
        for (hex, words) in vectors {
            let code = RecoveryCode::from_entropy(from_hex(hex));
            assert_eq!(code.to_text().as_str(), words);
            let back = RecoveryCode::parse(words).unwrap();
            assert_eq!(&back.0[..], &from_hex(hex)[..]);
        }
    }

    #[test]
    fn the_key_is_hkdf_of_the_code_and_the_same_code_gives_the_same_group() {
        let code = RecoveryCode::from_entropy([7; 16]);
        let hk = Hkdf::<Sha256>::new(Some(b"taco/recovery-key/1".as_slice()), &[7u8; 16]);
        let mut okm = [0u8; 32];
        hk.expand(b"ed25519 signing key", &mut okm).unwrap();
        assert_eq!(code.key().0.to_bytes(), okm);
        let typed = RecoveryCode::parse(&code.to_text().to_uppercase()).unwrap();
        assert_eq!(typed.key().id(), code.key().id());
        assert_ne!(RecoveryCode::generate().key().id(), code.key().id());
    }

    #[test]
    fn typed_codes_are_checked_word_by_word() {
        let code = RecoveryCode::generate();
        let group = code.key().id();
        let text = code.to_text();
        // The first four letters of each word are enough.
        let short: Vec<String> = code.words().iter().map(|w| w.chars().take(4).collect()).collect();
        assert_eq!(RecoveryCode::parse_for(&short.join("  \n"), &group).unwrap().id(), group);
        let mut words: Vec<&str> = text.split(' ').collect();
        words[4] = "notaword";
        assert_eq!(RecoveryCode::parse(&words.join(" ")).unwrap_err(), CodeError::UnknownWord(5));
        assert_eq!(RecoveryCode::parse(&text[..text.rfind(' ').unwrap()]).unwrap_err(), CodeError::WordCount(11));
        // Swapping two different words breaks the checksum in nearly every code; find a pair that does.
        let words: Vec<&str> = text.split(' ').collect();
        let swapped = (1..WORDS).find_map(|i| {
            let mut w = words.clone();
            w.swap(0, i);
            matches!(RecoveryCode::parse(&w.join(" ")), Err(CodeError::Checksum)).then_some(())
        });
        assert!(swapped.is_some());
        let other = RecoveryKey::generate().id();
        assert!(matches!(RecoveryCode::parse_for(&text, &other), Err(CodeError::OtherGroup)));
    }

    #[test]
    fn a_partial_code_is_judged_as_it_is_typed() {
        let code = RecoveryCode::generate();
        let group = code.key().id();
        let text = code.to_text();
        let words: Vec<&str> = text.split(' ').collect();
        assert_eq!(RecoveryCode::check_partial("", &group), (0, None));
        assert_eq!(RecoveryCode::check_partial(&words[..3].join(" "), &group), (3, None));
        // A word cut in the middle is not an error while it is being typed.
        assert_eq!(RecoveryCode::check_partial("aba", &group), (1, None));
        assert_eq!(RecoveryCode::check_partial("aba ", &group), (1, Some(CodeError::UnknownWord(1))));
        assert_eq!(RecoveryCode::check_partial("qqq", &group), (1, Some(CodeError::UnknownWord(1))));
        assert_eq!(RecoveryCode::check_partial(&text, &group), (12, None));
    }

    #[test]
    fn debug_shows_no_secret() {
        let code = RecoveryCode::generate();
        assert!(!format!("{code:?}").contains(code.words()[0]));
        let key = code.key();
        assert!(format!("{key:?}").starts_with("RecoveryKey("));
    }
}
