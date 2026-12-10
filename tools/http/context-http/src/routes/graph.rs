//! The graph routes: `/v1/execute` and the REST convenience routes.

use axum::{
    body::{
        Body,
        Bytes,
    },
    extract::{
        rejection::BytesRejection,
        FromRequest,
        Path,
        Query,
        Request as HttpRequest,
        State,
    },
    http::{
        header,
        HeaderMap,
    },
    response::{
        IntoResponse,
        Response as HttpResponse,
    },
    Extension,
};
use std::collections::HashMap;

use context_api::{
    command::DRY_RUN_REMOVED,
    framed::INPUTS_CONTENT_TYPE,
    types::{
        Gate,
        Input,
        LabelWidth,
        Limits,
        RenderFormat,
        SavePolicy,
        SearchView,
        Span,
        Split,
        VertexRef,
    },
    Command,
    CommandResult,
    ControlRequest,
    TokenPermission,
    Outcome,
    Request,
    Response,
};
use context_daemon::{
    Caller,
    ExecOptions,
};
use serde::{
    de::IgnoredAny,
    Deserialize,
};

use super::{
    control_reply,
    params::{
        bool_param,
        enum_param,
        known_params,
        observe_token,
        parsed_param,
        run_without_params,
        u64_param,
        usize_param,
        Params,
    },
    read_stream::{
        framed_request,
        Limits as FramedLimits,
    },
    reply::{
        bad_request,
        body,
        refused,
        utf8_text,
        Rejected,
    },
    reply,
};
use crate::state::{
    Access,
    AppState,
};

/// Whether a request body is a control (`{"control": ...}`).
#[derive(Deserialize)]
struct Probe {
    #[serde(default)]
    control: Option<IgnoredAny>,
}

/// A graph [`Request`] or a [`ControlRequest`]; `?wait_ms=` bounds the
/// waits of a graph command for locks held by others.
pub(super) async fn execute(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Extension(access): Extension<Access>,
    Query(params): Params,
    headers: HeaderMap,
    raw: Result<Bytes, BytesRejection>,
) -> HttpResponse {
    let parsed = (|| {
        known_params(&params, &["wait_ms"])?;
        let wait_ms = u64_param(&params, "wait_ms")?;
        let observe = observe_token(&headers)?;
        let raw = body(raw)?;
        let control = serde_json::from_slice::<Probe>(&raw)
            .is_ok_and(|probe| probe.control.is_some());
        if control {
            return serde_json::from_slice::<ControlRequest>(&raw)
                .map(|control| Err((control, observe)))
                .map_err(|err| bad_request(format!("invalid control: {err}")));
        }
        serde_json::from_slice::<Request>(&raw)
            .map(|request| Ok((request, ExecOptions { wait_ms, observe, ..ExecOptions::default() })))
            .map_err(|err| bad_request(format!("invalid request: {err}")))
    })();
    match parsed {
        Ok(Ok((request, opts))) =>
            reply(state.execute_with(caller, &access, request, opts).await),
        Ok(Err((control, observe))) => control_reply(
            state
                .control_with(caller, &access, control, ExecOptions { observe, ..ExecOptions::default() })
                .await,
        ),
        Err(rejected) => rejected.into_response(),
    }
}

pub(super) async fn run(
    state: &AppState,
    caller: Caller,
    access: &Access,
    command: Command,
) -> HttpResponse {
    reply(state.execute_as(caller, access, Request::new(command), None).await)
}

pub(super) async fn list(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Extension(access): Extension<Access>,
    Query(params): Params,
) -> HttpResponse {
    run_without_params(&state, caller, &access, &params, Command::List).await
}

pub(super) async fn info(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Extension(access): Extension<Access>,
    Path(graph): Path<String>,
    Query(params): Params,
) -> HttpResponse {
    run_without_params(&state, caller, &access, &params, Command::Info { graph }).await
}

pub(super) async fn save(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Extension(access): Extension<Access>,
    Path(graph): Path<String>,
    Query(params): Params,
) -> HttpResponse {
    run_without_params(&state, caller, &access, &params, Command::Save { graph }).await
}

pub(super) async fn search(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Extension(access): Extension<Access>,
    Path(graph): Path<String>,
    Query(params): Params,
) -> HttpResponse {
    let command: Result<Command, Rejected> = (|| {
        known_params(&params, &["q", "view", "limit", "label_width"])?;
        let query = params
            .get("q")
            .cloned()
            .ok_or_else(|| bad_request("missing query parameter q"))?;
        let view: Option<SearchView> = enum_param(&params, "view")?;
        let limits = Limits {
            limit: usize_param(&params, "limit")?,
            label_width: parsed_param::<LabelWidth>(&params, "label_width")?,
            ..Limits::default()
        };
        Ok(Command::Search {
            graph,
            query,
            view: view.unwrap_or_default(),
            limits,
        })
    })();
    match command {
        Ok(command) => run(&state, caller, &access, command).await,
        Err(rejected) => rejected.into_response(),
    }
}

