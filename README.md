# ZMC

A two-panel file manager with the look, keys and dialogs of
[GNU Midnight Commander](https://midnight-commander.org/), built on the engines of the
[Zed](https://zed.dev/) editor: a GPU-rendered window, Zed's text editor, syntax
highlighting, and a real terminal emulator.

MC maintainers closed the request to turn mcedit into an IDE as *wontfix* ("mcedit is a
simple text editor not IDE", [MC #2683](https://github.com/MidnightCommander/mc/issues/2683)).
ZMC aims to become that IDE: Midnight Commander's two-panel workflow and keyboard contract
on top of a modern editor, with Claude Code working alongside. It is not there yet.

![Two panels](doc/screenshots/panels.png)

## Support ZMC

ZMC is free software made by one person. If you would like it to go on, you can support the
work [on Patreon](https://www.patreon.com/mustafirus): it buys time to keep building it.

## Status

**Under active development: a preview, not yet a tool for daily use.** ZMC is published so
you can look at it and try it out. What that means in practice:

- Expect bugs, including ones that crash the window or lose unsaved work.
- It is a file manager: copy, move and delete act on real files. Try it on data you can afford
  to lose.
- Keys, behavior and features change from one version to the next without notice.
- Settings, history and session files change format without migration; an update may reset
  them.
- Releases are not compatible with each other: all parts of ZMC, including the helper process
  on remote hosts, must come from the same build.
- There is no support: issues and pull requests are not accepted. This repository is a
  read-only mirror of releases; development happens elsewhere.
- The documentation lags behind the code.

It runs on Linux (X11 and Wayland); it is built and tested on Debian 13, amd64. macOS is
not tested, and Windows is out of scope.

## What you will get

This is what ZMC is built to be once it is finished. All of it is there to try today, none of
it is finished yet.

**Midnight Commander, as your fingers remember it.**
Two panels, the MC menus, dialogs and colors, and MC's default key map: F3 to view,
F4 to edit, F5 to copy, Ctl-o for the shell, Ins to mark. Labels and dialog layouts are
taken from the MC sources, not from memory.

**Not limited by a terminal.**
Its own window rendered on the GPU. F3 shows images as pictures and Markdown rendered, with
headings, tables and working links. Every key combination reaches the program; truecolor,
proper fonts, the mouse and the system clipboard come with the window, and files can still
be opened in desktop applications.

**Zed's editor in place of mcedit.**
F4 opens the file in Zed's editor with tree-sitter highlighting in MC colors and the
mcedit keys. Code navigation (go to definition, references, type under cursor)
comes from lscode, a single index-based language server for all languages; lscode is a
separate project and will be published later.

**A real terminal.**
The shell under the panels is a full terminal emulator: `htop`, `vim` and `less` work in it.
Commands run from the panels keep their output, and finished runs stay listed.

**File operations you can trust.**
Copy and Move follow `cp` and `mv` from GNU coreutils for what happens to your data
(hard links, symlinks, sparse files, read-only targets, interrupted transfers), and MC for
the questions they ask you. The same engine works locally, inside archives and over SFTP.

![Copy dialog](doc/screenshots/copy.png)

**Remote hosts, as if you were sitting there.**
Like `ssh` + `mc`, but graphical. The window connects over SSH and installs a small helper
process on the host by itself. Panels, operations and terminals run there, and the work
survives a dropped connection or a closed window.

**A valise for each job.**
History, hotlist, projects and user commands live in a *valise*, one per job: a project,
server administration, fixing your own machine. Switch the valise, and the traces of the
other jobs are gone from view.

**Scriptable.**
`zmc-cmd` and a Python module drive a running window: navigate panels, open files, run
commands. Your own scripts become commands and menu items.

**Claude Code alongside.**
Projects and their Claude Code chats are a key away. Chats run as ordinary terminals on the
host you work on, marked files go to the agent as `@path` mentions, and edits made by the
agent show up in open files.

![Editor](doc/screenshots/editor.png)

## Install

Prebuilt Debian packages (amd64) are attached to the
[releases](https://github.com/zmc-project/zmc/releases):

```sh
sudo apt install ./zmc_*.deb
```

## Building from source

ZMC depends on Zed's crates pinned to one commit. All dependencies are downloaded into
`vendor/` once, and after that the build works offline.

Requirements: Linux, git, network access for the first step,
[rustup](https://rustup.rs/) (the toolchain version comes from `rust-toolchain.toml`), and
the packages below (Debian / Ubuntu names):

```sh
sudo apt install clang cmake pkg-config libfontconfig-dev libfreetype-dev \
  libwayland-dev libx11-xcb-dev libxkbcommon-x11-dev libzstd-dev
```

Build and run:

```sh
git clone https://github.com/zmc-project/zmc && cd zmc
script/fetch-deps.sh      # downloads Zed and all other dependencies into vendor/
cargo build --release -p zmc -p zmc_cmd -p zmc_opsbox
./target/release/zmc
```

ZMC consists of several binaries that must come from the same build: `zmc` (the
window), `zmc-opsbox` (the helper process) and `zmc-cmd`; build them with one command, as
above. Working on remote hosts needs the system OpenSSH client (`ssh`, 8.4 or newer) and the
static `zmc-opsbox` for each host architecture: `script/build-opsbox.sh --release x86_64 aarch64`.

## Documentation

The documents are in Ukrainian; the user interface itself is English only.

- [doc/PRD-zmc.md](doc/PRD-zmc.md): the requirements, what ZMC does and why. It refers to
  internal documents that are not published here.
- [doc/SPEC-zmc-cmd-toolkit.md](doc/SPEC-zmc-cmd-toolkit.md): `zmc-cmd` and the Python
  module for scripts.
- [doc/COMPATIBILITY.md](doc/COMPATIBILITY.md): what ZMC needs from the machine, and what is
  limited on older systems.

## How it is made

ZMC is built on the engines of Zed: GPUI, the text editor and the terminal. Thanks to the Zed
team for making them open: without them ZMC would not exist.

ZMC is not a fork of Zed. This repository holds only ZMC's own crates; Zed is a git
dependency on the original repository, pinned to a commit, with a few small patches in
`patches/`. ZMC does not use Zed's workspace, account, telemetry or settings, and never
touches `~/.config/zed`.

Thanks to the Midnight Commander developers: for three decades they have refined the
two-panel workflow and the keyboard model that ZMC follows.

ZMC contains no code from Midnight Commander. It is a new implementation in Rust: what it
takes from MC is the behavior, the ideas and the look, read off the MC 4.8.33 sources, and
for copy and move semantics, off GNU coreutils 9.9. None of MC's tested code runs inside
ZMC, so its maturity does not carry over. The only files taken from MC as they are are its
file type rules and their helper scripts (`mc.ext.ini`, `ext.d/`) and the panel file
highlighting rules (`filehighlight.ini`).

The code is written with [Claude Code](https://claude.com/claude-code); the design and the
decisions are the author's.

## License

ZMC is free software, licensed under the
[GNU General Public License v3.0 or later](LICENSE), the same license as Midnight Commander
and Zed's editor.
