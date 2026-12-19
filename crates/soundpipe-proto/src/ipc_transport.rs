use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

#[cfg(windows)]
fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// Converts a logical IPC socket path into a Windows Named Pipe path.
/// Paths already starting with `\\.\pipe\` are preserved verbatim; temporary test paths
/// are deterministically mapped to unique pipe names so cross-platform tests work unchanged.
#[cfg(windows)]
pub fn windows_pipe_name(path: &Path) -> String {
    let s = path.to_string_lossy();
    if s.starts_with(r"\\.\pipe\") {
        return s.into_owned();
    }
    format!(r"\\.\pipe\soundpipe-{:016x}", fnv1a64(s.as_bytes()))
}

#[cfg(unix)]
pub struct LocalStream {
    inner: tokio::net::UnixStream,
}

#[cfg(windows)]
pub enum LocalStream {
    Client(tokio::net::windows::named_pipe::NamedPipeClient),
    Server(tokio::net::windows::named_pipe::NamedPipeServer),
}

impl AsyncRead for LocalStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        #[cfg(unix)]
        {
            Pin::new(&mut self.get_mut().inner).poll_read(cx, buf)
        }
        #[cfg(windows)]
        {
            match self.get_mut() {
                LocalStream::Client(c) => Pin::new(c).poll_read(cx, buf),
                LocalStream::Server(s) => Pin::new(s).poll_read(cx, buf),
            }
        }
    }
}

impl AsyncWrite for LocalStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        #[cfg(unix)]
        {
            Pin::new(&mut self.get_mut().inner).poll_write(cx, buf)
        }
        #[cfg(windows)]
        {
            match self.get_mut() {
                LocalStream::Client(c) => Pin::new(c).poll_write(cx, buf),
                LocalStream::Server(s) => Pin::new(s).poll_write(cx, buf),
            }
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        #[cfg(unix)]
        {
            Pin::new(&mut self.get_mut().inner).poll_flush(cx)
        }
        #[cfg(windows)]
        {
            match self.get_mut() {
                LocalStream::Client(c) => Pin::new(c).poll_flush(cx),
                LocalStream::Server(s) => Pin::new(s).poll_flush(cx),
            }
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        #[cfg(unix)]
        {
            Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
        }
        #[cfg(windows)]
        {
            match self.get_mut() {
                LocalStream::Client(c) => Pin::new(c).poll_shutdown(cx),
                LocalStream::Server(s) => Pin::new(s).poll_shutdown(cx),
            }
        }
    }
}

pub struct LocalIpcListener {
    #[cfg(unix)]
    listener: tokio::net::UnixListener,
    #[cfg(unix)]
    socket_path: PathBuf,
    #[cfg(windows)]
    pipe_name: String,
    #[cfg(windows)]
    next_server: tokio::net::windows::named_pipe::NamedPipeServer,
}

impl LocalIpcListener {
    pub fn bind(path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent)?;
                }
            }
            if path.exists() {
                let _ = std::fs::remove_file(path);
            }
            let listener = tokio::net::UnixListener::bind(path)?;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
            Ok(Self {
                listener,
                socket_path: path.to_path_buf(),
            })
        }
        #[cfg(windows)]
        {
            use tokio::net::windows::named_pipe::ServerOptions;
            let pipe_name = windows_pipe_name(path);
            let next_server = ServerOptions::new()
                .first_pipe_instance(true)
                .create(&pipe_name)?;
            Ok(Self {
                pipe_name,
                next_server,
            })
        }
    }

    pub async fn accept(&mut self) -> io::Result<LocalStream> {
        #[cfg(unix)]
        {
            let (stream, _) = self.listener.accept().await?;
            Ok(LocalStream { inner: stream })
        }
        #[cfg(windows)]
        {
            use tokio::net::windows::named_pipe::ServerOptions;
            self.next_server.connect().await?;
            let replacement = ServerOptions::new().create(&self.pipe_name)?;
            let connected = std::mem::replace(&mut self.next_server, replacement);
            Ok(LocalStream::Server(connected))
        }
    }
}

impl Drop for LocalIpcListener {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            let _ = std::fs::remove_file(&self.socket_path);
        }
    }
}

