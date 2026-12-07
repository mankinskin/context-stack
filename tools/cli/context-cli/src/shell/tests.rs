use super::words::{
    line_words,
    split,
};

fn words(line: &str) -> Vec<String> {
    split(line).unwrap()
}

#[test]
fn split_keeps_hash_inside_a_line() {
    assert_eq!(words("vertex g #3"), ["vertex", "g", "#3"]);
    assert_eq!(words("a#b #"), ["a#b", "#"]);
}

#[test]
fn split_posix_quotes_and_escapes() {
    assert_eq!(words("vertex g '#3'"), ["vertex", "g", "#3"]);
    assert_eq!(words("read g \"a b\""), ["read", "g", "a b"]);
    assert_eq!(words("read g a\\ b"), ["read", "g", "a b"]);
    assert_eq!(words("'it'\\''s'"), ["it's"]);
    assert_eq!(words(r#""\"\\\$\n""#), [r#""\$\n"#]);
    assert_eq!(words("'' x"), ["", "x"]);
    assert_eq!(words("  a \t b  "), ["a", "b"]);
}

#[test]
fn comment_lines_have_no_words() {
    assert!(line_words("# comment").unwrap().is_empty());
    assert!(line_words("  # comment").unwrap().is_empty());
    assert!(line_words("   ").unwrap().is_empty());
    assert_eq!(line_words("  vertex g #3 ").unwrap(), ["vertex", "g", "#3"]);
}

#[test]
fn split_rejects_unclosed_quotes() {
    assert!(split("read g 'abc").is_err());
    assert!(split("read g \"abc").is_err());
    assert!(split("read g abc\\").is_err());
}
