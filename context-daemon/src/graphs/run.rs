//! Executing a command against a graph.

use std::path::PathBuf;

use super::{
    Graphs,
    PendingSource,
};
use context_api::{
    command::{
        Command,
        CommandResult,
    },
    error::ApiError,
    event::Event,
    input,
    types::SavePolicy,
    util::sync::lock,
};

use super::read::{
    ReadJob,
    Target,
};
use crate::{
    ops,
    signals::RequestCreated,
    store::OpenMode,
};
use context_telemetry::emit;

impl Graphs {
    pub(super) fn run(
        &self,
        command: Command,
        pending: &PendingSource,
    ) -> Result<CommandResult, ApiError> {
        match command {
            Command::New { graph, overwrite } => {
                let slot = self.create(&graph, overwrite)?;
                Ok(CommandResult::Graph(Self::summary_of(&slot)))
            },
            Command::List => {
                let mut graphs = self.store.list()?;
                for summary in &mut graphs {
                    if let Ok(location) = self.store.resolve(&summary.name) {
                        if self.find_loaded(&location).is_some() {
                            *summary = self.summary(&summary.name, pending)?;
                        }
                    }
                }
                Ok(CommandResult::Graphs { graphs })
            },
            Command::Info { graph } => Ok(CommandResult::Graph(self.summary(&graph, pending)?)),
            Command::Delete { graph } => {
                self.release(&self.store.resolve(&graph)?)?;
                self.store.delete(&graph)?;
                Ok(CommandResult::Deleted {
                    graph: self.store.resolve(&graph)?.name,
                })
            },
            Command::Save { graph } => {
                let slot = self.loaded(&graph, OpenMode::Exclusive)?;
                let mut open = self.write_access(&slot)?;
                let report = open.save()?;
                slot.publish(&open);
                self.emit(Event::Saved {
                    graph: slot.location.name.clone(),
                    generation: report.generation,
                });
                Ok(CommandResult::Saved(report))
            },
            Command::Close { graph, save } => {
                let location = self.store.resolve(&graph)?;
                let slot = lock(&self.loaded).remove(&location.path);
                let mut saved = None;
                if let Some(slot) = slot {
                    let mut open = lock(&slot.open);
                    if save && open.is_dirty() {
                        saved = Some(self.save_open(&mut open)?);
                    }
                }
                Ok(CommandResult::Closed {
                    graph: location.name,
                    saved,
                })
            },
            Command::Read {
                graph,
                inputs,
                split,
                create,
                save,
                steps,
            } => {
                let sequences = input::split(inputs, split)?;
                self.read(ReadJob {
                    graph,
                    sequences,
                    target: Target::Named { create },
                    save,
                    steps,
                })
                .map(CommandResult::Read)
            },
            Command::Create {
                graph,
                inputs,
                split,
                overwrite,
            } => {
                let sequences = input::split(inputs, split)?;
                let slot = self.create_with(&graph, overwrite, false)?;
                emit!(RequestCreated {});
                // Not kept open: the read must reuse this slot and its lock.
                let target = match (!self.config.keep_open).then_some(slot) {
                    Some(slot) => Target::Created(slot),
                    None => Target::Named { create: false },
                };
                self.read(ReadJob {
                    graph,
                    sequences,
                    target,
                    save: SavePolicy::Now,
                    steps: false,
                })
                .map(CommandResult::Read)
            },
            Command::Search {
                graph,
                query,
                view: search_view,
                limits,
            } => self.with_view(&graph, |view, _, _| {
                ops::search(view, &query, search_view, &limits)
                    .map(CommandResult::Search)
            }),
            Command::Vertex {
                graph,
                vertex,
                limits,
            } => self.with_view(&graph, |view, _, _| {
                context_render::info::vertex(view, &vertex, &limits).map(CommandResult::Vertex)
            }),
            Command::Inputs { graph, limits } =>
                self.with_view_pending(&graph, pending, |view, _, slot, pending| {
                    let pending = pending.of(&slot.location.path);
                    Ok(CommandResult::Inputs(context_render::info::inputs(view, pending, &limits)))
                }),
            Command::Validate { graph } =>
                self.with_view_pending(&graph, pending, |view, _, slot, pending| {
                    let pending = pending.of(&slot.location.path);
                    Ok(CommandResult::Validation(context_render::info::validate(view, pending)))
                }),
            Command::Render {
                graph,
                format,
                root,
                depth,
                gate,
                limits,
            } => self.with_view(&graph, |view, _, _| {
                context_render::render::render(
                    view,
                    format,
                    root.as_ref(),
                    depth,
                    &gate,
                    &limits,
                    self.config.render_cap,
                )
                .map(CommandResult::Render)
            }),
            Command::Export {
                graph,
                format,
                gate,
            } => self.with_view(&graph, |view, meta, _| {
                context_format::export(view, meta, format, &gate, self.config.render_cap)
                    .map(CommandResult::Export)
            }),
            Command::Import {
                graph,
                data,
                overwrite,
            } => {
                let location = self.store.resolve(&graph)?;
                let (meta, imported) = context_format::import(&location.name, data)?;
                let slot = self.create(&graph, overwrite)?;
                let mut open = self.write_access(&slot)?;
                *slot.graph.write() = imported;
                open.meta.inputs = meta.inputs;
                open.mark_dirty();
                open.save()?;
                slot.publish(&open);
                drop(open);
                Ok(CommandResult::Graph(Self::summary_of(&slot)))
            },
            #[cfg(feature = "logs")]
            command => self.run_log_command(command),
        }
    }

