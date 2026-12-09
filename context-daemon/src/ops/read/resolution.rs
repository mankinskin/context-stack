use std::time::{Duration, Instant};

use super::{ReadSignal, SignalSink};

/// Resolution progress of one input at a time. A text input is one pass (the
/// split); a file input is two (read, then split), so its total is twice its
/// size and `done = bytes read + split offset`. The signal reports
/// `copied = done * size / total`, which stays within `size` and is monotone.
pub(super) struct ResolutionProgress<'a> {
    sink: &'a SignalSink,
    interval: Duration,
    last_emit: Instant,
    input: usize,
    completed: u64,
    size: u64,
    file: bool,
    read: u64,
    split: u64,
}

impl<'a> ResolutionProgress<'a> {
    pub(super) fn new(sink: &'a SignalSink, interval: Duration) -> Self {
        Self {
            sink,
            interval,
            last_emit: Instant::now(),
            input: 0,
            completed: 0,
            size: 0,
            file: false,
            read: 0,
            split: 0,
        }
    }

    pub(super) fn source(
        &mut self,
        input: usize,
        completed: u64,
        size: u64,
        file: bool,
    ) {
        self.input = input;
        self.completed = completed;
        self.size = size;
        self.file = file;
        self.read = 0;
        self.split = 0;
        self.maybe_emit();
    }

    pub(super) fn file_read(
        &mut self,
        bytes: u64,
        finished: bool,
    ) {
        self.read = bytes;
        // The file may differ from its metadata; the bytes read win.
        self.size = if finished {
            bytes
        } else {
            self.size.max(bytes)
        };
        self.maybe_emit();
    }

    /// The split has produced every item ending at or before `offset`.
    pub(super) fn split_to(
        &mut self,
        offset: usize,
    ) {
        self.split = self.split.max(offset as u64);
        self.maybe_emit();
    }

    pub(super) fn finish_source(&mut self) {
        self.read = self.size;
        self.split = self.size;
        self.maybe_emit();
    }

    fn maybe_emit(&mut self) {
        let now = Instant::now();
        if now.duration_since(self.last_emit) >= self.interval {
            let passes = 1 + u128::from(self.file);
            let done = self.split as u128 + if self.file { self.read as u128 } else { 0 };
            let total = (self.size as u128 * passes).max(1);
            (self.sink)(&ReadSignal::ResolutionProgress {
                input: self.input,
                completed: self.completed,
                size: self.size,
                copied: (done * self.size as u128 / total).min(self.size as u128) as u64,
            });
            self.last_emit = now;
        }
    }
}
