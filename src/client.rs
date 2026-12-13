use crate::proto::*;
use crate::term::Scanner;
use anyhow::{bail, Context, Result};
use crossterm::{
    cursor::{Hide, MoveTo, Show},
    event::{
        self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyModifiers,
        MouseButton, MouseEvent, MouseEventKind,
    },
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

use crate::tree::{self, FlatEntry, FlatKind, Item};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::PathBuf;

const PURPLE: Color = Color::Rgb {
    r: 192,
    g: 132,
    b: 252,
};
const DIM: Color = Color::Rgb {
    r: 107,
    g: 114,
    b: 128,
};
const ACCENT: Color = Color::Rgb {
    r: 216,
    g: 180,
    b: 254,
};
const ON_ACCENT: Color = Color::Rgb {
    r: 26,
    g: 22,
    b: 35,
};
const SEL_BG: Color = Color::Rgb {
    r: 42,
    g: 36,
    b: 56,
};
const BAR_BG: Color = Color::Rgb {
    r: 27,
    g: 24,
    b: 34,
};
const MUTED: Color = Color::Rgb {
    r: 75,
    g: 85,
    b: 99,
};
const GROUP: Color = Color::Rgb {
    r: 255,
    g: 176,
    b: 96,
};
const DETACH: u8 = 0x1d; // Ctrl-]

// Powerline round caps for the selection pill (need a Nerd Font / Powerline font).
const CAP_LEFT: &str = "\u{e0b6}";
const CAP_RIGHT: &str = "\u{e0b4}";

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

const STAR_NAMES: &[&str] = &[
    "Sirius",
    "Vega",
    "Rigel",
    "Canopus",
    "Arcturus",
    "Betelgeuse",
    "Capella",
    "Procyon",
    "Altair",
    "Antares",
    "Deneb",
    "Polaris",
    "Aldebaran",
    "Pollux",
    "Regulus",
    "Spica",
    "Fomalhaut",
    "Achernar",
    "Castor",
    "Bellatrix",
    "Alnilam",
    "Alnitak",
    "Mintaka",
    "Mimosa",
    "Alphard",
    "Alioth",
    "Dubhe",
    "Mizar",
    "Alcor",
    "Suhail",
    "Naos",
    "Shaula",
];

const CONSTELLATIONS: &[&str] = &[
    "Orion",
    "Lyra",
    "Cygnus",
    "Aquila",
    "Cassiopeia",
    "Ursa Major",
    "Ursa Minor",
    "Draco",
    "Andromeda",
    "Pegasus",
    "Perseus",
    "Scorpius",
    "Sagittarius",
    "Leo",
    "Gemini",
    "Taurus",
    "Aries",
    "Virgo",
    "Libra",
    "Apus",
    "Carina",
    "Vela",
    "Puppis",
    "Hydra",
    "Cepheus",
    "Crux",
    "Centaurus",
    "Phoenix",
    "Pavo",
    "Tucana",
    "Vulpecula",
    "Aquarius",
];

fn random_offset(len: usize) -> usize {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as usize)
        .unwrap_or(0)
        % len
}

