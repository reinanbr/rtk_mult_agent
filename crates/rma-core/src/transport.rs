//! Local daemon transport.
//!
//! - Unix (Linux, macOS): a Unix socket at [`crate::paths::socket_file`], in a directory
//!   private to the user (mode 0700, socket 0600).
//! - Windows: TCP on `127.0.0.1`, port chosen by the OS. The "socket file" is an endpoint
//!   file in the user's own data directory holding `<port> <token>`. Every connection
//!   starts with the token on its own line; the daemon drops connections that don't send
//!   it, so other local users (who can reach loopback but not the file) can't talk to it.

use std::io;
use std::path::Path;

#[cfg(unix)]
pub type Stream = std::os::unix::net::UnixStream;
#[cfg(windows)]
pub type Stream = std::net::TcpStream;

/// Connect to the daemon behind `endpoint` (socket path, or endpoint file on Windows).
pub fn connect(endpoint: &Path) -> io::Result<Stream> {
    #[cfg(unix)]
    {
        Stream::connect(endpoint)
    }
    #[cfg(windows)]
    {
        use std::io::Write;
        let (port, token) = read_endpoint(endpoint)?;
        let s = std::net::TcpStream::connect(("127.0.0.1", port))?;
        s.set_nodelay(true)?;
        (&s).write_all(format!("{token}\n").as_bytes())?;
        Ok(s)
    }
}

/// `<port> <token>` from an endpoint file.
pub fn parse_endpoint(text: &str) -> Option<(u16, String)> {
    let mut it = text.split_whitespace();
    let port = it.next()?.parse().ok()?;
    let token = it.next()?.to_string();
    (token.len() >= 32).then_some((port, token))
}

pub fn read_endpoint(endpoint: &Path) -> io::Result<(u16, String)> {
    let text = std::fs::read_to_string(endpoint)?;
    parse_endpoint(&text)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad endpoint file"))
}

/// A fresh random token: OS-seeded hashers (std's `RandomState`), no extra dependency.
pub fn new_token() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut out = String::new();
    for i in 0..4u64 {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(i);
        h.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0),
        );
        h.write_u32(std::process::id());
        out.push_str(&format!("{:016x}", h.finish()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_round_trip() {
        let t = new_token();
        assert_eq!(t.len(), 64);
        assert_ne!(t, new_token());
        assert_eq!(
            parse_endpoint(&format!("50123 {t}\n")),
            Some((50123, t.clone()))
        );
        assert_eq!(parse_endpoint("50123 short"), None);
        assert_eq!(parse_endpoint("x y"), None);
    }
}
