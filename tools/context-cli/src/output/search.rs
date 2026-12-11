//! Text renderer of search results (one block per view).

use std::fmt::Write;

use context_api::types::{
    PathStep,
    SearchOutcome,
    SearchResult,
    TokenInfo,
};

use super::{
    graph::offsets,
    token,
};

pub(super) fn search(result: &SearchResult) -> String {
    let mut out = outcome(result);
    if let Some(path) = &result.path {
        let _ = write!(
            out,
            "\nhost {}  coverage {:?}  span [{}, {})  query [{}, {})",
            token(&path.root),
            path.coverage,
            path.span.start,
            path.span.end,
            path.query_start,
            path.checkpoint_position
        );
        let _ = write!(out, "\nstart: {}", steps(&path.root, &path.start_path));
        let _ = write!(out, "\nend:   {}", steps(&path.root, &path.end_path));
    }
    if let Some(parents) = &result.parents {
        let _ = write!(
            out,
            "\n{} parent{}",
            parents.len(),
            if parents.len() == 1 { "" } else { "s" }
        );
        if let Some(total) = result.parents_total.filter(|&t| t > parents.len()) {
            let _ = write!(out, " (of {total})");
        }
        for parent in parents {
            let _ = write!(
                out,
                "\n  {}  width {}  @{}",
                token(&parent.parent),
                parent.parent.width,
                offsets(&parent.offsets)
            );
        }
    }
    out
}

fn outcome(result: &SearchResult) -> String {
    match &result.outcome {
        SearchOutcome::NotFound { unknown_chars }
            if unknown_chars.is_empty() =>
            format!("not found: {:?}", result.query),
        SearchOutcome::NotFound { unknown_chars } => {
            let chars: Vec<_> =
                unknown_chars.iter().map(|c| format!("{c:?}")).collect();
            format!(
                "not found: {:?} contains unknown chars {}",
                result.query,
                chars.join(", ")
            )
        },
        SearchOutcome::Vertex { token: t } =>
            format!("found: vertex {} (width {})", token(t), t.width),
        SearchOutcome::InHost { host, span } => format!(
            "found in host {} at [{}, {})",
            token(host),
            span.start,
            span.end
        ),
        SearchOutcome::Partial {
            host,
            matched_chars,
            query_chars,
            ..
        } => {
            let matched: String =
                result.query.chars().take(*matched_chars).collect();
            format!(
                "partial: matched {:?} ({matched_chars}/{query_chars} chars) in host {}; full query not in graph",
                matched,
                token(host)
            )
        },
    }
}

/// `#812 ─@0→ #95 "brown" ─@0→ #7 "b"`.
fn steps(
    root: &TokenInfo,
    path: &[PathStep],
) -> String {
    let mut out = format!("#{}", root.index);
    if path.is_empty() {
        out = token(root);
    }
    for step in path {
        let _ = write!(out, " ─@{}→ {}", step.offset, token(&step.child));
    }
    out
}
