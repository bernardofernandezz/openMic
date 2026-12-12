//! Connection to the daemon. All socket work happens on background threads;
//! the main loop only sees [`Event`]s and never blocks.

use async_channel::{Receiver, Sender};
use openmic_core::protocol::{Command, Message, Request, socket_path};
use std::cell::Cell;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

const FIRST_RETRY: Duration = Duration::from_millis(200);
const SLOWEST_RETRY: Duration = Duration::from_secs(5);
const SERVICE: &str = "openmic.service";

#[derive(Debug)]
pub enum Event {
    Connected,
    /// Sent after every failed attempt and when an open connection drops.
    Disconnected,
    Message(Message),
}

type Outbox = Arc<Mutex<Option<mpsc::Sender<Vec<u8>>>>>;

pub struct Client {
    outbox: Outbox,
    retry: mpsc::Sender<()>,
    start_daemon: Arc<AtomicBool>,
    next_id: Cell<u64>,
}

impl Client {
    pub fn start() -> (Self, Receiver<Event>) {
        // Bounded: if the window stalls, the daemon drops meter frames for us.
        let (events, rx) = async_channel::bounded(256);
        let (retry, wake) = mpsc::channel();
        let outbox = Outbox::default();
        let start_daemon = Arc::new(AtomicBool::new(may_start_daemon()));
        let (slot, start) = (outbox.clone(), start_daemon.clone());
        let spawned = std::thread::Builder::new()
            .name("ipc".into())
            .spawn(move || run(&events, &slot, &wake, &start));
        if let Err(e) = spawned {
            log::error!("cannot start the connection thread: {e}");
        }
        (
            Self {
                outbox,
                retry,
                start_daemon,
                next_id: Cell::new(1),
            },
            rx,
        )
    }

    /// Queue a request. `None` while there is no connection.
    pub fn send(&self, command: Command) -> Option<u64> {
        let id = self.next_id.get();
        let mut line = serde_json::to_vec(&Request { id, command })
            .inspect_err(|e| log::error!("cannot encode a request: {e}"))
            .ok()?;
        line.push(b'\n');
        let slot = self.outbox.lock().unwrap_or_else(PoisonError::into_inner);
        slot.as_ref()?.send(line).ok()?;
        self.next_id.set(id + 1);
        Some(id)
    }

    /// The user asked: try right now, starting the daemon again if needed.
    pub fn retry(&self) {
        self.start_daemon.store(may_start_daemon(), Relaxed);
        let _ = self.retry.send(());
    }
}

/// Someone who points us at a particular socket runs their own daemon.
fn may_start_daemon() -> bool {
    std::env::var_os("OPENMIC_SOCKET").is_none()
}

fn run(events: &Sender<Event>, outbox: &Outbox, wake: &mpsc::Receiver<()>, start: &AtomicBool) {
    let path = socket_path();
    let mut wait = FIRST_RETRY;
    loop {
        match UnixStream::connect(&path) {
            Ok(stream) => {
                // It runs. Should the user stop it later, leave it stopped.
                start.store(false, Relaxed);
                let since = Instant::now();
                if let Err(e) = serve(stream, events, outbox) {
                    log::info!("connection to the daemon ended: {e}");
                }
                set(outbox, None);
                // A daemon that hangs up at once is not worth hammering.
                if since.elapsed() > SLOWEST_RETRY {
                    wait = FIRST_RETRY;
                }
            }
            Err(e) => {
                log::debug!("{}: {e}", path.display());
                if start.swap(false, Relaxed) {
                    start_daemon();
                    wait = FIRST_RETRY;
                }
            }
        }
        if events.send_blocking(Event::Disconnected).is_err() {
            return; // the window is gone
        }
        match wake.recv_timeout(wait) {
            Ok(()) => wait = FIRST_RETRY,
            Err(mpsc::RecvTimeoutError::Timeout) => wait = (wait * 2).min(SLOWEST_RETRY),
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
        while wake.try_recv().is_ok() {}
    }
}

fn set(outbox: &Outbox, to: Option<mpsc::Sender<Vec<u8>>>) {
    *outbox.lock().unwrap_or_else(PoisonError::into_inner) = to;
}

/// Read messages until the connection ends.
fn serve(stream: UnixStream, events: &Sender<Event>, outbox: &Outbox) -> anyhow::Result<()> {
    let mut writer = stream.try_clone()?;
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    std::thread::Builder::new()
        .name("ipc-write".into())
        .spawn(move || {
            for line in rx {
                if writer.write_all(&line).is_err() {
                    let _ = writer.shutdown(std::net::Shutdown::Both);
                    break;
                }
            }
        })?;
    set(outbox, Some(tx));
    events.send_blocking(Event::Connected)?;
    for line in BufReader::new(stream).lines() {
        match serde_json::from_str::<Message>(&line?) {
            // Skipping a frame beats falling behind.
            Ok(m @ (Message::Meters(_) | Message::Spectrum(_))) => {
                let _ = events.try_send(Event::Message(m));
            }
            Ok(m) => events.send_blocking(Event::Message(m))?,
            // Probably a newer daemon; the version check tells the user.
            Err(e) => log::warn!("message not understood: {e}"),
        }
    }
    Ok(())
}

/// Prefer the systemd service; without it, run the binary ourselves.
fn start_daemon() {
    let service = std::process::Command::new("systemctl")
        .args(["--user", "start", SERVICE])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if service.is_ok_and(|s| s.success()) {
        log::info!("started {SERVICE}");
        return;
    }
    let own = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_owned));
    let path = std::env::var_os("PATH").unwrap_or_default();
    let Some(binary) = find_daemon(own.into_iter().chain(std::env::split_paths(&path))) else {
        log::warn!("openmicd is not installed");
        return;
    };
    // Its own process group: it outlives this window, like the service does.
    let child = std::process::Command::new(&binary)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn();
    match child {
        Ok(mut child) => {
            log::info!("started {}", binary.display());
            let _ = std::thread::Builder::new()
                .name("reaper".into())
                .spawn(move || child.wait());
        }
        Err(e) => log::warn!("{}: {e}", binary.display()),
    }
}

fn find_daemon(dirs: impl Iterator<Item = PathBuf>) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    dirs.map(|d| d.join("openmicd")).find(|p| {
        p.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_an_executable_daemon_only() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("openmic-gui-test-{}", std::process::id()));
        let (a, b) = (root.join("a"), root.join("b"));
        for (dir, mode) in [(&a, 0o644), (&b, 0o755)] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("openmicd"), "").unwrap();
            std::fs::set_permissions(dir.join("openmicd"), std::fs::Permissions::from_mode(mode))
                .unwrap();
        }
        assert_eq!(
            find_daemon([root.clone(), a, b.clone()].into_iter()),
            Some(b.join("openmicd"))
        );
        assert_eq!(find_daemon([root.clone()].into_iter()), None);
        std::fs::remove_dir_all(root).unwrap();
    }
}
