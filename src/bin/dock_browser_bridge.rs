//! Native-messaging host that forwards browser extension messages to Dock.

use library::services::browser_tabs::{BrowserTabCommand, BrowserTabHostMessage};
use std::io::{self, Read, Write};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::UnixDatagram;
use std::os::unix::prelude::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_NATIVE_MESSAGE_BYTES: usize = 64 * 1024;

struct HostSocket {
    socket: UnixDatagram,
    path: PathBuf,
}

impl Drop for HostSocket {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn main() {
    if let Err(error) = run() {
        eprintln!("dock browser bridge: {error}");
        std::process::exit(1);
    }
}

fn run() -> io::Result<()> {
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "XDG_RUNTIME_DIR is unset"))?;
    let dock_path = runtime_dir.join("dock-browser-tabs.sock");
    let dock_metadata = std::fs::symlink_metadata(&dock_path)?;
    if !dock_metadata.file_type().is_socket() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Dock browser bridge endpoint is not a socket",
        ));
    }

    let host = bind_host_socket(&runtime_dir)?;
    let mut browser = None;
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut input = stdin.lock();
    let mut output = stdout.lock();

    loop {
        let mut descriptors = [
            libc::pollfd {
                fd: libc::STDIN_FILENO,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: host.socket.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let result = unsafe { libc::poll(descriptors.as_mut_ptr(), descriptors.len() as _, -1) };
        if result < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }

        if descriptors[1].revents & libc::POLLIN != 0 {
            let mut buffer = [0_u8; MAX_NATIVE_MESSAGE_BYTES];
            match host.socket.recv(&mut buffer) {
                Ok(length) => {
                    if serde_json::from_slice::<BrowserTabCommand>(&buffer[..length]).is_ok() {
                        write_native_message(&mut output, &buffer[..length])?;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(error),
            }
        }

        if descriptors[0].revents & (libc::POLLIN | libc::POLLHUP) != 0 {
            let Some(message) = read_native_message(&mut input)? else {
                break;
            };
            let parsed = serde_json::from_slice::<BrowserTabHostMessage>(&message)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            match parsed {
                BrowserTabHostMessage::Register { browser: kind } => {
                    browser = Some(kind);
                }
                BrowserTabHostMessage::Snapshot { browser: kind, .. } if browser == Some(kind) => {}
                _ => continue,
            }
            host.socket.send_to(&message, &dock_path)?;
        }
        if descriptors[0].revents & (libc::POLLERR | libc::POLLNVAL) != 0 {
            break;
        }
    }

    if let Some(browser) = browser {
        let disconnected = serde_json::to_vec(&BrowserTabHostMessage::Disconnected { browser })
            .map_err(io::Error::other)?;
        let _ = host.socket.send_to(&disconnected, dock_path);
    }
    Ok(())
}

fn bind_host_socket(runtime_dir: &Path) -> io::Result<HostSocket> {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let path = runtime_dir.join(format!(
        "dock-browser-host-{}-{nonce:x}.sock",
        std::process::id()
    ));
    let socket = UnixDatagram::bind(&path)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    socket.set_nonblocking(true)?;
    Ok(HostSocket { socket, path })
}

fn read_native_message(reader: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
    let mut header = [0_u8; 4];
    match reader.read(&mut header[..1])? {
        0 => return Ok(None),
        1 => {}
        _ => unreachable!(),
    }
    reader.read_exact(&mut header[1..])?;
    let length = u32::from_le_bytes(header) as usize;
    if length > MAX_NATIVE_MESSAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "native message exceeds the configured size limit",
        ));
    }
    let mut message = vec![0_u8; length];
    reader.read_exact(&mut message)?;
    Ok(Some(message))
}

fn write_native_message(writer: &mut impl Write, message: &[u8]) -> io::Result<()> {
    if message.len() > MAX_NATIVE_MESSAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "native response exceeds the configured size limit",
        ));
    }
    writer.write_all(&(message.len() as u32).to_le_bytes())?;
    writer.write_all(message)?;
    writer.flush()
}

#[cfg(test)]
mod tests {
    use super::{read_native_message, write_native_message};
    use std::io::Cursor;

    #[test]
    fn native_messaging_frames_round_trip_json_payloads() {
        let payload = br#"{"type":"register","browser":"firefox"}"#;
        let mut frame = Vec::new();
        write_native_message(&mut frame, payload).expect("write frame");
        assert_eq!(
            read_native_message(&mut Cursor::new(frame)).expect("read frame"),
            Some(payload.to_vec())
        );
    }

    #[test]
    fn native_messaging_accepts_clean_eof_without_a_partial_header() {
        assert_eq!(
            read_native_message(&mut Cursor::new(Vec::<u8>::new())).expect("read eof"),
            None
        );
    }
}
