# ZMC

A graphical (GUI) two-panel file manager for Linux with the panels, keys, menus and dialogs of
[GNU Midnight Commander](https://midnight-commander.org/), on the engines of the
[Zed](https://zed.dev/) editor.

MC is a file manager for the terminal, and it should stay what it is. ZMC does not replace it
or try to fix it. It is a different program that looks and feels alike: a place to work on a
project, with an editor, terminals, remote machines and Claude Code around the same two
panels.

**One job, one window.** ZMC is built so that a busy window does not send you to open another
one. A command is still running? F12 gives you a fresh shell. A long copy? Send it to the
background and go on. A dialog asks for something you have to look up? Go to the terminal, and
the dialog waits with everything you typed. And if you want a second window, open it: it is
there at once.

![An image in the quick view panel](doc/screenshots/quick-view-image.png)

What is different:

- **F4** opens the editor of Zed, with syntax highlighting and the mcedit keys.
- **Code navigation** in C, C++ and Rust: definitions, references, completion and renaming a
  symbol in the whole project, with [lscode](https://github.com/zmc-project/lscode).
- **F3** shows images as pictures and Markdown as a formatted document.
- **The shell under the panels** is a full terminal: `htop`, `vim` and `less` work in it.
- **A remote machine** feels like the local one, and its work goes on when the connection
  drops.
- **Claude Code** works next to the panels, in the project you are in.
- **Copy and move** treat your data as `cp` and `mv` do, and ask you what MC asks.
- **A valise** for each job keeps its own history, hotlist and projects.
- **Scripts** drive a running window through `zmc-cmd` or Python and become its commands.

More in the [screenshots](doc/screenshots/README.md) and, in Ukrainian, in the
[list of differences from MC](doc/zmc-vs-mc.md).

## Try it in five minutes

1. Download the Debian package (amd64) from the
   [releases](https://github.com/zmc-project/zmc/releases) and install it:

   ```sh
   sudo apt install ./zmc_*.deb
   ```

2. Run `zmc`. If you know MC, you can already work: F5 copies, F6 moves, Ins marks, Ctl-o
   shows the terminal, F10 quits.

3. Forgot a key? **Hold Ctl and Alt.** ZMC shows the keys of the screen you are on, in the
   panels, the editor, the viewer or the terminal. Release them, and the sheet is gone.

   ![The key sheet](doc/screenshots/keys.png)

4. Do not know the command? **Press Ctl-F9.** All commands of the screen are there by group:
   type a word, see what fits and its key, and run it with Enter.

   ![The command palette](doc/screenshots/commands.png)

Your MC stays as it is: ZMC installs next to it and neither reads nor changes its settings.
The files of ZMC are in `~/.config/zmc`, `~/.local/share/zmc` and
`~/.local/state/zmc`. If you do not like it, `sudo apt remove zmc`.

## Code navigation

Code navigation is optional. It comes from [lscode](https://github.com/zmc-project/lscode), a
separate language server that answers from an index on disk.

1. Install lscode and the indexer for your language, as
   [its README](https://github.com/zmc-project/lscode#install) says.
2. Press Alt-F9, create a project for your directory with "New project", and describe its code
   in `.lscode.json`.
3. Press Alt-R and choose Reindex. After that ZMC updates the index by itself.

In the editor, Alt-Enter goes to the definition, Alt-Sht-Enter lists the references, and
Sht-F6 renames the symbol.

## Status

**Alpha.** The author works in ZMC every day, and you are welcome to join. What to expect:

- There are bugs. ZMC copies, moves and deletes real files, so keep backups, as with any
  young program.
- Code navigation covers C, C++ and Rust only, and ZMC does not show compiler errors.
- Keys and settings may change from one version to the next, and an update may reset
  settings and history.
- Before you update, let running commands and copies finish and close the ZMC windows: the
  first window of the new version restarts the background process that runs them.
- It runs on Linux (X11 and Wayland); it is built and tested on Debian 13, amd64. macOS is
  not tested, and Windows is out of scope.
- There is no user guide yet; the key sheet and the command palette stand in for it.
- Issues will open with the beta. Until then this repository is a read-only mirror of
  releases, and pull requests are not accepted.

## Support ZMC

ZMC is free software made by one person. If you would like it to go on, you can support the
work [on Patreon](https://www.patreon.com/mustafirus): it buys time to keep building it.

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

The code is written with [Claude Code](https://claude.com/claude-code), but ZMC did not come
out of a single prompt. Its architecture, its technologies and its behavior are the author's
own idea of what such a program should be. The code has been reviewed and reworked many times
to match that idea, and it still is.

Nor is ZMC the work of one person. Most of what runs in it was written and tested by others:
the window and the editor by the Zed team, the terminal emulator by
[Alacritty](https://alacritty.org/), syntax parsing by
[Tree-sitter](https://tree-sitter.github.io/). Remote connections go through your system's
OpenSSH, and the shell is your own bash. ZMC's own part is what joins them: the panels, the
dialogs, the file operations, and the way it all works together.

## License

ZMC is free software, licensed under the
[GNU General Public License v3.0 or later](LICENSE), the same license as Midnight Commander
and Zed's editor.
