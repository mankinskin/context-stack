//! The control routes: the controls of the daemon as REST calls.

use std::collections::HashMap;

use axum::{
    body::Bytes,
    extract::{
        rejection::BytesRejection,
        Path,
        Query,
        State,
    },
    http::StatusCode,
    response::{
        IntoResponse,
        Response as HttpResponse,
    },
    Extension,
    Json,
};
use context_api::{
    Control,
    ControlOutcome,
    ControlRequest,
    ControlResponse,
};
use context_daemon::Caller;
use serde::Deserialize;
use serde_json::{
    Map,
    Value,
};

use super::{
    params::{
        known_params,
        Params,
    },
    reply::{
        bad_request,
        body,
        Rejected,
    },
    status_for,
};
use crate::state::{
    Access,
    AppState,
};

/// The control response JSON with the status of its outcome.
pub(crate) fn control_reply(response: ControlResponse) -> HttpResponse {
    let status = match &response.outcome {
        ControlOutcome::Ok(_) => StatusCode::OK,
        ControlOutcome::Error(error) => status_for(error.kind),
    };
    (status, Json(response)).into_response()
}

/// Run control `name`: its fields are the JSON object of the body (empty:
/// none) plus the `graph` of the route.
pub(super) async fn control_route(
    state: &AppState,
    caller: Caller,
    access: &Access,
    params: &HashMap<String, String>,
    raw: Result<Bytes, BytesRejection>,
    name: &str,
    route: Option<(&str, String)>,
) -> HttpResponse {
    let control: Result<Control, Rejected> = (|| {
        known_params(params, &[])?;
        let raw = body(raw)?;
        let mut fields = if raw.iter().all(u8::is_ascii_whitespace) {
            Map::new()
        } else {
            match serde_json::from_slice::<Value>(&raw) {
                Ok(Value::Object(fields)) => fields,
                Ok(_) => return Err(bad_request("the body must be a JSON object")),
                Err(err) => return Err(bad_request(format!("invalid JSON: {err}"))),
            }
        };
        if fields.contains_key("control") {
            return Err(bad_request("the control is given by the route"));
        }
        if let Some((field, value)) = route {
            if fields.insert(field.into(), Value::String(value)).is_some() {
                return Err(bad_request(format!("the {field} is given by the route")));
            }
        }
        fields.insert("control".into(), Value::String(name.into()));
        Control::deserialize(Value::Object(fields))
            .map_err(|err| bad_request(format!("invalid {name}: {err}")))
    })();
    match control {
        Ok(control) => control_reply(
            state.control(caller, access, ControlRequest::new(control)).await,
        ),
        Err(rejected) => rejected.into_response(),
    }
}

pub(super) async fn hello(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Extension(access): Extension<Access>,
    Query(params): Params,
    raw: Result<Bytes, BytesRejection>,
) -> HttpResponse {
    control_route(&state, caller, &access, &params, raw, "hello", None).await
}

pub(super) async fn lease(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Extension(access): Extension<Access>,
    Query(params): Params,
    raw: Result<Bytes, BytesRejection>,
) -> HttpResponse {
    control_route(&state, caller, &access, &params, raw, "lease", None).await
}

pub(super) async fn release(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Extension(access): Extension<Access>,
    Path(graph): Path<String>,
    Query(params): Params,
    raw: Result<Bytes, BytesRejection>,
) -> HttpResponse {
    control_route(&state, caller, &access, &params, raw, "release", Some(("graph", graph)))
        .await
}

pub(super) async fn close(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Extension(access): Extension<Access>,
    Path(graph): Path<String>,
    Query(params): Params,
    raw: Result<Bytes, BytesRejection>,
) -> HttpResponse {
    control_route(&state, caller, &access, &params, raw, "close", Some(("graph", graph)))
        .await
}

pub(super) async fn status(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Extension(access): Extension<Access>,
    Query(params): Params,
    raw: Result<Bytes, BytesRejection>,
) -> HttpResponse {
    control_route(&state, caller, &access, &params, raw, "status", None).await
}

pub(super) async fn shutdown(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Extension(access): Extension<Access>,
    Query(params): Params,
    raw: Result<Bytes, BytesRejection>,
) -> HttpResponse {
    control_route(&state, caller, &access, &params, raw, "shutdown", None).await
}

pub(super) async fn configure(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Extension(access): Extension<Access>,
    Query(params): Params,
    raw: Result<Bytes, BytesRejection>,
) -> HttpResponse {
    control_route(&state, caller, &access, &params, raw, "configure", None).await
}

pub(super) async fn listen(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Extension(access): Extension<Access>,
    Query(params): Params,
    raw: Result<Bytes, BytesRejection>,
) -> HttpResponse {
    control_route(&state, caller, &access, &params, raw, "listen", None).await
}

pub(super) async fn unlisten(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Extension(access): Extension<Access>,
    Query(params): Params,
    raw: Result<Bytes, BytesRejection>,
) -> HttpResponse {
    control_route(&state, caller, &access, &params, raw, "unlisten", None).await
}

pub(super) async fn token_list(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Extension(access): Extension<Access>,
    Query(params): Params,
    raw: Result<Bytes, BytesRejection>,
) -> HttpResponse {
    control_route(&state, caller, &access, &params, raw, "token_list", None).await
}

pub(super) async fn token_issue(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Extension(access): Extension<Access>,
    Query(params): Params,
    raw: Result<Bytes, BytesRejection>,
) -> HttpResponse {
    control_route(&state, caller, &access, &params, raw, "token_issue", None).await
}

pub(super) async fn token_revoke(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Extension(access): Extension<Access>,
    Path(name): Path<String>,
    Query(params): Params,
    raw: Result<Bytes, BytesRejection>,
) -> HttpResponse {
    control_route(&state, caller, &access, &params, raw, "token_revoke", Some(("name", name))).await
}
