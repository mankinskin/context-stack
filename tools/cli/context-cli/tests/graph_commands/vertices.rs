//! Vertex lookup and rendering.

use super::*;

#[test]
fn vertex_by_index_and_text() {
    let store = Store::new();
    store
        .cmd()
        .args(["create", "g", "abcabca", "bcab"])
        .assert()
        .success();
    let CommandResult::Vertex(by_text) = store.ok(&["vertex", "g", "bca"])
    else {
        panic!()
    };
    assert_eq!(by_text.token.label, "bca");
    let index = format!("#{}", by_text.token.index);
    let CommandResult::Vertex(by_index) = store.ok(&["vertex", "g", &index])
    else {
        panic!()
    };
    assert_eq!(by_index, by_text);
    store
        .cmd()
        .args(["vertex", "g", "bca"])
        .assert()
        .success()
        .stdout(predicate::str::contains("parents"));
    store.cmd().args(["vertex", "g", "#9999"]).assert().code(1);
}

#[test]
fn vertex_composition_header() {
    let store = Store::new();
    store
        .cmd()
        .args(["create", "g", "abcabca", "bcab", "xyz"])
        .assert()
        .success();
    store
        .cmd()
        .args(["vertex", "g", "abcabca"])
        .assert()
        .success()
        .stdout(
            "#3 \"abcabca\"  width 7\n\
             composition: 3 children (overlapping cover)\n\
             \x20 @0     #4 \"abca\"\n\
             \x20 @1     #7 \"bcab\"\n\
             \x20 @3     #4 \"abca\"\n\
             parents: none\n\
             input: [0]\n",
        );
    store
        .cmd()
        .args(["vertex", "g", "xyz"])
        .assert()
        .success()
        .stdout(
            "#11 \"xyz\"  width 3\n\
             composition: 3 children (disjoint cover)\n\
             \x20 @0     #8 \"x\"\n\
             \x20 @1     #9 \"y\"\n\
             \x20 @2     #10 \"z\"\n\
             parents: none\n\
             input: [2]\n",
        );
}

#[test]
fn full_labels_and_spans() {
    let store = Store::new();
    let text: String = (0..60).map(|i| format!("word{} ", i % 7)).collect();
    let line: String = text.trim_end().to_string();
    let file = store.path().join("long.txt");
    fs::write(&file, format!("{line}\nsecond line\n")).unwrap();
    store
        .cmd()
        .args(["create", "g", "-f", file.to_str().unwrap(), "short"])
        .assert()
        .success();
    let full = fs::read_to_string(&file).unwrap();
    let width = full.chars().count();
    let CommandResult::Inputs(list) = store.ok(&["inputs", "g"]) else {
        panic!()
    };
    assert!(list.items.iter().all(|item| item.vertex.is_none()));
    let index = format!("#{}", list.items[0].token);

    // --label-width full: the whole input text.
    let CommandResult::Vertex(info) =
        store.ok(&["vertex", "g", &index, "--label-width", "full"])
    else {
        panic!()
    };
    assert_eq!((info.token.label.as_str(), info.token.label_truncated), (full.as_str(), false));
    let CommandResult::Vertex(info) = store.ok(&["vertex", "g", &index]) else {
        panic!()
    };
    assert_eq!(info.token.label.chars().count(), 80);
    store
        .cmd()
        .args(["vertex", "g", &index, "--label-width", "full"])
        .assert()
        .success()
        .stdout(predicate::str::contains(format!("{index} \"{}\"  width {width}", full.escape_debug())));

    // --span A..B: that slice.
    let CommandResult::Vertex(info) =
        store.ok(&["vertex", "g", &index, "--span", "100..150"])
    else {
        panic!()
    };
    let slice: String = full.chars().skip(100).take(50).collect();
    assert_eq!(info.token.label, slice);
    store
        .cmd()
        .args(["vertex", "g", &index, "--span", "100..150"])
        .assert()
        .success()
        .stdout(predicate::str::starts_with(format!("{index} chars 100..150 \"{slice}\"")));
    store
        .cmd()
        .args(["vertex", "g", &index, "--span", &format!("0..{}", width + 1)])
        .assert()
        .code(1)
        .stderr(predicate::str::contains(format!("width {width}")));
    store
        .cmd()
        .args(["vertex", "g", &index, "--span", "5"])
        .assert()
        .code(2);

    // inputs: the vertex text only with --label-width.
    let plain = store.cmd().args(["inputs", "g"]).output().unwrap();
    assert_eq!(String::from_utf8(plain.stdout).unwrap().lines().count(), 3);
    store
        .cmd()
        .args(["inputs", "g", "--label-width", "full", "--limit", "1"])
        .assert()
        .success()
        .stdout(predicate::str::contains(format!("\"{}\"", full.escape_debug())));
    let CommandResult::Inputs(list) =
        store.ok(&["inputs", "g", "--label-width", "full", "--limit", "1"])
    else {
        panic!()
    };
    assert_eq!(list.items.len(), 1);
    assert_eq!(list.items[0].vertex.as_ref().unwrap().label, full);
}

