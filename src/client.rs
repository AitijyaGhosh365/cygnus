use crate::proto::*;
use crate::term::Scanner;
use anyhow::{bail, Context, Result};
use crossterm::{
    cursor::{Hide, MoveTo, Show},
    event::{self, Event, KeyCode, KeyEvent, KeyModifiers},
    execute, queue,
    style::{
        Attribute, Color, Print, ResetColor, SetAttribute, SetBackgroundColor, SetForegroundColor,
    },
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

fn popup_geometry(cols: u16, rows: u16) -> (u16, u16, u16, u16) {
    let w = ((cols as u32 * 95 / 100) as u16)
        .min(cols)
        .max(12.min(cols));
    let h = ((rows as u32 * 80 / 100) as u16).min(rows).max(6.min(rows));
    (
        (cols.saturating_sub(w)) / 2,
        (rows.saturating_sub(h)) / 2,
        w,
        h,
    )
}

fn nz(value: u16) -> std::num::NonZeroU16 {
    std::num::NonZeroU16::new(value).unwrap_or(std::num::NonZeroU16::MIN)
}

fn term_color(color: vt100::Color) -> Color {
    match color {
        vt100::Color::Default => Color::Reset,
        vt100::Color::Idx(index) => Color::AnsiValue(index),
        vt100::Color::Rgb(r, g, b) => Color::Rgb { r, g, b },
    }
}

const SHADOW: Color = Color::Rgb {
    r: 24,
    g: 24,
    b: 34,
};

fn draw_popup_chrome(
    out: &mut impl Write,
    x: u16,
    y: u16,
    w: u16,
    h: u16,
    title: &str,
    cols: u16,
    rows: u16,
) -> Result<()> {
    let inner = w.saturating_sub(2) as usize;

    // Soft shadow: one column on the right, one row along the bottom.
    for row in 0..h {
        if x + w < cols {
            queue!(
                out,
                MoveTo(x + w, y + row),
                SetBackgroundColor(SHADOW),
                Print(" "),
                ResetColor
            )?;
        }
    }
    if y + h < rows {
        for col in 2..=w {
            if x + col < cols {
                queue!(
                    out,
                    MoveTo(x + col, y + h),
                    SetBackgroundColor(SHADOW),
                    Print(" "),
                    ResetColor
                )?;
            }
        }
    }

    queue!(
        out,
        MoveTo(x, y),
        SetForegroundColor(PURPLE),
        Print("\u{256d}"),
        Print("\u{2500}".repeat(inner)),
        Print("\u{256e}"),
        ResetColor
    )?;
    let hint = " esc / ctrl-] close ";
    let hint_len = hint.chars().count();
    let label: String = title
        .chars()
        .take(inner.saturating_sub(hint_len + 2))
        .collect();
    queue!(
        out,
        MoveTo(x + 2, y),
        SetForegroundColor(PURPLE),
        SetAttribute(Attribute::Bold),
        Print(format!(" {label} ")),
        SetAttribute(Attribute::Reset),
        ResetColor
    )?;
    if inner > hint_len {
        queue!(
            out,
            MoveTo(x + 1 + (inner - hint_len) as u16, y),
            SetForegroundColor(DIM),
            Print(hint),
            ResetColor
        )?;
    }
    for row in 0..h.saturating_sub(2) {
        queue!(
            out,
            MoveTo(x, y + 1 + row),
            SetForegroundColor(PURPLE),
            Print("\u{2502}"),
            MoveTo(x + w - 1, y + 1 + row),
            Print("\u{2502}"),
            ResetColor
        )?;
    }
    queue!(
        out,
        MoveTo(x, y + h - 1),
        SetForegroundColor(PURPLE),
        Print("\u{2570}"),
        Print("\u{2500}".repeat(inner)),
        Print("\u{256f}"),
        ResetColor
    )?;
    Ok(())
}

fn draw_popup_cells(
    out: &mut impl Write,
    screen: &vt100::Screen,
    x: u16,
    y: u16,
    w: u16,
    h: u16,
) -> Result<()> {
    let inner_w = w.saturating_sub(2);
    let inner_h = h.saturating_sub(2);
    for row in 0..inner_h {
        for col in 0..inner_w {
            let Some(cell) = screen.cell(row, col) else {
                continue;
            };
            if cell.is_wide_continuation() {
                continue;
            }
            let mut fg = term_color(cell.fgcolor());
            let mut bg = term_color(cell.bgcolor());
            if cell.inverse() {
                std::mem::swap(&mut fg, &mut bg);
            }
            queue!(
                out,
                MoveTo(x + 1 + col, y + 1 + row),
                SetForegroundColor(fg),
                SetBackgroundColor(bg)
            )?;
            if cell.bold() {
                queue!(out, SetAttribute(Attribute::Bold))?;
            }
            if cell.italic() {
                queue!(out, SetAttribute(Attribute::Italic))?;
            }
            if cell.underline() {
                queue!(out, SetAttribute(Attribute::Underlined))?;
            }
            let text = cell.contents();
            queue!(
                out,
                Print(if text.is_empty() { " " } else { text }),
                SetAttribute(Attribute::Reset)
            )?;
        }
    }
    if !screen.hide_cursor() {
        let (crow, ccol) = screen.cursor_position();
        if crow < inner_h && ccol < inner_w {
            if let Some(cell) = screen.cell(crow, ccol) {
                let fg = term_color(cell.bgcolor());
                let bg = term_color(cell.fgcolor());
                queue!(
                    out,
                    MoveTo(x + 1 + ccol, y + 1 + crow),
                    SetForegroundColor(fg),
                    SetBackgroundColor(bg),
                    Print(" "),
                    ResetColor
                )?;
            }
        }
    }
    Ok(())
}

/// Draws the session as a floating popup over the list. The daemon's screen
/// is parsed locally so the session keeps its colors and layout, and keys go
/// straight to the pty. Ctrl-] closes the popup; the session keeps running.
fn attach_popup(client: &mut Client, tui: &Tui, session: &SessionInfo) -> Result<()> {
    let (mut cols, mut rows) = terminal::size()?;
    let (mut x, mut y, mut w, mut h) = popup_geometry(cols, rows);
    if w < 4 || h < 4 {
        bail!("terminal too small for the popup");
    }
    let mut parser = vt100::Parser::new(nz(h - 2), nz(w - 2), 0);
    match client.request(&Req::Attach {
        id: session.id,
        cols: w - 2,
        rows: h - 2,
    })? {
        Resp::Ok => {}
        Resp::Error(err) => bail!(err),
        _ => bail!("attach failed"),
    }

    let stdin_fd = libc::STDIN_FILENO;
    let socket_fd = client.stream.as_raw_fd();
    let mut out = std::io::BufWriter::new(std::io::stdout());
    let mut stdin = std::io::stdin();
    let mut buf = [0u8; 8192];
    let mut scanner = Scanner::new();
    let mut dirty = true;
    let mut full = true;
    let mut last_draw = Instant::now() - Duration::from_millis(100);
    let mut last_size = Instant::now();

    loop {
        if last_size.elapsed() >= Duration::from_millis(100) {
            last_size = Instant::now();
            if let Ok(size) = terminal::size() {
                if size != (cols, rows) {
                    (cols, rows) = size;
                    let (nx, ny, nw, nh) = popup_geometry(cols, rows);
                    if nw < 4 || nh < 4 {
                        break;
                    }
                    x = nx;
                    y = ny;
                    w = nw;
                    h = nh;
                    parser = vt100::Parser::new(nz(h - 2), nz(w - 2), 0);
                    write_json(
                        &mut client.stream,
                        &Req::Resize {
                            cols: w - 2,
                            rows: h - 2,
                        },
                    )?;
                    full = true;
                    dirty = true;
                }
            }
        }

        if dirty && last_draw.elapsed() >= Duration::from_millis(15) {
            if full {
                tui.draw(&mut out, false)?;
                draw_popup_chrome(&mut out, x, y, w, h, &session.name, cols, rows)?;
                full = false;
            }
            draw_popup_cells(&mut out, parser.screen(), x, y, w, h)?;
            out.flush()?;
            dirty = false;
            last_draw = Instant::now();
        }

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
                    parser.process(&payload);
                    let cursor = parser.screen().cursor_position();
                    let replies = scanner.scan(&payload, cursor);
                    if !replies.is_empty() {
                        write_frame(&mut client.stream, TAG_DATA, &replies)?;
                    }
                    dirty = true;
                }
                Ok(_) => break,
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
            // A lone Escape closes the popup. Full-screen programs (vim, less)
            // live on the alternate screen and still need their Escape key.
            if n == 1 && buf[0] == 0x1b && !parser.screen().alternate_screen() {
                detach = true;
            }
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
    }

    let _ = write_json(&mut client.stream, &Req::Detach);
    out.flush()?;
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
                    let mut client = Client::connect()?;
                    let result = attach_popup(&mut client, &*self, &session);
                    drop(client);
                    self.refresh()?;
                    self.status = match result {
                        Ok(()) => format!("closed {}", session.name),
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

    fn draw(&self, out: &mut impl Write, preview: bool) -> Result<()> {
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
            Print(clip(
                &format!(
                    "{} session{}",
                    self.sessions.len(),
                    if self.sessions.len() == 1 { "" } else { "s" }
                ),
                18,
            )),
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

        if preview && show_preview {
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
                "↑↓ move  ·  ↵ open  ·  a new  ·  r rename  ·  x kill  ·  q quit",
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
            tui.draw(&mut out, true)?;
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
