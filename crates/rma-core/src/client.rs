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

    /// Send one request and wait for its response.
    pub fn call(&self, op: Op) -> Result<Response> {
        let stream = UnixStream::connect(&self.socket)
            .with_context(|| format!("connect {}", self.socket.display()))?;
        stream.set_read_timeout(Some(self.timeout))?;
        stream.set_write_timeout(Some(self.timeout))?;
        let mut line = serde_json::to_vec(&Request::new(op))?;
        line.push(b'\n');
        (&stream).write_all(&line)?;
        let mut reader = BufReader::new(&stream);
        let mut buf = String::new();
        reader.read_line(&mut buf).context("read daemon response")?;
        if buf.is_empty() {
            bail!("daemon closed the connection");
        }
        let resp: Response = serde_json::from_str(&buf).context("decode daemon response")?;
        if resp.v != PROTOCOL_VERSION {
            bail!(
                "daemon speaks protocol v{}, this binary v{PROTOCOL_VERSION}; restart it with `rtk_mult_agent daemon restart`",
                resp.v
            );
        }
        Ok(resp)
    }

    pub fn ping(&self) -> bool {
        matches!(self.call(Op::Ping), Ok(r) if r.ok)
    }
}
