//! A socket only this machine's processes can reach, named by a path. On Unix
//! it is a Unix socket at that path. Windows has no Unix sockets in std, so
//! there it is a TCP socket on 127.0.0.1, and the path names a small file
//! holding its address and a random token. A connection must start with the
//! token, so other programs on the machine can't talk to the app.
use std::{io, path::Path};

#[cfg(unix)]
pub use std::os::unix::net::UnixStream as Stream;
#[cfg(not(unix))]
pub use std::net::TcpStream as Stream;

pub struct Listener {
    #[cfg(unix)]
    inner: std::os::unix::net::UnixListener,
    #[cfg(not(unix))]
    inner: std::net::TcpListener,
    #[cfg(not(unix))]
    token: std::sync::Arc<str>,
}

/// What a connection has to show before it's served: nothing on Unix, where
/// the socket's file guards it; the token on Windows. Checked on the
/// connection's own thread, so a client that connects and says nothing holds
/// up only itself, not everyone after it.
#[derive(Clone)]
pub struct Gate {
    #[cfg(not(unix))]
    token: std::sync::Arc<str>,
}

impl Gate {
    pub fn admits(&self, stream: &Stream) -> bool {
        #[cfg(unix)]
        {
            let _ = stream;
            true
        }
        #[cfg(not(unix))]
        {
            authorized(stream, &self.token)
        }
    }
}

/// Listen at `path`, replacing whatever an earlier run left there.
pub fn bind(path: &Path) -> io::Result<Listener> {
    let _ = std::fs::remove_file(path);
    #[cfg(unix)]
    {
        Ok(Listener { inner: std::os::unix::net::UnixListener::bind(path)? })
    }
    #[cfg(not(unix))]
    {
        let inner = std::net::TcpListener::bind(("127.0.0.1", 0))?;
        let token = hex::encode(rand::random::<[u8; 32]>());
        std::fs::write(path, format!("{} {token}", inner.local_addr()?))?;
        Ok(Listener { inner, token: token.into() })
    }
}

impl Listener {
    /// Connections as they come, each to be let in by [`Gate::admits`].
    pub fn incoming(&self) -> impl Iterator<Item = io::Result<Stream>> + '_ {
        self.inner.incoming()
    }

    pub fn gate(&self) -> Gate {
        Gate {
            #[cfg(not(unix))]
            token: self.token.clone(),
        }
    }
}

/// Connect to the app listening at `path`.
pub fn connect(path: &Path) -> io::Result<Stream> {
    #[cfg(unix)]
    {
        Stream::connect(path)
    }
    #[cfg(not(unix))]
    {
        use std::io::Write;
        let found = std::fs::read_to_string(path)?;
        let (addr, token) = found.trim().split_once(' ').ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad socket file"))?;
        let mut stream = Stream::connect(addr)?;
        stream.write_all(format!("{token}\n").as_bytes())?;
        Ok(stream)
    }
}

/// Whether the connection's first line is the token. Read a byte at a time,
/// so nothing after the line is taken from whoever reads the stream next.
#[cfg(not(unix))]
fn authorized(stream: &Stream, token: &str) -> bool {
    use std::io::Read;
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
    let mut line = Vec::with_capacity(token.len() + 1);
    let mut byte = [0u8; 1];
    let mut reader = stream;
    while line.len() <= token.len() {
        match reader.read(&mut byte) {
            Ok(1) if byte[0] == b'\n' => break,
            Ok(1) => line.push(byte[0]),
            _ => return false,
        }
    }
    let _ = stream.set_read_timeout(None);
    // Every byte compared, so how long it takes says nothing about how much matched.
    line.len() == token.len() && line.iter().zip(token.as_bytes()).fold(0, |diff, (a, b)| diff | (a ^ b)) == 0
}
