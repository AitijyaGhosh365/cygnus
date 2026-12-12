use crate::proto::*;
use anyhow::{bail, Context, Result};
use crossterm::{
    cursor::{Hide, MoveTo, Show},
    event::{self, Event, KeyCode, KeyEvent, KeyModifiers},
    execute, queue,
    style::{Attribute, Color, Print, ResetColor, SetAttribute, SetForegroundColor},
    terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen},
};
use std::io::{Read, Write};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const PURPLE: Color = Color::Rgb {
    r: 192,
    g: 132,
    b: 252,
};
const BORDER: Color = Color::Rgb {
    r: 124,
    g: 58,
    b: 237,
};
const TEAL: Color = Color::Rgb {
    r: 45,
    g: 212,
    b: 191,
};
const RED: Color = Color::Rgb {
    r: 239,
    g: 68,
    b: 68,
};
const DIM: Color = Color::Rgb {
    r: 110,
    g: 110,
    b: 122,
};

const DETACH: u8 = 0x1d; // Ctrl-]

struct Client {
    stream: UnixStream,
    reader: UnixStream,
}

impl Client {
    fn connect() -> Result<Self> {
        ensure_daemon()?;
        let stream = UnixStream::connect(socket_path())
            .context("connect to berth daemon (is it running?)")?;
        let reader = stream.try_clone()?;
        Ok(Self { stream, reader })
    }

    fn request(&mut self, req: &Req) -> Result<Resp> {
        write_json(&mut self.stream, req)?;
        loop {
            let (tag, payload) = read_frame(&mut self.reader)?;
            if tag == TAG_JSON {
                return Ok(serde_json::from_slice(&payload)?);
            }
        }
    }

    fn sessions(&mut self) -> Result<Vec<SessionInfo>> {
        match self.request(&Req::List)? {
            Resp::Sessions(list) => Ok(list),
            Resp::Error(err) => bail!(err),
            _ => bail!("unexpected reply"),
        }
    }
}

fn ensure_daemon() -> Result<()> {
    let path = socket_path();
    if UnixStream::connect(&path).is_ok() {
        return Ok(());
    }
    let exe = std::env::current_exe()?;
    let mut command = Command::new(exe);
    command
        .arg("--daemon")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    unsafe {
        use std::os::unix::process::CommandExt;
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    command.spawn().context("start berth daemon")?;
    for _ in 0..80 {
        if UnixStream::connect(&path).is_ok() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    bail!("berth daemon did not start")
}

fn age(created: u64) -> String {
    let secs = now_secs().saturating_sub(created);
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        format!("{}h", secs / 3600)
    } else {
        format!("{}d", secs / 86_400)
    }
}

fn unique_name(sessions: &[SessionInfo]) -> String {
    let mut n = sessions.len() + 1;
    loop {
        let candidate = format!("session-{n}");
        if !sessions.iter().any(|s| s.name == candidate) {
            return candidate;
        }
        n += 1;
    }
}

fn reset_terminal(out: &mut impl Write) -> Result<()> {
    write!(
        out,
        "\x1b[0m\x1b[?25h\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?2004l\x1b[?1049l\x1b[2J\x1b[H"
    )?;
    out.flush()?;
    Ok(())
}

fn attach_loop(client: &mut Client, id: u64, name: &str) -> Result<()> {
    let (cols, rows) = terminal::size()?;
    match client.request(&Req::Attach { id, cols, rows })? {
        Resp::Ok => {}
        Resp::Error(err) => bail!(err),
        _ => bail!("attach failed"),
    }

    let mut out = std::io::stdout();
    execute!(out, LeaveAlternateScreen, Show)?;
    reset_terminal(&mut out)?;
    write!(out, "\x1b[2J\x1b[H")?;
    out.flush()?;

    let stdin_fd = libc::STDIN_FILENO;
    let socket_fd = client.stream.as_raw_fd();
    let mut buf = [0u8; 8192];
    let mut size = (cols, rows);
    let mut last_size_check = Instant::now();
    let mut stdin = std::io::stdin();

    loop {
        let mut fds = [
            libc::pollfd {
                fd: stdin_fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: socket_fd,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, 25) };
        if ready < 0 {
            break;
        }

        if fds[1].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
            match read_frame(&mut client.reader) {
                Ok((TAG_DATA, payload)) => {
                    out.write_all(&payload)?;
                    out.flush()?;
                }
                Ok((TAG_JSON, _)) | Ok(_) => break,
                Err(_) => break,
            }
        }

        if fds[0].revents & libc::POLLIN != 0 {
            let n = stdin.read(&mut buf)?;
            if n == 0 {
                break;
            }
            let mut data = Vec::with_capacity(n);
            let mut detach = false;
            for &byte in &buf[..n] {
                if byte == DETACH {
                    detach = true;
                } else {
                    data.push(byte);
                }
            }
            if !data.is_empty() {
                write_frame(&mut client.stream, TAG_DATA, &data)?;
            }
            if detach {
                break;
            }
        }

        if last_size_check.elapsed() >= Duration::from_millis(200) {
            last_size_check = Instant::now();
            if let Ok(now) = terminal::size() {
                if now != size {
                    size = now;
                    let _ = write_json(
                        &mut client.stream,
                        &Req::Resize {
                            cols: now.0,
                            rows: now.1,
                        },
                    );
                }
            }
        }
    }

    let _ = write_json(&mut client.stream, &Req::Detach);
    reset_terminal(&mut out)?;
    execute!(out, EnterAlternateScreen, Hide)?;
    let _ = name;
    Ok(())
}

