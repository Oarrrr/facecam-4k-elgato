//! Line-based control socket in $XDG_RUNTIME_DIR, so compositor keybinds
//! (Hyprland `bind`, sway `bindsym`) and waybar can drive the daemon.
//!
//! Request: one word per line (start, stop, toggle, status, reload,
//! reload-loopback, quit). Reply: one JSON `Snapshot` line, or `{"ipc_error":..}`.

use crate::config;
use crate::daemon::{Cmd, Snapshot};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::time::Duration;

pub struct Server {
    path: PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Bind the socket. Fails if another daemon is already answering on it,
/// which also makes the daemon single-instance.
pub fn serve(tx: Sender<Cmd>) -> Result<Server, String> {
    let path = config::socket_path();
    if UnixStream::connect(&path).is_ok() {
        return Err(format!("ya hay otra instancia corriendo ({})", path.display()));
    }
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    std::thread::Builder::new()
        .name("ipc".into())
        .spawn(move || {
            for conn in listener.incoming().flatten() {
                let tx = tx.clone();
                std::thread::spawn(move || {
                    if let Err(e) = handle(conn, &tx) {
                        log::debug!("ipc: {e}");
                    }
                });
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(Server { path })
}

fn handle(conn: UnixStream, tx: &Sender<Cmd>) -> std::io::Result<()> {
    conn.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut line = String::new();
    BufReader::new(&conn).read_line(&mut line)?;
    let cmd = match line.trim() {
        "start" => Some(Cmd::Start),
        "stop" => Some(Cmd::Stop),
        "toggle" => Some(Cmd::Toggle),
        "reload" => Some(Cmd::ReloadConfig),
        "reload-loopback" => Some(Cmd::ReloadLoopback),
        "quit" => Some(Cmd::Quit),
        "status" => None,
        other => {
            let msg = serde_json::json!({ "ipc_error": format!("comando desconocido: {other}") });
            return writeln!(&conn, "{msg}");
        }
    };
    let quitting = matches!(cmd, Some(Cmd::Quit));
    if let Some(c) = cmd {
        let _ = tx.send(c);
    }
    if quitting {
        return writeln!(&conn, "{}", serde_json::json!({ "ok": true }));
    }
    let (rtx, rrx) = mpsc::channel();
    let _ = tx.send(Cmd::Status(rtx));
    match rrx.recv_timeout(Duration::from_secs(10)) {
        Ok(snap) => writeln!(&conn, "{}", serde_json::to_string(&snap).unwrap_or_default()),
        Err(_) => writeln!(&conn, "{}", serde_json::json!({ "ipc_error": "el demonio no respondió" })),
    }
}

pub enum ClientError {
    NotRunning,
    Other(String),
}

/// Send one command to the running daemon.
pub fn request(cmd: &str) -> Result<Option<Snapshot>, ClientError> {
    let path = config::socket_path();
    let mut conn = UnixStream::connect(&path).map_err(|_| ClientError::NotRunning)?;
    conn.set_read_timeout(Some(Duration::from_secs(15))).ok();
    writeln!(conn, "{cmd}").map_err(|e| ClientError::Other(e.to_string()))?;
    let mut line = String::new();
    BufReader::new(&conn).read_line(&mut line).map_err(|e| ClientError::Other(e.to_string()))?;
    let v: serde_json::Value =
        serde_json::from_str(line.trim()).map_err(|e| ClientError::Other(format!("respuesta inválida: {e}")))?;
    if let Some(e) = v.get("ipc_error").and_then(|e| e.as_str()) {
        return Err(ClientError::Other(e.to_string()));
    }
    if v.get("ok").is_some() {
        return Ok(None);
    }
    serde_json::from_value::<Snapshot>(v).map(Some).map_err(|e| ClientError::Other(e.to_string()))
}
