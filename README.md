# Strata

Disk space analyzer for Windows and WSL 2. Strata reads the NTFS master file table directly, scans inside WSL virtual disks, and ranks cleanup suggestions for developer machines: build artifacts, package caches, AI models, duplicates, cold data, and growth since the last scan.

Ships as one portable `strata.exe` with the WSL helper embedded. No installer.

## Features

- Scanning: elevated, NTFS volumes are read raw from the MFT with concurrent readers and a parser pool. Unelevated, and on ReFS, exFAT and network shares, a parallel directory walker (`GetFileInformationByHandleEx`) is used. It follows no links and lists cloud-synced folders (OneDrive and others), but not one whose listing the provider has not fetched yet, which opening would download.
- WSL: each WSL 2 distro is scanned from inside by a static Linux helper streamed in through `wsl.exe`. The result is grafted into the Windows tree under the distro's `ext4.vhdx`, together with the virtual disk's trapped free space.
- Disk images: a VHDX or VMDK file opens in a tab that shows the files and folders on the virtual disk. The image is read in place: nothing is mounted, no administrator rights are needed and the file is never written. Read are VHDX (fixed, dynamic, and differencing disks with their parents, such as Hyper-V checkpoints, `.avhdx`; an image that was not closed cleanly has its log applied in memory) and VMDK (monolithic and split sparse, flat, stream-optimized as in OVA exports, snapshots with their parents), with a GPT, an MBR or no partition table, holding NTFS or ext2/3/4 volumes. A disk with one such volume shows that volume's folders; with several, each is a folder ("Partition 3 · Windows (NTFS)"). Partitions that are not read (EFI, swap, BitLocker and others) are listed with their size, and each volume shows its free space. An image tab is for looking: nothing in it can be opened, deleted or cleaned, and insights only list what is there. An image a running virtual machine holds open cannot be read; the disk of a running WSL distro is scanned from inside the distro instead. Open an image from Explorer's menu, by dropping it on the window, from the command line, or with "Look inside this disk image" on a `.vhdx` or `.vmdk` file in a scanned tree.
- Treemap: rendered on worker threads. Levels (1 to 4, or All) sets how many folder levels deep the map goes; all but the deepest are boxes with a header strip (name, size), a folder that is most of its box shares that box's strip, and one that is nearly all of it costs no level. Files are flat tiles, and items too small to read are grouped into a dotted "+N more" tile. Colored by file type, age or cleanup safety, a folder by most of the bytes in it; in the cleanup coloring, paths excluded from insights get their own color, and a folder tile shows each class where its subfolders are, or as stacked bands where that would hide one. A type picked in the Types tab or the legend lights every block holding files of that type. A hover card shows what a block mostly holds, its size and share, a composition bar, file count, age and safety. Legend chips show each color's share in one row (file types as the Types tab counts them), the smallest under "+N more": hover one to show only that color (a type: every block holding it), click to pin it. Grafted WSL file systems are framed and tagged with their distro.
- Address bar: shows the path of the selection, so a click in the tree or a double-click on the treemap changes it; after Back, Forward, Up or a zoom it shows where the treemap is. A click on one of its folders goes there in the tree and the treemap. A click in the empty space after the path, or Ctrl+L, makes it a text field with the whole path to copy or edit; Enter or leaving the field goes to the path typed when it is in a scan (a path without a drive is taken from the drive shown), Esc puts it back.
- Tree table: sortable by size, name, file count and modification time. "Collapse all" keeps the path to the selection open; a folder's context menu expands or collapses everything within it. Settings › Tree can fold folders smaller than a size, and the files of a folder holding more than a number of them, into one "N items" row per folder with their total; it opens like a folder.
- Explorer: Settings › Explorer adds "Analyze with Strata" to the right-click menu of folders, of the background of an open folder, of drives and of virtual disk files (`.vhdx`, `.avhdx`, `.vmdk`), for the current user and without administrator rights. A drive opens in its drive tab, a folder or a disk image in a tab of its own. Windows 11 lists the entry under "Show more options", which Shift + right-click opens directly. The entries follow the program when it is moved or replaced by a newer download, the next time it starts.
- One window: a start while Strata is running hands its folders, drives and disk images to the open window, which shows each as a tab and comes to the front (also from minimized). Several folders selected in Explorer (it shows such entries for up to 15 items) become several tabs, scanned three at a time. With no window open, a start that names a folder, drive or disk image asks for administrator rights once, however many come together.
- Rescans keep location, selection, expanded folders, scroll position, sidebar scope and insight choices, matched by path, including inside WSL. Previous insights stay visible, dimmed, until the new ones are ready.
- Rescan one item: Shift+F5, "Rescan" in the right-click menu, an insight card's "Rescan these N locations" link or the offer after a cleanup's commands that could not be followed (a window closed early, a Steam link) scans only those places again, also inside WSL. A toast shows the effect, e.g. "docker_data.vhdx: 64.3 GB → 29.7 GB (−34.6 GB)". No history snapshot is written.
- Insights: ranked, hard-link-aware suggestions in 14 categories: dev artifacts, package caches, AI models, app caches, system, WSL, downloads, installers, duplicates, cold data, growth, large files, virtual machines, games. Each item states what the location is and how to clean it. Insights cover the selected folder or the whole drive. Where a tool offers several methods (prune the pnpm store or uv cache, or delete it), the item picks one and sizes and the cleanup plan follow. A setting shows WSL items per distro or merged with Windows items. Right-click excludes an item from insights; Ctrl+click or Shift+click several items in a card, or tick them yourself, to exclude them together. Exclusions apply to every card, and Settings lists them; a duplicate copy inside an excluded folder is kept while its other copies are still offered.
- Duplicates: size groups, then a hash of three 64 KiB samples, then a full BLAKE3 hash within a read budget. Matching works across the WSL boundary. Folders with identical contents are found by names and sizes and confirmed by the hashes of every file; they get a card of their own and their files are not listed again. Each item lists every copy (row hover, treemap hover, clean dialog), and the clean dialog picks which copies go: one stays by default, preferring one synced by OneDrive or another cloud provider (deleting it would delete it in the cloud too; it stays also when the other copies are inside duplicate folders), then one outside Downloads and Temp, on Windows rather than in WSL, the oldest. Copies that free nothing, being hard linked elsewhere, stay too; copies inside duplicate folders or not deletable from there are listed without a tick, and a plan that would leave no copy does not run. In a folder scope the cards count the copies there, size items by the copies deleted there (a set whose copy there is the one kept still shows, freeing nothing there, as the insight size threshold weighs the whole set), and Clean selected ticks only those (the other copies are listed to pick). The Details tab of a selected duplicate names its other copies, and its Clean this… ticks the copy holding the selection.
- History: scan snapshots in `%LOCALAPPDATA%\Strata\history` (40 by default), compared to show growth on the whole drive or the folder Insights cover. A drive's change is its used space as Windows reports it; folders only one of the two scans could open, and WSL contents unless both scans looked inside the distro, are not compared.
- Cleanup: a confirmed plan moves items to the Recycle Bin or deletes them (every folder of an item in parallel; the next item begins as the one before nears its end, small items together), deletes inside WSL through the helper, runs the cleaning commands some locations require, and optionally compacts affected WSL disks with `diskpart`. Runs can be stopped part-way (the items under way keep what is left of them, items not begun stay whole) and are logged to `%LOCALAPPDATA%\Strata\cleanups.jsonl` (last 300). The history also keeps how each command ended (exit code or error), what the places it works on held before and after (those are scanned again by themselves once it is done), why each item was in the cleanup, and which programs held files that could not be deleted.
- Diagnostics: Settings › Diagnostics saves a JSON file for a bug report: how each drive was scanned and why a scan failed or fell back to walking folders, what could not be read, the time per phase, how the scans, deletes and hashing inside each WSL distro went, and every logged cleanup. User names and account SIDs are replaced by default.
- Reports: the right-click menu of a folder, a drive tab's menu and Settings › Diagnostics save a JSON inventory of a folder, a drive or every scanned drive to `%LOCALAPPDATA%\Strata`, made for extending Strata's rules: file types per extension, flags, the rules and insights that matched, and the largest folders and frequent folder names nothing identifies yet, how the duplicate search came to its result (what it compared, what it left out and why, what it read), plus volumes, WSL, Docker and relocated tool caches. The folder itself and each unidentified one come with file name patterns (`Trace-#-#.etl`), ages, file sizes, neighbouring folders and files that mark a project. Sizes, folder names, file name patterns and paths only, a pattern only when at least three files share it; user names and account SIDs are replaced by default.
- Crash reports: an internal error leaves a JSON report in `%LOCALAPPDATA%\Strata` (`strata-crash-<date>.json`), and the next start offers it once. It holds the message, the place in the source, the backtrace, version, Windows build and elevation, the work in progress and the latest events (scans, analyses, cleanups, rescans). Nothing is sent; user names and account SIDs are replaced by default, as in the other reports. Where Strata can go on without the work that broke off, it does. A run that ended without closing (a crash in a driver, a hang that was ended, a kill) is noticed at the next start by the `running-*.json` it left and gets a report too, without a backtrace. A window that cannot be created is told in a message box.
- Size check: each drive scan is compared with the used space Windows reports. Missing space shows as "Unaccounted space", a surplus as a note in the status bar; diagnostics and reports list the difference with its known causes (reserved storage, changes during the scan, orphaned files).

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
| Shift+F5 | rescan only the selected items |
| Ctrl+F | search; Enter jumps to the first match |
| Ctrl+L | edit or copy the path in the address bar |
| ↑ ↓ PgUp PgDn Home End | move in the tree or search results |
| → ← | expand / collapse, go to parent |
| \* | expand all folders within the selected one |
| Enter, double-click (tree) | zoom the treemap into the folder |
| Backspace | zoom out one level |
| Alt+← Alt+→, mouse back/forward | back / forward |
| Ctrl+click, Shift+click | select several items in the tree or an insight card |
| Del, Shift+Del | move to Recycle Bin / delete permanently |
| Ctrl+C | copy the path |
| Ctrl+B | show or hide the insights panel |
| Esc | clear the search, the pinned color or the extra selected items |
| Click (treemap) | select; click again to go one level deeper |
| Double-click (treemap) | select the item under the pointer |
| Wheel (treemap) | zoom in / out |
| Right-click | Explorer, terminal, WSL shell, copy, rescan, report, delete |
| Drop a folder | scan only that folder |
| F1 | show this list |