fn clip(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut used = 0;
    for ch in text.chars() {
        if used >= width {
            break;
        }
        out.push(ch);
        used += 1;
    }
    out
}

fn pad(text: &str, width: usize) -> String {
    let clipped = clip(text, width);
    format!("{clipped:<width$}")
}

fn draw_preview(
    out: &mut impl Write,
    x: u16,
    y: u16,
    w: u16,
    h: u16,
    session: &SessionInfo,
) -> Result<()> {
    if w < 10 || h < 4 {
        return Ok(());
    }
    let inner = w.saturating_sub(2) as usize;
    queue!(
        out,
        MoveTo(x, y),
        SetForegroundColor(BORDER),
        Print(format!("╭{}╮", "─".repeat(inner))),
        ResetColor
    )?;
    queue!(
        out,
        MoveTo(x + 2, y),
        SetAttribute(Attribute::Bold),
        SetForegroundColor(PURPLE),
        Print(clip(&session.name, inner.saturating_sub(4))),
        ResetColor
    )?;

    let mut lines = session.preview.clone();
    if lines.is_empty() {
        lines.push("(no output yet)".to_string());
    }
    let body = h.saturating_sub(2) as usize;
    let start = lines.len().saturating_sub(body);
    for (i, line) in lines[start..].iter().enumerate() {
        let row = y + 1 + i as u16;
        queue!(
            out,
            MoveTo(x, row),
            SetForegroundColor(BORDER),
            Print("│"),
            ResetColor,
            MoveTo(x + 2, row),
            SetForegroundColor(DIM),
            Print(clip(line, inner.saturating_sub(2))),
            ResetColor,
            MoveTo(x + w - 1, row),
            SetForegroundColor(BORDER),
            Print("│"),
            ResetColor
        )?;
    }
    queue!(
        out,
        MoveTo(x, y + h - 1),
        SetForegroundColor(BORDER),
        Print(format!("╰{}╯", "─".repeat(inner))),
        ResetColor
    )?;
    Ok(())
}

struct Tui {
    client: Client,
    sessions: Vec<SessionInfo>,
    selected: usize,
    rename: Option<String>,
    rename_fresh: bool,
    status: String,
}

enum Flow {
    Continue,
    Quit,
}

impl Tui {
    fn new() -> Result<Self> {
        let mut client = Client::connect()?;
        let sessions = client.sessions()?;
        Ok(Self {
            client,
            sessions,
            selected: 0,
            rename: None,
            rename_fresh: false,
            status: String::new(),
        })
    }

    fn refresh(&mut self) -> Result<()> {
        let sessions = self.client.sessions()?;
        self.sessions = sessions;
        if self.selected >= self.sessions.len() {
            self.selected = self.sessions.len().saturating_sub(1);
        }
        Ok(())
    }

