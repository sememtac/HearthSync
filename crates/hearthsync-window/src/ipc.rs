//! Talking to the tray app: one JSON message per line, requests on stdout and replies and pushes on stdin
//! (`hearthsync_config::window`). When stdin closes (the app quit), the window closes too.
//!
//! In replay mode (`HEARTHSYNC_WINDOW_TEST=<dir>`) there is no app: requests are answered from `<dir>/<cmd>.json`
//! (or `<cmd>-<flavour>.json`), anything else succeeds with nothing, and every request is logged to
//! `<dir>/requests.log`.

use hearthsync_config::window::{FromApp, Push, ReplyResult, Request};
use iced::futures::channel::{mpsc, oneshot};
use iced::futures::{Stream, StreamExt};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

/// What arrives from the app unasked, or that it went away.
#[derive(Debug, Clone)]
pub enum Event {
    Push(Push),
    /// stdin closed: the app quit.
    Gone,
}

type Waiting = Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>;

static NEXT: AtomicU64 = AtomicU64::new(1);
static WAITING: LazyLock<Waiting> = LazyLock::new(Default::default);
static OUT: Mutex<()> = Mutex::new(());

/// The replay directory, when the window runs without the app.
pub fn replay_dir() -> Option<PathBuf> {
    std::env::var_os("HEARTHSYNC_WINDOW_TEST").map(PathBuf::from)
}

/// Runs a command in the app and decodes its result.
pub async fn call<T: DeserializeOwned>(cmd: &'static str, args: Value) -> Result<T, String> {
    let value = request(cmd, args).await?;
    serde_json::from_value(value).map_err(|e| format!("Unexpected answer to {cmd}: {e}"))
}

/// Runs a command in the app.
pub async fn request(cmd: &'static str, args: Value) -> Result<Value, String> {
    if let Some(dir) = replay_dir() {
        return replay(&dir, cmd, &args);
    }
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = oneshot::channel();
    WAITING.lock().unwrap().insert(id, tx);
    let line = serde_json::to_string(&Request { id, cmd: cmd.to_string(), args }).expect("request as JSON");
    {
        let _one_at_a_time = OUT.lock().unwrap();
        let mut out = std::io::stdout().lock();
        if writeln!(out, "{line}").and_then(|_| out.flush()).is_err() {
            WAITING.lock().unwrap().remove(&id);
            return Err("HearthSync is not running".into());
        }
    }
    rx.await.unwrap_or_else(|_| Err("HearthSync is not running".into()))
}

fn replay(dir: &std::path::Path, cmd: &str, args: &Value) -> Result<Value, String> {
    if let Ok(mut log) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("requests.log")) {
        let _ = writeln!(log, "{cmd} {args}");
    }
    let flavour = args.get("flavour").and_then(Value::as_str);
    let files = [flavour.map(|f| format!("{cmd}-{f}.json")), Some(format!("{cmd}.json"))];
    for file in files.into_iter().flatten() {
        if let Ok(text) = std::fs::read_to_string(dir.join(file)) {
            return serde_json::from_str(&text).map_err(|e| e.to_string());
        }
    }
    Ok(Value::Null)
}

/// The app's pushes, and `Gone` when it goes away. Reads stdin on its own thread; replies go to their requests.
pub fn events() -> impl Stream<Item = Event> {
    let (tx, rx) = mpsc::unbounded();
    if replay_dir().is_none() {
        std::thread::spawn(move || read(tx));
    }
    rx
}

fn read(tx: mpsc::UnboundedSender<Event>) {
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        match serde_json::from_str::<FromApp>(&line) {
            Ok(FromApp::Reply(reply)) => {
                if let Some(waiting) = WAITING.lock().unwrap().remove(&reply.id) {
                    let _ = waiting.send(match reply.result {
                        ReplyResult::Ok(value) => Ok(value),
                        ReplyResult::Err(message) => Err(message),
                    });
                }
            }
            Ok(FromApp::Push(push)) => {
                if tx.unbounded_send(Event::Push(push)).is_err() {
                    return;
                }
            }
            Err(e) => eprintln!("hearthsync-window: unreadable line from the app: {e}"),
        }
    }
    let _ = tx.unbounded_send(Event::Gone);
}

/// `events` as an iced subscription stream (its builder must be a plain function).
pub fn subscription_stream() -> impl Stream<Item = Event> {
    events().boxed()
}
