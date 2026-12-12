use crate::proto::*;
use anyhow::{Context, Result};
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use std::collections::HashMap;
use std::io::{BufReader, Read, Write};
use std::num::NonZeroU16;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};

pub struct Session {
    pub id: u64,
    pub name: Mutex<String>,
    pub alive: Arc<AtomicBool>,
    pub created: u64,
    pub master: Mutex<Box<dyn MasterPty + Send>>,
    pub writer: Arc<Mutex<Box<dyn Write + Send>>>,
    pub out: Arc<Mutex<Option<mpsc::Sender<Vec<u8>>>>>,
    pub screen: Arc<Mutex<vt100::Parser>>,
    pub child: Mutex<Box<dyn Child + Send + Sync>>,
}

pub struct Shared {
    pub sessions: Mutex<HashMap<u64, Arc<Session>>>,
    pub next_id: AtomicU64,
}

fn nz(value: u16) -> NonZeroU16 {
    NonZeroU16::new(value.max(1)).unwrap_or(NonZeroU16::MIN)
}

fn new_parser(rows: u16, cols: u16) -> vt100::Parser {
    vt100::Parser::new(nz(rows), nz(cols), 2000)
}

fn repaint(parser: &Arc<Mutex<vt100::Parser>>) -> Vec<u8> {
    let parser = parser.lock().unwrap();
    let screen = parser.screen();
    let mut out = b"\x1b[0m\x1b[2J\x1b[H".to_vec();
    out.extend_from_slice(screen.contents_formatted().as_bytes());
    let (row, col) = screen.cursor_position();
    out.extend_from_slice(format!("\x1b[{};{}H", row + 1, col + 1).as_bytes());
    if screen.hide_cursor() {
        out.extend_from_slice(b"\x1b[?25l");
    } else {
        out.extend_from_slice(b"\x1b[?25h");
    }
    out
}

fn preview(parser: &Arc<Mutex<vt100::Parser>>) -> Vec<String> {
    let parser = parser.lock().unwrap();
    let text = parser.screen().contents();
    let mut lines: Vec<String> = text
        .lines()
        .rev()
        .filter(|l| !l.trim().is_empty())
        .take(5)
        .map(|l| l.trim_end().to_string())
        .collect();
    lines.reverse();
    lines
}

/// Answers the terminal capability queries a shell sends before drawing
/// (DA1, XTVERSION, OSC 10/11). A pty is not a terminal: without these
/// replies fish waits forever and paints nothing.
struct Responder {
    replies: Vec<u8>,
}

impl Responder {
    fn new() -> Self {
        Self {
            replies: Vec::new(),
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        self.replies.extend_from_slice(bytes);
    }
}

impl vte::Perform for Responder {
    fn csi_dispatch(
        &mut self,
        params: &vte::Params,
        intermediates: &[u8],
        _ignore: bool,
        action: char,
    ) {
        match action {
            'c' => {
                let first = params
                    .iter()
                    .next()
                    .and_then(|p| p.first())
                    .copied()
                    .unwrap_or(0);
                if intermediates.is_empty() && first == 0 {
                    self.push(b"\x1b[?62;22c");
                }
            }
            'q' if intermediates.contains(&b'>') => self.push(b"\x1bP>|berth 0.1.0\x1b\\"),
            'u' if intermediates.contains(&b'?') => self.push(b"\x1b[?0u"),
            _ => {}
        }
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], _bell_terminated: bool) {
        if params.len() >= 2 && params[1] == b"?" {
            match params[0] {
                b"11" => self.push(b"\x1b]11;rgb:0000/0000/0000\x1b\\"),
                b"10" => self.push(b"\x1b]10;rgb:ffff/ffff/ffff\x1b\\"),
                _ => {}
            }
        }
    }
}

fn pty_size(cols: u16, rows: u16) -> PtySize {
    PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    }
}

fn create_session(
    shared: &Arc<Shared>,
    name: &str,
    cwd: &str,
    cols: u16,
    rows: u16,
) -> Result<u64> {
    let pair = native_pty_system().openpty(pty_size(cols, rows))?;
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string());
    let mut cmd = CommandBuilder::new(shell);
    cmd.env("TERM", "xterm-256color");
    if !cwd.is_empty() {
        cmd.cwd(cwd);
    }
    let child = pair.slave.spawn_command(cmd)?;
    drop(pair.slave);

    let mut reader = pair.master.try_clone_reader()?;
    let writer = Arc::new(Mutex::new(pair.master.take_writer()?));

    let id = shared.next_id.fetch_add(1, Ordering::SeqCst);
    let out: Arc<Mutex<Option<mpsc::Sender<Vec<u8>>>>> = Arc::new(Mutex::new(None));
    let alive = Arc::new(AtomicBool::new(true));

    let session = Arc::new(Session {
        id,
        name: Mutex::new(name.to_string()),
        alive: alive.clone(),
        created: now_secs(),
        master: Mutex::new(pair.master),
        writer: writer.clone(),
        out: out.clone(),
        screen: Arc::new(Mutex::new(new_parser(rows, cols))),
        child: Mutex::new(child),
    });

    // Always drain the pty, even when nobody is attached: otherwise a chatty
    // shell would block once the pty buffer fills.
    let out_pump = out.clone();
    let screen = session.screen.clone();
    let write_pump = session.writer.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        let mut scanner = vte::Parser::new();
        let mut responder = Responder::new();
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    // Only when detached: an attached client's real terminal
                    // answers these itself, and double replies confuse apps.
                    if out_pump.lock().unwrap().is_none() {
                        scanner.advance(&mut responder, &buf[..n]);
                        if !responder.replies.is_empty() {
                            if let Ok(mut writer) = write_pump.lock() {
                                let _ = writer.write_all(&responder.replies);
                                let _ = writer.flush();
                            }
                            responder.replies.clear();
                        }
                    }
                    screen.lock().unwrap().process(&buf[..n]);
                    let sender = out_pump.lock().unwrap().clone();
                    if let Some(tx) = sender {
                        if tx.send(buf[..n].to_vec()).is_err() {
                            *out_pump.lock().unwrap() = None;
                        }
                    }
                }
            }
        }
        alive.store(false, Ordering::SeqCst);
    });

    shared.sessions.lock().unwrap().insert(id, session);
    Ok(id)
}

