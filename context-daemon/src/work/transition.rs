//! Events affect only the current slot; unexpected and duplicate boundaries
//! cannot select a different slot by its display phase.
//!
//! | Current slot | Event | Next state / sample |
//! | --- | --- | --- |
//! | Optional Load prefix | LoadReady | Next; sample only with a loader measurement |
//! | Fixed | BeginFixed / CompleteFixed | Start once / next and sample once |
//! | Close with Save next | CloseSaving | Start Save, no Close sample |
//! | Create or ReadCreate | Created | Next and sample |
//! | Read | Items / Item / Chars | Discover / start item and sample previous / credit chars |
//! | Read | Saving | Next (Save or end), sample final item |
//! | Any | Finish | Terminal, sample final item if still reading |

use std::time::{
    Duration,
    Instant,
};

use super::{
    Kind,
    Models,
    Sample,
    Work,
    model::{
        PhaseWork,
        seconds_to_duration,
    },
    reading::Reading,
};

#[derive(Debug, Default)]
pub(crate) struct Progress {
    index: usize,
    active: Active,
    touched: bool,
    load_ready: bool,
}

#[derive(Debug, Default)]
enum Active {
    #[default]
    End,
    Finished,
    Fixed(Option<Instant>),
    Reading(Reading),
}

#[derive(Clone, Copy)]
pub(crate) enum Fixed {
    Operation,
    Open,
    Close,
    Save,
    List,
}

impl Fixed {
    fn matches(
        self,
        kind: Kind,
    ) -> bool {
        match self {
            Self::Operation => !matches!(
                kind,
                Kind::Load | Kind::Create | Kind::ReadCreate | Kind::Read
                    | Kind::Open | Kind::Close | Kind::Save | Kind::List
            ),
            Self::Open => kind == Kind::Open,
            Self::Close => kind == Kind::Close,
            Self::Save => kind == Kind::Save,
            Self::List => kind == Kind::List,
        }
    }
}

/// The stages of a read request the tracker follows. Decoded from the read
/// and request signals by the host's progress sink.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ReadEvent {
    Created,
    Items { items: Vec<(String, usize)> },
    Item { index: usize },
    Chars { done: usize },
    Saving,
}

pub(crate) enum Event<'a> {
    LoadReady {
        measured: Option<(u64, Duration)>,
    },
    BeginFixed(Fixed),
    CompleteFixed {
        phase: Fixed,
        size: Option<f64>,
        elapsed: Duration,
    },
    CloseSaving,
    Read(&'a ReadEvent),
    Finish,
}

impl Progress {
    pub(crate) fn untouched(&self) -> bool {
        !self.touched
    }

    pub(crate) fn current<'a>(
        &self,
        work: &'a Work,
    ) -> Option<&'a PhaseWork> {
        work.phases.get(self.index)
    }

    pub(crate) fn fixed_started(
        &self,
        work: &Work,
        kind: Kind,
    ) -> Option<Instant> {
        match self.active {
            Active::Fixed(started) if self.current(work).is_some_and(|phase| phase.kind == kind) =>
                started,
            _ => None,
        }
    }
}

pub(crate) fn start(
    work: &Work,
    now: Instant,
) -> Progress {
    Progress { active: activate(work, 0, now), ..Progress::default() }
}

fn activate(
    work: &Work,
    index: usize,
    now: Instant,
) -> Active {
    match work.phases.get(index).map(|phase| phase.kind) {
        None => Active::End,
        Some(Kind::Read) => Active::Reading(Reading::default()),
        Some(Kind::Load | Kind::Create | Kind::ReadCreate) => Active::Fixed(Some(now)),
        Some(_) => Active::Fixed(None),
    }
}

fn advance(
    mut progress: Progress,
    work: &Work,
    now: Instant,
) -> Progress {
    progress.index += 1;
    progress.active = activate(work, progress.index, now);
    progress
}

