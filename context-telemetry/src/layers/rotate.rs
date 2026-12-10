//! Private files and the rotating trace file.

use std::{
    fs::{
        self,
        File,
        OpenOptions,
    },
    io::{
        self,
        Write,
    },
    path::{
        Path,
        PathBuf,
    },
    time::{
        SystemTime,
        UNIX_EPOCH,
    },
};

/// Create `dir` and its parents; mode `0700` on Unix.
pub(crate) fn private_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(dir)
    }
}

fn private_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

/// Open `path` for appending, mode `0600`.
pub(crate) fn open_private(path: &Path) -> io::Result<File> {
    let file = private_options().open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

/// A trace file `<start>.jsonl` (start in unix milliseconds) in `dir`
/// that starts the next file at `max_bytes` and keeps `max_files` files.
pub struct RotatingFile {
    dir: PathBuf,
    /// Only files `<prefix><start>.jsonl` are this writer's to rotate and prune.
    prefix: String,
    max_files: usize,
    max_bytes: u64,
    file: File,
    written: u64,
    /// Start of the current file; the next one is later, even within a millisecond.
    start: u128,
}

impl RotatingFile {
    pub fn create(
        dir: &Path,
        prefix: &str,
        max_files: usize,
        max_bytes: u64,
    ) -> io::Result<Self> {
        private_dir(dir)?;
        let (file, start) = Self::next_file(dir, prefix, 0)?;
        let mut rotating = Self {
            dir: dir.to_owned(),
            prefix: prefix.to_owned(),
            max_files: max_files.max(1),
            max_bytes,
            file,
            written: 0,
            start,
        };
        rotating.prune();
        Ok(rotating)
    }

    fn next_file(
        dir: &Path,
        prefix: &str,
        after: u128,
    ) -> io::Result<(File, u128)> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_millis());
        let mut start = now.max(after + 1);
        loop {
            let path = dir.join(format!("{prefix}{start:013}.jsonl"));
            if !path.exists() {
                return Ok((open_private(&path)?, start));
            }
            start += 1;
        }
    }

    /// Remove the oldest trace files of this prefix beyond `max_files`; other files stay.
    fn prune(&mut self) {
        let Ok(entries) = fs::read_dir(&self.dir) else { return };
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.extension().is_some_and(|ext| ext == "jsonl")
                    && path
                        .file_stem()
                        .and_then(|stem| stem.to_str())
                        .and_then(|stem| stem.strip_prefix(self.prefix.as_str()))
                        .is_some_and(|start| !start.is_empty() && start.bytes().all(|byte| byte.is_ascii_digit()))
            })
            .collect();
        files.sort();
        let excess = files.len().saturating_sub(self.max_files);
        for path in files.into_iter().take(excess) {
            let _ = fs::remove_file(path);
        }
    }
}

impl Write for RotatingFile {
    fn write(
        &mut self,
        buf: &[u8],
    ) -> io::Result<usize> {
        if self.written > 0 && self.written + buf.len() as u64 > self.max_bytes {
            (self.file, self.start) = Self::next_file(&self.dir, &self.prefix, self.start)?;
            self.written = 0;
            self.prune();
        }
        self.file.write_all(buf)?;
        self.written += buf.len() as u64;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}
