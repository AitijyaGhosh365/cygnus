//! Terminal capability query responder.
//!
//! A pty is not a terminal. Shells and full-screen programs ask the terminal
//! what it supports before they draw (DA1, CPR, XTVERSION, OSC colors, kitty
//! keyboard). The daemon answers these while a session is detached, and the
//! popup client answers them for its local screen while it is attached.

pub struct Responder {
    replies: Vec<u8>,
    cursor: (u16, u16),
}

impl Responder {
    fn new() -> Self {
        Self {
            replies: Vec::new(),
            cursor: (0, 0),
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        self.replies.extend_from_slice(bytes);
    }
}

fn first_param(params: &vte::Params) -> u16 {
    params
        .iter()
        .next()
        .and_then(|param| param.first())
        .copied()
        .unwrap_or(0)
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
                if intermediates.is_empty() && first_param(params) == 0 {
                    self.push(b"\x1b[?62;22c");
                }
            }
            'n' => {
                if intermediates.is_empty() && first_param(params) == 6 {
                    let (row, col) = self.cursor;
                    self.push(format!("\x1b[{};{}R", row + 1, col + 1).as_bytes());
                }
            }
            'q' if intermediates.contains(&b'>') => self.push(b"\x1bP>|cygnus 0.1.0\x1b\\"),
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

pub struct Scanner {
    parser: vte::Parser,
    responder: Responder,
}

impl Scanner {
    pub fn new() -> Self {
        Self {
            parser: vte::Parser::new(),
            responder: Responder::new(),
        }
    }

    /// Scans terminal output and returns the replies the program expects.
    /// `cursor` is the screen position a CPR query should report.
    pub fn scan(&mut self, bytes: &[u8], cursor: (u16, u16)) -> Vec<u8> {
        self.responder.cursor = cursor;
        self.parser.advance(&mut self.responder, bytes);
        std::mem::take(&mut self.responder.replies)
    }
}
