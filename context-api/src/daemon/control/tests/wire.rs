use super::*;

#[test]
fn controls_round_trip() {
    for control in controls() {
        round_trip(control.clone());
        round_trip(ControlRequest {
            id: Some(1),
            control,
        });
    }
}

#[test]
fn replies_round_trip() {
    for reply in replies() {
        round_trip(reply.clone());
        round_trip(ControlResponse {
            id: Some(1),
            outcome: ControlOutcome::Ok(reply),
        });
    }
    round_trip(ControlResponse {
        id: None,
        outcome: ControlOutcome::Error(ErrorResponse::from(&ApiError::UnknownTenant)),
    });
}

#[test]
fn events_round_trip() {
    for event in events() {
        round_trip(event);
    }
}

#[test]
fn wire_shapes() {
    let request: ControlRequest = serde_json::from_value(json!({
        "id": 1, "control": "lease", "graph": "g", "mode": "exclusive"
    }))
    .unwrap();
    assert_eq!(
        request,
        ControlRequest {
            id: Some(1),
            control: Control::Lease {
                graph: "g".into(),
                mode: LeaseMode::Exclusive,
                wait_ms: None,
                ttl_ms: None,
            },
        }
    );
    // `save` defaults to true, `force` to false.
    let close: Control =
        serde_json::from_value(json!({"control": "close", "graph": "g"})).unwrap();
    assert_eq!(
        close,
        Control::Close {
            graph: "g".into(),
            save: true,
            wait_ms: None,
            force: false,
        }
    );
    assert_eq!(
        serde_json::to_value(TenantKind::McpHttp).unwrap(),
        json!("mcp-http")
    );
    assert_eq!(
        serde_json::to_value(Event::Wait {
            request_id: None,
            graph: "g".into(),
            reason: WaitReason::WriterQueue,
            holder: None,
            position: 1,
            eta_ms: None,
            since: 5,
        })
        .unwrap(),
        json!({"event": "wait", "graph": "g", "reason": "writer_queue",
               "position": 1, "since": 5}),
        "an unknown estimate is absent, not null"
    );
}

#[test]
fn secrets_are_hidden_from_debug() {
    let hello = ControlReply::Hello {
        tenant_secret: Secret::new("s3cret-value"),
        public_id: "a1b2".into(),
        daemon: daemon(),
    };
    let issued = ControlReply::TokenIssued {
        name: "n".into(),
        token: Secret::new("t0ken-value"),
    };
    let issue = Control::TokenIssue {
        name: "n".into(),
        permissions: vec![],
        token: Some(Secret::new("u5er-value")),
    };
    for text in [
        format!("{hello:?}"),
        format!("{:?}", ControlResponse { id: None, outcome: ControlOutcome::Ok(hello.clone()) }),
        format!("{issued:?}"),
        format!("{:?}", ControlResponse { id: None, outcome: ControlOutcome::Ok(issued) }),
        format!("{issue:?}"),
        format!("{:?}", ControlRequest { id: None, control: issue.clone() }),
    ] {
        assert!(text.contains("***"), "{text}");
        for secret in ["s3cret-value", "t0ken-value", "u5er-value"] {
            assert!(!text.contains(secret), "{text}");
        }
    }
    assert_eq!(
        serde_json::to_value(&hello).unwrap()["tenant_secret"],
        json!("s3cret-value")
    );
}

#[test]
fn daemon_errors_carry_hints_and_estimates() {
    let unavailable = ErrorResponse::from(&ApiError::DaemonUnavailable {
        store: "/s".into(),
        reason: "connection refused".into(),
        hints: vec!["run `context-cli daemon status`".into(), "see .daemon.log".into()],
    });
    assert_eq!(unavailable.kind, ErrorKind::DaemonUnavailable);
    assert_eq!(unavailable.hint.as_deref(), Some("run `context-cli daemon status`"));
    assert_eq!(unavailable.hints.len(), 2);
    assert!(unavailable.to_string().ends_with("hint: see .daemon.log"));
    round_trip(unavailable);

    let incompatible = ErrorResponse::from(&ApiError::DaemonIncompatible {
        daemon: "0.4.0 (protocol 1)".into(),
        client: "0.5.0 (protocol 2)".into(),
        hints: vec!["context-cli daemon stop --force".into()],
    });
    assert_eq!(incompatible.kind, ErrorKind::DaemonIncompatible);
    round_trip(incompatible);

    let tenant = ErrorResponse::from(&ApiError::UnknownTenant);
    assert_eq!(tenant.kind, ErrorKind::UnknownTenant);
    assert_eq!(tenant.hints.len(), 1);
    round_trip(tenant);

    let busy = ErrorResponse::from(&ApiError::Busy {
        graph: "g".into(),
        holder: Some(holder()),
        eta_ms: Some(4000),
        reason: None,
    });
    assert_eq!(busy.kind, ErrorKind::Locked);
    assert_eq!(busy.eta_ms, Some(4000));
    assert_eq!(busy.holder, Some(holder()));
    round_trip(busy);

    let locked = ErrorResponse::from(&ApiError::Locked {
        graph: "g".into(),
        pid: Some(47102),
        eta_ms: None,
    });
    assert_eq!(locked.holder.and_then(|h| h.pid), Some(47102));
    assert_eq!(locked.eta_ms, None);

    let closed = ErrorResponse::from(&ApiError::Closed {
        graph: "g".into(),
        eta_ms: Some(10),
    });
    assert_eq!(closed.kind, ErrorKind::Closed);
    assert_eq!(closed.eta_ms, Some(10));
    round_trip(closed);
}
