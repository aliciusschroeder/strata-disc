# Strata

Disk space analyzer for Windows and WSL 2. Strata scans NTFS volumes by reading the master file table directly, looks inside WSL virtual disks, and turns the result into ranked cleanup suggestions for a developer machine: build artifacts, package caches, AI models, duplicates, cold data, and what grew since the last scan.

One portable `strata.exe`, no installer. The Linux helper that scans WSL distros is embedded in the executable.

## Features

- MFT scan: when elevated, NTFS volumes are read raw, with several concurrent readers and a pool of record parsers. Without elevation, or on ReFS, exFAT and network shares, a parallel directory walker using `GetFileInformationByHandleEx` takes over.
- WSL: each WSL 2 distro is scanned from inside by a static Linux helper streamed in through `wsl.exe`. The result is grafted into the Windows tree under the distro's `ext4.vhdx`, together with the virtual disk's trapped free space.
- Treemap: squarified cushion treemap, rendered on worker threads. Color by file type, age or cleanup safety. A click selects and goes one level deeper on each further click; a double-click selects the item under the pointer. A grafted WSL file system gets a dashed frame and a tag with its distro, also around the whole picture when zoomed inside it.
- Tree table: sortable by size, name, file count and modification time. "Collapse all" in its header closes every folder except the way to the selection and to the treemap's location; a folder's right-click menu expands or collapses everything within it (nearest levels first, up to 5,000 folders and a list of 100,000 rows).
- Rescans keep the view: location, selection (its nearest folder when it is gone), expanded folders, the rows in view, the sidebar scope, ticks and clean modes of insight items and the picked search result follow by path, also into WSL once the distro is grafted again; the previous insights stay up, dimmed, until the new ones are in.
- Insights: ranked, explained, hard-link-aware suggestions in 13 categories: dev artifacts, package caches, AI models, app caches, system, WSL, downloads, duplicates, cold data, growth, large files, virtual machines, games. Each suggestion states what the location is and how to clean it; browser cache items name their browser and profile. Insights and Types follow the selection in the tree and cover only that folder, with "Whole drive" going back. Cards tick items one by one or all at once, list 8 items and "Show next 20" or all. A setting puts WSL items in separate cards per distro (tagged with the distro) or together with the Windows items. Where a tool offers more than one way (prune the pnpm store or uv cache, or delete it whole), the chip under the item picks how; sizes, totals and the cleanup plan follow it.
- Duplicates: size groups, then a hash of three 64 KiB samples, then a full BLAKE3 hash within a read budget. Matching works across the WSL boundary, so model weights downloaded both on Windows and inside Linux are found.
- History: scan snapshots are kept under `%LOCALAPPDATA%\Strata\history` (40 by default) and compared to show what grew, on the whole drive or inside the folder Insights cover.
- Cleanup: a confirmed plan moves items to the Recycle Bin or deletes them permanently, deletes inside WSL through the helper, runs the cleaning commands some locations require (one terminal per shell), and optionally compacts the affected WSL disks with `diskpart` afterwards. The dialog ticks entries all at once or per insight, shows progress while it runs and can be stopped part-way; every run is kept in a cleanup history (`%LOCALAPPDATA%\Strata\cleanups.jsonl`, the last 300) with what went where and how long it took, and can be exported as a diagnostics file.

## Search

Space-separated terms; all must match.

| Term | Matches |
|---|---|
| `foo` | name contains "foo" (case-insensitive) |
| `*.mp4`, `a*b` | glob on the name |
| `ext:mp4,mkv` | extension |
| `type:video` | category: video, image, audio, archive, installer, disk, model, code, binary, document, data, database, log, font |
| `>1gb`, `<10mb` | size on disk |
| `older:6mo` | not modified for (d, w, mo, y) |
| `newer:7d` | modified within |
| `dir:`, `file:` | only folders / only files |
| `path:foo` | full path contains "foo" |
| `linux:`, `win:` | only inside WSL disks / only Windows files |
| `-term` | excludes matches of term |

## Keyboard and mouse

