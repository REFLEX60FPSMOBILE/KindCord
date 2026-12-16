//! Unix datagram bridge for the optional native input library.
//!
//! `kindcord-inject` (loaded into Discord with `LD_PRELOAD` on Linux) sends
//! `SHIFT 1` / `SHIFT 0` datagrams roughly every 50 ms. The bridge forwards
//! them to [`kindcord_core::input`], where plugins such as `NoReplyMention` read
//! the Shift state. The socket lives in the user's runtime directory (or at
//! `KINDCORD_INJECT_SOCKET`) and is restricted to the current user.

use std::io;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use tokio::net::UnixDatagram;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use kindcord_core::input;

/// A running input bridge. Shut it down with [`InputBridge::shutdown`], or let
/// it stop when dropped.
pub struct InputBridge {
    path: PathBuf,
    shutdown: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
}

impl InputBridge {
    /// Socket path the native library sends to.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Stop the bridge and remove the socket file.
    pub async fn shutdown(mut self) {
        if let Some(signal) = self.shutdown.take() {
            let _ = signal.send(());
        }
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Drop for InputBridge {
    fn drop(&mut self) {
        if let Some(signal) = self.shutdown.take() {
            let _ = signal.send(());
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Bind the input socket and start reading Shift reports.
///
/// Fails when the socket cannot be bound, for example when another KindCord
/// instance already uses the same path.
pub fn start_input_bridge(path: &Path) -> io::Result<InputBridge> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(parent);
        }
    }
    let socket = match UnixDatagram::bind(path) {
        Ok(socket) => socket,
        Err(err) if err.kind() == io::ErrorKind::AddrInUse => {
            // Something exists at this path. Distinguish a live KindCord
            // instance (connect() succeeds) from a socket left behind by a
            // crashed run (connection refused).
            let live = std::os::unix::net::UnixDatagram::unbound()
                .and_then(|probe| probe.connect(path))
                .is_ok();
            if live {
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    format!(
                        "another KindCord instance is already using {}",
                        path.display()
                    ),
                ));
            }
            // Only remove actual socket files, never a regular file or symlink.
            let is_socket = std::fs::symlink_metadata(path)
                .is_ok_and(|metadata| metadata.file_type().is_socket());
            if !is_socket {
                return Err(err);
            }
            std::fs::remove_file(path)?;
            UnixDatagram::bind(path)?
        }
        Err(err) => return Err(err),
    };
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));

    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        let mut buf = [0u8; 128];
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => break,
                received = socket.recv(&mut buf) => {
                    let Ok(size) = received else {
                        continue;
                    };
                    let text = String::from_utf8_lossy(&buf[..size]);
                    for line in text.lines() {
                        match line.trim().to_ascii_uppercase().as_str() {
                            "SHIFT 1" => input::set_shift_held(true),
                            "SHIFT 0" => input::set_shift_held(false),
                            _ => {}
                        }
                    }
                }
            }
        }
        input::clear_shift();
    });

    Ok(InputBridge {
        path: path.to_path_buf(),
        shutdown: Some(shutdown_tx),
        task: Some(task),
    })
}
