//! Non-blocking Unix domain socket listener for Phase 1 IPC.

use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::mpsc::Sender;
use std::thread;

use anyhow::{Context, Result};
use tracing::{info, warn};

use crate::common::protocol::{parse_line, DisplayMessage};

/// Spawns a background thread accepting NDJSON messages on `socket_path`.
pub fn spawn_ipc_server(socket_path: &Path, tx: Sender<DisplayMessage>) -> Result<()> {
    if socket_path.exists() {
        fs::remove_file(socket_path)
            .with_context(|| format!("failed to remove stale socket {}", socket_path.display()))?;
    }

    let listener = UnixListener::bind(socket_path)
        .with_context(|| format!("failed to bind socket {}", socket_path.display()))?;
    info!(path = %socket_path.display(), "IPC Unix socket listening");

    thread::spawn(move || {
        for incoming in listener.incoming() {
            match incoming {
                Ok(stream) => {
                    let tx_clone = tx.clone();
                    thread::spawn(move || handle_client(stream, &tx_clone));
                }
                Err(err) => warn!(error = %err, "IPC accept failed"),
            }
        }
    });

    Ok(())
}

fn handle_client(stream: UnixStream, tx: &Sender<DisplayMessage>) {
    let reader = BufReader::new(stream);
    for line in reader.lines() {
        let Ok(line) = line else {
            break;
        };
        if line.trim().is_empty() {
            continue;
        }
        match parse_line(&line) {
            Ok(msg) => {
                if tx.send(msg).is_err() {
                    break;
                }
            }
            Err(err) => warn!(error = %err, "ignoring invalid IPC JSON line"),
        }
    }
}
