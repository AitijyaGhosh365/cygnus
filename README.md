# cygnus

A tiny terminal **session dock** — persistent shells you detach from and reattach
to, with no tmux, no prefix keys, and no Escape timeout.

Sessions live in a background daemon (spawned automatically) that owns their
ptys **and their terminal screen state**. The `cygnus` client is a two-pane TUI:
a session/group list on the left, and a **live terminal** on the right that
streams the focused session in real time. Press `Enter` to move the cursor into
the terminal and start typing; `Esc` or `Ctrl-]` takes you back to the list.
Sessions keep running the whole time — detach from `vim`, come back later, and
the screen is replayed exactly as you left it, never blank.

```
 SESSIONS            2  │ Procyon                                   72×14
   1 Sirius         3s  │ ❯ echo hi
 █ 2 Procyon        1s  │ hi
    3 Rigel        12m  │ ❯
 ▾ 4 Orion           0  │
   NORM   ↑↓ nav · 1–9 jump · g goto · ↵ open · a add · c group · r rename · m move · x del · Ctrl+Q
```

New sessions are named after **stars** (Sirius, Vega, Rigel …) and groups after
**constellations** (Orion, Lyra, Cygnus …).

## Install

```bash
cargo install --path .
# binary: ~/.cargo/bin/cygnus
```

Requires Rust (stable) and a Unix system (Linux/macOS).

## Use

```bash
cygnus                 # open the session list
cygnus new [name]      # create a session
cygnus ls              # list sessions
cygnus attach <name>   # attach directly to a session
cygnus kill <name>     # kill a session
cygnus stop            # stop the daemon (kills all its sessions)
```

The daemon starts on first use. Sessions survive the client exiting — quit the
list, come back later, and they're still running. `cygnus stop` (or a reboot)
ends them.

### Keys

| Context | Key | Action |
| --- | --- | --- |
| list | `↑` `↓` / `j` `k` | move |
| list | `1`–`9` | jump to that row |
| list | `g` | go-to: type a number, selection moves as you type; `Esc` exits |
| list | `↵` | focus the right-hand terminal (or toggle a group's collapse) |
| list | `a` | new session |
| list | `c` | new group |
| list | `r` | rename session or group |
| list | `m` | move mode: `↑` `↓` reorders, `↵` or `Esc` finishes |
| list | `x` | delete session or group (a group must be empty) |
| list | `z` | collapse all groups |
| list | `Ctrl+Q` | quit (sessions keep running; `Ctrl+C` also works) |
| terminal | `Esc` / `Ctrl-]` | back to the list |

While the cursor is in the right-hand terminal, your keys go straight to the
shell. `Esc` and `Ctrl-]` are the only keys intercepted, and they return to the
list. Full-screen programs (vim, less, fzf) switch to the alternate screen, so
there `Esc` is passed through and `Ctrl-]` is the way out — both single bytes,
no Escape-timeout.

Full-screen attach outside the TUI (`cygnus attach <name>`) uses the real
terminal: the session's query responses are handled by your terminal, and
`Ctrl-]` detaches back to your shell.

## Groups & order

The list is a client-side tree of sessions and groups. `a` adds a session, `c`
adds a group, `r` renames, `↵` on a group collapses/expands it, and `x` deletes
the selected item (non-empty groups are refused). `m` enters move mode — `↑`/`↓`
reorders, `↵`/`Esc` finishes; moving a session past an expanded group's boundary
regroups it. `z` collapses everything.

Groups and order live only in the UI: sessions stay in the daemon, and
rearranging never restarts them. The layout is saved at
`~/.local/state/cygnus/ui.json` (or `$XDG_STATE_HOME/cygnus/ui.json`). Sessions
created from the CLI are appended to the end of the list.

## How it works

```
cygnus (client)  ──unix socket──  cygnus --daemon
                                 ├── session 1: pty + shell + vt100 screen
                                 ├── session 2: pty + shell + vt100 screen
                                 └── ...
```

- One binary. `cygnus --daemon` runs the server; the client auto-spawns it
  detached (`setsid`, stdio on `/dev/null`) and talks over
  `$XDG_RUNTIME_DIR/cygnus.sock` (or `/tmp/cygnus-$UID.sock`).
- Each session owns a pty, a shell, and a `vt100` screen model. The daemon
  always drains the pty — even with no client attached — so chatty output never
  blocks, and detached output is parsed into the screen instead of discarded.
- While nobody is attached, the daemon answers the terminal capability queries a
  program sends before drawing (DA1, CPR, XTVERSION, OSC 10/11, kitty keyboard).
  A bare pty is not a terminal, and fish, for example, waits forever without
  those replies.
- The right-hand terminal pane streams the session's screen from the daemon
  (styles and cursor included) and echoes its query replies back, so the shell
  draws immediately.
- The TUI is a small [crossterm](https://crates.io/crates/crossterm) UI; ptys
  come from [portable-pty](https://crates.io/crates/portable-pty).
- Frames are length-prefixed (`tag:u8`, `len:u32`, payload) — JSON for control,
  raw bytes for terminal data. One attached client per session.

## Layout

```
src/
  main.rs      entry + CLI dispatch
  proto.rs     frame format, request/response types, socket path
  daemon.rs    pty sessions, relay, unix-socket server
  client.rs    TUI, live terminal pane, attach loop, CLI verbs
  term.rs      vt100 → terminal feed, query responder
  tree.rs      groups/ordering tree, persistence
```

## Limitations (v1)

- No scrollback browsing in the UI yet (the daemon keeps 2000 lines, but only
  the current screen is shown).
- One attached client per session.
- Sessions die with the daemon; `cygnus stop` kills them all.
- Unix only.