    fn handle(&mut self, key: KeyEvent) -> Result<Flow> {
        if let Some(buffer) = self.rename.as_mut() {
            match key.code {
                KeyCode::Esc => {
                    self.rename = None;
                }
                KeyCode::Enter => {
                    let name = buffer.trim().to_string();
                    self.rename = None;
                    if !name.is_empty() {
                        if let Some(session) = self.sessions.get(self.selected) {
                            let _ = self.client.request(&Req::Rename {
                                id: session.id,
                                name: name.clone(),
                            });
                            self.status = format!("renamed to {name}");
                            self.refresh()?;
                        }
                    }
                }
                KeyCode::Backspace => {
                    if self.rename_fresh {
                        buffer.clear();
                        self.rename_fresh = false;
                    } else {
                        buffer.pop();
                    }
                }
                KeyCode::Char(ch) => {
                    if !key.modifiers.contains(KeyModifiers::CONTROL) {
                        if self.rename_fresh {
                            buffer.clear();
                            self.rename_fresh = false;
                        }
                        buffer.push(ch);
                    }
                }
                _ => {}
            }
            return Ok(Flow::Continue);
        }

        match key.code {
            KeyCode::Char('q') => return Ok(Flow::Quit),
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                return Ok(Flow::Quit)
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if self.selected > 0 {
                    self.selected -= 1;
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if self.selected + 1 < self.sessions.len() {
                    self.selected += 1;
                }
            }
            KeyCode::Enter => {
                if let Some(session) = self.sessions.get(self.selected).cloned() {
                    let result = attach_loop(&mut self.client, session.id, &session.name);
                    self.client = Client::connect()?;
                    self.refresh()?;
                    self.status = match result {
                        Ok(()) => format!("detached from {}", session.name),
                        Err(err) => format!("{err:#}"),
                    };
                }
            }
            KeyCode::Char('a') => {
                let name = unique_name(&self.sessions);
                let (cols, rows) = terminal::size()?;
                let cwd = std::env::current_dir()?.to_string_lossy().to_string();
                match self.client.request(&Req::New {
                    name: name.clone(),
                    cwd,
                    cols,
                    rows,
                })? {
                    Resp::Id(id) => {
                        self.status = format!("opened {name}");
                        self.refresh()?;
                        if let Some(pos) = self.sessions.iter().position(|s| s.id == id) {
                            self.selected = pos;
                        }
                    }
                    Resp::Error(err) => self.status = err,
                    _ => {}
                }
            }
            KeyCode::Char('x') => {
                if let Some(session) = self.sessions.get(self.selected).cloned() {
                    let _ = self.client.request(&Req::Kill { id: session.id });
                    self.status = format!("killed {}", session.name);
                    self.refresh()?;
                }
            }
            KeyCode::Char('r') => {
                if let Some(session) = self.sessions.get(self.selected) {
                    self.rename = Some(session.name.clone());
                    self.rename_fresh = true;
                }
            }
            _ => {}
        }
        Ok(Flow::Continue)
    }

    fn draw(&self, out: &mut impl Write) -> Result<()> {
        let (cols, rows) = terminal::size()?;
        let width = cols as usize;
        let height = rows as usize;
        let show_preview = width >= 74;
        let list_w = if show_preview {
            (width * 55 / 100).max(40).min(width.saturating_sub(20))
        } else {
            width
        };
        let name_w = list_w.saturating_sub(26).clamp(10, 26);

        queue!(out, MoveTo(0, 0), Clear(ClearType::All))?;
        queue!(
            out,
            MoveTo(2, 0),
            SetAttribute(Attribute::Bold),
            SetForegroundColor(PURPLE),
            Print("berth"),
            ResetColor,
            SetForegroundColor(DIM),
            Print("  session dock"),
            ResetColor,
            MoveTo(width.saturating_sub(18) as u16, 0),
            SetForegroundColor(DIM),
            Print(clip(&format!("{} sessions", self.sessions.len()), 18)),
            ResetColor
        )?;
        queue!(
            out,
            MoveTo(0, 2),
            SetForegroundColor(BORDER),
            Print("─".repeat(width)),
            ResetColor
        )?;

        if self.sessions.is_empty() {
            queue!(
                out,
                MoveTo(2, 4),
                SetForegroundColor(DIM),
                Print("no sessions — press a to open one"),
                ResetColor
            )?;
        }

        let visible = height.saturating_sub(5);
        let start = if self.selected >= visible {
            self.selected + 1 - visible
        } else {
            0
        };
        for (row, session) in self.sessions.iter().enumerate().skip(start).take(visible) {
            let active = row == self.selected;
            let y = 3 + (row - start) as u16;
            let age = age(session.created);
            let (dot, label) = if session.alive {
                (TEAL, "alive")
            } else {
                (RED, "exited")
            };
            queue!(out, MoveTo(0, y))?;
            if active {
                queue!(
                    out,
                    SetForegroundColor(PURPLE),
                    SetAttribute(Attribute::Bold),
                    Print("▶ "),
                    ResetColor
                )?;
            } else {
                queue!(out, Print("  "))?;
            }
            queue!(
                out,
                SetForegroundColor(DIM),
                Print(format!("{:>2}  ", row + 1)),
                ResetColor
            )?;
            if active {
                queue!(
                    out,
                    SetAttribute(Attribute::Bold),
                    SetForegroundColor(Color::White),
                    Print(pad(&session.name, name_w)),
                    ResetColor
                )?;
            } else {
                queue!(
                    out,
                    SetForegroundColor(Color::Grey),
                    Print(pad(&session.name, name_w)),
                    ResetColor
                )?;
            }
            queue!(
                out,
                SetForegroundColor(dot),
                Print("● "),
                ResetColor,
                SetForegroundColor(DIM),
                Print(format!("{label:<8} {age}")),
                ResetColor
            )?;
        }

        if show_preview {
            if let Some(session) = self.sessions.get(self.selected) {
                let box_w = width.saturating_sub(list_w + 3) as u16;
                let box_h = (height.saturating_sub(6)).min(9).max(4) as u16;
                draw_preview(out, list_w as u16 + 2, 3, box_w, box_h, session)?;
            }
        }

        let hint_y = height.saturating_sub(2) as u16;
        queue!(
            out,
            MoveTo(1, hint_y),
            SetForegroundColor(DIM),
            Print(clip(
                "↑↓ move  ·  ↵ attach  ·  a new  ·  r rename  ·  x kill  ·  q quit",
                width.saturating_sub(2)
            )),
            ResetColor
        )?;

        let line_y = height.saturating_sub(1) as u16;
        queue!(out, MoveTo(1, line_y))?;
        if let Some(buffer) = &self.rename {
            queue!(
                out,
                SetForegroundColor(PURPLE),
                Print("rename: "),
                ResetColor,
                Print(clip(buffer, width.saturating_sub(10))),
                Print("▌")
            )?;
        } else if !self.status.is_empty() {
            queue!(
                out,
                SetForegroundColor(DIM),
                Print(clip(&self.status, width.saturating_sub(2))),
                ResetColor
            )?;
        } else {
            queue!(
                out,
                SetForegroundColor(DIM),
                Print("Ctrl-] detaches from a session"),
                ResetColor
            )?;
        }

        out.flush()?;
        Ok(())
    }
}

