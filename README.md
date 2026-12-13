# cygnus

**A small terminal session dock.** Persistent shells you can detach from and
reattach to — with no tmux, no prefix keys, and no 500 ms Escape delay.

Sessions live in a tiny background daemon (spawned automatically) that owns
their ptys **and their terminal screen state**. The `cygnus` client shows a live
preview of each session; `↵` opens it in a floating popup over the list,
`Esc` or `Ctrl-]` closes the popup instantly and leaves the shell running. Reopening
replays the screen, so you never land on a blank terminal. `cygnus attach <name>`
gives the same session as a full-screen terminal.

```
                 ▄▀▀▀▀ █   █ ▄▀▀▀▀ █   █ █   █ ▄▀▀▀▀
                 █      ▀▀▀  █  ▀▀ █▄  █ █   █ ▀▀▀▄
                 ▀▀▀▀▀   █   ▀▀▀▀▀ █ ▀▄█ ▀▀▀▀▀ ▀▀▀▀▀
                  ☽ persistent terminal sessions ☾

         ↑↓ nav · 1–9 jump · ↵ open · a add · g group · r rename · m move · x delete · q quit
 ╭─ SESSIONS ──────────────────────╮  ╭─ api ──────────── ● alive ─╮
 │ ▶ 1 ● api                   12m │  │ cwd   ~/Projects/api      │
 │   2 ● logs                   3s │  │ cmd   /usr/bin/fish       │
 │                                 │  ╰───────────────────────────╯
 │                                 │  ╭─ ▍ preview        5 lines ─╮
 │                                 │  │ ~/Projects/api master*    │
 │                                 │  │ ❯                         │
 ╰─────────────────────────────────╯  ╰───────────────────────────╯
 2 sessions · 2 alive
```

## Build

```bash
cargo build --release
# binary: target/release/cygnus
```

Requires Rust (stable) and a Unix system (Linux/macOS).

## Use

```bash
cygnus                 # open the session list
cygnus new api         # create a named session
cygnus ls              # list sessions
cygnus attach api      # attach directly to a session
cygnus kill api        # kill a session
cygnus stop            # stop the daemon (kills all its sessions)
```

The daemon starts on first use. Sessions survive client exit — quit the list
with `q`, come back later, and they're still running. `cygnus stop` (or a
reboot) ends them.

### Keys

| Context | Key | Action |
| --- | --- | --- |
| list | `↑` `↓` / `j` `k` | move |
| list | `1`–`9` | jump to that row |
| list | `↵` | open a floating popup; collapse or expand a group |
| list | `a` | new session |
| list | `g` | new group |
| list | `r` | rename session or group |
| list | `m` | move mode: `↑` `↓` reorders, `↵` or `Esc` finishes |
| list | `x` | delete session or group (a group must be empty) |
| list | `z` | collapse all groups |
| list | `q` | quit (sessions keep running) |
| popup | `Esc` / `Ctrl-]` | close (instant; the session keeps running) |
| popup (vim, less) | `Ctrl-]` | close; `Esc` goes to the program |

`Esc` closes the popup while the session is on its normal screen. Full-screen
programs (vim, less, fzf) switch to the alternate screen, so there `Esc` is
passed through to the program and `Ctrl-]` remains the way out. Both are single
bytes — no tmux-style Escape timeout.

## Groups & order

The list is a client-side tree of sessions and groups. Press `g` to create a
group, `r` to rename a session or group, and `↵` on a group to collapse or
expand it. `x` deletes the selected item; deleting a non-empty group is
refused, so move its sessions out first.

Groups and ordering are UI organization only — sessions still live in the
daemon, and rearranging the list never restarts or reattaches them. The layout
is saved on the client at `~/.local/state/cygnus/ui.json` (or
`$XDG_STATE_HOME/cygnus/ui.json` when that variable is set).

Press `m` to enter move mode, then `↑`/`↓` to reorder the selected item; `↵` or
`Esc` finishes. Moving a session past the boundary of an expanded group puts it
into — or out of — that group, so reordering also regroups. Collapse state is
part of the saved layout; `z` collapses all groups. Sessions created by the CLI
appear at the end of the list.

## How it works

```
cygnus (client)  ──unix socket──  cygnus --daemon
                                 ├── session 1: pty + shell
                                 ├── session 2: pty + shell
                                 └── ...
```

- One binary. `cygnus --daemon` runs the server; the client auto-spawns it
  detached (`setsid`, stdio on `/dev/null`) and talks to it over
  `$XDG_RUNTIME_DIR/cygnus.sock` (or `/tmp/cygnus-$UID.sock`).
- Each session owns a pty and a shell, plus a `vt100` screen model. The daemon
  always drains the pty, even with no client attached, so a chatty program
  never blocks — and output produced while detached is parsed into the screen
  instead of being thrown away.
- While nobody is attached the daemon answers the terminal capability queries
  a program sends before drawing (DA1, CPR, XTVERSION, OSC 10/11, kitty
  keyboard) — a bare pty is not a terminal, and fish, for example, waits
  forever without those replies.
- Opening a session draws the daemon's screen (styles + cursor) inside a
  centered popup over the list; a local `vt100` parser keeps it current, keys
  go to the pty, and the popup client answers the session's queries itself.
  The full-screen `cygnus attach` relies on the real terminal for those.
- The session list asks the daemon for each screen's last lines, so the preview
  pane is live without a second connection.
- The list is a small [crossterm](https://crates.io/crates/crossterm) UI; the
  daemon uses [portable-pty](https://crates.io/crates/portable-pty).
- Groups and order are client-side only: the client keeps a tree of groups and
  session ids, persists it to `ui.json`, and reconciles it with the daemon's
  session list, appending new sessions at the end.
- Frames are length-prefixed (`tag:u8`, `len:u32`, payload); JSON for control,
  raw bytes for terminal data.

## Limitations (v1)

- No scrollback browsing yet: the daemon keeps 2000 lines, but the UI only
  shows/repaints the current screen.
- One attached client per session.
- Sessions die with the daemon; `cygnus stop` kills them all.
- Unix only.

## Layout

```
src/
  main.rs      entry + CLI dispatch
  proto.rs     frame format, request/response types, socket path
  daemon.rs    pty sessions, relay, unix-socket server
  client.rs    session list UI, attach loop, CLI verbs
```
