//! Drain pipes without waiting on the mailbox. Only selected stdout lines enter
//! the bounded channel. Terminal events are handled separately and never throttled.
use super::{MonitorSpec, Source, websocket};
use crate::{
    execution::{Process, deadline, drain, finish_drain},
    store::{Database, MonitorEnd},
    workspace_files,
};
use anyhow::Result;
use std::{
    fs::File,
    os::unix::process::ExitStatusExt,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{Notify, mpsc},
    time::Instant,
};

const EVENT_BYTES: usize = 4096;
const BATCH_BYTES: usize = 32 * 1024;
const MAX_EVENTS: usize = 64;
const BATCH_INTERVAL: Duration = Duration::from_millis(200);

struct Event {
    text: String,
    truncated: bool,
}

pub(super) struct Events {
    tx: mpsc::Sender<Event>,
    dropped: Arc<AtomicU64>,
    patterns: Vec<String>,
    exit_only: bool,
}

impl Events {
    // Keep the match visible even when it lies far beyond the event limit.
    fn excerpt<'a>(&self, text: &'a str) -> Option<&'a str> {
        let start = if self.patterns.is_empty() {
            0
        } else {
            let found = self.patterns.iter().filter_map(|p| text.find(p)).min()?;
            if text.len() <= EVENT_BYTES {
                0
            } else {
                text.floor_char_boundary(found.saturating_sub(512))
            }
        };
        let end = text.floor_char_boundary((start + EVENT_BYTES).min(text.len()));
        Some(&text[start..end])
    }

    pub(super) fn emit(&self, text: &str, truncated: bool) {
        if !self.exit_only
            && let Some(excerpt) = self.excerpt(text)
        {
            let event = Event {
                text: excerpt.to_owned(),
                truncated: truncated || excerpt.len() < text.len(),
            };
            if self.tx.try_send(event).is_err() {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

// Keep memory bounded even if the subprocess never writes a newline. For a
// filtered, overlong line retain an excerpt around the first match.
struct Lines {
    events: Events,
    buffer: Vec<u8>,
    truncated: bool,
    selected: bool,
}

impl Lines {
    fn new(events: Events) -> Self {
        Self {
            events,
            buffer: Vec::new(),
            truncated: false,
            selected: false,
        }
    }

    fn feed(&mut self, bytes: &[u8]) {
        if self.events.exit_only {
            return;
        }
        if bytes.is_empty() {
            if !self.buffer.is_empty() || self.truncated {
                self.finish();
            }
            return;
        }
        for chunk in bytes.split_inclusive(|&b| b == b'\n') {
            if !self.selected {
                self.buffer
                    .extend_from_slice(chunk.strip_suffix(b"\n").unwrap_or(chunk));
                if self.buffer.len() > EVENT_BYTES {
                    self.truncated = true;
                    let text = String::from_utf8_lossy(&self.buffer);
                    if let Some(excerpt) = self.events.excerpt(&text) {
                        self.buffer = excerpt.as_bytes().to_vec();
                        self.selected = true;
                    } else {
                        // A match can straddle reads. Patterns are at most 512 bytes.
                        self.buffer.drain(..self.buffer.len() - 512);
                    }
                }
            }
            if chunk.ends_with(b"\n") {
                self.finish();
            }
        }
    }

    fn finish(&mut self) {
        let line = self.buffer.strip_suffix(b"\r").unwrap_or(&self.buffer);
        self.events
            .emit(&String::from_utf8_lossy(line), self.truncated);
        self.buffer.clear();
        self.truncated = false;
        self.selected = false;
    }
}

async fn batches(
    mut rx: mpsc::Receiver<Event>,
    dropped: Arc<AtomicU64>,
    id: &str,
    db: &Database,
    wake: &Notify,
) -> Result<()> {
    while let Some(first) = rx.recv().await {
        let until = Instant::now() + BATCH_INTERVAL;
        let mut bytes = first.text.len();
        let mut truncated = first.truncated;
        let mut batch = vec![first.text];
        let mut lost = 0;
        while Instant::now() < until {
            let Ok(Some(event)) = tokio::time::timeout_at(until, rx.recv()).await else {
                break;
            };
            if batch.len() == MAX_EVENTS || bytes + event.text.len() > BATCH_BYTES {
                lost += 1;
                continue;
            }
            bytes += event.text.len();
            truncated |= event.truncated;
            batch.push(event.text);
        }
        lost += dropped.swap(0, Ordering::Relaxed);
        let key = id.to_owned();
        if db
            .run(move |store| store.monitor_batch(&key, batch, lost, truncated))
            .await?
        {
            wake.notify_one();
        }
    }
    Ok(())
}

async fn watch(
    source: Source,
    timeout: Option<Duration>,
    cancel: Arc<Notify>,
    events: Events,
    stdout: File,
    stderr: File,
) -> Result<MonitorEnd> {
    let (mut end, out, err) = match source {
        Source::Command {
            command,
            cwd,
            search_path,
        } => {
            let cwd = workspace_files::directory(&cwd, ".")?;
            let mut process = Process::spawn("/bin/bash", &command, cwd, search_path.as_deref())?;
            let mut lines = Lines::new(events);
            let out = tokio::spawn(drain(
                process.child.stdout.take().unwrap(),
                stdout,
                move |bytes| lines.feed(bytes),
            ));
            let err = tokio::spawn(drain(process.child.stderr.take().unwrap(), stderr, |_| {}));
            let (status, exit, error) = process.wait(&cancel, timeout).await;
            let end = MonitorEnd {
                exit_code: exit.and_then(|s| s.code()),
                signal: exit.and_then(|s| s.signal()),
                error,
                ..MonitorEnd::new(status)
            };
            (end, out, Some(err))
        }
        Source::Websocket { url, protocols } => {
            let (read, mut write) = tokio::io::duplex(65536);
            let out = tokio::spawn(drain(read, stdout, |_| {}));
            let end = tokio::select! {
                result = websocket::watch(&url,&protocols,&events,&mut write) => result.unwrap_or_else(MonitorEnd::failed),
                _ = cancel.notified() => MonitorEnd::new("cancelled"),
                _ = deadline(timeout) => MonitorEnd::new("timed_out"),
            };
            (end, out, None)
        }
    };
    let (stdout, stderr) = tokio::join!(finish_drain(out), async {
        if let Some(task) = err {
            finish_drain(task).await
        } else {
            Ok(false)
        }
    });
    end.stdout_truncated = *stdout.as_ref().unwrap_or(&true);
    end.stderr_truncated = *stderr.as_ref().unwrap_or(&true);
    if stdout.is_err() || stderr.is_err() {
        end.error = Some("output incomplete due to an I/O error or an inherited pipe".into());
    }
    Ok(end)
}

pub async fn run(
    id: &str,
    spec: MonitorSpec,
    cancel: Arc<Notify>,
    db: &Database,
    wake: &Notify,
    stdout: File,
    stderr: File,
) -> MonitorEnd {
    let (tx, rx) = mpsc::channel(MAX_EVENTS);
    let dropped = Arc::new(AtomicU64::new(0));
    let events = Events {
        tx,
        dropped: dropped.clone(),
        patterns: spec.patterns,
        exit_only: spec.exit_only,
    };
    let (result, delivered) = tokio::join!(
        watch(
            spec.source,
            spec.timeout_ms.map(Duration::from_millis),
            cancel,
            events,
            stdout,
            stderr
        ),
        batches(rx, dropped, id, db, wake)
    );
    let mut end = result.unwrap_or_else(MonitorEnd::failed);
    if let Err(e) = delivered {
        end.error = Some(format!("event delivery failed: {e}"));
    }
    end
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::{SinkExt, StreamExt};
    use http::header::{HeaderValue, SEC_WEBSOCKET_PROTOCOL};
    use tokio_websockets::{CloseCode, Message, ServerBuilder};

    fn channel(patterns: Vec<String>) -> (Events, mpsc::Receiver<Event>) {
        let (tx, rx) = mpsc::channel(64);
        (
            Events {
                tx,
                patterns,
                dropped: Default::default(),
                exit_only: false,
            },
            rx,
        )
    }

    #[test]
    fn split_utf8_partial_line_and_late_match() {
        let (events, mut rx) = channel(vec!["就绪".to_owned()]);
        let mut lines = Lines::new(events);
        let mut bytes = vec![b'x'; 9000];
        bytes.extend_from_slice("就绪\r\nignored\n就绪!".as_bytes());
        for chunk in bytes.chunks(7) {
            lines.feed(chunk);
        }
        lines.feed(&[]);
        let event = rx.try_recv().unwrap();
        assert!(event.truncated);
        assert!(event.text.ends_with("就绪"));
        assert_eq!(rx.try_recv().unwrap().text, "就绪!");
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn long_message_keeps_a_late_match_and_utf8_boundaries() {
        let (events, mut rx) = channel(vec!["错误".into()]);
        events.emit(
            &format!("{}错误{}", "前".repeat(8192), "后".repeat(8192)),
            false,
        );
        let event = rx.try_recv().unwrap();
        assert!(event.truncated && event.text.len() <= EVENT_BYTES);
        assert!(event.text.contains("前错误后"));
        assert!(!event.text.contains('\u{fffd}'));
    }

    #[tokio::test]
    async fn websocket_text_binary_ping_and_close_without_network() -> Result<()> {
        let (client, server) = tokio::io::duplex(65536);
        let server = tokio::spawn(async move {
            let (req, mut socket) = ServerBuilder::new()
                .add_header(
                    SEC_WEBSOCKET_PROTOCOL,
                    HeaderValue::from_static("changes.v2"),
                )?
                .accept(server)
                .await?;
            assert_eq!(
                req.headers()[SEC_WEBSOCKET_PROTOCOL],
                "changes.v2, changes.v1"
            );
            socket.send(Message::text("一\ntwo")).await?;
            socket.send(Message::ping("ping")).await?;
            let pong = tokio::time::timeout(Duration::from_secs(3), socket.next()).await?;
            assert!(pong.unwrap()?.is_pong());
            socket.send(Message::binary(vec![0, 1, 2, 3])).await?;
            socket
                .send(Message::close(Some(CloseCode::NORMAL_CLOSURE), "end"))
                .await?;
            Ok::<_, anyhow::Error>(())
        });
        let (events, mut rx) = channel(Vec::new());
        let url = websocket::validate("wss://example.org/feed", &[])?;
        let mut output = Vec::new();
        let end = websocket::receive(
            client,
            &url,
            &["changes.v2".into(), "changes.v1".into()],
            Instant::now() + Duration::from_secs(3),
            &events,
            &mut output,
        )
        .await?;
        server.await??;
        assert_eq!(end.close_code, Some(1000));
        assert_eq!(end.status, "succeeded");
        assert_eq!(rx.try_recv()?.text, "一\ntwo");
        assert_eq!(rx.try_recv()?.text, "[binary frame, 4 bytes]");
        assert!(rx.try_recv().is_err());
        assert_eq!(
            String::from_utf8(output)?,
            "一\ntwo\n[binary frame, 4 bytes]\n"
        );
        Ok(())
    }

    #[tokio::test]
    async fn websocket_oversize_and_abnormal_close() -> Result<()> {
        for too_big in [false, true] {
            let (client, server) = tokio::io::duplex(65536);
            let server = tokio::spawn(async move {
                let (_, mut socket) = ServerBuilder::new().accept(server).await.unwrap();
                if too_big {
                    let _ = socket
                        .send(Message::text("x".repeat(1024 * 1024 + 1)))
                        .await;
                } else {
                    socket
                        .send(Message::close(
                            Some(CloseCode::PROTOCOL_ERROR),
                            "bad source",
                        ))
                        .await
                        .unwrap();
                }
            });
            let (events, mut rx) = channel(Vec::new());
            let url = websocket::validate("ws://example.org/feed", &[])?;
            let result = websocket::receive(
                client,
                &url,
                &[],
                Instant::now() + Duration::from_secs(3),
                &events,
                &mut Vec::new(),
            )
            .await;
            server.await?;
            if too_big {
                assert!(result.is_err());
            } else {
                let end = result?;
                assert_eq!(end.status, "failed");
                assert_eq!(end.close_code, Some(1002));
            }
            assert!(rx.try_recv().is_err());
        }
        Ok(())
    }
}