pub async fn connect_local_ipc(path: &Path) -> io::Result<LocalStream> {
    #[cfg(unix)]
    {
        let inner = tokio::net::UnixStream::connect(path).await?;
        Ok(LocalStream { inner })
    }
    #[cfg(windows)]
    {
        use tokio::net::windows::named_pipe::ClientOptions;
        const ERROR_PIPE_BUSY: i32 = 231;
        let pipe_name = windows_pipe_name(path);
        let mut attempts = 0u8;
        loop {
            match ClientOptions::new().open(&pipe_name) {
                Ok(client) => return Ok(LocalStream::Client(client)),
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) && attempts < 40 => {
                    attempts += 1;
                    tokio::time::sleep(Duration::from_millis(15)).await;
                }
                Err(e) => return Err(e),
            }
        }
    }
}

pub fn cleanup_stale_endpoint(path: &Path) {
    #[cfg(unix)]
    {
        let _ = std::fs::remove_file(path);
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

/// Synchronous NDJSON single request/response helper for CLI (`soundpipe-ctl`).
pub fn send_request_sync(
    path: &Path,
    request_line: &str,
    read_timeout: Duration,
) -> Result<String, String> {
    use std::io::{BufRead, BufReader, Write};

    #[cfg(unix)]
    {
        let mut stream = std::os::unix::net::UnixStream::connect(path)
            .map_err(|e| format!("cannot connect to {}: {e}", path.display()))?;
        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
        let _ = stream.set_read_timeout(Some(read_timeout));
        stream
            .write_all(request_line.as_bytes())
            .map_err(|e| format!("IPC write failed: {e}"))?;
        stream.flush().map_err(|e| e.to_string())?;
        let mut reader = BufReader::new(stream);
        let mut resp_line = String::new();
        let n = reader
            .read_line(&mut resp_line)
            .map_err(|e| format!("IPC read failed: {e}"))?;
        if n == 0 {
            return Err("daemon closed IPC connection without response".into());
        }
        Ok(resp_line)
    }

    #[cfg(windows)]
    {
        const ERROR_PIPE_BUSY: i32 = 231;
        let _ = read_timeout;
        let pipe_name = windows_pipe_name(path);
        let mut attempts = 0u8;
        let mut file = loop {
            match std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&pipe_name)
            {
                Ok(f) => break f,
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) && attempts < 40 => {
                    attempts += 1;
                    std::thread::sleep(Duration::from_millis(15));
                }
                Err(e) => return Err(format!("cannot connect to {pipe_name}: {e}")),
            }
        };
        file.write_all(request_line.as_bytes())
            .map_err(|e| format!("IPC write failed: {e}"))?;
        file.flush().map_err(|e| e.to_string())?;
        let mut reader = BufReader::new(file);
        let mut resp_line = String::new();
        let n = reader
            .read_line(&mut resp_line)
            .map_err(|e| format!("IPC read failed: {e}"))?;
        if n == 0 {
            return Err("daemon closed IPC connection without response".into());
        }
        Ok(resp_line)
    }
}

/// Synchronous one-way send for single-instance GUI wakeup (`show\n`).
pub fn send_one_way_sync(path: &Path, payload: &[u8]) -> bool {
    use std::io::Write;

    #[cfg(unix)]
    {
        if let Ok(mut stream) = std::os::unix::net::UnixStream::connect(path) {
            let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
            let _ = stream.write_all(payload);
            let _ = stream.flush();
            return true;
        }
        false
    }

    #[cfg(windows)]
    {
        let pipe_name = windows_pipe_name(path);
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&pipe_name)
        {
            let _ = file.write_all(payload);
            let _ = file.flush();
            return true;
        }
        false
    }
}

/// Synchronous liveness check for local IPC endpoint.
pub fn probe_local_ipc_sync(path: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::net::UnixStream::connect(path).is_ok()
    }
    #[cfg(windows)]
    {
        let pipe_name = windows_pipe_name(path);
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&pipe_name)
            .is_ok()
    }
}

pub fn derived_gui_wakeup_path(daemon_socket: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let _ = daemon_socket;
        let user = std::env::var("USERNAME")
            .unwrap_or_else(|_| "user".to_string())
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect::<String>();
        let suffix = if user.is_empty() { "user" } else { &user };
        PathBuf::from(format!(r"\\.\pipe\soundpipe-gui-{suffix}"))
    }
    #[cfg(not(windows))]
    {
        daemon_socket
            .parent()
            .map(|p| p.join("soundpipe-gui.sock"))
            .unwrap_or_else(|| PathBuf::from("/tmp/soundpipe-gui.sock"))
    }
}
