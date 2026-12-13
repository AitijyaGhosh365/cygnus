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
const RED: Color = Color::Rgb {
    r: 239,
    g: 68,
    b: 68,
};
const DIM: Color = Color::Rgb {
    r: 107,
    g: 114,
    b: 128,
};
const MUTED: Color = Color::Rgb {
    r: 75,
    g: 85,
    b: 99,
};
const ACTIVE: Color = Color::Rgb {
    r: 243,
    g: 232,
    b: 255,
};
const ALIVE: Color = Color::Rgb {
    r: 16,
    g: 185,
    b: 129,
};
const YELLOW: Color = Color::Rgb {
    r: 219,
    g: 226,
    b: 115,
};
const SESSION_RGB: [(u8, u8, u8); 8] = [
    (192, 132, 252),
    (129, 140, 248),
    (56, 189, 248),
    (45, 212, 191),
    (163, 230, 53),
    (219, 226, 115),
    (251, 146, 60),
    (244, 114, 182),
];
const MARK_RGB: [(u8, u8, u8); 4] = [
    (192, 132, 252),
    (129, 140, 248),
    (56, 189, 248),
    (45, 212, 191),
];

const DETACH: u8 = 0x1d; // Ctrl-]

struct Client {
    stream: UnixStream,
    reader: UnixStream,
}

impl Client {
    fn connect() -> Result<Self> {
        ensure_daemon()?;
        let stream = UnixStream::connect(socket_path())
            .context("connect to cygnus daemon (is it running?)")?;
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
    command.spawn().context("start cygnus daemon")?;
    for _ in 0..80 {
        if UnixStream::connect(&path).is_ok() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    bail!("cygnus daemon did not start")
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
    title_color: Color,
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
        SetForegroundColor(title_color),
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
                let title_color = tui
                    .sessions
                    .iter()
                    .position(|s| s.id == session.id)
                    .map(session_color)
                    .unwrap_or(PURPLE);
                draw_popup_chrome(&mut out, x, y, w, h, &session.name, title_color, cols, rows)?;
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

fn session_color(index: usize) -> Color {
    let (r, g, b) = SESSION_RGB[index % SESSION_RGB.len()];
    Color::Rgb { r, g, b }
}

fn mark_color(index: usize) -> Color {
    let (r, g, b) = MARK_RGB[index % MARK_RGB.len()];
    Color::Rgb { r, g, b }
}

fn gradient(t: f32) -> Color {
    let t = t.clamp(0.0, 1.0);
    let scaled = t * (MARK_RGB.len() - 1) as f32;
    let i = (scaled.floor() as usize).min(MARK_RGB.len() - 2);
    let f = scaled - i as f32;
    let (ar, ag, ab) = MARK_RGB[i];
    let (br, bg, bb) = MARK_RGB[i + 1];
    let mix = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * f).round() as u8;
    Color::Rgb {
        r: mix(ar, br),
        g: mix(ag, bg),
        b: mix(ab, bb),
    }
}

fn print_gradient(out: &mut impl Write, text: &str, bold: bool) -> Result<()> {
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    if bold {
        queue!(out, SetAttribute(Attribute::Bold))?;
    }
    for (i, ch) in chars.iter().enumerate() {
        if *ch == ' ' {
            queue!(out, Print(" "))?;
            continue;
        }
        let t = if n <= 1 {
            0.0
        } else {
            i as f32 / (n - 1) as f32
        };
        queue!(out, SetForegroundColor(gradient(t)), Print(*ch), ResetColor)?;
    }
    if bold {
        queue!(out, SetAttribute(Attribute::Reset))?;
    }
    Ok(())
}

fn draw_card(out: &mut impl Write, x: u16, y: u16, w: u16, h: u16) -> Result<()> {
    if w < 4 || h < 3 {
        return Ok(());
    }
    let inner = (w - 2) as usize;
    queue!(
        out,
        MoveTo(x, y),
        SetForegroundColor(BORDER),
        Print("\u{256d}"),
        Print("\u{2500}".repeat(inner)),
        Print("\u{256e}"),
        ResetColor
    )?;
    for row in 1..h - 1 {
        queue!(
            out,
            MoveTo(x, y + row),
            SetForegroundColor(BORDER),
            Print("\u{2502}"),
            MoveTo(x + w - 1, y + row),
            Print("\u{2502}"),
            ResetColor
        )?;
    }
    queue!(
        out,
        MoveTo(x, y + h - 1),
        SetForegroundColor(BORDER),
        Print("\u{2570}"),
        Print("\u{2500}".repeat(inner)),
        Print("\u{256f}"),
        ResetColor
    )?;
    Ok(())
}

const HELP_FULL: &str = "↑↓ nav · ↵ open · a new · r rename · x kill · q quit";
const HELP_SHORT: &str = "↑↓ · ↵ · a · r · x · q";
const TAGLINE: &str = "persistent terminal sessions";

fn draw_hints(out: &mut impl Write, x: u16, y: u16, width: usize, text: &str) -> Result<()> {
    let mut used = 0usize;
    let mut first = true;
    queue!(out, MoveTo(x, y))?;
    for (i, part) in text.split(" · ").enumerate() {
        if used >= width {
            break;
        }
        if !first {
            if used + 3 > width {
                break;
            }
            queue!(out, SetForegroundColor(MUTED), Print(" · "), ResetColor)?;
            used += 3;
        }
        first = false;
        let color = mark_color(i);
        let (key, rest) = match part.find(' ') {
            Some(split) => (&part[..split], &part[split..]),
            None => (part, ""),
        };
        let key = clip(key, width - used);
        used += key.chars().count();
        queue!(
            out,
            SetForegroundColor(color),
            SetAttribute(Attribute::Bold),
            Print(key),
            SetAttribute(Attribute::Reset),
            ResetColor
        )?;
        if used < width && !rest.is_empty() {
            let rest = clip(rest, width - used);
            used += rest.chars().count();
            queue!(out, SetForegroundColor(color), Print(rest), ResetColor)?;
        }
    }
    Ok(())
}

fn short_cwd(path: &str) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    if !home.is_empty() && path.starts_with(&home) {
        format!("~{}", &path[home.len()..])
    } else {
        path.to_string()
    }
}

struct Tui {
    client: Client,
    sessions: Vec<SessionInfo>,
    selected: usize,
    status: String,
    rename: Option<String>,
    rename_fresh: bool,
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
        let width = (cols as usize).max(8);
        let height = (rows as usize).max(4);
        queue!(out, MoveTo(0, 0), Clear(ClearType::All))?;