    #[cfg(feature = "logs")]
    fn run_log_command(
        &self,
        command: Command,
    ) -> Result<CommandResult, ApiError> {
        use crate::logs;
        let dir = |graph: &str| -> Result<PathBuf, ApiError> {
            Ok(self.store.resolve(graph)?.logs_dir())
        };
        Ok(match command {
            Command::ListLogs {
                graph,
                pattern,
                limit,
            } => CommandResult::LogList {
                logs: logs::list_logs(&dir(&graph)?, pattern.as_deref(), limit)?,
            },
            Command::GetLog {
                graph,
                filename,
                filter,
                limit,
                offset,
            } => {
                let (entries, total) =
                    logs::get_log(&dir(&graph)?, &filename, filter.as_deref(), limit, offset)?;
                CommandResult::LogEntries {
                    filename,
                    total,
                    offset,
                    limit,
                    returned: entries.len(),
                    entries,
                }
            },
            Command::QueryLog {
                graph,
                filename,
                query,
                limit,
            } => {
                let (entries, matches) = logs::query_log(&dir(&graph)?, &filename, &query, limit)?;
                CommandResult::LogQueryResult {
                    query,
                    matches,
                    entries,
                }
            },
            Command::AnalyzeLog { graph, filename } =>
                CommandResult::LogAnalysis(logs::analyze_log(&dir(&graph)?, &filename)?),
            Command::SearchLogs {
                graph,
                query,
                limit_per_file,
            } => {
                let (results, files_with_matches) =
                    logs::search_logs(&dir(&graph)?, &query, limit_per_file)?;
                CommandResult::LogSearchResult {
                    query,
                    files_with_matches,
                    results,
                }
            },
            Command::DeleteLog { graph, filename } => {
                logs::delete_log(&dir(&graph)?, &filename)?;
                CommandResult::LogDeleteResult(context_api::types::logs::LogDeleteResult {
                    deleted_count: 1,
                    freed_bytes: 0,
                })
            },
            Command::DeleteLogs {
                graph,
                older_than_days,
            } => CommandResult::LogDeleteResult(logs::delete_logs(&dir(&graph)?, older_than_days)?),
            other => unreachable!("not a log command: {}", other.name()),
        })
    }
}
