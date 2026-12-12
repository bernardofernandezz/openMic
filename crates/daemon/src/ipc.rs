//! The Unix socket side: one reader and one writer thread per client, both
//! asleep unless there is traffic.

use anyhow::{Context, Result, bail};
use openmic_core::protocol::{Message, Request, socket_path};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};

pub type ClientId = u64;

pub enum ClientEvent {
    Connected(ClientId, Outbox),
    Request(ClientId, Box<Request>),
    Disconnected(ClientId),
}

/// No legitimate request comes close.
const MAX_LINE: u64 = 1 << 20;
const MAX_CLIENTS: usize = 32;

/// Sending end of a client's queue. Dropping it hangs up, so a client that
/// was given up on notices and can connect again.
pub struct Outbox {
    queue: SyncSender<Arc<[u8]>>,
    stream: UnixStream,
}

impl Drop for Outbox {
    fn drop(&mut self) {
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }
}

pub fn encode(m: &Message) -> Arc<[u8]> {
    let mut line = serde_json::to_vec(m).unwrap_or_default();
    line.push(b'\n');
    line.into()
}

impl Outbox {
    /// For messages that must arrive. False = the client is gone or stuck.
    pub fn send(&self, line: Arc<[u8]>) -> bool {
        self.queue.try_send(line).is_ok()
    }

    /// For meters: skipping one for a slow client is fine.
    pub fn send_lossy(&self, line: Arc<[u8]>) -> bool {
        !matches!(
            self.queue.try_send(line),
            Err(TrySendError::Disconnected(_))
        )
    }
}

/// Removes the socket file again when dropped.
pub struct Server {
    path: PathBuf,
}

impl Server {
    /// `sink` is called from the client threads.
    pub fn start(sink: impl Fn(ClientEvent) + Clone + Send + 'static) -> Result<Self> {
        let path = socket_path();
        if UnixStream::connect(&path).is_ok() {
            bail!("openmicd is already running");
        }
        let _ = std::fs::remove_file(&path);
        let listener =
            UnixListener::bind(&path).with_context(|| format!("creating {}", path.display()))?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        std::thread::Builder::new()
            .name("ipc-accept".into())
            .spawn(move || accept(&listener, sink))?;
        Ok(Self { path })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn accept(listener: &UnixListener, sink: impl Fn(ClientEvent) + Clone + Send + 'static) {
    let alive = Arc::new(());
    let ids = AtomicU64::new(1);
    for stream in listener.incoming() {
        let Ok(stream) = stream else {
            // Out of file descriptors, most likely: do not spin.
            std::thread::sleep(std::time::Duration::from_millis(200));
            continue;
        };
        if Arc::strong_count(&alive) > MAX_CLIENTS {
            continue;
        }
        let (id, sink, guard) = (ids.fetch_add(1, Relaxed), sink.clone(), alive.clone());
        let _ = std::thread::Builder::new()
            .name("ipc-client".into())
            .spawn(move || {
                let _guard = guard;
                serve(id, stream, &sink);
                sink(ClientEvent::Disconnected(id));
            });
    }
}

fn serve(id: ClientId, stream: UnixStream, sink: &impl Fn(ClientEvent)) {
    let (Ok(writer), Ok(hangup)) = (stream.try_clone(), stream.try_clone()) else {
        return;
    };
    let (tx, rx) = sync_channel(256);
    let errors = tx.clone();
    if std::thread::Builder::new()
        .name("ipc-write".into())
        .spawn(move || write(writer, &rx))
        .is_err()
    {
        return;
    }
    sink(ClientEvent::Connected(
        id,
        Outbox {
            queue: tx,
            stream: hangup,
        },
    ));
    let mut reader = BufReader::new(&stream);
    let mut line = Vec::new();
    loop {
        line.clear();
        match (&mut reader).take(MAX_LINE).read_until(b'\n', &mut line) {
            Ok(n) if n > 0 && line.ends_with(b"\n") => {}
            _ => break,
        }
        if line.trim_ascii().is_empty() {
            continue;
        }
        match serde_json::from_slice::<Request>(&line) {
            Ok(r) => sink(ClientEvent::Request(id, Box::new(r))),
            Err(e) => {
                let id = serde_json::from_slice::<serde_json::Value>(&line)
                    .ok()
                    .and_then(|v| v.get("id")?.as_u64())
                    .unwrap_or(0);
                let reply = Message::Reply {
                    id,
                    error: Some(format!("pedido inválido: {e}")),
                    state: None,
                };
                let _ = errors.try_send(encode(&reply));
            }
        }
    }
    let _ = stream.shutdown(std::net::Shutdown::Both);
}

fn write(mut stream: UnixStream, rx: &Receiver<Arc<[u8]>>) {
    while let Ok(line) = rx.recv() {
        if stream.write_all(&line).is_err() {
            break;
        }
    }
    let _ = stream.shutdown(std::net::Shutdown::Both);
}