pub fn run_tui() -> Result<()> {
    ensure_daemon()?;
    terminal::enable_raw_mode()?;
    let mut out = std::io::stdout();
    execute!(out, EnterAlternateScreen, Hide)?;
    let result = (|| -> Result<()> {
        let mut tui = Tui::new()?;
        loop {
            tui.draw(&mut out)?;
            if event::poll(Duration::from_millis(400))? {
                match event::read()? {
                    Event::Key(key) => {
                        if let Flow::Quit = tui.handle(key)? {
                            break;
                        }
                    }
                    _ => {}
                }
            } else {
                tui.refresh()?;
            }
        }
        Ok(())
    })();
    execute!(out, Show, LeaveAlternateScreen)?;
    terminal::disable_raw_mode()?;
    result
}

fn find_by_name(client: &mut Client, name: &str) -> Result<SessionInfo> {
    let sessions = client.sessions()?;
    sessions
        .into_iter()
        .find(|s| s.name == name)
        .with_context(|| format!("no session named {name}"))
}

pub fn list_cli() -> Result<()> {
    let mut client = Client::connect()?;
    let sessions = client.sessions()?;
    if sessions.is_empty() {
        println!("no sessions");
        return Ok(());
    }
    for session in sessions {
        println!(
            "{:>3}  {:<24} {:<7} {}",
            session.id,
            session.name,
            if session.alive { "alive" } else { "exited" },
            age(session.created)
        );
    }
    Ok(())
}

pub fn attach_cli(name: Option<&str>) -> Result<()> {
    let name = name.context("usage: berth attach <name>")?;
    let mut client = Client::connect()?;
    let session = find_by_name(&mut client, name)?;
    terminal::enable_raw_mode()?;
    let result = attach_loop(&mut client, session.id, &session.name);
    terminal::disable_raw_mode()?;
    result
}

pub fn new_cli(name: Option<&str>) -> Result<()> {
    let mut client = Client::connect()?;
    let sessions = client.sessions()?;
    let name = name
        .map(str::to_string)
        .unwrap_or_else(|| unique_name(&sessions));
    let (cols, rows) = terminal::size().unwrap_or((80, 24));
    let cwd = std::env::current_dir()?.to_string_lossy().to_string();
    match client.request(&Req::New {
        name: name.clone(),
        cwd,
        cols,
        rows,
    })? {
        Resp::Id(id) => {
            println!("opened {name} ({id})");
            Ok(())
        }
        Resp::Error(err) => bail!(err),
        _ => bail!("unexpected reply"),
    }
}

pub fn stop_cli() -> Result<()> {
    let mut client = Client::connect()?;
    let _ = client.request(&Req::Shutdown);
    println!("stopped berth daemon");
    Ok(())
}

pub fn kill_cli(name: Option<&str>) -> Result<()> {
    let name = name.context("usage: berth kill <name>")?;
    let mut client = Client::connect()?;
    let session = find_by_name(&mut client, name)?;
    client.request(&Req::Kill { id: session.id })?;
    println!("killed {}", session.name);
    Ok(())
}
