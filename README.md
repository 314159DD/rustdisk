<p align="center">
  <img src="brand/readme-header.png" alt="rustdisk" width="100%">
</p>

<h1 align="center">rustdisk</h1>

<p align="center">
  <b>See what fills your disk on Windows, and clear old git worktrees and build folders.</b>
</p>

<p align="center">
  <a href="https://github.com/314159DD/rustdisk/releases/latest"><img src="https://img.shields.io/badge/release-v0.1.0-8FA2FF?style=flat-square" alt="Release"></a>
  <img src="https://img.shields.io/badge/Windows-10%20%7C%2011-2B3A8C?style=flat-square" alt="Windows 10 and 11">
  <img src="https://img.shields.io/badge/exe-570%20KB-2B3A8C?style=flat-square" alt="570 KB">
  <img src="https://img.shields.io/badge/built%20with-Rust-2B3A8C?style=flat-square" alt="Built with Rust">
  <img src="https://img.shields.io/badge/runtime-none-1A1E27?style=flat-square" alt="No runtime">
  <img src="https://img.shields.io/badge/network-none-1A1E27?style=flat-square" alt="No network access">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-1A1E27?style=flat-square" alt="MIT"></a>
</p>

<p align="center">
  <a href="https://github.com/314159DD/rustdisk/releases/latest"><img src="https://img.shields.io/badge/Download-rustdisk.exe-8FA2FF?style=for-the-badge&labelColor=8FA2FF" alt="Download"></a>
</p>

---

Coding agents and parallel branches leave copies behind: a worktree per task, a `node_modules` in each, a Rust `target` folder that grows to many gigabytes. rustdisk scans a drive, shows where the space went as a tree and as a tile map, and lists every git worktree and build folder it found so you can remove the old ones in one go.

<p align="center">
  <img src="brand/screenshot-folders.png" alt="Folder tree and tile map" width="900">
</p>

## Features

- **Folder tree.** Biggest first. Click a folder to unfold it. Guide lines and a tinted background show which folder you are in.
- **Right-click menu.** Open, show in Explorer, open a terminal, copy the path, delete, properties. The full Windows menu sits one level down. Works in the tree, the tile map and both lists.
- **Tile map.** The area of a tile is its size, two levels deep. Click a tile to go into it.
- **Worktree finder.** Every linked git worktree, grouped by repository, newest commit first, with branch, last commit date and whether it has uncommitted changes.
- **Keep the newest.** One click ticks everything except the newest one, three or five. Worktrees with uncommitted changes are left out, you tick those yourself.
- **Build junk.** `node_modules`, Python venvs, Rust `target` folders and caches such as `.next`, listed with their size. Only inside projects: a folder counts when the file that can rebuild it sits next to it (`package.json`, `Cargo.toml`, a Python project file). Anything under `AppData`, `Program Files` or a dot folder in your user profile is never listed, because that is where globally installed tools live.
- **Progress you can read.** A bar with percent and time left while scanning and while deleting.
- **Small.** One native exe, nothing to install, zero network calls.

<p align="center">
  <img src="brand/screenshot-worktrees.png" alt="Worktree list with Keep 3 applied" width="900">
</p>

## Install

1. Download `rustdisk.exe` from [Releases](https://github.com/314159DD/rustdisk/releases/latest).
2. Run it and click a drive.

The exe is not signed, so Windows SmartScreen may ask once before it starts.

To scan one folder, pass it as an argument:

```
rustdisk.exe C:\code
```

## Keys

| Key | Action |
| --- | --- |
| `Up` / `Down` | Move through the tree |
| `Right` / `Enter` | Unfold a folder |
| `Enter` | Open a file |
| `Left` | Fold it, or go to the parent |
| `Backspace` | Tile map one level up |
| `Del` | Delete the selected entry |
| `Ctrl+C` | Copy the path |
| `Alt+Enter` | Windows properties |
| `Menu` / `Shift+F10` | Right-click menu |
| `F5` | Scan again |

## Deleting

- Every delete asks first and lists what goes.
- Deleted files do not go to the Recycle Bin.
- The drive root, `Windows`, `Users`, `Program Files` and `ProgramData` cannot be deleted from the app.
- Symlinks and junctions are removed as links. rustdisk never follows them, neither when scanning nor when deleting.
- After a worktree is removed, rustdisk runs `git worktree prune` on its repository. Commits made in the worktree stay in the repository.

<details>
<summary><b>Build from source</b></summary>

Needs Rust with the MSVC toolchain.

```
cargo build --release
```

The result is `target\release\rustdisk.exe`. The same build produces `rustdisk-cli.exe`, a terminal version with German texts.
</details>

<details>
<summary><b>Good to know</b></summary>

- Sizes are file sizes, not allocated clusters. Compressed and sparse files can take less room on disk than shown.
- Files under 1 MB are counted but folded into one row per folder to keep the tree small.
- Folders that Windows does not let you read are skipped and counted in the status line.
- The time left during a scan is an estimate from the used space of the drive. For a single folder the size is not known in advance, so the bar only shows activity.
- The interface is German on a German Windows and English everywhere else. Set `RUSTDISK_LANG=en` or `de` to choose.
- `git` has to be on the PATH for branch names, commit dates and the uncommitted check.
</details>

---

<p align="center">MIT licensed.</p>
