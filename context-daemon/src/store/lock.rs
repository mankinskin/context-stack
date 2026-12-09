//! Who holds the lock of a graph file.

use std::{
    fs,
    path::Path,
};

/// The process holding a `flock` on `path`, as named by the kernel
/// (Linux: `/proc/locks`); `None` elsewhere or when it is not listed.
pub fn lock_holder(path: &Path) -> Option<u32> {
    #[cfg(target_os = "linux")]
    {
        use std::{
            io::Read,
            os::unix::fs::MetadataExt,
        };
        let metadata = fs::metadata(path).ok()?;
        // `/proc/locks` is produced page by page; locks released between two
        // `read` calls shift the list and can skip a held entry, so read with
        // a large buffer and look again before giving up.
        (0..3).find_map(|_| {
            let mut locks = String::with_capacity(1 << 16);
            fs::File::open("/proc/locks").ok()?.read_to_string(&mut locks).ok()?;
            proc_locks_holder(&locks, metadata.dev(), metadata.ino())
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        None
    }
}

/// The pid of the first granted `FLOCK` of `/proc/locks` on the file
/// `(dev, ino)`. Lines look like
/// `1: FLOCK  ADVISORY  WRITE 4711 08:02:131090 0 EOF`; waiting requests
/// (`1: -> FLOCK ...`) are skipped.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(super) fn proc_locks_holder(
    locks: &str,
    dev: u64,
    ino: u64,
) -> Option<u32> {
    // glibc's `major`/`minor` of a `dev_t`.
    let major = ((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff);
    let minor = (dev & 0xff) | ((dev >> 12) & !0xff);
    locks.lines().find_map(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [_, kind, _, _, pid, file, ..] = fields.as_slice() else {
            return None;
        };
        if *kind != "FLOCK" {
            return None;
        }
        let mut parts = file.split(':');
        let file_major = u64::from_str_radix(parts.next()?, 16).ok()?;
        let file_minor = u64::from_str_radix(parts.next()?, 16).ok()?;
        let file_ino = parts.next()?.parse::<u64>().ok()?;
        ((file_major, file_minor, file_ino) == (major, minor, ino))
            .then(|| pid.parse().ok())
            .flatten()
    })
}
