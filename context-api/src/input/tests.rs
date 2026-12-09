use std::{
    fs,
    path::Path,
};

use super::*;
use crate::{
    command::Command,
    types::{
        GraphRef,
        SavePolicy,
    },
};

fn text(
    label: Option<&str>,
    text: &str,
) -> Input {
    Input::Text {
        text: text.into(),
        label: label.map(Into::into),
    }
}

fn pairs(sequences: &[Sequence]) -> Vec<(&str, &str)> {
    sequences
        .iter()
        .map(|s| (s.label.as_str(), s.text.as_str()))
        .collect()
}

#[test]
fn splitting() {
    let body = "one\n\n  \ntwo\nthree\n\n\nfour";
    let one = |by| split(vec![text(Some("f"), body)], by).unwrap();
    assert_eq!(
        pairs(&one(Split::Lines)),
        [("f:1", "one"), ("f:4", "two"), ("f:5", "three"), ("f:8", "four")]
    );
    assert_eq!(
        pairs(&one(Split::Paragraphs)),
        [("f:1", "one"), ("f:4", "two\nthree"), ("f:8", "four")]
    );
    assert_eq!(pairs(&one(Split::None)), [("f", body)]);
}

#[test]
fn an_empty_none_input_stays_one_empty_sequence() {
    let sequences = split(vec![text(Some("e"), "")], Split::None).unwrap();
    assert_eq!(pairs(&sequences), [("e", "")]);
    assert!(split(vec![text(None, "\n\n")], Split::Lines).unwrap().is_empty());
}

#[test]
fn crlf_lines_are_split_without_the_carriage_return() {
    let sequences = split(vec![text(Some("w"), "a\r\n\r\nb\r\n")], Split::Lines).unwrap();
    assert_eq!(pairs(&sequences), [("w:1", "a"), ("w:3", "b")]);
}

#[test]
fn unlabelled_text_is_called_text() {
    let sequences = split(vec![text(None, "x")], Split::None).unwrap();
    assert_eq!(pairs(&sequences), [("<text>", "x")]);
}

#[test]
fn split_rejects_files() {
    let file = Input::File { path: "a.txt".into() };
    assert!(matches!(
        split(vec![text(None, "x"), file], Split::None),
        Err(ApiError::InvalidInput(_))
    ));
}

fn read(
    inputs: Vec<Input>,
    by: Split,
) -> Command {
    Command::Read {
        graph: GraphRef::from("g"),
        inputs,
        split: by,
        create: true,
        save: SavePolicy::default(),
        steps: true,
    }
}

fn split_of(command: &Command) -> Vec<Sequence> {
    match command {
        Command::Read { inputs, split: by, .. }
        | Command::Create { inputs, split: by, .. } => split(inputs.clone(), *by).unwrap(),
        _ => panic!("not an input command"),
    }
}

#[test]
fn normalize_is_idempotent_for_split() {
    let body = "one\n\n  \ntwo\nthree\n\n\nfour";
    let cases = [
        (vec![text(Some("f"), body)], Split::None),
        (vec![text(Some("f"), body)], Split::Lines),
        (vec![text(Some("f"), body)], Split::Paragraphs),
        (vec![text(Some("w"), "a\r\n\r\nb\r\n")], Split::Lines),
        (vec![text(None, "x\ny"), text(Some("e"), "")], Split::Lines),
        (vec![text(Some("e"), "")], Split::None),
        (vec![text(None, "\n\n")], Split::Paragraphs),
    ];
    for (inputs, by) in cases {
        let command = read(inputs.clone(), by);
        let normal = normalize(command.clone()).unwrap();
        assert_eq!(split_of(&normal), split_of(&command), "{inputs:?} {by:?}");
        let Command::Read { inputs, split: by, create, steps, .. } = &normal else {
            panic!("normalize keeps the command");
        };
        assert_eq!(*by, Split::None);
        assert!(*create && *steps);
        assert!(inputs.iter().all(|i| matches!(i, Input::Text { label: Some(_), .. })));
        assert_eq!(normalize(normal.clone()).unwrap(), normal);
    }
}

#[test]
fn normalize_covers_create_and_leaves_other_commands() {
    let create = Command::Create {
        graph: GraphRef::from("g"),
        inputs: vec![text(Some("f"), "a\nb")],
        split: Split::Lines,
        overwrite: true,
    };
    let Command::Create { inputs, split: by, overwrite, .. } = normalize(create).unwrap() else {
        panic!("create stays create");
    };
    assert_eq!((inputs.len(), by, overwrite), (2, Split::None, true));
    assert_eq!(normalize(Command::List).unwrap(), Command::List);
}

