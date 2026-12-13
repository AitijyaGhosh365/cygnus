use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::PathBuf;

pub const TAG_JSON: u8 = 1;
pub const TAG_DATA: u8 = 2;

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct SessionInfo {
    pub id: u64,
    pub name: String,
    pub alive: bool,
    pub created: u64,
    pub cwd: String,
    pub cmd: String,
    pub preview: Vec<String>,
}

#[derive(Serialize, Deserialize, Debug)]
pub enum Req {
    List,
    New {
        name: String,
        cwd: String,
        cols: u16,
        rows: u16,
    },
    Kill {
        id: u64,
    },
    Rename {
        id: u64,
        name: String,
    },
    Attach {
        id: u64,
        cols: u16,
        rows: u16,
    },
    Resize {
        cols: u16,
        rows: u16,
    },
    Detach,
    Shutdown,
}

#[derive(Serialize, Deserialize, Debug)]
pub enum Resp {
    Sessions(Vec<SessionInfo>),
    Ok,
    Id(u64),
    Error(String),
}

pub fn write_frame(w: &mut impl Write, tag: u8, payload: &[u8]) -> std::io::Result<()> {
    w.write_all(&[tag])?;
    w.write_all(&(payload.len() as u32).to_le_bytes())?;
    w.write_all(payload)?;
    w.flush()
}

pub fn write_json(w: &mut impl Write, msg: &impl Serialize) -> std::io::Result<()> {
    let payload = serde_json::to_vec(msg)?;
    write_frame(w, TAG_JSON, &payload)
}

pub fn read_frame(r: &mut impl Read) -> std::io::Result<(u8, Vec<u8>)> {
    let mut head = [0u8; 5];
    r.read_exact(&mut head)?;
    let len = u32::from_le_bytes([head[1], head[2], head[3], head[4]]) as usize;
    if len > 16 * 1024 * 1024 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "frame too large",
        ));
    }
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload)?;
    Ok((head[0], payload))
}

pub fn socket_path() -> PathBuf {
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
        return PathBuf::from(dir).join("cygnus.sock");
    }
    PathBuf::from(format!("/tmp/cygnus-{}.sock", unsafe { libc::getuid() }))
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
