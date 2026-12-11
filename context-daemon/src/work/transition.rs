//! Events affect only the current slot; unexpected and duplicate boundaries
//! cannot select a different slot by its display phase.
//!
//! | Current slot | Event | Next state / sample |
//! | --- | --- | --- |
//! | Optional Load prefix | LoadReady | Next; sample only with a loader measurement |
//! | Fixed | BeginFixed / CompleteFixed | Start once / next and sample once |
//! | Close with Save next | CloseSaving | Start Save, no Close sample |
//! | Create or ReadCreate | Created | Next and sample |
//! | Read | Set / ItemStart / Chars / ItemEnd | Check plan / start / credit / sample |
//! | Read | Saving | Next (Save or end), sample final item |
//! | Any | Finish | Terminal, sample final item if still reading |

use std::time::{
    Duration,
    Instant,
};

use context_read::{
    ReadDone,
    ReadSequence,
    ReadSet,
    ReadStep,
};
use context_telemetry::{
    FieldValue,
    Record,
    RecordKind,
    Signal,
};

use crate::signals::{
    RequestCreated,
    RequestSaving,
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

#[derive(Clone, Copy)]
pub(crate) enum Event {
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
    Created,
    Set {
        sequences: usize,
        chars: usize,
    },
    ItemStart {
        index: usize,
        chars: usize,
    },
    Chars {
        index: usize,
        done: usize,
    },
    ItemEnd {
        index: usize,
    },
    Saving,
    Finish,
}

impl Event {
    pub(crate) fn decode(record: &Record) -> Option<Self> {
        match record.name {
            RequestCreated::NAME => RequestCreated::decode(record).map(|_| Self::Created),
            RequestSaving::NAME => RequestSaving::decode(record).map(|_| Self::Saving),
            ReadSet::NAME => ReadSet::decode(record).map(|set| Self::Set {
                sequences: set.sequences,
                chars: set.chars,
            }),
            ReadSequence::NAME => ReadSequence::decode(record).map(|item| Self::ItemStart {
                index: item.sequence,
                chars: item.chars,
            }),
            ReadStep::NAME => {
                if record.kind != RecordKind::Event
                    || record.target != ReadStep::TARGET
                    || record.level != ReadStep::LEVEL
                {
                    return None;
                }
                Some(Self::Chars {
                    index: usize::decode(record.fields.get("sequence"))?,
                    done: usize::decode(record.fields.get("root"))?,
                })
            },
            ReadDone::NAME => ReadDone::decode(record).map(|item| Self::ItemEnd {
                index: item.sequence,
            }),
            _ => None,
        }
    }
}

impl Progress {
    pub(super) fn amount(
        &self,
        work: &Work,
    ) -> Option<(u64, u64, &'static str, Option<usize>)> {
        let phase = self.current(work)?;
        match (&self.active, phase.kind) {
            (Active::Reading(reading), Kind::Read) => {
                let (done, total, item) = reading.amount(phase.read_inputs());
                Some((done, total, "chars", item))
            }
            (_, Kind::Load) => Some((0, work.load_bytes?, "bytes", None)),
            (_, Kind::Save) => Some((0, phase.sample_size() as u64, "bytes", None)),
            _ => None,
        }
    }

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
    event: Event,
    now: Instant,
) -> (Progress, Vec<Sample>) {
    if matches!(progress.active, Active::Finished) {
        return (progress, Vec::new());
    }
    progress.touched |= !matches!(event, Event::Set { .. });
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
        Event::CloseSaving | Event::Saving
            if phase.is_some_and(|phase| phase.kind == Kind::Close)
                && work.phases.get(progress.index + 1).is_some_and(|p| p.kind == Kind::Save) =>
        {
            let mut next = advance(progress, work, now);
            next.active = Active::Fixed(Some(now));
            (next, None)
        }
        Event::Created | Event::Set { .. } | Event::ItemStart { .. } | Event::Chars { .. }
        | Event::ItemEnd { .. } | Event::Saving => apply_read(work, progress, models, event, now),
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
    event: Event,
    now: Instant,
) -> (Progress, Option<Sample>) {
    let Some(slots) = work.reader else {
        return (progress, None);
    };
    let index = progress.index;
    if slots.create == Some(index)
        && matches!(event, Event::Created)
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
        && let Active::Reading(reading) = &mut progress.active
    {
        let items = work.phases[index].read_inputs();
        let sample = match event {
            Event::Set { sequences, chars } => {
                debug_assert_eq!(sequences, items.len());
                debug_assert_eq!(chars, items.iter().map(|&size| size as usize).sum::<usize>());
                None
            },
            Event::ItemStart { index, chars } => {
                debug_assert_eq!(items.get(index).map(|&size| size as usize), Some(chars));
                reading.start_item(index, items, &models.curve(Kind::Read), now)
            },
            Event::Chars { index, done } => {
                reading.credit(index, done, &models.curve(Kind::Read), now);
                None
            },
            Event::ItemEnd { index } => reading.end_item(index, now),
            Event::Saving => {
                let sample = reading.sample(now);
                let mut next = advance(progress, work, now);
                if slots.save == Some(next.index) {
                    next.active = Active::Fixed(Some(now));
                }
                return (next, sample);
            }
            _ => None,
        };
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
        Active::Reading(reading) =>
            reading.remaining(current.read_inputs(), &models.curve(Kind::Read), now),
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