        let pad = 1usize;
        let inner_w = width.saturating_sub(pad * 2);
        let inner_h = height.saturating_sub(pad * 2);
        let x0 = pad as u16;
        let y0 = pad as u16;

        let big_banner = height >= 21 && inner_w >= 37;
        let banner_rows = if big_banner {
            5
        } else if inner_h >= 8 {
            2
        } else {
            0
        };
        let show_help = inner_h >= 12;
        let show_status = inner_h >= 14;
        let status_rows = usize::from(show_status);

        let mut y = y0 as usize;
        if banner_rows > 0 {
            if big_banner {
                self.draw_wordmark(out, x0, y as u16, inner_w)?;
                self.draw_tagline(out, x0, (y + 3) as u16, inner_w)?;
            } else {
                self.draw_compact_banner(out, x0, y as u16, inner_w)?;
            }
            y += banner_rows;
        }
        if show_help {
            let help = if HELP_FULL.chars().count() <= inner_w {
                HELP_FULL
            } else {
                HELP_SHORT
            };
            let sx = x0 + ((inner_w.saturating_sub(help.chars().count())) / 2) as u16;
            draw_hints(out, sx, y as u16, inner_w, help)?;
            y += 1;
        }

        let panes_h = inner_h
            .saturating_sub(y.saturating_sub(y0 as usize))
            .saturating_sub(status_rows)
            .max(3);
        let show_side = preview && inner_w >= 64;
        let gap = if show_side { 2 } else { 0 };
        let left_w = if show_side {
            (inner_w.saturating_sub(gap) * 52 / 100)
                .max(30)
                .min(inner_w)
        } else {
            inner_w
        };
        let right_w = inner_w.saturating_sub(gap + left_w);

        self.draw_list_card(out, x0, y as u16, left_w as u16, panes_h as u16)?;

