# berth

**A small terminal session dock.** Persistent shells you can detach from and
reattach to — with no tmux, no prefix keys, and no 500 ms Escape delay.

Sessions live in a tiny background daemon (spawned automatically) that owns
their ptys. The `berth` client is a session list; `↵` attaches, `Ctrl-]`
detaches instantly and leaves the shell running.

```
  berth  session dock                                         2 sessions
──────────────────────────────────────────────────────────────────────────
▶  1  api                       ● alive    12m
   2  logs                      ● exited   3s

 ↑↓ move  ·  ↵ attach  ·  a new  ·  r rename  ·  x kill  ·  q quit
```

## Build

```bash
cargo build --release
# binary: target/release/berth
```

Requires Rust (stable) and a Unix system (Linux/macOS).

## Use

```bash
berth                 # open the session list
berth new api         # create a named session
berth ls              # list sessions
berth attach api      # attach directly to a session
berth kill api        # kill a session
berth stop            # stop the daemon (kills all its sessions)
```

The daemon starts on first use. Sessions survive client exit — quit the list
with `q`, come back later, and they're still running. `berth stop` (or a
reboot) ends them.

### Keys

| Context | Key | Action |
| --- | --- | --- |
| list | `↑` `↓` / `j` `k` | move |
| list | `↵` | attach |
| list | `a` | new session |
| list | `r` | rename |
| list | `x` | kill |
| list | `q` | quit (sessions keep running) |
| session | `Ctrl-]` | detach (instant; the session keeps running) |

`Esc` is deliberately **not** the detach key: full-screen programs (vim, less,
fzf) need it. `Ctrl-]` is a single byte, so detaching is immediate — unlike
tmux, which waits for a bare Escape to decide whether it's the start of a key
sequence.

## How it works

```
berth (client)  ──unix socket──  berth --daemon
                                 ├── session 1: pty + shell
                                 ├── session 2: pty + shell
                                 └── ...
```

- One binary. `berth --daemon` runs the server; the client auto-spawns it
  detached (`setsid`, stdio on `/dev/null`) and talks to it over
  `$XDG_RUNTIME_DIR/berth.sock` (or `/tmp/berth-$UID.sock`).
- Each session owns a pty and a shell. The daemon always drains the pty, even
  with no client attached, so a chatty program never blocks on a full buffer.
- Attach is a raw byte relay: keystrokes go to the pty, output comes back.
  There is no terminal screen model in the daemon.
- The list is a small [crossterm](https://crates.io/crates/crossterm) UI; the
  daemon uses [portable-pty](https://crates.io/crates/portable-pty).
- Frames are length-prefixed (`tag:u8`, `len:u32`, payload); JSON for control,
  raw bytes for terminal data.

## Limitations (v1)

- No screen model: output produced while detached is discarded (the daemon
  drains it), and reattaching shows a fresh screen. Shells are fine; a
  full-screen app may need a keypress to redraw.
- One attached client per session.
- Sessions die with the daemon; `berth stop` kills them all.
- Unix only.

## Layout

```
src/
  main.rs      entry + CLI dispatch
  proto.rs     frame format, request/response types, socket path
  daemon.rs    pty sessions, relay, unix-socket server
  client.rs    session list UI, attach loop, CLI verbs
```