pub(super) async fn vertex(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Extension(access): Extension<Access>,
    Path((graph, vertex)): Path<(String, String)>,
    Query(params): Params,
) -> HttpResponse {
    let command: Result<Command, Rejected> = (|| {
        known_params(&params, &["label_width", "span"])?;
        Ok(Command::Vertex {
            graph,
            vertex: VertexRef::parse_digits(vertex),
            limits: Limits {
                label_width: parsed_param::<LabelWidth>(&params, "label_width")?,
                span: parsed_param::<Span>(&params, "span")?,
                ..Limits::default()
            },
        })
    })();
    match command {
        Ok(command) => run(&state, caller, &access, command).await,
        Err(rejected) => rejected.into_response(),
    }
}

pub(super) async fn render(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Extension(access): Extension<Access>,
    Path(graph): Path<String>,
    Query(params): Params,
) -> HttpResponse {
    let command: Result<Command, Rejected> = (|| {
        known_params(
            &params,
            &["format", "root", "depth", "force", "label_width"],
        )?;
        let format: Option<RenderFormat> = enum_param(&params, "format")?;
        Ok(Command::Render {
            graph,
            format: format.unwrap_or_default(),
            root: params.get("root").cloned().map(VertexRef::parse_digits),
            depth: usize_param(&params, "depth")?,
            gate: Gate {
                force: bool_param(&params, "force")?,
                ..Gate::default()
            },
            limits: Limits {
                label_width: parsed_param::<LabelWidth>(&params, "label_width")?,
                ..Limits::default()
            },
        })
    })();
    let command = match command {
        Ok(command) => command,
        Err(rejected) => return rejected.into_response(),
    };
    let response = state.execute_as(caller, &access, Request::new(command), None).await;
    let content_type = match &response.outcome {
        Outcome::Ok(CommandResult::Render(output)) => match output.format {
            RenderFormat::Json => None,
            RenderFormat::Dot => Some("text/vnd.graphviz; charset=utf-8"),
            RenderFormat::Ascii
            | RenderFormat::AsciiDag
            | RenderFormat::Mermaid => Some("text/plain; charset=utf-8"),
        },
        _ => None,
    };
    match (content_type, response.outcome) {
        (Some(content_type), Outcome::Ok(CommandResult::Render(output))) => (
            [(header::CONTENT_TYPE, content_type)],
            Body::from(output.text.unwrap_or_default()),
        )
            .into_response(),
        (_, outcome) => reply(Response {
            id: response.id,
            outcome,
        }),
    }
}

/// `read` of the `text/plain` body as one input, or of a framed body
/// ([`context_api::framed`]) with all inputs of the read; the framed body
/// carries the options in its header and takes no query parameters.
pub(super) async fn read(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Extension(access): Extension<Access>,
    Path(graph): Path<String>,
    Query(params): Params,
    request: HttpRequest,
) -> HttpResponse {
    let observe = match observe_token(request.headers()) {
        Ok(observe) => observe,
        Err(rejected) => return rejected.into_response(),
    };
    let framed = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case(INPUTS_CONTENT_TYPE));
    let request = if framed {
        // A read needs `write`: checked before the body is read, so a token
        // without it cannot make the daemon buffer inputs.
        let limits = FramedLimits {
            max_body: state.config().max_body,
            max_read_total: state.config().max_read_total,
        };
        match known_params(&params, &[]).and_then(|()| access.check(Some(TokenPermission::Write)).map_err(refused)) {
            Ok(()) => framed_request(graph, request.into_body(), limits).await,
            Err(rejected) => Err(rejected),
        }
    } else {
        let raw = Bytes::from_request(request, &state).await;
        text_request(graph, &params, raw)
    };
    match request {
        Ok(request) => reply(
            state
                .execute_with(caller, &access, request, ExecOptions { observe, ..ExecOptions::default() })
                .await,
        ),
        Err(rejected) => rejected.into_response(),
    }
}

fn text_request(
    graph: String,
    params: &HashMap<String, String>,
    raw: Result<Bytes, BytesRejection>,
) -> Result<Request, Rejected> {
    known_params(params, &["split", "id", "label", "create", "dry_run"])?;
    // Removed; `false` from older clients is accepted and ignored.
    if bool_param(params, "dry_run")? {
        return Err(bad_request(DRY_RUN_REMOVED));
    }
    let text = utf8_text(Vec::from(body(raw)?), "request body")?;
    let split: Option<Split> = enum_param(params, "split")?;
    let id = u64_param(params, "id")?;
    let command = Command::Read {
        graph,
        inputs: vec![Input::Text {
            text,
            label: params.get("label").cloned(),
        }],
        split: split.unwrap_or_default(),
        create: bool_param(params, "create")?,
        save: SavePolicy::Auto,
        steps: false,
    };
    Ok(Request { id, command })
}