pub(crate) fn apply(
    work: &Work,
    mut progress: Progress,
    models: &Models,
    event: Event<'_>,
    now: Instant,
) -> (Progress, Vec<Sample>) {
    if matches!(progress.active, Active::Finished) {
        return (progress, Vec::new());
    }
    progress.touched = true;
    let phase = progress.current(work);
    let (next, sample) = match event {
        Event::LoadReady { measured } if !progress.load_ready => {
            progress.load_ready = true;
            let sample = measured.and_then(|(bytes, elapsed)| {
                Sample::new(Kind::Load, bytes as f64, elapsed)
            });
            if progress.index == 0 && work.has_load() {
                progress = advance(progress, work, now);
            }
            (progress, sample)
        }
        Event::BeginFixed(role)
            if phase.is_some_and(|phase| role.matches(phase.kind))
                && matches!(progress.active, Active::Fixed(None)) =>
        {
            progress.active = Active::Fixed(Some(now));
            (progress, None)
        }
        Event::CompleteFixed { phase: role, size, elapsed } => {
            let phase = phase.filter(|phase| role.matches(phase.kind));
            if let Some(phase) = phase
                && matches!(progress.active, Active::Fixed(Some(_)))
            {
                let sample = Sample::new(
                    phase.kind,
                    size.unwrap_or_else(|| phase.sample_size()),
                    elapsed,
                );
                (advance(progress, work, now), sample)
            } else {
                (progress, None)
            }
        }
        Event::CloseSaving
            if phase.is_some_and(|phase| phase.kind == Kind::Close)
                && work.phases.get(progress.index + 1).is_some_and(|p| p.kind == Kind::Save) =>
        {
            let mut next = advance(progress, work, now);
            next.active = Active::Fixed(Some(now));
            (next, None)
        }
        Event::Read(signal) => apply_read(work, progress, models, signal, now),
        Event::Finish => {
            let sample = match &progress.active {
                Active::Reading(reading) => reading.sample(now),
                _ => None,
            };
            progress.index = work.phases.len();
            progress.active = Active::Finished;
            (progress, sample)
        }
        _ => (progress, None),
    };
    (next, sample.into_iter().collect())
}

fn apply_read(
    work: &Work,
    mut progress: Progress,
    models: &Models,
    signal: &ReadEvent,
    now: Instant,
) -> (Progress, Option<Sample>) {
    let Some(slots) = work.reader else {
        return (progress, None);
    };
    let index = progress.index;
    if slots.create == Some(index)
        && matches!(signal, ReadEvent::Created)
        && let Active::Fixed(Some(started)) = progress.active
    {
        let phase = &work.phases[index];
        let sample = Sample::new(
            phase.kind,
            phase.sample_size(),
            now.saturating_duration_since(started),
        );
        return (advance(progress, work, now), sample);
    } else if slots.read == index
        && let Active::Reading(reading) = std::mem::take(&mut progress.active)
    {
        let (reading, sample) = match signal {
            ReadEvent::Items { items } => (reading.discover(items), None),
            ReadEvent::Item { index } => reading.start_item(*index, &models.curve(Kind::Read), now),
            ReadEvent::Chars { done } => (reading.credit(*done, &models.curve(Kind::Read), now), None),
            ReadEvent::Saving => {
                let mut next = advance(progress, work, now);
                if slots.save == Some(next.index) {
                    next.active = Active::Fixed(Some(now));
                }
                return (next, reading.sample(now));
            }
            _ => (reading, None),
        };
        progress.active = Active::Reading(reading);
        return (progress, sample);
    }
    (progress, None)
}

pub(crate) fn remaining(
    work: &Work,
    progress: &Progress,
    models: &Models,
    now: Instant,
) -> Duration {
    let Some(current) = progress.current(work) else {
        return Duration::ZERO;
    };
    let active = active_remaining(current, progress, models, now);
    let pending = pending_remaining(work, progress.index + 1, models);
    seconds_to_duration(active + pending)
}

impl Work {
    pub(crate) fn estimate(
        &self,
        models: &Models,
    ) -> Duration {
        seconds_to_duration(pending_remaining(self, 0, models))
    }
}

fn pending_remaining(
    work: &Work,
    index: usize,
    models: &Models,
) -> f64 {
    work.phases.iter().skip(index).map(|phase| models.predict_phase(phase)).sum()
}

pub(crate) fn loading_remaining(
    work: &Work,
    progress: &Progress,
    models: &Models,
    now: Instant,
) -> Duration {
    progress.current(work)
        .filter(|phase| phase.kind == Kind::Load)
        .map_or(Duration::ZERO, |phase| {
            seconds_to_duration(active_remaining(phase, progress, models, now))
        })
}

fn active_remaining(
    current: &PhaseWork,
    progress: &Progress,
    models: &Models,
    now: Instant,
) -> f64 {
    let predicted = || models.predict_phase(current);
    match &progress.active {
        Active::Fixed(Some(started)) => fixed_remaining(predicted(), *started, now),
        Active::Fixed(None) => predicted(),
        Active::Reading(reading) => reading.remaining(&models.curve(Kind::Read), now)
            .unwrap_or_else(predicted),
        Active::End | Active::Finished => 0.0,
    }
}

fn fixed_remaining(
    prediction: f64,
    started: Instant,
    now: Instant,
) -> f64 {
    (prediction - now.saturating_duration_since(started).as_secs_f64()).max(0.0)
}
