//! HTTP over the store daemon's Unix socket: a ureq connector whose
//! connections are checked like every socket connection of this module.

use std::{
    io::{
        self,
        Read,
        Write,
    },
    net::{
        Shutdown,
        SocketAddr,
    },
    os::unix::{
        fs::{
            FileTypeExt,
            MetadataExt,
        },
        io::AsRawFd,
        net::UnixStream,
    },
    path::{
        Path,
        PathBuf,
    },
    sync::{
        Arc,
        Weak,
    },
};

use ureq::{
    Timeout,
    http::Uri,
    unversioned::{
        resolver::{
            ResolvedSocketAddrs,
            Resolver as UreqResolver,
        },
        transport::{
            Buffers,
            ConnectionDetails,
            Connector as UreqConnector,
            LazyBuffers,
            NextTimeout,
            ShutdownHandle,
            Transport as UreqTransport,
        },
    },
};

pub use crate::util::unix::current_uid;

/// Refuse a socket that is not a socket or not owned by `uid` (a
/// socket planted by another user), before connecting to it.
pub fn check_owner(
    socket: &Path,
    uid: u32,
) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(socket)?;
    if !meta.file_type().is_socket() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a socket", socket.display()),
        ));
    }
    if meta.uid() != uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "the socket {} is owned by uid {}, not by this user (uid {uid}); refusing to use it",
                socket.display(),
                meta.uid()
            ),
        ));
    }
    Ok(())
}

/// The uid of the process at the other end of `stream`.
#[cfg(target_os = "linux")]
pub fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `cred` and `len` are valid for writes of the sizes given.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(cred.uid)
}

/// The uid of the process at the other end of `stream`.
#[cfg(not(target_os = "linux"))]
pub fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    let mut uid = 0;
    let mut gid = 0;
    // SAFETY: `uid` and `gid` are valid for writes.
    let rc = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(uid)
}

/// Connect to `socket` after checking its owner, and check that the
/// peer runs as `uid` before anything is sent.
pub fn connect_checked(
    socket: &Path,
    uid: u32,
) -> io::Result<UnixStream> {
    check_owner(socket, uid)?;
    let stream = UnixStream::connect(socket)?;
    let peer = peer_uid(&stream)?;
    if peer != uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "the process serving {} runs as uid {peer}, not as this user (uid {uid}); refusing to use it",
                socket.display()
            ),
        ));
    }
    Ok(stream)
}

/// Connects every request to the daemon socket, whatever the URL's
/// host.
#[derive(Debug)]
pub struct Connector {
    pub(super) socket: PathBuf,
    pub(super) uid: u32,
}

impl UreqConnector<()> for Connector {
    type Out = Transport;

    fn connect(
        &self,
        details: &ConnectionDetails,
        _chained: Option<()>,
    ) -> Result<Option<Transport>, ureq::Error> {
        let stream = Arc::new(Shared(connect_checked(&self.socket, self.uid)?));
        (details.register_shutdown)(Arc::downgrade(&stream) as Weak<dyn ShutdownHandle>)?;
        Ok(Some(Transport {
            stream,
            buffers: LazyBuffers::new(
                details.config.input_buffer_size(),
                details.config.output_buffer_size(),
            ),
        }))
    }
}

/// No DNS: the socket is the address.
#[derive(Debug)]
pub struct Resolver;

impl UreqResolver for Resolver {
    fn resolve(
        &self,
        _uri: &Uri,
        _config: &ureq::config::Config,
        _timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let mut addrs = self.empty();
        addrs.push(SocketAddr::from(([127, 0, 0, 1], 80)));
        Ok(addrs)
    }
}

#[derive(Debug)]
struct Shared(UnixStream);

impl ShutdownHandle for Shared {
    fn shutdown(&self) {
        let _ = self.0.shutdown(Shutdown::Both);
    }
}

/// An HTTP/1.1 connection over the socket.
#[derive(Debug)]
pub struct Transport {
    stream: Arc<Shared>,
    buffers: LazyBuffers,
}

fn timed_out(
    err: io::Error,
    reason: Timeout,
) -> ureq::Error {
    match err.kind() {
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => ureq::Error::Timeout(reason),
        _ => ureq::Error::Io(err),
    }
}

impl UreqTransport for Transport {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(
        &mut self,
        amount: usize,
        timeout: NextTimeout,
    ) -> Result<(), ureq::Error> {
        let timeout = timeout.for_write();
        if timeout.after.is_zero() {
            return Err(ureq::Error::Timeout(timeout.reason));
        }
        self.stream.0.set_write_timeout(timeout.not_zero().map(|t| *t))?;
        let output = &self.buffers.output()[..amount];
        (&self.stream.0)
            .write_all(output)
            .map_err(|err| timed_out(err, timeout.reason))
    }

    fn await_input(
        &mut self,
        timeout: NextTimeout,
    ) -> Result<bool, ureq::Error> {
        let timeout = timeout.for_read();
        if timeout.after.is_zero() {
            return Err(ureq::Error::Timeout(timeout.reason));
        }
        self.stream.0.set_read_timeout(timeout.not_zero().map(|t| *t))?;
        let input = self.buffers.input_append_buf();
        let amount = loop {
            match (&self.stream.0).read(input) {
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                result => break result,
            }
        }
        .map_err(|err| timed_out(err, timeout.reason))?;
        self.buffers.input_appended(amount);
        Ok(amount > 0)
    }

    fn is_open(&mut self) -> bool {
        let stream = &self.stream.0;
        if stream.set_nonblocking(true).is_err() {
            return false;
        }
        let mut buf = [0];
        let open = matches!(
            (&*stream).read(&mut buf),
            Err(err) if err.kind() == io::ErrorKind::WouldBlock
        );
        stream.set_nonblocking(false).is_ok() && open
    }
}