        if show_side && right_w >= 24 {
            let rx = x0 + (left_w + gap) as u16;
            let card_h = if panes_h >= 13 { 7 } else { 0 };
            if card_h > 0 {
                self.draw_info_card(out, rx, y as u16, right_w as u16, card_h as u16)?;
            }
            let preview_y = y + card_h + usize::from(card_h > 0);
            let preview_h = panes_h
                .saturating_sub(card_h + usize::from(card_h > 0))
                .max(3);
            self.draw_preview_card(out, rx, preview_y as u16, right_w as u16, preview_h as u16)?;
        }

        if show_status {
            let status_y = (y0 as usize + inner_h).saturating_sub(1) as u16;
            self.draw_status(out, x0, status_y, inner_w)?;
        }

        out.flush()?;
        Ok(())
    }

    fn draw_wordmark(&self, out: &mut impl Write, x: u16, y: u16, width: usize) -> Result<()> {
        const MARK: [&str; 3] = [
            "▄▀▀▀▀ █   █ ▄▀▀▀▀ █   █ █   █ ▄▀▀▀▀",
            "█      ▀▀▀  █  ▀▀ █▄  █ █   █ ▀▀▀▄ ",
            "▀▀▀▀▀   █   ▀▀▀▀▀ █ ▀▄█ ▀▀▀▀▀ ▀▀▀▀▀",
        ];
        let w = MARK[0].chars().count();
        let sx = x + ((width.saturating_sub(w)) / 2) as u16;
        for (row, line) in MARK.iter().enumerate() {
            for (i, ch) in line.chars().enumerate() {
                if ch == ' ' {
                    continue;
                }
                let t = if w <= 1 {
                    0.0
                } else {
                    i as f32 / (w - 1) as f32 + row as f32 * 0.06
                };
                queue!(
                    out,
                    MoveTo(sx + i as u16, y + row as u16),
                    SetForegroundColor(gradient(t)),
                    Print(ch),
                    ResetColor
                )?;
            }
        }
        Ok(())
    }

    fn draw_tagline(&self, out: &mut impl Write, x: u16, y: u16, width: usize) -> Result<()> {
        let total = 2 + TAGLINE.chars().count() + 2;
        let sx = x + ((width.saturating_sub(total)) / 2) as u16;
        queue!(
            out,
            MoveTo(sx, y),
            SetForegroundColor(YELLOW),
            Print("☽ "),
            ResetColor
        )?;
        print_gradient(out, TAGLINE, false)?;
        queue!(out, SetForegroundColor(YELLOW), Print(" ☾"), ResetColor)?;
        Ok(())
    }

    fn draw_compact_banner(
        &self,
        out: &mut impl Write,
        x: u16,
        y: u16,
        width: usize,
    ) -> Result<()> {
        let show_tag = width >= 40;
        let total = 2
            + 5
            + 2
            + if show_tag {
                2 + TAGLINE.chars().count()
            } else {
                0
            };
        let sx = x + ((width.saturating_sub(total)) / 2) as u16;
        queue!(
            out,
            MoveTo(sx, y),
            SetForegroundColor(YELLOW),
            Print("☽ "),
            ResetColor
        )?;
        print_gradient(out, "cygnus", false)?;
        queue!(out, SetForegroundColor(YELLOW), Print(" ☾"), ResetColor)?;
        if show_tag {
            queue!(out, Print("  "))?;
            print_gradient(out, TAGLINE, false)?;
        }
        Ok(())
    }

