use std::time::{Duration, Instant};

use super::{ReadSignal, SignalSink};

const COPY_CHUNK: usize = 64 * 1024;

pub(super) struct ResolutionProgress<'a> {
    sink: &'a SignalSink,
    interval: Duration,
    last_emit: Instant,
    input: usize,
    completed: u64,
    size: u64,
    copied: u64,
    file_read: Option<u64>,
    since_check: usize,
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
            copied: 0,
            file_read: None,
            since_check: 0,
        }
    }

    pub(super) fn source(&mut self, input: usize, completed: u64, size: u64, file: bool) {
        self.input = input;
        self.completed = completed;
        self.size = size;
        self.copied = 0;
        self.file_read = file.then_some(0);
        self.maybe_emit();
    }

    pub(super) fn file_read(&mut self, bytes: u64, finished: bool) {
        self.file_read = Some(bytes);
        self.size = if finished {
            bytes
        } else {
            self.size.max(bytes)
        };
        self.maybe_emit();
    }

    pub(super) fn copy(&mut self, text: &str) -> String {
        let mut result = String::with_capacity(text.len());
        let mut start = 0;
        while start < text.len() {
            let mut end = start.saturating_add(COPY_CHUNK).min(text.len());
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            result.push_str(&text[start..end]);
            let bytes = end - start;
            self.copied = self.copied.saturating_add(bytes as u64).min(self.size);
            self.since_check = self.since_check.saturating_add(bytes);
            if self.since_check >= COPY_CHUNK {
                self.since_check = 0;
                self.maybe_emit();
            }
            start = end;
        }
        result
    }

    pub(super) fn finish_source(&mut self) {
        self.copied = self.size;
        self.maybe_emit();
    }

    fn maybe_emit(&mut self) {
        let now = Instant::now();
        if now.duration_since(self.last_emit) >= self.interval {
            (self.sink)(&ReadSignal::ResolutionProgress {
                input: self.input,
                completed: self.completed,
                size: self.size,
                copied: self.file_read.map_or(self.copied, |read| {
                    // File bytes pay for both I/O and splitting; neither pass
                    // alone completes resolution of the source.
                    ((read as u128 + self.copied as u128) / 2).min(self.size as u128) as u64
                }),
            });
            self.last_emit = now;
        }
    }
}