## Command line

```
strata [PATH...] [--demo] [--no-scan] [--no-elevate] [--register-shell | --unregister-shell]
       [--crash-test=WHERE] [--bench [DRIVE]] [--bench-demo]
       [--bench-delete DIR [FILES] [--threads N] [--like SRC]]
```

| Argument | Effect |
|---|---|
| `PATH...` | scan these folders, drives and disk images (`.vhdx`, `.vmdk`) instead of all drives; a drive (`C:\`) is scanned as a drive. With Strata running, they open as tabs in its window |
| `--demo` | synthetic Windows 11 + WSL 2 developer machine, deterministic; no elevation prompt; a window of its own |
| `--no-scan` | start without scanning |
| `--no-elevate` | skip the administrator prompt |
| `--register-shell`, `--unregister-shell` | add or remove the "Analyze with Strata" entries in Explorer's right-click menu, then exit |
| `--crash-test=WHERE` | force an internal error the first time Strata gets to WHERE, to see its crash report: `scan`, `analysis`, `duplicates` or `window` (the window's thread, which ends Strata) |
| `--bench [DRIVE]` | scan fixed drives (or `DRIVE`, e.g. `C:`) and print timings to the console |
| `--bench-demo` | build the demo tree and time the insights analysis and a drive report |
| `--bench-delete DIR [FILES] [--threads N] [--like SRC]` | build a node_modules-like folder of FILES files (100,000) in DIR three times and time deleting it with std, the 1.1 way and the current way; deletes only what it built. `--threads` sets the delete threads (two per core, at most 32); `--like SRC` copies the shape of a real folder (names and nesting, sizes capped at 64 KB) instead |

On start, Strata asks to relaunch as administrator for the MFT scan. Declining is remembered; the status bar offers elevation again. A start that names a path always asks, unless Strata is running (its window keeps the rights it has) or `--no-elevate` is given. Settings live in `%LOCALAPPDATA%\Strata\settings.json`.

Strata runs once per user and logon session. A second start passes its paths to the first through a named pipe (`\\.\pipe\Strata-<user SID>-<session>`, open to that user) and exits; without paths it brings the window to the front. "Restart as administrator" in the status bar reopens the scanned tabs in the elevated window.

## Layout

| Path | Contents |
|---|---|
| `crates/core` | `strata-core`: tree, NTFS reader, directory walkers, disk image readers (VHDX, VMDK, partition tables, ext4), tree deletion, tree codec, insights and knowledge base, duplicates, history, size check, search, demo data, the scripts commands run by, start arguments and the single-instance messages |
| `crates/wslhelper` | `strata-wslhelper`: static musl binary with the commands `scan`, `info`, `hash` and `rm` |
| `crates/app` | `strata`: egui/eframe application |
| `tools/` | Wine screenshot and interaction scripts, Wine checks of the single instance and Explorer's menu entries and of crash reports, the resolver for their backtraces, NTFS test image builder, a check of the disk image readers against qemu-img and ntfs-3g |

The tree stores 48-byte nodes in one vector with children in CSR form, sorted by allocated size, and names in one UTF-8 arena. The WSL helper sends its scan as a compact binary stream (`core/src/codec.rs`).

## Building

Windows is the target; the app is cross-compiled from Linux with mingw. The app embeds the WSL helper at compile time, so build the helper first:

```sh
rustup target add x86_64-unknown-linux-musl x86_64-pc-windows-gnu
sudo apt-get install musl-tools gcc-mingw-w64-x86-64

cargo build --release -p strata-wslhelper --target x86_64-unknown-linux-musl
cargo build --release -p strata --target x86_64-pc-windows-gnu
```

Output: `target/x86_64-pc-windows-gnu/release/strata.exe`. Release builds fail if the helper is older than its sources; debug builds warn. `STRATA_WSL_HELPER` overrides the helper path.

Tests and lints:

```sh
cargo fmt --all --check
cargo clippy -p strata-core -p strata-wslhelper --all-targets -- -D warnings
cargo test -p strata-core -p strata-wslhelper
```

The app's tests are built for Windows and run there or under Wine:

```sh
cargo test -p strata --target x86_64-pc-windows-gnu --no-run   # prints the test executable
wine target/x86_64-pc-windows-gnu/debug/deps/strata-<hash>.exe
bash tools/instance.sh target/x86_64-pc-windows-gnu/debug/strata.exe   # single instance and Explorer's menu entries, end to end
bash tools/crash.sh target/x86_64-pc-windows-gnu/debug/strata.exe      # crash reports, end to end
```

A crash report's backtrace is resolved with the symbols of its release (`strata-<version>-windows-x64.debug.gz`):

```sh
python3 tools/symbolize.py strata-crash-<date>.json strata-<version>-windows-x64.debug.gz
```

The disk image readers are checked against other tools' images: `tools/disk_images.sh` builds partitioned disks with NTFS and ext4 volumes, converts them with `qemu-img` into every format read, and checks that each holds the same bytes and scans to the same tree as the disk it was made from, and that the NTFS volume holds what ntfs-3g listed. It needs root (ntfs-3g mounts the volume it fills), `qemu-utils`, `ntfs-3g`, `gdisk` and `fdisk`; CI runs it.

```sh
sudo bash tools/disk_images.sh
```

Core examples (Linux):

- `ntfs_check`: compares the NTFS reader against ground truth from `tools/make_ntfs_image.py` (needs ntfs-3g and root)
- `ntfsbench`, `speedlab`: NTFS reader and stream decoding throughput
- `decode_stream`: decoding time of a saved helper stream
- `demo_insights`: insights analysis on the demo tree

## CI and releases

- `CI` (pushes to `main`, pull requests): rustfmt, clippy and tests for the Linux crates, clippy for the Windows target, tests of the app and the core on Windows.
- `Build` (manual): `strata.exe` and its SHA-256 as a workflow artifact, its debug symbols as another.
- `Release` (`v*` tags, or manual as a draft): the tag must match the workspace version in `Cargo.toml`. Publishes `strata-<version>-windows-x64.exe` and its debug symbols (`.debug.gz`) with generated release notes.