fn unique_name(sessions: &[SessionInfo]) -> String {
    let used = |name: &str| sessions.iter().any(|s| s.name == name);
    let len = STAR_NAMES.len();
    let start = random_offset(len);
    for i in 0..len {
        let name = STAR_NAMES[(start + i) % len];
        if !used(name) {
            return name.to_string();
        }
    }
    let base = STAR_NAMES[random_offset(len)];
    let mut n = 2;
    loop {
        let candidate = format!("{base}-{n}");
        if !used(&candidate) {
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

fn collect_group_names(items: &[Item], names: &mut Vec<String>) {
    for item in items {
        if let Item::Group { name, children, .. } = item {
            names.push(name.clone());
            collect_group_names(children, names);
        }
    }
}

fn unique_group_name(items: &[Item]) -> String {
    let mut names = Vec::new();
    collect_group_names(items, &mut names);
    let used = |name: &str| names.iter().any(|n| n.as_str() == name);
    let len = CONSTELLATIONS.len();
    let start = random_offset(len);
    for i in 0..len {
        let name = CONSTELLATIONS[(start + i) % len];
        if !used(name) {
            return name.to_string();
        }
    }
    let base = CONSTELLATIONS[random_offset(len)];
    let mut n = 2;
    loop {
        let candidate = format!("{base}-{n}");
        if !used(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

fn draw_pane_title(
    out: &mut impl Write,
    x: u16,
    y: u16,
    w: usize,
    title: &str,
    meta: &str,
) -> Result<()> {
    queue!(
        out,
        MoveTo(x, y),
        SetForegroundColor(ACCENT),
        SetAttribute(Attribute::Bold),
        Print(clip(title, w)),
        SetAttribute(Attribute::Reset),
        ResetColor
    )?;
    let meta_w = meta.chars().count();
    if meta_w > 0 && meta_w + title.chars().count() + 2 <= w {
        queue!(
            out,
            MoveTo(x + (w - meta_w) as u16, y),
            SetForegroundColor(MUTED),
            Print(meta),
            ResetColor
        )?;
    }
    Ok(())
}

fn draw_bar_hints(out: &mut impl Write, x: u16, y: u16, width: usize, text: &str) -> Result<()> {
    let mut used = 0usize;
    let mut first = true;
    queue!(out, MoveTo(x, y), SetBackgroundColor(BAR_BG))?;
    for part in text.split("  ") {
        if used >= width {
            break;
        }
        if !first {
            if used + 2 > width {
                break;
            }
            queue!(out, SetForegroundColor(MUTED), Print("  "))?;
            used += 2;
        }
        first = false;
        let (key, rest) = match part.find(' ') {
            Some(split) => (&part[..split], &part[split..]),
            None => (part, ""),
        };
        let key = clip(key, width - used);
        used += key.chars().count();
        queue!(
            out,
            SetForegroundColor(ACCENT),
            SetAttribute(Attribute::Bold),
            Print(key),
            SetAttribute(Attribute::NormalIntensity)
        )?;
        if used < width && !rest.is_empty() {
            let rest = clip(rest, width - used);
            used += rest.chars().count();
            queue!(out, SetForegroundColor(DIM), Print(rest))?;
        }
    }
    Ok(())
}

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

const HELP_FULL: &str =
    "↑↓ nav  1–9 jump  g goto  ↵ open  a add  c group  r rename  m move  x del  ⌃q quit";
const HELP_SHORT: &str = "↑↓  1–9  g  ↵  a  c  r  m  x  ⌃q";

#[derive(Default, Serialize, Deserialize)]
struct UiState {
    #[serde(default)]
    items: Vec<Item>,
}

fn ui_path() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("XDG_STATE_HOME") {
        if !dir.is_empty() {
            return Some(PathBuf::from(dir).join("cygnus").join("ui.json"));
        }
    }
    std::env::var("HOME")
        .ok()
        .filter(|home| !home.is_empty())
        .map(|home| PathBuf::from(home).join(".local/state/cygnus/ui.json"))
}

fn load_items() -> Vec<Item> {
    ui_path()
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice::<UiState>(&bytes).ok())
        .map(|state| state.items)
        .unwrap_or_default()
}

fn pane_layout(width: usize, preview: bool) -> (usize, usize) {
    let gap = 2usize;
    let show_preview = preview && width >= 52;
    let gaps = if show_preview { gap } else { 0 };
    let content = width.saturating_sub(gaps);
    let list_w = if show_preview {
        content * 25 / 100
    } else {
        content
    };
    let live_w = if show_preview {
        content.saturating_sub(list_w)
    } else {
        0
    };
    (list_w.max(1), live_w)
}

fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((bytes.len() + 2) / 3 * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

fn write_osc52(out: &mut impl Write, text: &str) -> Result<()> {
    let encoded = base64(text.as_bytes());
    write!(out, "\x1b]52;c;{}\x07", encoded)?;
    out.flush()?;
    Ok(())
}

fn copy_external(text: &str) {
    let tools: [(&str, &[&str]); 3] = [
        ("wl-copy", &[]),
        ("xclip", &["-selection", "clipboard"]),
        ("xsel", &["--clipboard", "--input"]),
    ];
    for (tool, args) in tools {
        match Command::new(tool)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(mut child) => {
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(text.as_bytes());
                }
                let _ = child.wait();
                return;
            }
            Err(_) => continue,
        }
    }
}

fn sel_bounds(a: (u16, u16), b: (u16, u16)) -> (u16, u16, u16, u16) {
    if a <= b {
        (a.0, a.1, b.0, b.1)
    } else {
        (b.0, b.1, a.0, a.1)
    }
}

fn draw_live_cells(
    out: &mut impl Write,
    screen: &vt100::Screen,
    x: u16,
    y: u16,
    w: usize,
    h: usize,
    show_cursor: bool,
    sel: Option<(u16, u16, u16, u16)>,
) -> Result<()> {
    for row in 0..h {
        for col in 0..w {
            let Some(cell) = screen.cell(row as u16, col as u16) else {
                continue;
            };
            if cell.is_wide_continuation() {
                continue;
            }
            let selected = sel.is_some_and(|(sr, sc, er, ec)| {
                let (r, c) = (row as u16, col as u16);
                r >= sr && r <= er && !(r == sr && c < sc) && !(r == er && c > ec)
            });
            let mut fg = term_color(cell.fgcolor());
            let mut bg = term_color(cell.bgcolor());
            if cell.inverse() {
                std::mem::swap(&mut fg, &mut bg);
            }
            if selected {
                fg = Color::White;
                bg = ACCENT;
            }
            queue!(
                out,
                MoveTo(x + col as u16, y + row as u16),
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
    if show_cursor && !screen.hide_cursor() {
        let (cr, cc) = screen.cursor_position();
        if (cr as usize) < h && (cc as usize) < w {
            if let Some(cell) = screen.cell(cr, cc) {
                let fg = term_color(cell.bgcolor());
                let bg = match cell.fgcolor() {
                    vt100::Color::Default => Color::White,
                    _ => term_color(cell.fgcolor()),
                };
                let text = cell.contents();
                queue!(
                    out,
                    MoveTo(x + cc, y + cr),
                    SetForegroundColor(fg),
                    SetBackgroundColor(bg),
                    Print(if text.is_empty() { " " } else { text }),
                    SetAttribute(Attribute::Reset)
                )?;
            }
        }
    }
    Ok(())
}

struct Tui {
    client: Client,
    sessions: Vec<SessionInfo>,
    items: Vec<Item>,
    selected: usize,
    move_mode: bool,
    status: String,
    rename: Option<String>,
    rename_path: Option<Vec<usize>>,
    rename_fresh: bool,
    rename_cursor: usize,
    live: Option<Live>,
    focus: bool,
    goto: Option<String>,
    clipboard: Option<String>,
    confirm_kill: Option<ConfirmKill>,
}

struct Live {
    id: u64,
    client: Client,
    parser: vt100::Parser,
    scanner: Scanner,
    cols: u16,
    rows: u16,
    scroll: usize,
    sel_anchor: Option<(u16, u16)>,
    sel_end: (u16, u16),
}

enum Flow {
    Continue,
    Quit,
}

struct ConfirmKill {
    path: Vec<usize>,
    name: String,
}

impl Tui {
    fn new() -> Result<Self> {
        let mut client = Client::connect()?;
        let sessions = client.sessions()?;
        let mut tui = Self {
            client,
            sessions,
            items: load_items(),
            selected: 0,
            move_mode: false,
            status: String::new(),
            rename: None,
            rename_path: None,
            rename_fresh: false,
            rename_cursor: 0,
            live: None,
            focus: false,
            goto: None,
            clipboard: None,
            confirm_kill: None,
        };
        if tui.sync_tree() {
            tui.save();
        }
        Ok(tui)
    }

    fn flat(&self) -> Vec<FlatEntry> {
        tree::flatten(&self.items)
    }

    fn focused(&self) -> Option<FlatEntry> {
        self.flat().into_iter().nth(self.selected)
    }

    fn focused_path(&self) -> Option<Vec<usize>> {
        self.focused().map(|entry| entry.path)
    }

    fn session_for(&self, id: u64) -> Option<&SessionInfo> {
        self.sessions.iter().find(|session| session.id == id)
    }

    fn select_path(&mut self, path: &[usize]) {
        let flat = self.flat();
        self.selected = match tree::find_flat(&flat, path) {
            Some(pos) => pos,
            None => self.selected.min(flat.len().saturating_sub(1)),
        };
    }

    fn clamp_selection(&mut self) {
        let len = self.flat().len();
        if self.selected >= len {
            self.selected = len.saturating_sub(1);
        }
    }

    fn step(&mut self, delta: isize) {
        let len = self.flat().len();
        if len == 0 {
            self.selected = 0;
            return;
        }
        self.selected = (self.selected as isize + delta).rem_euclid(len as isize) as usize;
    }

    fn jump_to(&mut self, n: usize) {
        let len = self.flat().len();
        self.selected = n.saturating_sub(1).min(len.saturating_sub(1));
    }

    fn list_scroll(&self, body: usize) -> (usize, usize) {
        let count = self.flat().len();
        let scrolling = count > body;
        let cap = body.saturating_sub(if scrolling { 2 } else { 0 }).max(1);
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
        (start, end)
    }

    fn list_index_at(&self, row: u16, rows: u16) -> Option<usize> {
        let count = self.flat().len();
        if count == 0 {
            return None;
        }
        let body = (rows as usize).saturating_sub(2);
        let (start, end) = self.list_scroll(body);
        let data_top = 1 + usize::from(start > 0);
        let r = row as usize;
        if r < data_top {
            return None;
        }
        let idx = start + (r - data_top);
        if idx < end {
            Some(idx)
        } else {
            None
        }
    }

    fn handle_mouse(&mut self, ev: MouseEvent, cols: u16, rows: u16) {
        let (list_w, live_w) = pane_layout((cols as usize).max(24), true);
        let live_x = (list_w + 2) as u16;
        let cw = live_w.saturating_sub(2) as u16;
        let body = rows.saturating_sub(2);
        let over_list = (ev.column as usize) < list_w;
        let cell_at = |col: u16, row: u16| -> Option<(u16, u16)> {
            if col < live_x + 1 {
                return None;
            }
            let tc = col - (live_x + 1);
            let tr = row.checked_sub(1)?;
            if tc < cw && tr < body {
                Some((tr, tc))
            } else {
                None
            }
        };

        match ev.kind {
            MouseEventKind::ScrollUp => {
                if over_list {
                    self.step(-1);
                } else {
                    self.scroll_live(4);
                }
            }
            MouseEventKind::ScrollDown => {
                if over_list {
                    self.step(1);
                } else {
                    self.scroll_live(-4);
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if over_list {
                    self.sel_clear();
                    if let Some(idx) = self.list_index_at(ev.row, rows) {
                        self.selected = idx;
                        self.focus = false;
                    }
                } else if let Some(cell) = cell_at(ev.column, ev.row) {
                    self.sel_start(cell);
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if !over_list {
                    if let Some(cell) = cell_at(ev.column, ev.row) {
                        self.sel_extend(cell);
                    }
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if !over_list {
                    self.sel_finish();
                }
            }
            _ => {}
        }
    }

    fn sel_clear(&mut self) {
        if let Some(live) = self.live.as_mut() {
            live.sel_anchor = None;
        }
    }

    fn sel_start(&mut self, cell: (u16, u16)) {
        if let Some(live) = self.live.as_mut() {
            live.sel_anchor = Some(cell);
            live.sel_end = cell;
        }
    }

    fn sel_extend(&mut self, cell: (u16, u16)) {
        if let Some(live) = self.live.as_mut() {
            if live.sel_anchor.is_some() {
                live.sel_end = cell;
            }
        }
    }

    fn sel_finish(&mut self) {
        let Some(live) = self.live.as_mut() else {
            return;
        };
        let Some(anchor) = live.sel_anchor.take() else {
            return;
        };
        let end = live.sel_end;
        let (sr, sc, er, ec) = sel_bounds(anchor, end);
        if sr == er && sc == ec {
            self.focus = true;
        } else {
            let text = live.parser.screen().contents_between(sr, sc, er, ec);
            if !text.is_empty() {
                let count = text.chars().count();
                self.clipboard = Some(text);
                self.status = format!("copied {count} chars");
            }
        }
    }

    fn scroll_live(&mut self, delta: isize) {
        let Some(live) = self.live.as_mut() else {
            return;
        };
        let len = live.parser.screen().scrollback_len();
        let cur = live.scroll;
        let next = if delta > 0 {
            (cur + delta as usize).min(len)
        } else {
            cur.saturating_sub(delta.unsigned_abs())
        };
        live.scroll = next;
        live.parser.screen_mut().set_scrollback(next);
    }

    fn save(&self) {
        let Some(path) = ui_path() else {
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(bytes) = serde_json::to_vec(&UiState {
            items: self.items.clone(),
        }) {
            let _ = std::fs::write(path, bytes);
        }
    }

    fn sync_tree(&mut self) -> bool {
        let ids: HashSet<u64> = self.sessions.iter().map(|session| session.id).collect();
        let order: Vec<u64> = self.sessions.iter().map(|session| session.id).collect();
        let mut known: HashSet<u64> = tree::slot_ids(&self.items).into_iter().collect();
        let dirty =
            known.iter().any(|id| !ids.contains(id)) || order.iter().any(|id| !known.contains(id));
        tree::prune(&mut self.items, &ids);
        tree::append_missing(&mut self.items, &mut known, &order);
        dirty
    }

    fn refresh(&mut self) -> Result<()> {
        let path = self.focused_path();
        self.sessions = self.client.sessions()?;
        if self.sync_tree() {
            self.save();
        }
        match path
            .as_deref()
            .and_then(|path| tree::find_flat(&self.flat(), path))
        {
            Some(pos) => self.selected = pos,
            None => self.clamp_selection(),
        }
        Ok(())
    }

    fn apply_rename(&mut self, path: Option<Vec<usize>>, name: String) -> Result<()> {
        let Some(path) = path else {
            return Ok(());
        };
        match tree::at(&self.items, &path).cloned() {
            Some(Item::Group { .. }) if path.len() == 1 => {
                tree::rename_group(&mut self.items, path[0], name.clone());
                self.save();
                self.status = format!("renamed to {name}");
            }
            Some(Item::Slot { id }) => {
                let _ = self.client.request(&Req::Rename {
                    id,
                    name: name.clone(),
                });
                self.status = format!("renamed to {name}");
                self.refresh()?;
            }
            _ => {}
        }
        Ok(())
    }

    fn move_focused(&mut self, up: bool) {
        let Some(path) = self.focused_path() else {
            return;
        };
        let moved = if up {
            tree::move_up(&mut self.items, &path)
        } else {
            tree::move_down(&mut self.items, &path)
        };
        if let Some(path) = moved {
            self.save();
            self.select_path(&path);
        }
    }

    fn kill_entry(&mut self, path: Vec<usize>) -> Result<()> {
        match tree::at(&self.items, &path).cloned() {
            Some(Item::Slot { id }) => {
                let name = self
                    .session_for(id)
                    .map(|session| session.name.clone())
                    .unwrap_or_default();
                let _ = self.client.request(&Req::Kill { id });
                tree::remove(&mut self.items, &path);
                self.clamp_selection();
                self.save();
                self.status = format!("killed {name}");
                self.refresh()?;
            }
            Some(Item::Group { .. }) => {
                let empty = tree::at(&self.items, &path)
                    .and_then(tree::group)
                    .map(|(_, _, children)| children.is_empty())
                    .unwrap_or(false);
                if empty {
                    tree::remove(&mut self.items, &path);
                    self.clamp_selection();
                    self.save();
                    self.status = "group removed".to_string();
                } else {
                    self.status = "group not empty".to_string();
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn handle(&mut self, key: KeyEvent) -> Result<Flow> {
        if self.rename.is_some() {
            let text = self.rename.take().unwrap_or_default();
            let mut buf: Vec<char> = text.chars().collect();
            let mut cur = self.rename_cursor.min(buf.len());
            let mut keep = true;
            match key.code {
                KeyCode::Esc => {
                    keep = false;
                    self.rename_path = None;
                    self.rename_cursor = 0;
                }
                KeyCode::Enter => {
                    let name = buf.iter().collect::<String>().trim().to_string();
                    let path = self.rename_path.clone();
                    keep = false;
                    self.rename_path = None;
                    self.rename_cursor = 0;
                    if !name.is_empty() {
                        self.apply_rename(path, name)?;
                    }
                }
                KeyCode::Backspace => {
                    if self.rename_fresh {
                        self.rename_fresh = false;
                        buf.clear();
                        cur = 0;
                    } else if cur > 0 {
                        buf.remove(cur - 1);
                        cur -= 1;
                    }
                }
                KeyCode::Delete => {
                    self.rename_fresh = false;
                    if cur < buf.len() {
                        buf.remove(cur);
                    }
                }
                KeyCode::Left => {
                    if self.rename_fresh {
                        self.rename_fresh = false;
                        cur = 0;
                    } else {
                        cur = cur.saturating_sub(1);
                    }
                }
                KeyCode::Right => {
                    if self.rename_fresh {
                        self.rename_fresh = false;
                        cur = buf.len();
                    } else {
                        cur = (cur + 1).min(buf.len());
                    }
                }
                KeyCode::Home => {
                    self.rename_fresh = false;
                    cur = 0;
                }
                KeyCode::End => {
                    self.rename_fresh = false;
                    cur = buf.len();
                }
                KeyCode::Char(ch) => {
                    if !key.modifiers.contains(KeyModifiers::CONTROL) {
                        if self.rename_fresh {
                            self.rename_fresh = false;
                            buf.clear();
                            cur = 0;
                        }
                        buf.insert(cur, ch);
                        cur += 1;
                    }
                }
                _ => {}
            }
            if keep {
                self.rename = Some(buf.into_iter().collect());
                self.rename_cursor = cur;
            }
            return Ok(Flow::Continue);
        }

        if let Some(confirm) = self.confirm_kill.take() {
            match key.code {
                KeyCode::Char('y') | KeyCode::Enter => {
                    self.kill_entry(confirm.path)?;
                }
                KeyCode::Char('n') | KeyCode::Esc => {}
                _ => {
                    self.confirm_kill = Some(confirm);
                }
            }
            return Ok(Flow::Continue);
        }

        if self.move_mode {
            match key.code {
                KeyCode::Esc | KeyCode::Enter | KeyCode::Char('m') => self.move_mode = false,
                KeyCode::Up => self.move_focused(true),
                KeyCode::Down => self.move_focused(false),
                _ => {}
            }
            return Ok(Flow::Continue);
        }

        if self.goto.is_some() {
            match key.code {
                KeyCode::Esc | KeyCode::Enter => self.goto = None,
                KeyCode::Backspace => {
                    if let Some(buffer) = self.goto.as_mut() {
                        buffer.pop();
                    }
                    if let Some(digits) = self.goto.as_deref() {
                        if let Ok(n) = digits.parse::<usize>() {
                            self.jump_to(n);
                        }
                    }
                }
                KeyCode::Char(ch @ '0'..='9') if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    if let Some(buffer) = self.goto.as_mut() {
                        if buffer.len() < 4 {
                            buffer.push(ch);
                        }
                    }
                    if let Some(digits) = self.goto.as_deref() {
                        if let Ok(n) = digits.parse::<usize>() {
                            self.jump_to(n);
                        }
                    }
                }
                _ => {}
            }
            return Ok(Flow::Continue);
        }

        match key.code {
            KeyCode::Char('q') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                return Ok(Flow::Quit)
            }
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                return Ok(Flow::Quit)
            }
            KeyCode::Up | KeyCode::Char('k') => self.step(-1),
            KeyCode::Down | KeyCode::Char('j') => self.step(1),
            KeyCode::Char(ch @ '1'..='9') => {
                let index = ch as usize - '1' as usize;
                let len = self.flat().len();
                self.selected = index.min(len.saturating_sub(1));
            }
            KeyCode::Char('g') => self.goto = Some(String::new()),
            KeyCode::Enter => {
                let Some(entry) = self.focused() else {
                    return Ok(Flow::Continue);
                };
                match entry.kind {
                    FlatKind::Group => {
                        tree::toggle_group(&mut self.items, entry.path[0]);
                        self.save();
                        self.select_path(&entry.path);
                    }
                    FlatKind::Slot(id) => {
                        if self.live.is_some() {
                            self.focus = true;
                            self.status = String::new();
                        } else if let Some(session) = self.session_for(id).cloned() {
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
                        let path = self.focused_path().unwrap_or_default();
                        let new_path = tree::add_slot(&mut self.items, &path, id);
                        self.save();
                        self.status = format!("opened {name}");
                        self.refresh()?;
                        self.select_path(&new_path);
                    }
                    Resp::Error(err) => self.status = err,
                    _ => {}
                }
            }
            KeyCode::Char('c') => {
                let name = unique_group_name(&self.items);
                let path = tree::add_group(&mut self.items, name.clone());
                self.save();
                self.select_path(&path);
                self.status = format!("added {name}");
            }
            KeyCode::Char('r') => {
                let Some(entry) = self.focused() else {
                    return Ok(Flow::Continue);
                };
                let label = match entry.kind {
                    FlatKind::Slot(id) => self.session_for(id).map(|session| session.name.clone()),
                    FlatKind::Group => tree::at(&self.items, &entry.path)
                        .and_then(tree::group)
                        .map(|(name, _, _)| name.to_string()),
                };
                if let Some(label) = label {
                    self.rename = Some(label);
                    self.rename_path = Some(entry.path);
                    self.rename_fresh = true;
                    self.rename_cursor = 0;
                }
            }
            KeyCode::Char('m') => self.move_mode = true,
            KeyCode::Char('x') => {
                let Some(entry) = self.focused() else {
                    return Ok(Flow::Continue);
                };
                let name = match entry.kind {
                    FlatKind::Slot(id) => self
                        .session_for(id)
                        .map(|session| session.name.clone())
                        .unwrap_or_default(),
                    FlatKind::Group => tree::at(&self.items, &entry.path)
                        .and_then(tree::group)
                        .map(|(name, _, _)| name.to_string())
                        .unwrap_or_default(),
                };
                self.confirm_kill = Some(ConfirmKill {
                    path: entry.path.clone(),
                    name,
                });
            }
            KeyCode::Char('z') => {
                let path = self.focused_path();
                tree::collapse_all(&mut self.items);
                self.save();
                match path {
                    Some(path) => {
                        let flat = self.flat();
                        let pos = tree::find_flat(&flat, &path).or_else(|| {
                            if path.len() == 2 {
                                tree::find_flat(&flat, &path[..1])
                            } else {
                                None
                            }
                        });
                        match pos {
                            Some(pos) => self.selected = pos,
                            None => self.clamp_selection(),
                        }
                    }
                    None => self.clamp_selection(),
                }
            }
            _ => {}
        }
        Ok(Flow::Continue)
    }

    fn draw(&self, out: &mut impl Write, preview: bool) -> Result<()> {
        let (cols, rows) = terminal::size()?;
        let width = (cols as usize).max(24);
        let height = (rows as usize).max(4);
        queue!(out, MoveTo(0, 0), Clear(ClearType::All))?;

        let content_h = height.saturating_sub(1);
        let gap = 2usize;
        let (list_w, live_w) = pane_layout(width, preview);
        let live_x = if live_w > 0 { list_w + gap } else { 0 };

        self.draw_list(out, 0, 0, list_w as u16, content_h as u16)?;
        if live_w > 0 {
            self.draw_live(out, live_x as u16, 0, live_w as u16, content_h as u16)?;
        }

        // yazi-style vertical separator between the panes
        if live_w > 0 {
            let boundary = (live_x - 1) as u16;
            for row in 0..content_h {
                queue!(
                    out,
                    MoveTo(boundary, row as u16),
                    SetForegroundColor(ACCENT),
                    Print("\u{2502}")
                )?;
            }
        }

        self.draw_status_bar(out, (height - 1) as u16, width)?;
        out.flush()?;
        Ok(())
    }

    fn draw_list(&self, out: &mut impl Write, x: u16, y: u16, w: u16, h: u16) -> Result<()> {
        let x = x + 1;
        let cw = w.saturating_sub(2) as usize;
        let flat = self.flat();
        let count = flat.len();
        draw_pane_title(out, x, y, cw, "SESSIONS", &count.to_string())?;
        if count == 0 {
            queue!(
                out,
                MoveTo(x, y + 1),
                SetForegroundColor(DIM),
                Print(clip("no sessions — press a", cw)),
                ResetColor
            )?;
            return Ok(());
        }
        let body = (h as usize).saturating_sub(1);
        let (start, end) = self.list_scroll(body);
        let above = start;
        let below = count - end;
        let index_w = count.to_string().len();
        let mut row = y + 1;
        if above > 0 && (row as usize) < y as usize + h as usize {
            queue!(
                out,
                MoveTo(x, row),
                SetForegroundColor(MUTED),
                Print(clip(&format!("↑ {above} above"), cw)),
                ResetColor
            )?;
            row += 1;
        }
        for idx in start..end {
            if (row as usize) >= y as usize + h as usize {
                break;
            }
            self.draw_row(out, x, row, cw, index_w, idx, &flat[idx])?;
            row += 1;
        }
        if below > 0 && (row as usize) < y as usize + h as usize {
            queue!(
                out,
                MoveTo(x, row),
                SetForegroundColor(MUTED),
                Print(clip(&format!("↓ {below} below"), cw)),
                ResetColor
            )?;
        }
        Ok(())
    }

    fn rename_label(&self) -> String {
        let text = self.rename.as_deref().unwrap_or("");
        if self.rename_fresh {
            text.to_string()
        } else {
            let len = text.chars().count();
            let cur = self.rename_cursor.min(len);
            let mut out = String::new();
            for (i, ch) in text.chars().enumerate() {
                if i == cur {
                    out.push('▌');
                }
                out.push(ch);
            }
            if cur >= len {
                out.push('▌');
            }
            out
        }
    }

    fn draw_row(
        &self,
        out: &mut impl Write,
        x: u16,
        y: u16,
        cw: usize,
        index_w: usize,
        idx: usize,
        entry: &FlatEntry,
    ) -> Result<()> {
        let active = idx == self.selected;
        if active {
            // Rounded pill: left cap, filled body, right cap.
            // `x` is already offset by 1 in draw_list, so the left cap sits in the margin.
            queue!(
                out,
                MoveTo(x.saturating_sub(1), y),
                SetForegroundColor(SEL_BG),
                SetBackgroundColor(Color::Reset),
                Print(CAP_LEFT),
                SetBackgroundColor(SEL_BG),
                Print(" ".repeat(cw)),
                SetForegroundColor(SEL_BG),
                SetBackgroundColor(Color::Reset),
                Print(CAP_RIGHT),
                SetBackgroundColor(SEL_BG),
                MoveTo(x, y)
            )?;
        } else {
            queue!(out, MoveTo(x, y))?;
        }
        // No arrow any more; keep the 2-col gutter so everything stays aligned.
        let cursor = if active && self.move_mode {
            "↕ "
        } else {
            "  "
        };
        queue!(
            out,
            SetForegroundColor(if active { ACCENT } else { MUTED }),
            Print(cursor),
            SetForegroundColor(DIM),
            Print(format!("{:>width$} ", idx + 1, width = index_w))
        )?;
        let glyph_x = x + (2 + index_w + 1) as u16;
        let renaming = active && self.rename_path.as_deref() == Some(entry.path.as_slice());
        match entry.kind {
            FlatKind::Group => {
                let Some((name, collapsed, children)) =
                    tree::at(&self.items, &entry.path).and_then(tree::group)
                else {
                    queue!(out, ResetColor)?;
                    return Ok(());
                };
                queue!(
                    out,
                    MoveTo(glyph_x, y),
                    SetForegroundColor(MUTED),
                    Print(if collapsed { "▸ " } else { "▾ " })
                )?;
                let name_x = glyph_x + 2;
                let count_text = children.len().to_string();
                let count_w = count_text.chars().count();
                let name_w = cw
                    .saturating_sub((name_x - x) as usize + count_w + 1)
                    .max(4);
                let label = if renaming {
                    self.rename_label()
                } else {
                    name.to_string()
                };
                let sel = renaming && self.rename_fresh;
                if sel {
                    queue!(
                        out,
                        MoveTo(name_x, y),
                        SetBackgroundColor(ACCENT),
                        SetForegroundColor(Color::White),
                        SetAttribute(Attribute::Bold),
                        Print(clip(&label, name_w)),
                        SetAttribute(Attribute::NormalIntensity),
                        SetBackgroundColor(SEL_BG)
                    )?;
                } else {
                    queue!(
                        out,
                        MoveTo(name_x, y),
                        SetForegroundColor(GROUP),
                        SetAttribute(Attribute::Bold),
                        Print(clip(&label, name_w)),
                        SetAttribute(Attribute::NormalIntensity)
                    )?;
                }
                queue!(
                    out,
                    MoveTo(x + (cw.saturating_sub(count_w)) as u16, y),
                    SetForegroundColor(MUTED),
                    Print(&count_text)
                )?;
            }
            FlatKind::Slot(id) => {
                let session = self.session_for(id);
                let mut name_x = glyph_x;
                if entry.indent > 0 {
                    queue!(
                        out,
                        MoveTo(name_x, y),
                        SetForegroundColor(MUTED),
                        Print("   └ ")
                    )?;
                    name_x += 5;
                }
                let age_text = session
                    .map(|session| age(session.created))
                    .unwrap_or_default();
                let age_w = age_text.chars().count();
                let name_w = cw.saturating_sub((name_x - x) as usize + age_w + 1).max(4);
                let name = session.map(|session| session.name.as_str()).unwrap_or("?");
                let label = if renaming {
                    self.rename_label()
                } else {
                    name.to_string()
                };
                let sel = renaming && self.rename_fresh;
                if sel {
                    queue!(
                        out,
                        MoveTo(name_x, y),
                        SetBackgroundColor(ACCENT),
                        SetForegroundColor(Color::White),
                        SetAttribute(Attribute::Bold),
                        Print(clip(&label, name_w)),
                        SetAttribute(Attribute::NormalIntensity),
                        SetBackgroundColor(SEL_BG)
                    )?;
                } else {
                    queue!(
                        out,
                        MoveTo(name_x, y),
                        SetForegroundColor(Color::Reset),
                        SetAttribute(if active {
                            Attribute::Bold
                        } else {
                            Attribute::NormalIntensity
                        }),
                        Print(clip(&label, name_w)),
                        SetAttribute(Attribute::NormalIntensity)
                    )?;
                }
                if !age_text.is_empty() {
                    queue!(
                        out,
                        MoveTo(x + (cw.saturating_sub(age_w)) as u16, y),
                        SetForegroundColor(MUTED),
                        Print(&age_text)
                    )?;
                }
            }
        }
        queue!(out, ResetColor)?;
        Ok(())
    }

    fn draw_preview(&self, out: &mut impl Write, x: u16, y: u16, w: u16, h: u16) -> Result<()> {
        let x = x + 1;
        let cw = w.saturating_sub(2) as usize;
        let body = (h as usize).saturating_sub(1);
        let Some(entry) = self.focused() else {
            draw_pane_title(out, x, y, cw, "PREVIEW", "")?;
            return Ok(());
        };
        match entry.kind {
            FlatKind::Slot(id) => {
                let Some(session) = self.session_for(id) else {
                    return Ok(());
                };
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
                draw_pane_title(out, x, y, cw, "PREVIEW", &label)?;
                if lines.is_empty() {
                    queue!(
                        out,
                        MoveTo(x, y + 1),
                        SetForegroundColor(DIM),
                        Print(clip(
                            if session.alive {
                                "no output yet"
                            } else {
                                "session ended"
                            },
                            cw
                        )),
                        ResetColor
                    )?;
                } else {
                    for (i, line) in lines[start..].iter().enumerate() {
                        let text = if line.is_empty() { " " } else { line.as_str() };
                        queue!(
                            out,
                            MoveTo(x, y + 1 + i as u16),
                            SetForegroundColor(DIM),
                            Print(clip(text, cw)),
                            ResetColor
                        )?;
                    }
                }
            }
            FlatKind::Group => {
                let Some((_, _, children)) =
                    tree::at(&self.items, &entry.path).and_then(tree::group)
                else {
                    return Ok(());
                };
                let label = format!("{} sessions", children.len());
                draw_pane_title(out, x, y, cw, "PREVIEW", &label)?;
                if children.is_empty() {
                    queue!(
                        out,
                        MoveTo(x, y + 1),
                        SetForegroundColor(DIM),
                        Print("empty group"),
                        ResetColor
                    )?;
                }
                for (i, child) in children.iter().enumerate() {
                    if i >= body {
                        break;
                    }
                    if let Item::Slot { id } = child {
                        let name = self
                            .session_for(*id)
                            .map(|session| session.name.as_str())
                            .unwrap_or("?");
                        queue!(
                            out,
                            MoveTo(x, y + 1 + i as u16),
                            SetForegroundColor(Color::Reset),
                            Print(clip(name, cw)),
                            ResetColor
                        )?;
                    }
                }
            }
        }
        Ok(())
    }

    fn ensure_live(&mut self, cols: u16, rows: u16) -> Result<()> {
        if cols < 4 || rows < 4 {
            if let Some(mut live) = self.live.take() {
                let _ = write_json(&mut live.client.stream, &Req::Detach);
            }
            return Ok(());
        }
        let target = match self.focused() {
            Some(entry) => match entry.kind {
                FlatKind::Slot(id)
                    if self
                        .session_for(id)
                        .map(|session| session.alive)
                        .unwrap_or(false) =>
                {
                    Some(id)
                }
                _ => None,
            },
            None => None,
        };
        if target.is_none() {
            if let Some(mut live) = self.live.take() {
                let _ = write_json(&mut live.client.stream, &Req::Detach);
            }
            return Ok(());
        }
        let target = target.unwrap();
        if let Some(live) = self.live.as_mut() {
            if live.id == target {
                if live.cols == cols && live.rows == rows {
                    return Ok(());
                }
                write_json(&mut live.client.stream, &Req::Resize { cols, rows })?;
                live.parser.set_size(nz(rows), nz(cols));
                live.cols = cols;
                live.rows = rows;
                live.parser.screen_mut().set_scrollback(live.scroll);
                return Ok(());
            }
        }
        if let Some(mut live) = self.live.take() {
            let _ = write_json(&mut live.client.stream, &Req::Detach);
        }
        let mut client = Client::connect()?;
        match client.request(&Req::Attach {
            id: target,
            cols,
            rows,
        })? {
            Resp::Ok => {}
            Resp::Error(err) => bail!(err),
            _ => bail!("attach failed"),
        }
        self.live = Some(Live {
            id: target,
            client,
            parser: vt100::Parser::new(nz(rows), nz(cols), 2000),
            scanner: Scanner::new(),
            cols,
            rows,
            scroll: 0,
            sel_anchor: None,
            sel_end: (0, 0),
        });
        Ok(())
    }

    fn draw_live(&self, out: &mut impl Write, outer_x: u16, y: u16, w: u16, h: u16) -> Result<()> {
        let x = outer_x + 1;
        let cw = w.saturating_sub(2) as usize;
        let body = (h as usize).saturating_sub(1);
        let Some(entry) = self.focused() else {
            draw_pane_title(out, x, y, cw, "LIVE", "")?;
            return Ok(());
        };
        match entry.kind {
            FlatKind::Slot(id) => {
                let Some(session) = self.session_for(id) else {
                    return Ok(());
                };
                if let Some(live) = &self.live {
                    let scroll_tag = if live.scroll > 0 {
                        format!("↑{}", live.scroll)
                    } else {
                        String::new()
                    };
                    if self.focus {
                        queue!(
                            out,
                            MoveTo(x, y),
                            SetBackgroundColor(ACCENT),
                            Print(" ".repeat(cw)),
                            MoveTo(x, y),
                            SetForegroundColor(ON_ACCENT),
                            SetAttribute(Attribute::Bold),
                            Print(clip(&session.name, cw)),
                            SetAttribute(Attribute::NormalIntensity)
                        )?;
                        if !scroll_tag.is_empty() {
                            queue!(
                                out,
                                MoveTo(
                                    x + (cw.saturating_sub(scroll_tag.chars().count())) as u16,
                                    y
                                ),
                                Print(&scroll_tag)
                            )?;
                        }
                        queue!(out, ResetColor)?;
                    } else {
                        draw_pane_title(out, x, y, cw, &session.name, &scroll_tag)?;
                    }
                    let sel = live
                        .sel_anchor
                        .map(|anchor| sel_bounds(anchor, live.sel_end));
                    draw_live_cells(
                        out,
                        live.parser.screen(),
                        x,
                        y + 1,
                        cw,
                        body,
                        self.focus && live.scroll == 0,
                        sel,
                    )?;
                } else {
                    self.draw_preview(out, outer_x, y, w, h)?;
                }
            }
            FlatKind::Group => self.draw_preview(out, outer_x, y, w, h)?,
        }
        Ok(())
    }

    fn draw_status_bar(&self, out: &mut impl Write, y: u16, width: usize) -> Result<()> {
        queue!(
            out,
            MoveTo(0, y),
            SetBackgroundColor(BAR_BG),
            Print(" ".repeat(width))
        )?;
        let total = self.sessions.len();
        let mut groups = Vec::new();
        collect_group_names(&self.items, &mut groups);
        let mut summary = format!("{total} session{}", if total == 1 { "" } else { "s" });
        if !groups.is_empty() {
            summary.push_str(&format!(
                " · {} group{}",
                groups.len(),
                if groups.len() == 1 { "" } else { "s" }
            ));
        }
        let flat = self.flat();
        let count = flat.len();
        let pos_text = format!("{}/{}", self.selected + 1, count);
        let confirm_txt = self
            .confirm_kill
            .as_ref()
            .map(|c| format!(" kill {}? y/n ", clip(&c.name, 18)));
        let status_txt = if let Some(ct) = confirm_txt {
            ct
        } else if self.status.is_empty() {
            String::new()
        } else {
            format!(" {} ", clip(&self.status, 28))
        };
        let right_w =
            status_txt.chars().count() + pos_text.chars().count() + 2 + summary.chars().count() + 1;

        let mut cx = 1usize;
        queue!(
            out,
            MoveTo(cx as u16, y),
            SetBackgroundColor(ACCENT),
            SetForegroundColor(ON_ACCENT),
            SetAttribute(Attribute::Bold),
            Print(" NORM "),
            SetAttribute(Attribute::Reset),
            SetBackgroundColor(BAR_BG)
        )?;
        cx += 6 + 2;

        let room = width.saturating_sub(cx + right_w + 1);
        let goto_text = self
            .goto
            .as_deref()
            .map(|digits| format!("goto {digits}  esc exit"));
        let hint: &str = goto_text.as_deref().unwrap_or_else(|| {
            if self.focus {
                "esc / ctrl-] back to list"
            } else if self.move_mode {
                "↑↓ reorder  esc done"
            } else if self.rename.is_some() {
                "↵ apply  esc cancel"
            } else if self.confirm_kill.is_some() {
                "y confirm  n cancel"
            } else if HELP_FULL.chars().count() <= room {
                HELP_FULL
            } else {
                HELP_SHORT
            }
        });
        let hint = clip(hint, room);
        draw_bar_hints(out, cx as u16, y, room, &hint)?;

        if right_w + 1 <= width {
            let mut pos_x = width.saturating_sub(right_w + 1);
            if !status_txt.is_empty() {
                queue!(
                    out,
                    MoveTo(pos_x as u16, y),
                    SetBackgroundColor(BAR_BG),
                    SetForegroundColor(if self.confirm_kill.is_some() {
                        Color::Red
                    } else {
                        ACCENT
                    }),
                    Print(&status_txt)
                )?;
                pos_x += status_txt.chars().count();
            }
            queue!(
                out,
                MoveTo(pos_x as u16, y),
                SetBackgroundColor(SEL_BG),
                SetForegroundColor(ACCENT),
                Print(&format!(" {pos_text} ")),
                SetBackgroundColor(BAR_BG),
                SetForegroundColor(MUTED),
                Print(&format!(" {summary}")),
                ResetColor
            )?;
        } else {
            queue!(out, ResetColor)?;
        }
        Ok(())
    }
}

pub fn run_tui() -> Result<()> {
    ensure_daemon()?;
    terminal::enable_raw_mode()?;
    let mut out = std::io::BufWriter::new(std::io::stdout());
    execute!(out, EnterAlternateScreen, Hide, EnableMouseCapture)?;
    let result = (|| -> Result<()> {
        let mut tui = Tui::new()?;
        let mut stdin = std::io::stdin();
        let mut buf = [0u8; 4096];
        let mut last_refresh = Instant::now() - Duration::from_secs(10);
        loop {
            let (cols, rows) = terminal::size()?;
            let (list_w, live_w) = pane_layout((cols as usize).max(24), true);
            tui.ensure_live(
                live_w.saturating_sub(2) as u16,
                rows.saturating_sub(2) as u16,
            )?;

            // stream the session's screen into the right pane
            if let Some(live) = tui.live.as_mut() {
                let fd = live.client.stream.as_raw_fd();
                let mut closed = false;
                loop {
                    let mut fds = [libc::pollfd {
                        fd,
                        events: libc::POLLIN,
                        revents: 0,
                    }];
                    if unsafe { libc::poll(fds.as_mut_ptr(), 1, 0) } <= 0 {
                        break;
                    }
                    match read_frame(&mut live.client.reader) {
                        Ok((TAG_DATA, payload)) => {
                            live.parser.process(&payload);
                            let cursor = live.parser.screen().cursor_position();
                            let replies = live.scanner.scan(&payload, cursor);
                            if !replies.is_empty() {
                                write_frame(&mut live.client.stream, TAG_DATA, &replies)?;
                            }
                        }
                        _ => {
                            closed = true;
                            break;
                        }
                    }
                }
                if closed {
                    tui.live = None;
                }
            }

            if tui.focus {
                let mut fds = [libc::pollfd {
                    fd: libc::STDIN_FILENO,
                    events: libc::POLLIN,
                    revents: 0,
                }];
                if unsafe { libc::poll(fds.as_mut_ptr(), 1, 20) } > 0
                    && fds[0].revents & libc::POLLIN != 0
                {
                    let n = stdin.read(&mut buf)?;
                    if n == 0 {
                        tui.focus = false;
                    } else {
                        let mut fwd = Vec::with_capacity(n);
                        let mut leave = n == 1 && buf[0] == 0x1b;
                        let mut i = 0;
                        while i < n {
                            let byte = buf[i];
                            if byte == DETACH {
                                leave = true;
                                i += 1;
                                continue;
                            }
                            // SGR mouse: ESC [ < b ; x ; y M (press) / m (release)
                            if byte == 0x1b && i + 2 < n && buf[i + 1] == b'[' && buf[i + 2] == b'<'
                            {
                                let mut j = i + 3;
                                while j < n && buf[j] != b'M' && buf[j] != b'm' && j < i + 48 {
                                    j += 1;
                                }
                                if j < n && (buf[j] == b'M' || buf[j] == b'm') {
                                    let down = buf[j] == b'M';
                                    let mut nums = [0i64; 3];
                                    let mut part = 0usize;
                                    for &c in &buf[i + 3..j] {
                                        if c == b';' {
                                            part += 1;
                                        } else if part < 3 && c.is_ascii_digit() {
                                            nums[part] = nums[part] * 10 + (c - b'0') as i64;
                                        }
                                    }
                                    let (button, col, row) = (
                                        nums[0],
                                        (nums[1] - 1).max(0) as u16,
                                        (nums[2] - 1).max(0) as u16,
                                    );
                                    if (col as usize) < list_w {
                                        if down {
                                            match button {
                                                0 => {
                                                    if let Some(idx) = tui.list_index_at(row, rows)
                                                    {
                                                        tui.selected = idx;
                                                        tui.focus = false;
                                                    }
                                                }
                                                64 => tui.step(-1),
                                                65 => tui.step(1),
                                                _ => {}
                                            }
                                        }
                                    } else {
                                        let live_x = (list_w + 2) as u16;
                                        let cw = live_w.saturating_sub(2) as u16;
                                        let body = rows.saturating_sub(2);
                                        let tc = col.saturating_sub(live_x + 1);
                                        let tr = row.saturating_sub(1);
                                        if tc < cw && tr < body {
                                            if down {
                                                match button {
                                                    64 => tui.scroll_live(4),
                                                    65 => tui.scroll_live(-4),
                                                    0 => tui.sel_start((tr, tc)),
                                                    32 => tui.sel_extend((tr, tc)),
                                                    _ => {}
                                                }
                                            } else if button == 0 {
                                                tui.sel_finish();
                                            }
                                        }
                                    }
                                    i = j + 1;
                                    continue;
                                }
                            }
                            fwd.push(byte);
                            i += 1;
                        }
                        if !fwd.is_empty() {
                            if let Some(live) = tui.live.as_mut() {
                                write_frame(&mut live.client.stream, TAG_DATA, &fwd)?;
                            }
                        }
                        if leave {
                            tui.focus = false;
                        }
                    }
                }
            } else {
                if event::poll(Duration::from_millis(20))? {
                    match event::read()? {
                        Event::Key(key) => {
                            if let Flow::Quit = tui.handle(key)? {
                                return Ok(());
                            }
                        }
                        Event::Mouse(ev) => tui.handle_mouse(ev, cols, rows),
                        _ => {}
                    }
                }
                if last_refresh.elapsed() >= Duration::from_secs(1) {
                    tui.refresh()?;
                    last_refresh = Instant::now();
                }
            }

            tui.draw(&mut out, true)?;
            if let Some(text) = tui.clipboard.take() {
                write_osc52(&mut out, &text)?;
                copy_external(&text);
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    })();
    let _ = execute!(out, DisableMouseCapture, Show, LeaveAlternateScreen);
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
