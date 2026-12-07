use super::*;

#[test]
fn control_requests_reject_unknown_fields() {
    for value in [
        json!({"control": "release", "graph": "g", "future": 1}),
        json!({"id": 2, "control": "status", "future": true}),
    ] {
        assert!(serde_json::from_value::<ControlRequest>(value.clone()).is_err(), "{value}");
    }
    assert!(
        serde_json::from_value::<Control>(
            json!({"control": "release", "graph": "g", "future": 1})
        )
        .is_err()
    );
    let ok: ControlRequest =
        serde_json::from_value(json!({"id": 2, "control": "status"})).unwrap();
    assert_eq!(ok.control, Control::Status {});
}

/// A daemon from before the tenant limit sends settings without it.
#[test]
fn settings_without_a_tenant_limit_are_read() {
    let mut value = serde_json::to_value(ControlReply::Status { status: status() }).unwrap();
    value["status"]["settings"].as_object_mut().unwrap().remove("max_tenants_per_token");
    let reply: ControlReply = serde_json::from_value(value).unwrap();
    let ControlReply::Status { status } = reply else { panic!("{reply:?}") };
    assert_eq!(status.settings.max_tenants_per_token, None);
}

#[test]
fn unknown_fields_are_ignored() {
    let reply: ControlReply = serde_json::from_value(json!({
        "reply": "released", "graph": "g", "future": 1
    }))
    .unwrap();
    assert_eq!(reply, ControlReply::Released { graph: "g".into() });
    let event: Event = serde_json::from_value(json!({
        "event": "wait_end", "graph": "g", "request_id": 1, "future": []
    }))
    .unwrap();
    assert_eq!(
        event,
        Event::WaitEnd {
            request_id: Some(1),
            graph: "g".into()
        }
    );
    let error: ErrorResponse = serde_json::from_value(json!({
        "kind": "io", "message": "m", "future": 1
    }))
    .unwrap();
    assert_eq!(error.kind, ErrorKind::Io);
    assert!(error.hints.is_empty() && error.eta_ms.is_none());
}

#[test]
fn unknown_variants_become_unknown() {
    let event: Event = serde_json::from_value(json!({
        "event": "from_the_future", "graph": "g", "n": 1
    }))
    .unwrap();
    assert_eq!(event, Event::Unknown);
    let reply: ControlReply = serde_json::from_value(json!({
        "reply": "from_the_future", "n": 1
    }))
    .unwrap();
    assert_eq!(reply, ControlReply::Unknown);
    let error: ErrorResponse = serde_json::from_value(json!({
        "kind": "from_the_future", "message": "m", "hints": ["h"]
    }))
    .unwrap();
    assert_eq!(error.kind, ErrorKind::Unknown);
    assert_eq!(error.hints, ["h"]);
    let wait: Event = serde_json::from_value(json!({
        "event": "wait", "graph": "g", "reason": "from_the_future",
        "position": 0, "since": 1
    }))
    .unwrap();
    assert!(matches!(
        wait,
        Event::Wait {
            reason: WaitReason::Unknown,
            ..
        }
    ));
    let holder: WaitHolder =
        serde_json::from_value(json!({"kind": "from_the_future"})).unwrap();
    assert_eq!(holder.kind, Some(TenantKind::Unknown));
}

#[test]
fn old_error_responses_still_parse() {
    let old = json!({"kind": "locked", "message": "m", "hint": "h"});
    let error: ErrorResponse = serde_json::from_value(old).unwrap();
    assert_eq!(error.kind, ErrorKind::Locked);
    assert_eq!(error.hint.as_deref(), Some("h"));
    assert!(error.hints.is_empty() && error.holder.is_none());
    // Existing errors serialize exactly as before.
    let value = serde_json::to_value(ErrorResponse::from(&ApiError::Busy {
        graph: "g".into(),
        holder: None,
        eta_ms: None,
        reason: None,
    }))
    .unwrap();
    assert_eq!(
        value,
        json!({"kind": "locked",
               "message": "graph 'g' is in use by another command; retry when it finishes"})
    );
}
