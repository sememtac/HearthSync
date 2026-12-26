//! The settings window: a separate program (`hearthsync-window`, shipped next to the app) started when it's
//! wanted and spoken to over its stdin and stdout, one JSON message per line (`hearthsync_config::window`).
//! Closing it ends that program; the app keeps running in the tray. When the app quits, the window's stdin closes
//! and it closes too.

use crate::commands;
use crate::worker::Shared;
use hearthsync_config::window::{FromApp, Push, Reply, ReplyResult, Request};
use std::io::{BufRead, BufReader, Write};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Manager};

/// The window program while it runs: lines for it go to a thread that writes them to its stdin, so the sync
/// worker's pushes never wait on the window. Dropping the sender (taken here) closes that stdin, which ends it.
struct Link {
    pid: u32,
    out: Mutex<Option<Sender<String>>>,
}

static LINK: Mutex<Option<Arc<Link>>> = Mutex::new(None);

impl Link {
    fn new(pid: u32, mut stdin: ChildStdin) -> Link {
        let (tx, rx) = channel::<String>();
        std::thread::spawn(move || {
            for line in rx {
                if writeln!(stdin, "{line}").and_then(|_| stdin.flush()).is_err() {
                    break;
                }
            }
        });
        Link { pid, out: Mutex::new(Some(tx)) }
    }

    fn send(&self, message: &FromApp) {
        let Ok(line) = serde_json::to_string(message) else { return };
        if let Some(out) = self.out.lock().unwrap().as_ref() {
            let _ = out.send(line);
        }
    }
}

/// Opens the window, or brings it to the front if it's open.
pub fn open(app: &AppHandle) {
    let mut slot = LINK.lock().unwrap();
    if let Some(link) = slot.as_ref() {
        allow_foreground(link.pid);
        link.send(&FromApp::Push(Push::Focus));
        return;
    }
    let exe = match std::env::current_exe() {
        Ok(exe) => exe.with_file_name(if cfg!(windows) { "hearthsync-window.exe" } else { "hearthsync-window" }),
        Err(_) => return,
    };
    // Its error output goes to a log beside the settings, for when something goes wrong.
    let shared = app.state::<Arc<Shared>>().inner().clone();
    let log = std::fs::OpenOptions::new().create(true).append(true).open(shared.data_dir.join("window.log"));
    let mut command = Command::new(&exe);
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(log.map(Stdio::from).unwrap_or_else(|_| Stdio::null()));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // No console for a development build's window (a console program there).
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => {
            use tauri_plugin_notification::NotificationExt;
            let body = format!("Couldn't open the settings window ({}): {e}", exe.display());
            let _ = app.notification().builder().title("HearthSync").body(body).show();
            return;
        }
    };
    let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else { return };
    let link = Arc::new(Link::new(child.id(), stdin));
    allow_foreground(link.pid);
    *slot = Some(link.clone());
    let app = app.clone();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            let Ok(request) = serde_json::from_str::<Request>(&line) else { continue };
            let (app, link, shared) = (app.clone(), link.clone(), shared.clone());
            // Some commands wait on the network or the browser (sign-in): each gets its own thread.
            std::thread::spawn(move || {
                if cfg!(debug_assertions) {
                    eprintln!("window asks {} {}: {}", request.id, request.cmd, request.args);
                }
                let result = match commands::run(&app, &shared, &request.cmd, &request.args) {
                    Ok(value) => ReplyResult::Ok(value),
                    Err(message) => ReplyResult::Err(message),
                };
                if cfg!(debug_assertions) {
                    eprintln!("app answers {}", request.id);
                }
                link.send(&FromApp::Reply(Reply { id: request.id, result }));
            });
        }
        let _ = child.wait();
        let mut slot = LINK.lock().unwrap();
        if slot.as_ref().is_some_and(|l| Arc::ptr_eq(l, &link)) {
            *slot = None;
        }
    });
}

/// Closes the window, if it's open, and waits (up to 5 seconds) for its program to end: an update's installer
/// replaces that program.
pub fn close() {
    let Some(link) = LINK.lock().unwrap().clone() else { return };
    link.out.lock().unwrap().take();
    for _ in 0..50 {
        if LINK.lock().unwrap().is_none() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// Tells the window something changed, if it's open.
pub fn push(push: Push) {
    if let Some(link) = LINK.lock().unwrap().as_ref() {
        link.send(&FromApp::Push(push));
    }
}

/// Lets the window take the foreground: Windows only lets a program that was just used (the tray icon) do so.
#[cfg(windows)]
fn allow_foreground(pid: u32) {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn AllowSetForegroundWindow(process_id: u32) -> i32;
    }
    // SAFETY: a plain Win32 call taking a process id.
    unsafe {
        AllowSetForegroundWindow(pid);
    }
}

#[cfg(not(windows))]
fn allow_foreground(_pid: u32) {}
