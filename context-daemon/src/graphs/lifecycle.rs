//! Unloading, saving and closing the graphs of a [`Graphs`].

use std::{
    sync::{
        Arc,
        TryLockError,
        atomic::Ordering,
    },
    time::Instant,
};

use super::Graphs;
use context_trace::positioned::GraphRead;
use context_api::{
    error::ApiError,
    types::SaveReport,
    util::sync::lock,
};
use context_telemetry::emit;
use crate::{
    host::GraphSaved,
    signals::RequestSaving,
};

use crate::store::{
    GraphLocation,
    OpenMode,
};

impl Graphs {
    /// Lease mode with `idle_evict`: unload the graphs no command used for
    /// that long, saving dirty ones first (a failed save keeps the graph).
    /// Graphs a command is using stay. Returns the names unloaded.
    pub fn evict_idle(&self) -> Vec<String> {
        let Some(idle) = self.config.idle_evict.filter(|_| self.leased()) else {
            return Vec::new();
        };
        let now = Instant::now();
        let candidates: Vec<_> = {
            let mut graphs = lock(&self.loaded);
            let paths: Vec<_> = graphs
                .iter()
                .filter(|(_, slot)| {
                    // Clones are only made under `graphs`: a count of one means no command uses it.
                    Arc::strong_count(slot) == 1 && now.duration_since(*lock(&slot.used)) >= idle
                })
                .map(|(path, _)| path.clone())
                .collect();
            paths.iter().filter_map(|path| graphs.remove(path)).collect()
        };
        let mut evicted = Vec::new();
        for slot in candidates {
            let kept = {
                let mut open = lock(&slot.open);
                if open.is_dirty() {
                    match self.save_open(&mut open) {
                        Ok(_) => false,
                        Err(_) => true,
                    }
                } else {
                    false
                }
            };
            if kept {
                // Unless a load replaced it meanwhile.
                lock(&self.loaded).entry(slot.location.path.clone()).or_insert(slot);
            } else {
                evicted.push(slot.location.name.clone());
            }
        }
        evicted.sort();
        evicted
    }

    /// Save every dirty open graph and close all graphs. A graph that fails
    /// to save stays open with its changes; the first error is returned.
    pub fn shutdown(&self) -> Result<(), ApiError> {
        self.close_all().into_iter().next().map_or(Ok(()), |(_, err)| Err(err))
    }

    /// Save every dirty open graph and close all graphs. Graphs that fail
    /// to save stay open with their changes; they are returned by name with
    /// their errors.
    pub fn close_all(&self) -> Vec<(String, ApiError)> {
        let slots: Vec<_> = lock(&self.loaded).values().cloned().collect();
        let mut failed = Vec::new();
        for slot in slots {
            let saved = {
                let mut open = lock(&slot.open);
                if open.is_dirty() {
                    let saved = self.save_open(&mut open);
                    if saved.is_ok() {
                        slot.publish(&open);
                        emit!(GraphSaved {
                            graph: slot.location.name.clone(),
                            path: slot.location.path.to_str().map(str::to_owned),
                            generation: open.meta.generation,
                        });
                    }
                    saved.map(drop)
                } else {
                    Ok(())
                }
            };
            match saved {
                Ok(()) => self.drop_loaded(&slot),
                Err(err) => failed.push((slot.location.name.clone(), err)),
            }
        }
        failed
    }

    /// Save the open graphs with unsaved changes (`--save interval`),
    /// without counting as their use. Clean graphs are skipped, and so are
    /// graphs a mutating command holds (it saves them by its policy, or the
    /// next call does). Returns the graphs saved or failing to save.
    pub fn save_dirty(&self) -> Vec<(String, Result<SaveReport, ApiError>)> {
        let slots: Vec<_> = lock(&self.loaded)
            .values()
            .filter(|slot| slot.dirty.load(Ordering::SeqCst))
            .cloned()
            .collect();
        let mut saved = Vec::new();
        for slot in slots {
            let mut open = match slot.open.try_lock() {
                Ok(open) => open,
                Err(TryLockError::Poisoned(e)) => e.into_inner(),
                Err(TryLockError::WouldBlock) => continue,
            };
            if !open.is_dirty() {
                continue;
            }
            let report = self.save_open(&mut open);
            if let Ok(report) = &report {
                slot.publish(&open);
                emit!(GraphSaved {
                    graph: slot.location.name.clone(),
                    path: slot.location.path.to_str().map(str::to_owned),
                    generation: report.generation,
                });
            }
            saved.push((slot.location.name.clone(), report));
        }
        saved
    }

    /// Names of the graphs open in this session.
    pub fn open_graphs(&self) -> Vec<String> {
        let mut names: Vec<_> = lock(&self.loaded)
            .values()
            .map(|slot| slot.location.name.clone())
            .collect();
        names.sort();
        names
    }

    /// Locations of the graphs open in this session.
    pub fn open_locations(&self) -> Vec<GraphLocation> {
        let mut locations: Vec<_> = lock(&self.loaded)
            .values()
            .map(|slot| slot.location.clone())
            .collect();
        locations.sort_by(|a, b| a.path.cmp(&b.path));
        locations
    }

    /// Whether this session holds the graph in memory.
    pub fn is_open(
        &self,
        location: &GraphLocation,
    ) -> bool {
        // No clone of the slot: a clone would make `release` see it as busy.
        lock(&self.loaded).contains_key(&location.path)
    }

    /// The generation of a graph held in memory.
    pub fn open_generation(
        &self,
        location: &GraphLocation,
    ) -> Option<u64> {
        let graphs = lock(&self.loaded);
        graphs.get(&location.path).map(|slot| slot.graph.read().generation().base)
    }

    /// Vertices of a graph held in memory.
    pub fn open_vertex_count(
        &self,
        location: &GraphLocation,
    ) -> Option<usize> {
        let graphs = lock(&self.loaded);
        graphs.get(&location.path).map(|slot| slot.graph.read().vertex_count())
    }

    /// Load a graph into memory (a kept-open session keeps it).
    pub fn load(
        &self,
        graph: &str,
    ) -> Result<(), ApiError> {
        self.loaded(graph, OpenMode::Shared).map(drop)
    }

    /// Save a graph held in memory if `save` and dirty, then drop it and
    /// its file lock (once running commands release it). A failed save
    /// keeps the graph. Not held: nothing to do.
    pub fn unload(
        &self,
        graph: &str,
        save: bool,
    ) -> Result<Option<SaveReport>, ApiError> {
        let location = self.store.resolve(graph)?;
        let Some(slot) = self.find_loaded(&location) else {
            return Ok(None);
        };
        let mut saved = None;
        {
            let mut open = lock(&slot.open);
            if save && open.is_dirty() {
                emit!(deferred: RequestSaving {});
                let report = self.save_open(&mut open)?;
                slot.publish(&open);
                emit!(GraphSaved {
                    graph: slot.location.name.clone(),
                    path: slot.location.path.to_str().map(str::to_owned),
                    generation: report.generation,
                });
                saved = Some(report);
            }
        }
        self.drop_loaded(&slot);
        Ok(saved)
    }

    pub(super) fn forget(
        &self,
        graph: &str,
    ) {
        if let Ok(location) = self.store.resolve(graph) {
            lock(&self.loaded).remove(&location.path);
        }
    }
}
