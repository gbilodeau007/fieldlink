//! One window for double-clicked projects: the first FieldLink listens on a
//! localhost port; a later FieldLink started with a project file hands the path
//! to it and exits, and the running window comes to the front and opens it.
//!
//! The port, the process id and a random token are kept in `instance.json` in
//! the user's data folder; a request must carry the token, so only programs
//! that can read the user's files can send one.

use eframe::egui;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(serde::Serialize, serde::Deserialize)]
struct InstanceFile {
    port: u16,
    pid: u32,
    token: String,
}

fn instance_file() -> PathBuf {
    crate::library::data_dir().join("instance.json")
}

fn new_token() -> String {
    use std::hash::{BuildHasher, Hasher};
    // RandomState is seeded from the OS random source.
    let part = || {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
        h.write_u32(std::process::id());
        h.finish()
    };
    format!("{:016x}{:016x}", part(), part())
}

/// Hand `project` to a FieldLink that is already running. True if it took it.
pub fn hand_off(project: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(instance_file()) else { return false };
    let Ok(info) = serde_json::from_str::<InstanceFile>(&text) else { return false };
    let path = std::path::absolute(project).unwrap_or_else(|_| project.to_path_buf());
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, info.port));
    let Ok(mut s) = TcpStream::connect_timeout(&addr, Duration::from_millis(500)) else { return false };
    let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
    // We were started by the user's double-click, so we may pass the right to
    // come to the front on to the running window.
    allow_foreground(info.pid);
    if writeln!(s, "{}\t{}", info.token, path.display()).is_err() {
        return false;
    }
    let mut reply = String::new();
    let _ = BufReader::new(s).read_line(&mut reply);
    reply.trim() == "ok"
}

/// Project paths sent by later FieldLink starts, for the running window.
pub type Inbox = Arc<Mutex<Vec<PathBuf>>>;

/// Listen for hand-offs. Returns `None` if no port could be opened (then each
/// start keeps its own window, as before).
pub fn serve(ctx: egui::Context) -> Option<(Inbox, Listener)> {
    // Another FieldLink already takes the hand-offs: leave it in charge.
    if running() {
        return None;
    }
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).ok()?;
    let port = listener.local_addr().ok()?.port();
    let token = new_token();
    let info = InstanceFile { port, pid: std::process::id(), token: token.clone() };
    let file = instance_file();
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    std::fs::write(&file, serde_json::to_string(&info).ok()?).ok()?;
    let inbox: Inbox = Arc::default();
    let inbox2 = inbox.clone();
    std::thread::Builder::new()
        .name("instance".into())
        .spawn(move || {
            for conn in listener.incoming() {
                let Ok(mut s) = conn else { continue };
                let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                let mut line = String::new();
                if BufReader::new((&s).take(64 * 1024)).read_line(&mut line).is_err() {
                    continue;
                }
                let Some((tok, path)) = line.trim_end_matches(['\r', '\n']).split_once('\t') else { continue };
                if tok != token || path.is_empty() {
                    continue;
                }
                inbox2.lock().unwrap().push(PathBuf::from(path));
                let _ = writeln!(s, "ok");
                ctx.request_repaint();
            }
        })
        .ok()?;
    Some((inbox, Listener { port }))
}

/// Removes `instance.json` on exit if it is still ours.
pub struct Listener {
    port: u16,
}

impl Drop for Listener {
    fn drop(&mut self) {
        let file = instance_file();
        let ours = std::fs::read_to_string(&file)
            .ok()
            .and_then(|t| serde_json::from_str::<InstanceFile>(&t).ok())
            .is_some_and(|i| i.port == self.port && i.pid == std::process::id());
        if ours {
            let _ = std::fs::remove_file(file);
        }
    }
}

#[cfg(windows)]
fn allow_foreground(pid: u32) {
    #[link(name = "user32")]
    extern "system" {
        fn AllowSetForegroundWindow(process_id: u32) -> i32;
    }
    // SAFETY: plain Win32 call with a process id; failure only means the window
    // flashes in the taskbar instead of coming to the front.
    unsafe {
        AllowSetForegroundWindow(pid);
    }
}

#[cfg(not(windows))]
fn allow_foreground(_pid: u32) {}

/// Is a FieldLink listening for hand-offs?
fn running() -> bool {
    let Ok(text) = std::fs::read_to_string(instance_file()) else { return false };
    let Ok(info) = serde_json::from_str::<InstanceFile>(&text) else { return false };
    info.pid != std::process::id()
        && TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, info.port)), Duration::from_millis(300)).is_ok()
}
