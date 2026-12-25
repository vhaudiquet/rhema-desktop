//! Local byte-stream transport for broker attachments.
//!
//! On Unix an endpoint is a filesystem Unix socket path. Windows is
//! compiled without a Unix socket type in std, so an endpoint there is
//! a small file holding a loopback TCP address: the broker binds
//! 127.0.0.1:0 and writes the address to the path, and clients read it
//! back before connecting. The broker protocol runs over the resulting
//! stream unchanged.

use std::io::{self, Read, Write};
use std::path::Path;
use std::time::Duration;

#[cfg(windows)]
use std::net::{SocketAddr, TcpListener, TcpStream};
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};

/// One broker connection stream.
pub struct Stream {
    #[cfg(unix)]
    inner: UnixStream,
    #[cfg(windows)]
    inner: TcpStream,
}

/// One broker endpoint listener.
pub struct Listener {
    #[cfg(unix)]
    inner: UnixListener,
    #[cfg(windows)]
    inner: TcpListener,
}

/// What ties a broker endpoint path to the listener that published it.
/// The guard uses it to avoid unlinking a successor's endpoint.
pub struct EndpointIdentity {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(windows)]
    contents: Vec<u8>,
}

impl Stream {
    /// Connects to a listener at `path`.
    pub fn connect(path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        {
            UnixStream::connect(path).map(|inner| Self { inner })
        }
        #[cfg(windows)]
        {
            let address = read_endpoint(path)?;
            let inner = TcpStream::connect(address)?;
            let _ = inner.set_nodelay(true);
            Ok(Self { inner })
        }
    }

    /// Connects to a loopback TCP address. Used by the Windows SSH
    /// forward, whose local end is a port rather than a socket path.
    #[cfg(windows)]
    pub fn connect_tcp(address: SocketAddr) -> io::Result<Self> {
        let inner = TcpStream::connect(address)?;
        let _ = inner.set_nodelay(true);
        Ok(Self { inner })
    }

    pub fn try_clone(&self) -> io::Result<Self> {
        self.inner.try_clone().map(|inner| Self { inner })
    }

    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.inner.set_read_timeout(timeout)
    }

    pub fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.inner.set_write_timeout(timeout)
    }

    pub fn shutdown(&self, how: std::net::Shutdown) -> io::Result<()> {
        self.inner.shutdown(how)
    }

    /// Two connected streams, for tests of the broker wire and writer.
    #[cfg(test)]
    pub fn pair() -> io::Result<(Self, Self)> {
        #[cfg(unix)]
        {
            let (left, right) = UnixStream::pair()?;
            Ok((Self { inner: left }, Self { inner: right }))
        }
        #[cfg(windows)]
        {
            let listener = TcpListener::bind(("127.0.0.1", 0))?;
            let address = listener.local_addr()?;
            let left = TcpStream::connect(address)?;
            let (right, _) = listener.accept()?;
            let _ = left.set_nodelay(true);
            let _ = right.set_nodelay(true);
            Ok((Self { inner: left }, Self { inner: right }))
        }
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl Listener {
    /// Binds the endpoint at `path`. On Windows this also publishes the
    /// loopback TCP address in the file at `path`.
    pub fn bind(path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        {
            UnixListener::bind(path).map(|inner| Self { inner })
        }
        #[cfg(windows)]
        {
            let inner = TcpListener::bind(("127.0.0.1", 0))?;
            let address = inner.local_addr()?;
            if let Err(err) = std::fs::write(path, format!("{address}\n")) {
                let _ = std::fs::remove_file(path);
                return Err(err);
            }
            Ok(Self { inner })
        }
    }

    /// Accepts one connection.
    pub fn accept(&self) -> io::Result<Stream> {
        #[cfg(unix)]
        {
            self.inner
                .accept()
                .map(|(stream, _)| Stream { inner: stream })
        }
        #[cfg(windows)]
        {
            self.inner.accept().map(|(stream, _)| {
                let _ = stream.set_nodelay(true);
                Stream { inner: stream }
            })
        }
    }
}

/// Whether `path` names an endpoint this transport can connect to.
/// Windows endpoint files are plain text, so a regular file that does
/// not parse as a loopback address is not one.
#[cfg(windows)]
pub fn is_endpoint_file(path: &Path) -> bool {
    read_endpoint(path).is_ok()
}

/// Records the identity of the endpoint at `path`.
pub fn endpoint_identity(path: &Path) -> Option<EndpointIdentity> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::symlink_metadata(path).ok()?;
        Some(EndpointIdentity {
            dev: meta.dev(),
            ino: meta.ino(),
        })
    }
    #[cfg(windows)]
    {
        let contents = std::fs::read(path).ok()?;
        read_endpoint(path).ok()?;
        Some(EndpointIdentity { contents })
    }
}

/// Whether `path` still names the endpoint recorded in `identity`.
pub fn endpoint_matches(path: &Path, identity: &EndpointIdentity) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        std::fs::symlink_metadata(path).ok().is_some_and(|meta| {
            meta.file_type().is_socket() && (meta.dev(), meta.ino()) == (identity.dev, identity.ino)
        })
    }
    #[cfg(windows)]
    {
        std::fs::read(path).is_ok_and(|contents| contents == identity.contents)
    }
}

#[cfg(windows)]
fn read_endpoint(path: &Path) -> io::Result<SocketAddr> {
    let text = std::fs::read_to_string(path)?;
    let address = text
        .trim()
        .parse::<SocketAddr>()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "not a broker endpoint file"))?;
    if !address.ip().is_loopback() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the broker endpoint is not a loopback address",
        ));
    }
    Ok(address)
}
