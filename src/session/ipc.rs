//! The channel a running session listens on and `attach`, `cancel` and the
//! viewer talk to (ARCHITECTURE.md section 12.1).
//!
//! Unix: a Unix domain socket in the sessions directory, owner-only. Windows:
//! a named pipe, because tokio has no Unix sockets there. Both carry the same
//! thing, one JSON line per request, so everything above this file is identical.
//!
//! Differences worth knowing:
//! - A socket is a file, so a crash leaves one behind and the next session has
//!   to delete it. A pipe vanishes with its process; there is nothing to clean.
//! - A socket's mode makes it owner-only. A pipe has an ACL, and tokio's default
//!   lets other users read it but not write it. NAIVE: another local user could
//!   watch a session's replies. Production sets an owner-only ACL explicitly.
//! - A pipe name is global to the machine, so it includes a hash of the sessions
//!   directory: two sessions directories (a test and a real one) never collide.

use std::io;
use std::path::{Path, PathBuf};

/// Where session `id` of `dir` listens. A file on Unix; a pipe name on Windows.
pub fn endpoint(dir: &Path, id: &str) -> PathBuf {
    #[cfg(unix)]
    {
        dir.join(format!("{id}.sock"))
    }
    #[cfg(windows)]
    {
        // FNV-1a: fixed by definition, so every forge version agrees on the
        // name, unlike `DefaultHasher`, which makes no such promise.
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in dir.to_string_lossy().to_lowercase().bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        PathBuf::from(format!(r"\\.\pipe\forge-agent-{hash:016x}-{id}"))
    }
}

/// Whether a failed connect means "nobody is listening", as opposed to a fault.
pub fn is_not_listening(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
    )
}

/// Remove what a dead session left behind. Nothing to do on Windows.
pub fn remove_stale(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        match std::fs::remove_file(path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
    #[cfg(windows)]
    {
        let _ = path;
        Ok(())
    }
}

#[cfg(unix)]
pub use unix::{Listener, Stream, bind, connect};
#[cfg(windows)]
pub use windows::{Listener, Stream, bind, connect};

#[cfg(unix)]
mod unix {
    use super::*;
    use tokio::net::{UnixListener, UnixStream};

    pub type Stream = UnixStream;

    pub struct Listener(UnixListener);

    pub fn bind(path: &Path) -> io::Result<Listener> {
        let listener = UnixListener::bind(path)?;
        // The directory is private too, but a socket is a remote control.
        crate::platform::restrict_file(path)?;
        Ok(Listener(listener))
    }

    impl Listener {
        pub async fn accept(&mut self) -> io::Result<Stream> {
            self.0.accept().await.map(|(stream, _)| stream)
        }
    }

    pub async fn connect(path: &Path) -> io::Result<Stream> {
        UnixStream::connect(path).await
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::pin::Pin;
    use std::task::{Context, Poll};
    use std::time::Duration;
    use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
    use tokio::net::windows::named_pipe::{
        ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
    };

    /// ERROR_PIPE_BUSY: every instance is serving someone for the moment.
    const PIPE_BUSY: i32 = 231;

    /// One end of a connection, whichever side opened it.
    pub enum Stream {
        Server(NamedPipeServer),
        Client(NamedPipeClient),
    }

    impl AsyncRead for Stream {
        fn poll_read(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            match self.get_mut() {
                Self::Server(s) => Pin::new(s).poll_read(cx, buf),
                Self::Client(c) => Pin::new(c).poll_read(cx, buf),
            }
        }
    }

    impl AsyncWrite for Stream {
        fn poll_write(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            match self.get_mut() {
                Self::Server(s) => Pin::new(s).poll_write(cx, buf),
                Self::Client(c) => Pin::new(c).poll_write(cx, buf),
            }
        }

        fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            match self.get_mut() {
                Self::Server(s) => Pin::new(s).poll_flush(cx),
                Self::Client(c) => Pin::new(c).poll_flush(cx),
            }
        }

        fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            match self.get_mut() {
                Self::Server(s) => Pin::new(s).poll_shutdown(cx),
                Self::Client(c) => Pin::new(c).poll_shutdown(cx),
            }
        }
    }

    /// A pipe serves one client per instance, so there is always one waiting
    /// instance, and a new one is made the moment a client takes it.
    pub struct Listener {
        name: PathBuf,
        waiting: NamedPipeServer,
    }

    pub fn bind(path: &Path) -> io::Result<Listener> {
        // `first_pipe_instance` fails if the name is already served, which is
        // what stops a second session (or an impostor) taking over the name.
        let waiting = ServerOptions::new()
            .first_pipe_instance(true)
            .reject_remote_clients(true)
            .create(path)?;
        Ok(Listener {
            name: path.to_path_buf(),
            waiting,
        })
    }

    impl Listener {
        pub async fn accept(&mut self) -> io::Result<Stream> {
            self.waiting.connect().await?;
            let next = ServerOptions::new()
                .reject_remote_clients(true)
                .create(&self.name)?;
            Ok(Stream::Server(std::mem::replace(&mut self.waiting, next)))
        }
    }

    pub async fn connect(path: &Path) -> io::Result<Stream> {
        // Busy is brief: the server makes the next instance as soon as it
        // accepts. Not found means nobody listens, and is returned as is.
        for _ in 0..50 {
            match ClientOptions::new().open(path) {
                Ok(client) => return Ok(Stream::Client(client)),
                Err(e) if e.raw_os_error() == Some(PIPE_BUSY) => {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "the session is busy and did not accept the connection",
        ))
    }
}
