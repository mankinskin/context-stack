//! JSON shapes of the wire protocol (plan D6, 1.4).

use context_api::{
    command::DRY_RUN_REMOVED,
    types::*,
    ApiError,
    Command,
    CommandResult,
    Outcome,
    Request,
    Response,
};
use ::serde_json::{
    json,
    Value,
};

use crate::common::*;

fn keys(value: &Value) -> Vec<&str> {
    let mut keys: Vec<&str> = value
        .as_object()
        .unwrap_or_else(|| panic!("not an object: {value}"))
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort();
    keys
}

#[test]
fn request_with_id_round_trips() {
    let request = Request::with_id(
        7,
        Command::Read {
            graph: "g".into(),
            inputs: vec![
                Input::Text {
                    text: "ab".into(),
                    label: Some("t".into()),
                },
                Input::File { path: "x.txt".into() },
            ],
            split: Split::Lines,
            create: true,
            save: SavePolicy::Defer,
            steps: true,
        },
    );
    let text = ::serde_json::to_string(&request).unwrap();
    let value: Value = ::serde_json::from_str(&text).unwrap();
    assert_eq!(value["id"], 7);
    assert_eq!(value["command"], "read");
    assert_eq!(value["inputs"][0], json!({"kind": "text", "text": "ab", "label": "t"}));
    assert_eq!(value["split"], "lines");
    assert_eq!(::serde_json::from_str::<Request>(&text).unwrap(), request);

    let without_id = ::serde_json::to_value(Request::new(Command::List)).unwrap();
    assert_eq!(without_id, json!({"command": "list"}));
}

