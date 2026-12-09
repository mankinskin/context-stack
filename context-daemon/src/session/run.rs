//! Executing a command against a graph.

use std::path::PathBuf;

use super::Session;
use context_api::{
    command::{
        Command,
        CommandResult,
    },
    error::ApiError,
    event::{
        Event,
        EventSink,
    },
    types::SavePolicy,
    util::sync::lock,
};

use crate::{
    ops::self,
    ops::read::{
        ReadSignal,
        SignalSink,
    },
    store::OpenMode,
};

impl Session {
    pub(super) fn run(
        &self,
        id: Option<u64>,
        command: Command,
        observed: Option<&EventSink>,
        signals: Option<&SignalSink>,
    ) -> Result<CommandResult, ApiError> {
        match command {
            Command::New { graph, overwrite } => {
                let slot = self.create_slot(&graph, overwrite)?;
                Ok(CommandResult::Graph(Self::slot_summary(&slot)))
            },
            Command::List => {
                let mut graphs = self.store.list()?;
                for summary in &mut graphs {
                    if let Ok(location) = self.store.resolve(&summary.name) {
                        if self.open_slot(&location).is_some() {
                            *summary = self.summary(&summary.name)?;
                        }
                    }
                }
                Ok(CommandResult::Graphs { graphs })
            },
            Command::Info { graph } => Ok(CommandResult::Graph(self.summary(&graph)?)),
            Command::Delete { graph } => {
                self.release_slot(&self.store.resolve(&graph)?)?;
                self.store.delete(&graph)?;
                Ok(CommandResult::Deleted {
                    graph: self.store.resolve(&graph)?.name,
                })
            },
            Command::Save { graph } => {
                let slot = self.slot(&graph, OpenMode::Exclusive)?;
                let mut open = self.writer(&slot)?;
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
                let slot = lock(&self.graphs).remove(&location.path);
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
                let items = self.resolve_read_inputs(inputs, split, signals)?;
                self.read(id, &graph, items, create, save, steps, observed, signals)
                    .map(CommandResult::Read)
            },
            Command::Create {
                graph,
                inputs,
                split,
                overwrite,
            } => {
                let items = self.resolve_read_inputs(inputs, split, signals)?;
                let slot = self.create_slot_with(&graph, overwrite, false)?;
                if let Some(sink) = signals {
                    sink(&ReadSignal::Created);
                }
                // Not kept open: the read must reuse this slot and its lock.
                let created = (!self.config.keep_open).then_some(slot);
                self.read_into(
                    id,
                    &graph,
                    created,
                    items,
                    false,
                    SavePolicy::Now,
                    false,
                    observed,
                    signals,
                )
                    .map(CommandResult::Read)
            },
            Command::Search {
                graph,
                query,
                view: search_view,
                limits,
            } => self.with_view(&graph, |view, _| {
                ops::search::search(view, &query, search_view, &limits)
                    .map(CommandResult::Search)
            }),
            Command::Vertex {
                graph,
                vertex,
                limits,
            } => self.with_view(&graph, |view, _| {
                ops::info::vertex(view, &vertex, &limits).map(CommandResult::Vertex)
            }),
            Command::Inputs { graph, limits } => self.with_view(&graph, |view, _| {
                Ok(CommandResult::Inputs(ops::info::inputs(view, &limits)))
            }),
            Command::Validate { graph } => self.with_view(&graph, |view, _| {
                Ok(CommandResult::Validation(ops::info::validate(view)))
            }),
            Command::Render {
                graph,
                format,
                root,
                depth,
                gate,
                limits,
            } => self.with_view(&graph, |view, _| {
                ops::render::render(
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
            } => self.with_view(&graph, |view, _| {
                ops::export::export(view, format, &gate, self.config.render_cap)
                    .map(CommandResult::Export)
            }),
            Command::Import {
                graph,
                data,
                overwrite,
            } => {
                let location = self.store.resolve(&graph)?;
                let (meta, imported) = ops::export::import(&location.name, data)?;
                let slot = self.create_slot(&graph, overwrite)?;
                let mut open = self.writer(&slot)?;
                *slot.graph.write() = imported;
                open.meta.inputs = meta.inputs;
                open.mark_dirty();
                open.save()?;
                slot.publish(&open);
                drop(open);
                Ok(CommandResult::Graph(Self::slot_summary(&slot)))
            },
            #[cfg(feature = "logs")]
            command => self.run_log_command(command),
        }
    }

    fn resolve_read_inputs(
        &self,
        inputs: Vec<context_api::types::Input>,
        split: context_api::types::Split,
        signals: Option<&SignalSink>,
    ) -> Result<Vec<ops::read::Item>, ApiError> {
        if let Some(sink) = signals {
            sink(&ReadSignal::Resolving);
        }
        let (items, bytes) = ops::read::resolve_inputs_counted(
            inputs,
            split,
            self.config.allow_fs.as_deref(),
            signals,
        )?;
        if let Some(sink) = signals {
            sink(&ReadSignal::Resolved { bytes });
        }
        Ok(items)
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
