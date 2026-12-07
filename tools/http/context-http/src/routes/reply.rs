//! Reply bodies: responses with the status of their outcome, and refused
//! requests.

use axum::{
    body::Bytes,
    extract::rejection::BytesRejection,
    http::StatusCode,
    response::{
        IntoResponse,
        Response as HttpResponse,
    },
    Json,
};
use context_api::{
    ErrorKind,
    ErrorResponse,
    Outcome,
    Response,
};

use super::status_for;

/// The response JSON with the status of its outcome.
pub(crate) fn reply(response: Response) -> HttpResponse {
    let status = match &response.outcome {
        Outcome::Ok(_) => StatusCode::OK,
        Outcome::Error(error) => status_for(error.kind),
    };
    (status, Json(response)).into_response()
}

pub(crate) fn error(
    kind: ErrorKind,
    message: impl Into<String>,
) -> ErrorResponse {
    ErrorResponse::new(kind, message)
}

pub(crate) fn error_reply(
    status: StatusCode,
    error: ErrorResponse,
) -> HttpResponse {
    (status, Json(Response::error(None, error))).into_response()
}

/// A refused request, replied as `{"error": ...}` with its status.
pub(super) struct Rejected(StatusCode, ErrorResponse);

impl IntoResponse for Rejected {
    fn into_response(self) -> HttpResponse {
        error_reply(self.0, self.1)
    }
}

pub(super) fn bad_request(message: impl Into<String>) -> Rejected {
    Rejected(
        StatusCode::BAD_REQUEST,
        error(ErrorKind::InvalidInput, message),
    )
}

/// The request body, or the error reply of a failed read (413 above the
/// body limit).
pub(super) fn body(body: Result<Bytes, BytesRejection>) -> Result<Bytes, Rejected> {
    body.map_err(|rejection| {
        let status = rejection.status();
        let kind = if status == StatusCode::PAYLOAD_TOO_LARGE {
            ErrorKind::TooLarge
        } else {
            ErrorKind::InvalidInput
        };
        Rejected(status, error(kind, rejection.body_text()))
    })
}
