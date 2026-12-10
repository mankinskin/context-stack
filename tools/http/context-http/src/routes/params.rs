//! Parsing of query parameters.

use std::collections::HashMap;

use axum::{
    extract::Query,
    http::HeaderMap,
    response::{
        IntoResponse,
        Response as HttpResponse,
    },
};
use context_api::{
    Command,
    ObserveToken,
    OBSERVE_HEADER,
};
use context_daemon::Caller;
use serde::de::DeserializeOwned;

use super::{
    graph::run,
    reply::{
        bad_request,
        Rejected,
    },
};
use crate::state::{
    Access,
    AppState,
};

pub(super) type Params = Query<HashMap<String, String>>;

/// Refuse query parameters a route does not know, so a misspelled or
/// removed option never runs as a different command.
pub(super) fn known_params(
    params: &HashMap<String, String>,
    known: &[&str],
) -> Result<(), Rejected> {
    let mut unknown: Vec<&str> = params
        .keys()
        .map(String::as_str)
        .filter(|name| !known.contains(name))
        .collect();
    if unknown.is_empty() {
        return Ok(());
    }
    unknown.sort_unstable();
    let expected = if known.is_empty() {
        "this route takes none".to_string()
    } else {
        format!("expected {}", known.join(", "))
    };
    Err(bad_request(format!(
        "unknown query parameter{} {}; {expected}",
        if unknown.len() == 1 { "" } else { "s" },
        unknown.join(", ")
    )))
}

/// Run `command` unless the request has query parameters.
pub(super) async fn run_without_params(
    state: &AppState,
    caller: Caller,
    access: &Access,
    params: &HashMap<String, String>,
    command: Command,
) -> HttpResponse {
    match known_params(params, &[]) {
        Ok(()) => run(state, caller, access, command).await,
        Err(rejected) => rejected.into_response(),
    }
}

/// A `snake_case` enum value of a query parameter.
pub(super) fn enum_param<T: DeserializeOwned>(
    params: &HashMap<String, String>,
    name: &str,
) -> Result<Option<T>, Rejected> {
    params
        .get(name)
        .map(|value| {
            serde_json::from_value(serde_json::Value::String(value.clone()))
                .map_err(|_| bad_request(format!("invalid {name} '{value}'")))
        })
        .transpose()
}

pub(super) fn u64_param(
    params: &HashMap<String, String>,
    name: &str,
) -> Result<Option<u64>, Rejected> {
    params
        .get(name)
        .map(|value| {
            value.parse().map_err(|_| {
                bad_request(format!(
                    "invalid {name} '{value}': expected a number"
                ))
            })
        })
        .transpose()
}

pub(super) fn usize_param(
    params: &HashMap<String, String>,
    name: &str,
) -> Result<Option<usize>, Rejected> {
    params
        .get(name)
        .map(|value| {
            value.parse().map_err(|_| {
                bad_request(format!(
                    "invalid {name} '{value}': expected a number"
                ))
            })
        })
        .transpose()
}

/// A parameter in its text form (`FromStr`, e.g. `label_width=full`,
/// `span=0..200`).
pub(super) fn parsed_param<T: std::str::FromStr<Err = String>>(
    params: &HashMap<String, String>,
    name: &str,
) -> Result<Option<T>, Rejected> {
    params
        .get(name)
        .map(|value| value.parse().map_err(bad_request))
        .transpose()
}

pub(super) fn bool_param(
    params: &HashMap<String, String>,
    name: &str,
) -> Result<bool, Rejected> {
    match params.get(name).map(String::as_str) {
        None | Some("false" | "0" | "no") => Ok(false),
        Some("" | "true" | "1" | "yes") => Ok(true),
        Some(value) => Err(bad_request(format!(
            "invalid {name} '{value}': expected true or false"
        ))),
    }
}

/// The token of `X-Context-Observe`, which names the request's progress
/// stream.
pub(super) fn observe_token(headers: &HeaderMap) -> Result<Option<ObserveToken>, Rejected> {
    let Some(value) = headers.get(OBSERVE_HEADER) else { return Ok(None) };
    value
        .to_str()
        .map_err(|_| "not text".to_string())
        .and_then(ObserveToken::parse)
        .map(Some)
        .map_err(|why| bad_request(format!("invalid {OBSERVE_HEADER} header: {why}")))
}