#[test]
fn minimal_search_request_takes_defaults() {
    let request: Request =
        ::serde_json::from_str(r#"{"id":1,"command":"search","graph":"g","query":"ab"}"#).unwrap();
    assert_eq!(
        request,
        Request::with_id(
            1,
            Command::Search {
                graph: "g".into(),
                query: "ab".into(),
                view: SearchView::Summary,
                limits: Limits::default(),
            }
        )
    );
    let request: Request = ::serde_json::from_str(
        r#"{"command":"search","graph":"g","query":"ab","view":"parents","limits":{"limit":3}}"#,
    )
    .unwrap();
    let Command::Search { view, limits, .. } = request.command else {
        panic!("{request:?}");
    };
    assert_eq!(view, SearchView::Parents);
    assert_eq!(limits.limit, Some(3));
}

/// Old clients may still send the removed limits; they are ignored.
#[test]
fn removed_limits_are_ignored() {
    let request: Request = ::serde_json::from_str(
        r#"{"command":"search","graph":"g","query":"ab","limits":{"limit":3,"max_visited":10,"context_width":2,"max_depth":1}}"#,
    )
    .unwrap();
    let Command::Search { limits, .. } = request.command else {
        panic!("{request:?}");
    };
    assert_eq!(
        limits,
        Limits {
            limit: Some(3),
            ..Limits::default()
        }
    );
}

/// `label_width` is a number or `"full"`; `span` a `{start, end}` object.
#[test]
fn label_widths_and_spans() {
    let limits = |json: &str| {
        let request: Request = ::serde_json::from_str(&format!(
            r#"{{"command":"vertex","graph":"g","vertex":{{"index":3}},"limits":{json}}}"#
        ))
        .unwrap();
        let Command::Vertex { limits, .. } = request.command else {
            panic!("{request:?}");
        };
        limits
    };
    assert_eq!(limits(r#"{"label_width":80}"#).label_width, Some(LabelWidth::Chars(80)));
    assert_eq!(
        limits(r#"{"label_width":"full","span":{"start":2,"end":9}}"#),
        Limits {
            label_width: Some(LabelWidth::Full(FullLabel::Full)),
            span: Some(Span { start: 2, end: 9 }),
            ..Limits::default()
        }
    );
    let json = ::serde_json::to_value(Limits {
        label_width: Some(LabelWidth::Full(FullLabel::Full)),
        ..Limits::default()
    })
    .unwrap();
    assert_eq!(json["label_width"], "full");
}

/// The removed views and commands are unknown variants.
#[test]
fn removed_views_and_commands_are_rejected() {
    for request in [
        r#"{"command":"search","graph":"g","query":"ab","view":"occurrences"}"#,
        r#"{"command":"search","graph":"g","query":"ab","view":"contexts"}"#,
        r#"{"command":"stats","graph":"g"}"#,
    ] {
        let error = ::serde_json::from_str::<Request>(request).unwrap_err();
        assert!(error.to_string().contains("unknown variant"), "{request}: {error}");
    }
}

#[test]
fn ok_response_shape() {
    let token = TokenInfo {
        index: 3,
        width: 2,
        label: "ab".into(),
        label_truncated: false,
    };
    let response = Response {
        id: Some(1),
        outcome: Outcome::Ok(CommandResult::Search(SearchResult {
            graph: "g".into(),
            query: "ab".into(),
            outcome: SearchOutcome::Vertex { token },
            path: None,
            parents: None,
            parents_total: None,
        })),
    };
    let value = ::serde_json::to_value(&response).unwrap();
    assert_eq!(keys(&value), ["id", "ok"]);
    assert_eq!(value["id"], 1);
    assert_eq!(keys(&value["ok"]), ["search"]);
    let search = &value["ok"]["search"];
    assert_eq!(search["query"], "ab");
    assert_eq!(search["outcome"]["kind"], "vertex");
    assert_eq!(search["outcome"]["token"], json!({"index": 3, "width": 2, "label": "ab"}));
    assert_eq!(::serde_json::from_value::<Response>(value).unwrap(), response);
}

#[test]
fn error_response_shape() {
    let response = Response::from_result(
        Some(1),
        Err(ApiError::GraphNotFound { graph: "g".into() }),
    );
    let value = ::serde_json::to_value(&response).unwrap();
    assert_eq!(keys(&value), ["error", "id"]);
    assert_eq!(value["error"]["kind"], "not_found");
    assert!(value["error"]["message"].as_str().unwrap().contains("'g'"));
    assert!(value["error"]["hint"].is_string());
    assert_eq!(::serde_json::from_value::<Response>(value).unwrap(), response);
}

#[test]
fn execute_echoes_the_request_id() {
    let env = Env::new();
    let response = env.session.execute(Request::with_id(42, Command::List));
    assert_eq!(response.id, Some(42));
    let response = env.session.execute(Request::with_id(
        43,
        Command::Info {
            graph: "missing".into(),
        },
    ));
    assert_eq!(response.id, Some(43));
    assert!(!response.is_ok());
}

#[test]
fn read_progress_events_are_backward_compatible() {
    use context_api::{
        Event,
        ReadPhase,
    };
    let old = json!({"event": "read_progress", "graph": "g", "request": 3, "input": 1, "chars": 4, "total": 9});
    let event: Event = ::serde_json::from_value(old.clone()).unwrap();
    assert_eq!(
        event,
        Event::ReadProgress {
            graph: "g".into(),
            request: Some(3),
            input: 1,
            chars: 4,
            total: 9,
            phase: None,
            label: None,
            inputs: None,
            request_chars: None,
            request_total: None,
        }
    );
    assert_eq!(::serde_json::to_value(&event).unwrap(), old);

    let new = Event::ReadProgress {
        graph: "g".into(),
        request: None,
        input: 1,
        chars: 9,
        total: 9,
        phase: Some(ReadPhase::Saving),
        label: Some("b.txt".into()),
        inputs: Some(2),
        request_chars: Some(12),
        request_total: Some(12),
    };
    let value = ::serde_json::to_value(&new).unwrap();
    assert_eq!(
        keys(&value),
        ["chars", "event", "graph", "input", "inputs", "label", "phase", "request_chars", "request_total", "total"]
    );
    assert_eq!(value["phase"], "saving");
    assert_eq!(::serde_json::from_value::<Event>(value).unwrap(), new);

    // The generated TypeScript type marks the new fields optional.
    let ts = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../packages/context-types/src/generated/Event.ts"),
    )
    .unwrap();
    for field in ["phase?: ReadPhase", "label?: string", "inputs?: number", "request_chars?: number", "request_total?: number"] {
        assert!(ts.contains(field), "Event.ts lacks `{field}`");
    }
}

/// Unknown command fields are errors. Older clients send the removed
/// `"dry_run": false` with every read: it is ignored and the read commits;
/// `true` is refused.
#[test]
fn unknown_command_fields_are_rejected() {
    let env = Env::new();
    create(&env.session, "g", &strings(&["abab"]));
    let before = info(&env.session, "g");
    let read = |dry_run: Value| {
        json!({
            "id": 1,
            "command": "read",
            "graph": "g",
            "inputs": [{ "kind": "text", "text": "xyz" }],
            "dry_run": dry_run,
        })
    };
    for (request, message) in [
        (read(json!(true)), DRY_RUN_REMOVED),
        (read(json!("no")), DRY_RUN_REMOVED),
        (json!({ "command": "info", "graph": "g", "bogus": 1 }), "unknown field `bogus`"),
        (json!({ "command": "read", "graph": "g", "inputs": [], "bogus": 1 }), "unknown field `bogus`"),
    ] {
        let error = ::serde_json::from_value::<Request>(request.clone()).unwrap_err();
        assert!(error.to_string().contains(message), "{request}: {error}");
    }
    assert_eq!(info(&env.session, "g"), before);

    let request: Request = ::serde_json::from_value(read(json!(false))).unwrap();
    assert_eq!(request.id, Some(1));
    assert!(!::serde_json::to_string(&request).unwrap().contains("dry_run"));
    let response = env.session.execute(request);
    assert!(response.is_ok(), "{response:?}");
    let after = info(&env.session, "g");
    assert_eq!(after.input_count, before.input_count + 1);
    assert!(after.vertex_count > before.vertex_count);
}