#[test]
fn normalize_rejects_files() {
    let command = read(vec![Input::File { path: "a.txt".into() }], Split::None);
    assert!(matches!(normalize(command), Err(ApiError::InvalidInput(_))));
}

fn file(path: &Path) -> Vec<Input> {
    vec![Input::File { path: path.display().to_string() }]
}

#[test]
fn file_access() {
    let dir = tempfile::tempdir().unwrap();
    let inside = dir.path().join("a.txt");
    fs::write(&inside, "abc").unwrap();
    assert!(matches!(
        resolve_files(file(&inside), None),
        Err(ApiError::FileAccess(_))
    ));
    let resolved = resolve_files(file(&inside), Some(dir.path())).unwrap();
    assert_eq!(resolved, [text(Some(&inside.display().to_string()), "abc")]);
    let other = tempfile::tempdir().unwrap();
    let outside = other.path().join("b.txt");
    fs::write(&outside, "x").unwrap();
    assert!(matches!(
        resolve_files(file(&outside), Some(dir.path())),
        Err(ApiError::FileAccess(_))
    ));
    let binary = dir.path().join("bin");
    fs::write(&binary, [0xff, 0xfe]).unwrap();
    assert!(matches!(
        resolve_files(file(&binary), Some(dir.path())),
        Err(ApiError::InvalidInput(_))
    ));
    let missing = dir.path().join("missing");
    assert!(matches!(
        resolve_files(file(&missing), Some(dir.path())),
        Err(ApiError::InvalidInput(_))
    ));
}

#[test]
fn resolve_files_keeps_texts_and_order() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.txt");
    fs::write(&a, "A").unwrap();
    let inputs = vec![text(None, "t"), file(&a).remove(0), text(Some("l"), "u")];
    let resolved = resolve_files(inputs, Some(dir.path())).unwrap();
    assert_eq!(resolved[0], text(None, "t"));
    assert_eq!(resolved[1], text(Some(&a.display().to_string()), "A"));
    assert_eq!(resolved[2], text(Some("l"), "u"));
}

#[test]
fn dot_dot_cannot_leave_the_root() {
    let base = tempfile::tempdir().unwrap();
    let root = base.path().join("root");
    fs::create_dir(&root).unwrap();
    fs::write(base.path().join("secret"), "s").unwrap();
    let escaping = root.join("..").join("secret");
    assert!(matches!(
        resolve_files(file(&escaping), Some(&root)),
        Err(ApiError::FileAccess(_))
    ));
}

#[cfg(unix)]
#[test]
fn a_symlink_cannot_leave_the_root() {
    let base = tempfile::tempdir().unwrap();
    let root = base.path().join("root");
    fs::create_dir(&root).unwrap();
    fs::write(base.path().join("secret"), "s").unwrap();
    let link = root.join("link");
    std::os::unix::fs::symlink(base.path().join("secret"), &link).unwrap();
    assert!(matches!(
        resolve_files(file(&link), Some(&root)),
        Err(ApiError::FileAccess(_))
    ));
    let inside = root.join("in.txt");
    fs::write(&inside, "ok").unwrap();
    let good = root.join("good");
    std::os::unix::fs::symlink(&inside, &good).unwrap();
    assert!(resolve_files(file(&good), Some(&root)).is_ok());
}

#[test]
fn read_text_labels_and_checks_utf8() {
    let dir = tempfile::tempdir().unwrap();
    let ok = dir.path().join("ok");
    fs::write(&ok, "hi").unwrap();
    assert_eq!(read_text(&ok, "name").unwrap(), text(Some("name"), "hi"));
    let bad = dir.path().join("bad");
    fs::write(&bad, [0xff]).unwrap();
    assert!(matches!(read_text(&bad, "bad"), Err(ApiError::InvalidInput(_))));
    assert!(read_text(&dir.path().join("none"), "none").is_err());
}

#[test]
fn unreadable_files_below_the_root_are_io_errors() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let sub = root.join("sub");
    fs::create_dir(&sub).unwrap();
    assert!(matches!(read_text(&sub, "sub"), Err(ApiError::Io(_))));
    assert!(matches!(resolve_files(file(&sub), Some(&root)), Err(ApiError::Io(_))));
}
