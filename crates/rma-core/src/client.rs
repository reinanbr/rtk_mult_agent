//! Blocking daemon client used on the hook hot path. No tokio here: a hook process lives
//! for milliseconds and must not pay for a runtime.

use crate::protocol::{Op, Request, Response, PROTOCOL_VERSION};
use anyhow::{bail, Context, Result};

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub struct Client {
    socket: PathBuf,
    timeout: Duration,
}

impl Client {
    pub fn new(socket: impl Into<PathBuf>, timeout: Duration) -> Self {
        Self {
            socket: socket.into(),
            timeout,
        }
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// Open a connection that can carry several requests (needed for cache leads:
    /// `CacheBegin` and `CacheEnd` must use the same connection).
    pub fn connect(&self) -> Result<Conn> {
        if crate::paths::is_shortened(&self.socket)
            && !crate::paths::socket_dir_is_private(&self.socket)
        {
            bail!(
                "refusing {}: its directory is not private to this user",
                self.socket.display()
            );
        }
        let stream = UnixStream::connect(&self.socket)
            .with_context(|| format!("connect {}", self.socket.display()))?;
        stream.set_read_timeout(Some(self.timeout))?;
        stream.set_write_timeout(Some(self.timeout))?;
        let reader = BufReader::new(stream.try_clone()?);
        Ok(Conn { stream, reader })
    }

    /// Send one request on a fresh connection and wait for its response.
    pub fn call(&self, op: Op) -> Result<Response> {
        self.connect()?.request(op)
    }

    pub fn ping(&self) -> bool {
        matches!(self.call(Op::Ping), Ok(r) if r.ok)
    }
}

/// One open connection to the daemon.
pub struct Conn {
    stream: UnixStream,
    reader: BufReader<UnixStream>,
}

impl Conn {
    pub fn set_read_timeout(&self, t: Option<Duration>) -> Result<()> {
        Ok(self.stream.set_read_timeout(t)?)
    }

    pub fn request(&mut self, op: Op) -> Result<Response> {
        let mut line = serde_json::to_vec(&Request::new(op))?;
        line.push(b'\n');
        (&self.stream).write_all(&line)?;
        let mut buf = String::new();
        self.reader
            .read_line(&mut buf)
            .context("read daemon response")?;
        if buf.is_empty() {
            bail!("daemon closed the connection");
        }
        let resp: Response = serde_json::from_str(&buf).context("decode daemon response")?;
        if resp.v != PROTOCOL_VERSION {
            return Err(VersionMismatch { daemon: resp.v }.into());
        }
        Ok(resp)
    }

    /// Ask a daemon speaking protocol `v` (possibly older than ours) to shut down.
    /// `shutdown` has the same shape in every version.
    pub fn shutdown_as(&mut self, v: u32) -> Result<()> {
        (&self.stream).write_all(format!("{{\"v\":{v},\"op\":\"shutdown\"}}\n").as_bytes())?;
        let mut buf = String::new();
        let _ = self.reader.read_line(&mut buf);
        Ok(())
    }
}

/// The daemon answered with another protocol version (e.g. still running after an upgrade).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VersionMismatch {
    pub daemon: u32,
}

impl std::fmt::Display for VersionMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "daemon speaks protocol v{}, this binary v{PROTOCOL_VERSION}; restart it with `rtk_mult_agent daemon restart`",
            self.daemon
        )
    }
}

impl std::error::Error for VersionMismatch {}
