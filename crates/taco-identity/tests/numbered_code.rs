//! Point 10 of the review of PR 132: a code copied with its numbers (the file of `taco-node init`,
//! the window of a new code) is read as typed. A number with a dot before a word ("1.", "12.") is
//! a mark and is left out when it carries the number of the word after it. A mark out of order is
//! an error of its own; a number without a dot is a word that is not on the list. The codes are
//! invented here.

use taco_identity::{CodeError, RecoveryCode};

/// The code as `taco-node init` writes it: three lines of four numbered words.
fn numbered(code: &RecoveryCode) -> String {
    let mut out = String::new();
    for (i, word) in code.words().iter().enumerate() {
        out.push_str(&format!("{:>2}. {word:<10}", i + 1));
        if i % 4 == 3 {
            out.push('\n');
        }
    }
    out
}

#[test]
fn a_numbered_code_gives_the_same_key() {
    let code = RecoveryCode::from_entropy([5; 16]);
    let group = code.key().id();
    let text = numbered(&code);
    assert!(text.starts_with(" 1. ") && text.contains("12. "), "{text}");
    let read = RecoveryCode::parse(&text).expect("the numbered code is read");
    assert_eq!(read.key().id(), group);
    assert_eq!(RecoveryCode::check_partial(&text, &group), (12, None));
    // Numbers on some words only, as a person copies them, are read too.
    let words = code.words();
    let some = format!("1. {} {} 3. {} {}", words[0], words[1], words[2], words[3..].join(" "));
    assert_eq!(RecoveryCode::parse_for(&some, &group).unwrap().id(), group);
}

#[test]
fn a_mark_out_of_order_or_a_bare_number_is_refused() {
    let code = RecoveryCode::from_entropy([5; 16]);
    let group = code.key().id();
    let words = code.words();
    // "2." before the first word: the mark says another word than the one after it.
    let swapped = format!("2. {} 1. {}", words[0], words[1..].join(" "));
    assert_eq!(RecoveryCode::parse(&swapped).err(), Some(CodeError::Numbering(1)));
    assert_eq!(RecoveryCode::check_partial(&swapped, &group).1, Some(CodeError::Numbering(1)));
    // A mark past the twelfth word, and two marks in a row.
    let thirteen = format!("{} 13.", words.join(" "));
    assert_eq!(RecoveryCode::parse(&thirteen).err(), Some(CodeError::Numbering(13)));
    let twice = format!("1. 2. {}", words.join(" "));
    assert_eq!(RecoveryCode::parse(&twice).err(), Some(CodeError::Numbering(1)));
    // A number without a dot is a word, and not one of the list.
    let bare = format!("1 {}", words.join(" "));
    assert_eq!(RecoveryCode::parse(&bare).err(), Some(CodeError::UnknownWord(1)));
    assert_eq!(RecoveryCode::check_partial(&bare, &group).1, Some(CodeError::UnknownWord(1)));
}

#[test]
fn a_mark_being_typed_is_no_problem_yet() {
    let code = RecoveryCode::from_entropy([5; 16]);
    let group = code.key().id();
    let first = code.words()[0];
    // "1" may become "1."; the words so far do not count the marks.
    assert_eq!(RecoveryCode::check_partial("1", &group), (0, None));
    assert_eq!(RecoveryCode::check_partial("1.", &group), (0, None));
    assert_eq!(RecoveryCode::check_partial(&format!("1. {first} 2"), &group), (1, None));
    assert_eq!(RecoveryCode::check_partial(&format!("1. {first} 3. "), &group).1, Some(CodeError::Numbering(2)));
}
