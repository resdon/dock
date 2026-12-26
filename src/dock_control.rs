//! Per-process local control channel used by Dock-owned settings panels.

use std::io;
use std::os::unix::fs::FileTypeExt;
use std::os::unix::io::{AsRawFd, RawFd};
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};

const RECONFIGURE_COMMAND: &[u8] = b"reconfigure";

/// A private runtime-directory socket that lets a Dock-owned settings panel
/// request a clean process restart after saving configuration.
pub struct DockControlSocket {
    socket: UnixDatagram,
    path: PathBuf,
}

impl DockControlSocket {
    /// Binds the socket path for the current process in `XDG_RUNTIME_DIR`.
    pub fn bind_for_current_process() -> io::Result<Self> {
        let path = socket_path_for_process(std::process::id())
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "XDG_RUNTIME_DIR is unset"))?;
        Self::bind_at(path)
    }

    fn bind_at(path: PathBuf) -> io::Result<Self> {
        if let Ok(metadata) = std::fs::symlink_metadata(&path) {
            if !metadata.file_type().is_socket() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "Dock control socket path is occupied by a non-socket file",
                ));
            }
            match UnixDatagram::unbound()?.send_to(b"probe", &path) {
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::AddrInUse,
                        "Dock control socket is already active",
                    ));
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
                    ) =>
                {
                    std::fs::remove_file(&path)?;
                }
                Err(error) => return Err(error),
            }
        }

        let socket = UnixDatagram::bind(&path)?;
        socket.set_nonblocking(true)?;
        Ok(Self { socket, path })
    }

    /// Returns this process's control-socket path, if a runtime directory exists.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the descriptor for adding the socket to an existing `poll` loop.
    pub fn raw_fd(&self) -> RawFd {
        self.socket.as_raw_fd()
    }

    /// Consumes any pending request and reports whether a valid restart was requested.
    pub fn take_reconfigure_request(&self) -> io::Result<bool> {
        let mut requested = false;
        let mut buffer = [0_u8; 32];
        loop {
            match self.socket.recv(&mut buffer) {
                Ok(length) if &buffer[..length] == RECONFIGURE_COMMAND => requested = true,
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(requested),
                Err(error) => return Err(error),
            }
        }
    }
}

impl Drop for DockControlSocket {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_file(&self.path) {
            if error.kind() != io::ErrorKind::NotFound {
                tracing::warn!(path = %self.path.display(), %error, "Failed to remove Dock control socket");
            }
        }
    }
}

/// Resolves the Dock control endpoint shared with its spawned widget process.
pub fn socket_path_for_process(process_id: u32) -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .map(|runtime_dir| runtime_dir.join(format!("dock-settings-{process_id}.sock")))
}

/// Sends a reconfigure request to the Dock process named by its runtime socket.
pub fn request_reconfigure(path: &Path) -> io::Result<()> {
    let sender = UnixDatagram::unbound()?;
    let sent = sender.send_to(RECONFIGURE_COMMAND, path)?;
    if sent == RECONFIGURE_COMMAND.len() {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::WriteZero,
            "incomplete Dock reconfigure request",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::{request_reconfigure, DockControlSocket};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_SOCKET: AtomicU64 = AtomicU64::new(0);

    fn test_socket_path() -> PathBuf {
        let suffix = NEXT_SOCKET.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("dock-control-{}-{suffix}.sock", std::process::id()))
    }

    #[test]
    fn control_socket_accepts_reconfigure_and_removes_its_endpoint_on_drop() {
        let path = test_socket_path();
        let socket = DockControlSocket::bind_at(path.clone()).expect("bind control socket");
        assert!(path.exists());
        assert!(!socket
            .take_reconfigure_request()
            .expect("read empty socket"));

        request_reconfigure(&path).expect("send reconfigure request");
        assert!(socket
            .take_reconfigure_request()
            .expect("read reconfigure request"));
        assert!(!socket
            .take_reconfigure_request()
            .expect("request should be consumed"));

        drop(socket);
        assert!(!path.exists());
    }

    #[test]
    fn control_socket_ignores_unknown_datagrams() {
        let path = test_socket_path();
        let socket = DockControlSocket::bind_at(path.clone()).expect("bind control socket");
        std::os::unix::net::UnixDatagram::unbound()
            .expect("create sender")
            .send_to(b"unknown", &path)
            .expect("send unrelated command");
        assert!(!socket
            .take_reconfigure_request()
            .expect("read unrelated command"));
        drop(socket);
    }
}
