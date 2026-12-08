//! Creating graphs and reading inputs.

use super::*;

#[test]
fn new_then_info() {
    let store = Store::new();
    store
        .cmd()
        .args(["new", "g"])
        .assert()
        .success()
        .stdout(predicate::str::contains("created g"));
    assert!(store.graph_path("g").is_file());
    match store.ok(&["info", "g"]) {
        CommandResult::Graph(summary) => {
            assert_eq!(summary.vertex_count, 0);
            assert_eq!(summary.input_count, 0);
        },
        other => panic!("{other:?}"),
    }
    // Stopping the daemon releases the graph's lock.
    common::stop_daemon(store.path());
    GraphStore::new(store.path())
        .open("g", OpenMode::Exclusive)
        .unwrap();
    // A second `new` refuses to overwrite; --force replaces.
    store
        .cmd()
        .args(["new", "g"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("already exists"));
    store.cmd().args(["new", "g", "--force"]).assert().success();
}

#[test]
fn create_from_args_files_stdin() {
    let store = Store::new();
    let file = store.path().join("notes.txt");
    fs::write(&file, "the brown fox\nthe brown dog").unwrap();
    let file_label = file.display().to_string();
    store
        .cmd()
        .args([
            "create",
            "g",
            "abcabca",
            "-f",
            file.to_str().unwrap(),
            "-",
            "-t",
            "-bcab",
        ])
        .write_stdin("brown bear")
        .assert()
        .success()
        .stdout(predicate::str::contains("created g from 4 inputs"));
    assert_eq!(
        input_labels(&store, "g"),
        ["<text>", file_label.as_str(), "<stdin>", "<text>"]
    );

    // Same graph as `Create` through the API.
    let other = tempfile::tempdir().unwrap();
    let session = Session::new(SessionConfig::new(other.path()));
    let text = |text: &str, label: Option<&str>| Input::Text {
        text: text.into(),
        label: label.map(str::to_string),
    };
    let response = common::execute(
        &session,
        Command::Create {
            graph: "g".into(),
            inputs: vec![
                text("abcabca", None),
                text("the brown fox\nthe brown dog", Some(&file_label)),
                text("brown bear", Some("<stdin>")),
                text("-bcab", None),
            ],
            split: Split::None,
            // A retry after `Locked` may find the empty graph of the failed attempt.
            overwrite: true,
        },
    );
    assert!(response.is_ok(), "{response:?}");
    let expected = common::graph_data(&GraphStore::new(other.path()), "g");
    let d = diff(&expected, &store.graph_data("g"));
    assert!(d.is_empty(), "{d}");

    // `create` on an existing graph needs --force.
    store
        .cmd()
        .args(["create", "g", "x"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("already exists"));
    store
        .cmd()
        .args(["create", "g", "x", "--force"])
        .assert()
        .success();
    assert_eq!(input_labels(&store, "g"), ["<text>"]);
}

/// A read above the progress threshold with piped stderr draws no
/// progress line; stdout is the same as with `-q`.
#[test]
fn piped_stderr_shows_no_progress() {
    let store = Store::new();
    let file = store.path().join("big.txt");
    let text: String = (0..2_048u32)
        .map(|n| char::from(b'a' + (n * 7 % 13) as u8))
        .collect();
    fs::write(&file, text).unwrap();
    let output = store
        .cmd()
        .args(["create", "g", "-f", file.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(
        !output.stderr.iter().any(|b| *b == b'\r' || *b == 0x1b),
        "{:?}",
        String::from_utf8_lossy(&output.stderr)
    );
    let quiet = store
        .cmd()
        .args(["-q", "create", "h", "-f", file.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8(output.stdout)
            .unwrap()
            .replace("created g", "created h")
            .replace("g.ctx", "h.ctx"),
        String::from_utf8(quiet.stdout).unwrap()
    );
}

#[test]
fn read_appends_and_saves_atomically() {
    let store = Store::new();
    store
        .cmd()
        .args(["create", "g", "abcabc"])
        .assert()
        .success();
    store
        .cmd()
        .args(["read", "g", "bcdbcd"])
        .assert()
        .success()
        .stdout(predicate::str::contains("read 1 input into g"));
    assert_eq!(input_labels(&store, "g").len(), 2);

    let before = fs::read(store.graph_path("g")).unwrap();
    let good = store.path().join("good.txt");
    let bad = store.path().join("bad.bin");
    fs::write(&good, "cdecde").unwrap();
    fs::write(&bad, [b'a', 0xff, 0xfe, b'b']).unwrap();
    store
        .cmd()
        .args([
            "read",
            "g",
            "-f",
            good.to_str().unwrap(),
            "-f",
            bad.to_str().unwrap(),
        ])
        .assert()
        .code(3)
        .stderr(
            predicate::str::contains("bad.bin")
                .and(predicate::str::contains("UTF-8")),
        );
    assert_eq!(
        fs::read(store.graph_path("g")).unwrap(),
        before,
        "graph file changed"
    );

    // --dry-run was removed: a usage error that reads nothing.
    store
        .cmd()
        .args(["read", "g", "xyzxyz", "--dry-run"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("--dry-run"));
    assert_eq!(fs::read(store.graph_path("g")).unwrap(), before);

    // --steps includes the reader steps.
    match store.ok(&["read", "g", "abcd", "--steps"]) {
        CommandResult::Read(report) =>
            assert!(report.inputs[0].steps.is_some()),
        other => panic!("{other:?}"),
    }
}

#[test]
fn read_missing_graph_hint() {
    let store = Store::new();
    store
        .cmd()
        .args(["read", "missing", "abc"])
        .assert()
        .code(1)
        .stderr(
            predicate::str::contains("not found")
                .and(predicate::str::contains("--create")),
        );
    assert!(!store.graph_path("missing").exists());
    store
        .cmd()
        .args(["read", "missing", "abc", "--create"])
        .assert()
        .success();
    assert!(store.graph_path("missing").is_file());
}

#[test]
fn split_lines() {
    let store = Store::new();
    store
        .cmd()
        .args(["create", "g", "--split", "lines"])
        .write_stdin("one line\n\nsecond line\nthird\n")
        .assert()
        .success();
    assert_eq!(
        input_labels(&store, "g"),
        ["<stdin>:1", "<stdin>:3", "<stdin>:4"]
    );
    store
        .cmd()
        .args(["read", "g", "-", "--split", "paragraphs"])
        .write_stdin("a b\nc d\n\ne f\n")
        .assert()
        .success();
    assert_eq!(input_labels(&store, "g").len(), 5);
}

#[test]
fn recursive_directory_input() {
    let store = Store::new();
    let notes = store.path().join("notes");
    fs::create_dir_all(notes.join("sub")).unwrap();
    fs::write(notes.join("b.md"), "bravo").unwrap();
    fs::write(notes.join("a.md"), "alpha").unwrap();
    fs::write(notes.join("skip.txt"), "skip").unwrap();
    fs::write(notes.join("sub/c.md"), "charlie").unwrap();
    let dir = notes.to_str().unwrap();
    store
        .cmd()
        .args(["create", "g", "-f", dir])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("--recursive"));
    store
        .cmd()
        .args(["create", "g", "-f", dir, "--recursive", "--glob", "*.md"])
        .assert()
        .success();
    let labels = input_labels(&store, "g");
    let names: Vec<_> = labels
        .iter()
        .map(|l| l.rsplit('/').next().unwrap().to_string())
        .collect();
    assert_eq!(names, ["a.md", "b.md", "c.md"]);
}