    fn draw_list_card(&self, out: &mut impl Write, x: u16, y: u16, w: u16, h: u16) -> Result<()> {
        draw_card(out, x, y, w, h)?;
        let cw = (w - 4) as usize;
        if cw == 0 {
            return Ok(());
        }
        let cx = x + 2;
        queue!(out, MoveTo(cx, y + 1))?;
        print_gradient(out, "SESSIONS", true)?;
        let count = self.sessions.len().to_string();
        queue!(
            out,
            MoveTo(cx + (cw.saturating_sub(count.len())) as u16, y + 1),
            SetForegroundColor(mark_color(3)),
            Print(&count),
            ResetColor
        )?;

        if self.sessions.is_empty() {
            queue!(
                out,
                MoveTo(cx, y + 2),
                SetForegroundColor(DIM),
                Print(clip("no sessions — press a to open one", cw)),
                ResetColor
            )?;
            return Ok(());
        }

        let body = (h - 3) as usize;
        let count = self.sessions.len();
        let scrolling = count > body;
        let cap = body.saturating_sub(usize::from(scrolling) * 2).max(1);
        let half = cap / 2;
        let start = if count <= cap {
            0
        } else if self.selected <= half {
            0
        } else if self.selected + (cap - half) >= count {
            count - cap
        } else {
            self.selected - half
        };
        let start = start.min(count.saturating_sub(cap));
        let end = (start + cap).min(count);
        let above = start;
        let below = count - end;

        let mut row_y = y + 2;
        if above > 0 {
            queue!(
                out,
                MoveTo(cx, row_y),
                SetForegroundColor(MUTED),
                Print(clip(&format!("  ↑ {above} above"), cw)),
                ResetColor
            )?;
            row_y += 1;
        }
        let index_w = count.to_string().len();
        for idx in start..end {
            self.draw_session_row(out, cx, row_y, cw, index_w, idx)?;
            row_y += 1;
        }
        if below > 0 {
            queue!(
                out,
                MoveTo(cx, row_y),
                SetForegroundColor(MUTED),
                Print(clip(&format!("  ↓ {below} below"), cw)),
                ResetColor
            )?;
        }
        Ok(())
    }

    fn draw_session_row(
        &self,
        out: &mut impl Write,
        cx: u16,
        y: u16,
        cw: usize,
        index_w: usize,
        idx: usize,
    ) -> Result<()> {
        let session = &self.sessions[idx];
        let active = idx == self.selected;
        let age_text = age(session.created);
        let age_w = age_text.chars().count();
        let name_w = cw.saturating_sub(2 + index_w + 1 + 2 + age_w + 1).max(4);

        queue!(
            out,
            MoveTo(cx, y),
            SetForegroundColor(if active { PURPLE } else { MUTED }),
            Print(if active { "▶ " } else { "  " }),
            ResetColor,
            MoveTo(cx + 2, y),
            SetForegroundColor(DIM),
            Print(format!("{:>width$} ", idx + 1, width = index_w)),
            ResetColor
        )?;
        let dot_x = cx + (2 + index_w + 1) as u16;
        queue!(
            out,
            MoveTo(dot_x, y),
            SetForegroundColor(if session.alive { ALIVE } else { RED }),
            Print("● "),
            ResetColor
        )?;

        let name_x = dot_x + 2;
        let color = session_color(idx);
        if active && self.rename.is_some() {
            let buffer = self.rename.clone().unwrap_or_default();
            queue!(
                out,
                MoveTo(name_x, y),
                SetForegroundColor(color),
                SetAttribute(Attribute::Bold),
                Print(clip(&format!("{buffer}▌"), name_w)),
                SetAttribute(Attribute::Reset),
                ResetColor
            )?;
        } else if active {
            queue!(
                out,
                MoveTo(name_x, y),
                SetForegroundColor(color),
                SetAttribute(Attribute::Bold),
                Print(clip(&session.name, name_w)),
                SetAttribute(Attribute::Reset),
                ResetColor
            )?;
        } else {
            queue!(
                out,
                MoveTo(name_x, y),
                SetForegroundColor(color),
                Print(clip(&session.name, name_w)),
                ResetColor
            )?;
        }

        let age_x = cx + (cw.saturating_sub(age_w)) as u16;
        queue!(
            out,
            MoveTo(age_x, y),
            SetForegroundColor(MUTED),
            Print(&age_text),
            ResetColor
        )?;
        Ok(())
    }