fn list(shared: &Arc<Shared>) -> Vec<SessionInfo> {
    let mut infos: Vec<SessionInfo> = shared
        .sessions
        .lock()
        .unwrap()
        .values()
        .map(|s| SessionInfo {
            id: s.id,
            name: s.name.lock().unwrap().clone(),
            alive: s.alive.load(Ordering::SeqCst),
            created: s.created,
            preview: preview(&s.screen),
        })
        .collect();
    infos.sort_by_key(|s| s.id);
    infos
}

fn kill(shared: &Arc<Shared>, id: u64) {
    let removed = shared.sessions.lock().unwrap().remove(&id);
    if let Some(session) = removed {
        let _ = session.child.lock().unwrap().kill();
        session.alive.store(false, Ordering::SeqCst);
        *session.out.lock().unwrap() = None;
    }
}

fn find(shared: &Arc<Shared>, id: u64) -> Option<Arc<Session>> {
    shared.sessions.lock().unwrap().get(&id).cloned()
}

fn attach(
    stream: &mut UnixStream,
    reader: &mut BufReader<UnixStream>,
    session: Arc<Session>,
    cols: u16,
    rows: u16,
) {
    let _ = session.master.lock().unwrap().resize(pty_size(cols, rows));
    session.screen.lock().unwrap().set_size(nz(rows), nz(cols));
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    *session.out.lock().unwrap() = Some(tx);
    if write_json(stream, &Resp::Ok).is_err() {
        *session.out.lock().unwrap() = None;
        return;
    }
    // Replay the daemon's screen so reattaching never lands on a blank view.
    let _ = write_frame(stream, TAG_DATA, &repaint(&session.screen));

    let mut socket = match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    };
    let writer = std::thread::spawn(move || {
        while let Ok(data) = rx.recv() {
            if write_frame(&mut socket, TAG_DATA, &data).is_err() {
                break;
            }
        }
    });

    loop {
        match read_frame(reader) {
            Ok((TAG_DATA, payload)) => {
                let mut w = session.writer.lock().unwrap();
                if w.write_all(&payload).is_err() {
                    break;
                }
                let _ = w.flush();
            }
            Ok((TAG_JSON, payload)) => {
                if let Ok(req) = serde_json::from_slice::<Req>(&payload) {
                    match req {
                        Req::Resize { cols, rows } => {
                            let _ = session.master.lock().unwrap().resize(pty_size(cols, rows));
                            session.screen.lock().unwrap().set_size(nz(rows), nz(cols));
                        }
                        Req::Detach => break,
                        _ => {}
                    }
                }
            }
            Ok(_) => {}
            Err(_) => break,
        }
        if !session.alive.load(Ordering::SeqCst) {
            break;
        }
    }

    *session.out.lock().unwrap() = None;
    let _ = writer.join();
}

fn handle(mut stream: UnixStream, shared: Arc<Shared>) {
    let clone = match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    };
    let mut reader = BufReader::new(clone);

    loop {
        let (tag, payload) = match read_frame(&mut reader) {
            Ok(frame) => frame,
            Err(_) => return,
        };
        if tag != TAG_JSON {
            continue;
        }
        let req: Req = match serde_json::from_slice(&payload) {
            Ok(r) => r,
            Err(_) => {
                let _ = write_json(&mut stream, &Resp::Error("bad request".into()));
                continue;
            }
        };
        match req {
            Req::List => {
                let _ = write_json(&mut stream, &Resp::Sessions(list(&shared)));
            }
            Req::New {
                name,
                cwd,
                cols,
                rows,
            } => match create_session(&shared, &name, &cwd, cols, rows) {
                Ok(id) => {
                    let _ = write_json(&mut stream, &Resp::Id(id));
                }
                Err(err) => {
                    let _ = write_json(&mut stream, &Resp::Error(format!("{err:#}")));
                }
            },
            Req::Kill { id } => {
                kill(&shared, id);
                let _ = write_json(&mut stream, &Resp::Ok);
            }
            Req::Rename { id, name } => {
                if let Some(session) = find(&shared, id) {
                    *session.name.lock().unwrap() = name;
                }
                let _ = write_json(&mut stream, &Resp::Ok);
            }
            Req::Shutdown => {
                let sessions: Vec<Arc<Session>> =
                    shared.sessions.lock().unwrap().values().cloned().collect();
                for session in sessions {
                    let _ = session.child.lock().unwrap().kill();
                }
                let _ = std::fs::remove_file(socket_path());
                std::process::exit(0);
            }
            Req::Attach { id, cols, rows } => match find(&shared, id) {
                Some(session) => {
                    attach(&mut stream, &mut reader, session, cols, rows);
                    return;
                }
                None => {
                    let _ = write_json(&mut stream, &Resp::Error("no such session".into()));
                }
            },
            _ => {}
        }
    }
}

pub fn run() -> Result<()> {
    let path = socket_path();
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).with_context(|| format!("bind {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }

    let shared = Arc::new(Shared {
        sessions: Mutex::new(HashMap::new()),
        next_id: AtomicU64::new(1),
    });

    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let shared = shared.clone();
                std::thread::spawn(move || handle(stream, shared));
            }
            Err(_) => break,
        }
    }
    Ok(())
}