| Input | Action |
|---|---|
| F5 | rescan the drive, including WSL |
| Ctrl+F | search; Enter jumps to the first match |
| ↑ ↓ PgUp PgDn Home End | move in the tree or search results |
| → ← | expand / collapse, go to parent |
| \* | expand all folders within the selected one |
| Enter, double-click (tree) | zoom the treemap into the folder |
| Backspace | zoom out one level |
| Alt+← Alt+→, mouse back/forward | back / forward |
| Ctrl+click, Shift+click | select several items |
| Del, Shift+Del | move to Recycle Bin / delete permanently |
| Ctrl+C | copy the path |
| Ctrl+B | show or hide the insights panel |
| Esc | clear the search, the type filter or the extra selected items |
| Click (treemap) | select; click again to go one level deeper |
| Double-click (treemap) | select the item under the pointer |
| Wheel (treemap) | zoom in / out |
| Right-click | Explorer, terminal, WSL shell, copy, delete |
| Drop a folder | scan only that folder |
| F1 | show this list |

## Command line

```
strata [PATH...] [--demo] [--no-scan] [--no-elevate] [--bench [DRIVE]] [--bench-demo]
```

| Argument | Effect |
|---|---|
| `PATH...` | scan these folders instead of the drives |
| `--demo` | synthetic Windows 11 + WSL 2 developer machine, deterministic; no elevation prompt |
| `--no-scan` | start without scanning |
| `--no-elevate` | skip the administrator prompt |
| `--bench [DRIVE]` | scan fixed drives (or `DRIVE`, e.g. `C:`) and print timings to the console |
| `--bench-demo` | build the demo tree and time the insights analysis |

On start, Strata asks to relaunch as administrator, which enables the MFT scan. Declining is remembered; the status bar offers elevation again. Settings live in `%LOCALAPPDATA%\Strata\settings.json`.

## Layout

| Path | Contents |
|---|---|
| `crates/core` | `strata-core`: tree, NTFS reader, directory walkers, tree codec, insights and knowledge base, duplicates, history, search, demo data |
| `crates/wslhelper` | `strata-wslhelper`: static musl binary with the commands `scan`, `info`, `hash` and `rm` |
| `crates/app` | `strata`: egui/eframe application |
| `tools/` | Wine screenshot and interaction scripts, NTFS test image builder |

The tree stores 48-byte nodes in one vector with children in CSR form, sorted by allocated size, and names in one UTF-8 arena. The WSL helper sends its scan as a compact binary stream (`core/src/codec.rs`).

## Building

Windows is the real target; the app is cross-compiled from Linux with mingw. The app embeds the WSL helper at compile time, so the helper is built first:

```sh
rustup target add x86_64-unknown-linux-musl x86_64-pc-windows-gnu
sudo apt-get install musl-tools gcc-mingw-w64-x86-64

cargo build --release -p strata-wslhelper --target x86_64-unknown-linux-musl
cargo build --release -p strata --target x86_64-pc-windows-gnu
```

The executable is `target/x86_64-pc-windows-gnu/release/strata.exe`. A release build fails if the helper is older than its sources; debug builds only warn. `STRATA_WSL_HELPER` overrides the helper path.

Tests and lints:

```sh
cargo fmt --all --check
cargo clippy -p strata-core -p strata-wslhelper --all-targets -- -D warnings
cargo test -p strata-core -p strata-wslhelper
```

The core examples run on Linux. `ntfs_check` compares the NTFS reader against ground truth from `tools/make_ntfs_image.py` (needs ntfs-3g and root); `ntfsbench` and `speedlab` measure the NTFS reader and stream decoding; `decode_stream` times decoding of a saved helper stream; `demo_insights` runs the analysis on the demo tree.

## CI and releases

- `CI` runs on pushes to `main` and on pull requests: rustfmt, clippy and tests for the Linux crates, and clippy for the Windows target.
- `Build` (manual) produces `strata.exe` and its SHA-256 as a workflow artifact.
- `Release` runs on `v*` tags, or manually as a draft. A tag must match the workspace version in `Cargo.toml`. It publishes `strata-<version>-windows-x64.exe` with generated release notes.