    fn draw_info_card(&self, out: &mut impl Write, x: u16, y: u16, w: u16, h: u16) -> Result<()> {
        draw_card(out, x, y, w, h)?;
        let Some(session) = self.sessions.get(self.selected) else {
            return Ok(());
        };
        let cw = (w - 4) as usize;
        if cw == 0 {
            return Ok(());
        }
        let cx = x + 2;
        let status = if session.alive {
            "● alive"
        } else {
            "● exited"
        };
        let name_w = cw.saturating_sub(status.chars().count() + 2).max(4);
        queue!(
            out,
            MoveTo(cx, y + 1),
            SetForegroundColor(session_color(self.selected)),
            SetAttribute(Attribute::Bold),
            Print(clip(&session.name, name_w)),
            SetAttribute(Attribute::Reset),
            ResetColor
        )?;
        queue!(
            out,
            MoveTo(
                cx + (cw.saturating_sub(status.chars().count())) as u16,
                y + 1
            ),
            SetForegroundColor(if session.alive { ALIVE } else { RED }),
            Print(status),
            ResetColor
        )?;

        let fields: [(&str, String); 3] = [
            ("cwd", short_cwd(&session.cwd)),
            ("cmd", session.cmd.clone()),
            ("since", format!("{} ago", age(session.created))),
        ];
        for (i, (label, value)) in fields.iter().enumerate() {
            let fy = y + 3 + i as u16;
            queue!(
                out,
                MoveTo(cx, fy),
                SetForegroundColor(DIM),
                Print(format!("{label:<6}")),
                ResetColor,
                SetForegroundColor(if i == 2 { MUTED } else { Color::Reset }),
                Print(clip(value, cw.saturating_sub(6))),
                ResetColor
            )?;
        }
        Ok(())
    }

    fn draw_preview_card(
        &self,
        out: &mut impl Write,
        x: u16,
        y: u16,
        w: u16,
        h: u16,
    ) -> Result<()> {
        draw_card(out, x, y, w, h)?;
        let cw = (w - 4) as usize;
        if cw == 0 {
            return Ok(());
        }
        let cx = x + 2;
        queue!(
            out,
            MoveTo(cx, y + 1),
            SetForegroundColor(DIM),
            SetAttribute(Attribute::Bold),
            Print("▍ preview"),
            SetAttribute(Attribute::Reset),
            ResetColor
        )?;
        let Some(session) = self.sessions.get(self.selected) else {
            return Ok(());
        };
        let body = (h - 3) as usize;
        let lines = &session.preview;
        let shown = lines.len().min(body);
        let start = lines.len().saturating_sub(shown);
        let label = if lines.is_empty() {
            String::new()
        } else if lines.len() <= body {
            format!("{} lines", lines.len())
        } else {
            format!("{}–{}", start + 1, lines.len())
        };
        if !label.is_empty() {
            queue!(
                out,
                MoveTo(
                    cx + (cw.saturating_sub(label.chars().count())) as u16,
                    y + 1
                ),
                SetForegroundColor(MUTED),
                Print(label),
                ResetColor
            )?;
        }
        if lines.is_empty() {
            let message = if session.alive {
                "no output yet"
            } else {
                "session ended"
            };
            queue!(out, MoveTo(cx, y + 2))?;
            print_gradient(out, message, false)?;
            return Ok(());
        }
        for (i, line) in lines[start..].iter().enumerate() {
            let text = if line.is_empty() { " " } else { line.as_str() };
            queue!(
                out,
                MoveTo(cx, y + 2 + i as u16),
                Print(clip(text, cw)),
                ResetColor
            )?;
        }
        Ok(())
    }

    fn draw_status(&self, out: &mut impl Write, x: u16, y: u16, width: usize) -> Result<()> {
        let total = self.sessions.len();
        let alive = self.sessions.iter().filter(|s| s.alive).count();
        let summary = format!(
            "{total} session{} · {alive} alive",
            if total == 1 { "" } else { "s" }
        );
        queue!(
            out,
            MoveTo(
                x + (width.saturating_sub(summary.chars().count())) as u16,
                y
            ),
            SetForegroundColor(MUTED),
            Print(&summary),
            ResetColor
        )?;
        let left = if self.rename.is_some() {
            "rename · ↵ save · esc cancel".to_string()
        } else {
            self.status.clone()
        };
        if !left.is_empty() {
            let room = width.saturating_sub(summary.chars().count() + 2);
            queue!(
                out,
                MoveTo(x, y),
                SetForegroundColor(DIM),
                Print(clip(&left, room)),
                ResetColor
            )?;
        }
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
    let name = name.context("usage: cygnus attach <name>")?;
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
    println!("stopped cygnus daemon");
    Ok(())
}

pub fn kill_cli(name: Option<&str>) -> Result<()> {
    let name = name.context("usage: cygnus kill <name>")?;
    let mut client = Client::connect()?;
    let session = find_by_name(&mut client, name)?;
    client.request(&Req::Kill { id: session.id })?;
    println!("killed {}", session.name);
    Ok(())
}
