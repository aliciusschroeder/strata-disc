# Changelog

## [Unreleased]

## [1.4.0] - 2026-12-28

### Added

- Disk images: a VHDX or VMDK file opens in a tab that shows the files and folders on the virtual disk, read in place: nothing is mounted, no administrator rights are needed and the file is never written. Read are VHDX (fixed, dynamic, differencing disks with their parents such as Hyper-V checkpoints, and images whose log was left behind) and VMDK (monolithic and split sparse, flat, stream-optimized, snapshots with their parents), with a GPT, an MBR or no partition table, holding NTFS or ext2/3/4 volumes. Several volumes show as one folder each; partitions that are not read (EFI, swap, BitLocker and others) are listed with their size. Nothing in an image tab can be opened, deleted or cleaned, and insights only list what is there. The disk of a running WSL distro is scanned from inside the distro; an image a running virtual machine holds open says so. An image opens from Explorer's menu, dropped on the window, from the command line, or with "Look inside this disk image" on a `.vhdx` or `.vmdk` file in a scanned tree.
- Explorer's right-click menu: Settings › Explorer adds "Analyze with Strata" to folders, to the background of an open folder, to drives and to virtual disk files (`.vhdx`, `.avhdx`, `.vmdk`) (`--register-shell` and `--unregister-shell` do the same from a script). The entries are written for the current user, without administrator rights. Windows 11 lists them under "Show more options", which Shift + right-click opens directly. When the program is moved, renamed or replaced by a newer download, the entries follow it the next time it starts; entries of another copy that still exists are left alone, and Settings offers to take them over.
- Strata runs as one window per user: a start while it is running hands its folders, drives and disk images to that window, which opens each as a tab and comes to the front, also from minimized. Several folders selected in Explorer become several tabs; at most three scan at a time and a tab that waits says so. `--demo` stays a window of its own.
- A drive named on the command line or sent from Explorer (`C:\`) opens the drive's own tab and is scanned as a drive (raw MFT when elevated, WSL disks, history) instead of a folder tab.
- Folder, drive and system reports describe the reported folder itself, also inside a location Strata knows, and every folder it cannot identify in more detail: file name patterns with digits, GUIDs, long hex strings and user names replaced (`Trace-#-#.etl`) and their count, bytes and size range, bytes and files per age group, smallest, median and largest file, neighbouring folders, and files that mark a tool or project. Only patterns of at least three files are listed; the others are counted.
- The diagnostics export says how each scan went: whether it is done, running, failed (with the error) or was not started; the step and error code that made an NTFS drive be walked instead of read from its MFT; the folders that could not be opened, counted per error code with up to three example paths each, also inside WSL; MFT records and names that could not be used; the time per phase; and the last history snapshot that could not be saved. The file has a `schema` number.
- Folder, drive and system reports say how the duplicate search came to its result: whether it is done, its duration, the files and folders compared and left out per reason (too small, online-only, system folder, unreadable, over the file limit and so on), the files sampled and read in full on Windows and in each distro, the read budget and the groups it left unconfirmed, and the confirmed and likely sets. A folder report also says why the files of that folder were left out. Counts and sizes only.
- The diagnostics file tells what goes on inside WSL. Per distro: release, kernel, filesystem, mounts, number of home folders, whether Docker, systemd and the fstrim timer are there, the helper's version, and the scan's state, error, duration and unreadable folders; for the last scan, rescan, delete and hash call the exit code, the last 20 lines of error output, who ended it (watchdog or user) and how many files got no answer, with the latest failed call kept beside a later one that worked. Once per PC: the answer of `wsl.exe --version`, and whether `docker system df` worked, is not installed, timed out or failed, with its error text.
- Crash reports: an internal error, a window that cannot be created and a run that ended without closing (a crash in a driver, a kill) each leave a `strata-crash-<date>.json` in `%LOCALAPPDATA%\Strata`: the message, where in the source, the backtrace, the version, the Windows build, and what was running and happened before. Nothing is sent. The next start offers the report once, with "Show report" and "Dismiss". User names and account SIDs are replaced as in the other reports, also inside the message. Releases come with their debug symbols, which `tools/symbolize.py` resolves a report's backtrace with.
- `--crash-test=WHERE` forces an internal error, to see a report.
- WSLg's debug traces are recognized: the Temporary files card lists the Remote Desktop client traces in `%TEMP%\DiagOutputDir\RdClientAutoTrace`, of which every WSL start leaves about 10 MB behind. Cleaning leaves the newest one, which a running client still writes; "What is this?" tells how to stop them.
- Size check: every scan of a drive compares what it counted with what Windows reports as used, before and after the scan. The diagnostics export and the reports list the signed difference for each drive in bytes and percent, how much of it reserved storage, a change of free space during the scan and orphaned files account for, the shadow copies, the number of unreadable folders, and what is left without a cause (`size_check`). A figure that could not be read is `null` and named with the reason.
- When a scan counts clearly too much (more than 256 MB and more than 1% of the used space, the limits "Unaccounted space" has), the status bar says so, with the possible causes on hover.
- Windows Update downloads: cumulative updates that are already installed are listed on their own ("Installed update 26100.9711", with its KB numbers), told by comparing their build with the running Windows. An unpacked one that waits to be installed is kept when the download folder is cleaned.
- The cleanup history records how commands ended: finished or failed with the exit code or PowerShell's error, and when. A window closed before a command was done leaves its outcome unknown, as does closing Strata first and an app opened by a link (Steam).
- What commands freed is measured. The places a cleanup's commands work on are sized right before they start; once every command on a place has ended, Strata scans it again by itself (after any scan, rescan or cleanup running on that drive), and the cleanup dialog, a toast and the history show the size before and after. Commands sharing a place share one result. Space freed inside a WSL distro or Docker's data disk is listed apart from space given back to Windows, along with Docker's reclaimable data and the drive's free space around the commands. After a compaction only the disk file is read, so the distro stays stopped.
- The history keeps why each item was in a cleanup: its insight, safety level, the rule that found it, and whether it was suggested or ticked by you (in the row's hover and the diagnostics file).
- A file that could not be deleted because it is in use names the programs that hold it, in the cleanup dialog and the history.

### Changed

- A start that names a folder, drive or disk image always asks for administrator rights when no Strata is running, whatever the setting or an earlier refusal; a plain start follows them as before. Starts that come together ask once.
- "Restart as administrator" reopens the tabs that were scanned in the elevated window, with folders on mapped network drives given by their share, which the elevated window can reach.
- Paths on the command line are completed against the folder Strata was started from.
- The rescan offer after a cleanup's commands appears only where Strata cannot tell by itself that they are done. The totals of the cleanup history include what commands freed.
- A folder tab on a drive that is scanned already is taken from the drive's tree instead of being walked. With administrator rights, a folder on an NTFS drive (from Explorer's menu, the command line or Scan a folder) scans the whole drive from its MFT first and is taken from it, which is much faster than walking the folder; the folder's tab shows the drive's progress meanwhile, and cancelling it lets the drive's scan go on. F5 on such a folder scans the drive again. A folder the drive's scan does not find, and folders elsewhere, are walked as before.
- Reports no longer name single files as the examples per flag and the largest match of a rule: they give a file as its folder and extension (`C:\Users\<user1>\OneDrive\*.pdf`). The report's `schema` is 2.
- The setting that replaces user names and account SIDs in reports, on by default, now covers the diagnostics export and crash reports too: paths, cleanup runs, exclusions and error texts.
- When the helper does not start inside WSL, a delete names the reason the distro gave (no `mktemp`, `/tmp` full or mounted `noexec`, a WSL error) instead of guessing at it, and a scan that failed in wsl.exe itself shows its message.

### Fixed

- A folder tab opened on the Windows folder or a folder inside it (`C:\Windows\SoftwareDistribution`) shows the insights a scan of the drive finds there; it showed none.
- An internal error in the insights, the search, the treemap or the figures of the Details and Types tabs ended Strata without a word. It now ends that work only, and Strata says so.
- A scan or duplicate search that hit an internal error left its drive on "Scanning" or busy for good, with F5 ignored. The scan now ends as failed, with the reason, and F5 scans again.
- Without a working OpenGL driver Strata did not start and said nothing. A message box now gives the reason and the report's path.
- F5 used the free space a drive had when Strata started, so after a large download or delete "Free space", "Unaccounted space", the drive's tab and the growth card were wrong until a restart. Size and free space are read again with every scan.
- When a drive's free space could not be read after a cleanup or a rescan of single items, it was taken as 0; the last known value stays now.
- The exports gave a scanned folder a size and free space of 0; both are `null` now.
- A drive passed in quotes (`strata "C:\"`, as Explorer writes it) was read as `C:"` and not found.
- Deleting from a folder opened by a path with 8.3 short names (`C:\Users\RUNNER~1\…`, as `%TEMP%` often is) was refused with "it was moved, or a folder on the way was replaced by a link". Short names are now looked up before the paths are compared; links are still not followed.
- With many folder tabs, the tab on screen no longer runs under the search box: the tabs before it move into the "…" menu.

## [1.3.0] - 2026-12-28

### Added

- The address bar can be edited: a click in the empty space after the path, or Ctrl+L, shows the whole path as text to copy or change. Enter or leaving the field goes to the path typed (a folder or file in this or another scanned drive; a path without a drive is taken from the drive shown), Esc puts it back. Ctrl+L does nothing while a dialog is open.
- Tree table: Settings › Tree can fold folders smaller than a size, and the files of a folder holding more than a number of them, into one row per folder, "N items" with their total size, file count and newest date. It sorts among the other rows by the column sorted on (last by name) and opens like a folder; selecting something inside, from the treemap, search or an insight, opens it. Both are off by default.

### Changed

- The address bar shows the path of the selection: a click in the tree or a double-click on the treemap changes it, and a click on one of its folders selects that folder in the tree and zooms the treemap to it. After Back, Forward, Up or a zoom it shows where the treemap is, until the selection changes.
- Installers have an insight category of their own: setup programs and packages in Downloads (.exe, .msi, .msix and the like) are listed on an "Installers in Downloads" card, and the Downloads card lists only archives and disk images. Disk images no longer count as installers.

### Fixed

- Unreal Engine's shared derived data caches are recognized under Game engine caches: `%LOCALAPPDATA%\UnrealEngine\Common\DerivedDataCache` and the Zen server's store of UE 5.4 and later (`Common\Zen\Data`), together often tens of GB, as are an installed engine's intermediate files (`%LOCALAPPDATA%\UnrealEngine\5.x\Intermediate`) and `Engine\Intermediate` and `Engine\DerivedDataCache` of an engine built from source. Installed engines, which ship libraries in Intermediate, are left alone.
- Unreal Engine versions installed through the Epic Games Launcher (`Program Files\Epic Games\UE_5.x`) have a card of their own instead of being listed as installed games.
- Unreal Engine's file types count as data (`.uasset`, `.umap`, `.uexp`, `.ubulk`, `.ucas`, `.utoc`, `.udd`, `.ddp`) and precompiled headers (`.pch`) as programs & libraries, instead of Other.

## [1.2.0] - 2026-10-21

### Added

- Settings › Diagnostics: export the diagnostics file, open the cleanup history or the data folder, and see the last cleanup, also before anything was cleaned.
- The diagnostics file tells Windows 11 from Windows 10 and lists each volume's scan time, files and nodes.
- Rescan just the selected items (Shift+F5, right-click › Rescan). A folder, a file, a WSL disk file or a place inside WSL is scanned again and spliced into the tree. A toast shows the change, e.g. "docker_data.vhdx: 64.3 GB → 29.7 GB (−34.6 GB)". The growth card follows; no history snapshot is written.
- Folders a rescan cannot read keep their sizes from the last scan, and no rescan runs alongside a cleanup on the same drive.
- Insight cards have a "Rescan these N locations" link. When WSL items have cards of their own, it also takes the same card's places on the other side.
- After cleaning commands or a WSL disk compaction, the cleanup dialog offers to rescan the places they work on. Closed without it, the offer stays in the status bar.
- Rescanning Docker's data disk reads Docker's figures again; the toast tells what a prune freed inside the disk.
- Demo mode: a rescan shows what disk compaction, DISM's component cleanup, `uv cache prune` and `conda clean` would have freed, and the cleanup dialog offers it after those commands only.
- Folder, drive and system reports (right-click menu, drive tab menu, Settings › Diagnostics), saved to `%LOCALAPPDATA%\Strata`. Each is a JSON inventory of file types per extension, the rules that matched, and the large folders and frequent folder names Strata cannot identify yet, to help it recognize more. User names and account SIDs in paths are replaced unless turned off.
- Insight cards: Ctrl+click and Shift+click select several items, and the right-click menu excludes all selected ones from insights at once (also for a multi-selection in the tree), or all the rows you ticked (not the analysis' default ticks); Esc clears the selection. The exclusion list in Settings scrolls and keeps Remove in reach for long paths.
- Duplicate folders card: folders whose whole contents are identical, confirmed by the hashes of every file, with model repos stored on both Windows and WSL. Their files are not listed again under Duplicate files.
- Duplicates show every copy: in the row hover, in the treemap hover (also for a file inside a duplicate folder), in the Details tab and in the clean dialog with its path (whole in the hover), size, date and drive or distro. The clean dialog ticks copies one by one, so 1 or 2 of 3 can go; the copy kept by default is marked, copies inside a duplicate folder or not deletable from there are listed without a tick, and a plan that would leave no copy of a set (every copy ticked or inside a ticked folder) does not run.
- `--bench-delete DIR [FILES]` (with `--threads N` and `--like SRC`) times deleting a node_modules-like folder with std, the 1.1 way and the current way.
- Cleanup progress names how many more items are being deleted along with the one shown.
- Demo machine: the thesis recording also has a copy synced by OneDrive, the one cleaning keeps, marked synced in the row hover and the clean dialog.
- Crash dumps & error reports covers WSL's crash dumps (`%TEMP%\wsl-crashes`), crash dumps of Windows services and per-user error reports (previously under Temporary files).
- Cleanup coloring: paths excluded from insights, and everything below them (also a folder scan inside one), get their own color close to "Not flagged", with a legend chip. Folder tiles holding several cleanup classes show each class where its subfolders are, or as stacked bands where that would hide one, as "+N more" tiles do.

### Changed

- Treemap: folders are drawn as boxes with a header (name, size), files as flat tiles in a calmer palette for both themes, and items too small to read are grouped into a dotted "+N more" tile. A folder that is most of its box shares that box's header ("Program Files (x86) › Steam › steamapps"), so a chain of them costs one line. Free and unaccounted space are hatched. Age colors step in lightness in both themes.
- Treemap: Levels (1 to 4, or All) sets how many folder levels deep the map goes; all but the deepest are boxes with a header. A folder that is nearly all of its box costs no level, so Steam › steamapps › common still opens down to the games. A header over the map holds Up, the location with its size and file count, Color and Levels.
- Treemap hover card: what a block mostly holds, its size and share of the location, a composition bar, files, age, cleanup safety, and what a click or the wheel does there. The selection and the item pointed at in the tree or sidebar get a ring, also inside a folder tile, and a name pill where their name is not on the map already.
- Treemap legend: each color shows its share in one row, the smallest under "+N more" (every file type, with the Types tab's exact shares); hover a chip to show only that color, click to pin it, Esc clears. In the Type coloring both light every block holding that type, and blocks mostly of another type show at half strength with an edge in its color. A type filter shows as "Showing …" in the other colorings.
- Treemap search keeps blocks lit that hold a match, and a type picked in the Types tab or the legend lights every block holding files of that type. A folder's type or age color follows most of the bytes in it, counted through all its subfolders; age no longer follows its newest file.
- One duplicate item per file or folder, naming the places of its copies ("3 copies · ISOs, Ubuntu-24.04 isos, Downloads") instead of one item per extra copy. The insight size threshold weighs each by what cleaning it frees, small ones together as on every card.
- Card summaries in a folder scope list only the item names that fit whole, with a count of the rest. Duplicate cards there count the copies in the folder ("3 copies here, 1 kept"), size each item by the copies deleted there (a copy kept there still shows: "1 copy here, kept"), and Clean selected ticks only those; a file whose copies there are all inside duplicate folders is left to the Duplicate folders card.
- Copies of a duplicate hard linked elsewhere, which free nothing, are never ticked by default.
- Ctrl+click on a selected row clears its highlight, as in Explorer, and Del leaves that row out.
- The duplicate hash cache is written only when it changed; when full it keeps the hashes in use instead of starting over.

### Fixed

- Excluding an item from insights hides it in every card: Largest files, cold data, Downloads, model caches, toolchains, system and WSL cards refill or drop it. A duplicate leaves when one of its copies is excluded; a copy inside an excluded folder is kept and the other copies are still offered.
- Duplicate folders as big as the folder around them (an archive extracted twice with one folder inside, plus a third copy of that folder) are counted once, and cleaning no longer empties the copy it keeps.
- A model repo that one hub holds only part of is one duplicate item, not two with the same name; a copy two sets share no longer blocks a cleanup.
- Duplicates were not shown when a cleanup ran during the first search after a scan.
- An error inside a deleted folder names the file or folder that stayed, and how many more did.
- A permanently deleted item that is still there afterwards, although the file system accepted the delete (seen under Wine), is reported as not removed instead of cleaned. A new folder or file an app makes at the same path right away does not count.
- Copy path, Copy Linux path (now also in the Details panel), Copy command and Ctrl+C reach the Windows clipboard; text copied in other programs pastes into the search box.
- "Hide insights smaller than" applies to every item of every card, special checks and duplicates included: an item below it is hidden unless the small ones on its side of the card (Windows, each WSL distro) add up to it, a card left without items is hidden, and the Insights list says how many items it hid. Good to know cards always show in full.
- Only online-only files are marked as cloud placeholders. Programs and files written through WSL (both carry extended attributes) are no longer marked and are included in duplicate search; OneDrive files and folders kept on this device show as local, and of duplicate files the synced copy is the one kept. Files a program only marked offline show an "offline attribute" pill instead.
- Scans without administrator rights look inside OneDrive and other cloud-synced folders instead of showing them empty, except folders whose listing the provider has not fetched yet.
- Growth card: a WSL distro looked inside in only one of the two scans compared is left out of the comparison, with a note and a link to look inside it, instead of showing its disk growing and shrinking by the same amount and all its folders as new.
- Growth card: what one of the two scans could not read is no longer shown as growth or a saving. The headline is the drive's used space as Windows reports it, folders only one scan could open are left out with a note, and the files directly in the drive root (hiberfil.sys, pagefile.sys) have one row instead of a "C:\" row offsetting a folder.
- Growth card: no change is listed twice (a download inside WSL is one row, not one for its folder and one for the disk file), rows inside WSL name their distro, and without a net change worth naming the headline reads "Largest changes in the last …" instead of "+0 B".
- Demo machine: a file hard-linked into several places (the uv cache's libraries in each Python environment) is one file with all its links, so a cleanup that keeps one of them no longer counts it toward the free space and the growth card.
- Insight items that share a place, such as Docker's prune and compact steps, can be ticked one by one.
- Settings scroll when the window is short; the keyboard list and the cleanup history use the window's height instead of a fixed one.
- Items that clean with the same command (old snaps, display driver packages) count it once on the card button and in the clean dialog, as the cleanup runs it once.

### Performance

- Permanent deletes empty every folder of an item in parallel, and the next item begins as the one before nears its end instead of after it; small items go together. Each file is opened once, by name inside its open folder. A stop takes effect within moments and leaves only the items under way part-deleted.

## [1.1.0] - 2026-10-21

### Added

- Insights and Types follow the selection in the tree and cover only that folder; "Whole drive" goes back. The growth card follows the same scope.
- Clean modes per item where a tool offers more than one way (prune the pnpm store or uv cache, or delete it whole); sizes, totals and the cleanup plan follow the picked mode.
- Cleanup progress with time left, and stopping a running cleanup part-way.
- Cleanup history (`%LOCALAPPDATA%\Strata\cleanups.jsonl`, the last 300 runs) with totals, details and a diagnostics export.
- Clean dialog: tick all entries at once or per insight.
- Insight cards: Select all, paging 20 items at a time, Collapse all cards.
- Setting for WSL items: separate cards per distro, tagged with the distro, or merged with the Windows items. Mixed cards get one command button per side.
- Browser cache items name their browser and profile.
- Visual Studio installer cache suggestion; its instance records are kept.
- Tree table: Collapse all in the header, expand or collapse all within a folder from its right-click menu.
- Treemap: a double-click selects the item under the pointer; mounted WSL file systems get a dashed frame and a distro tag.
- Rescans keep the view: location, selection, expanded folders, scroll position, sidebar scope, insight ticks and clean modes, and the picked search result follow by path, also into WSL. Previous insights stay up, dimmed, until the new ones are in.
- F5 rescans the demo machine.
- Link-style text buttons and a pointing-hand cursor on every clickable control.

### Fixed

- Deletes act only on what is still where the scan saw it, through its own handle; folders are removed child by child.
- WSL deletes: the helper answers every request, resolves folders without following links or mounts, and reports what a partial delete kept. Stopping before the helper starts stops at once.
- Cleanups never sweep away what an item keeps or a path excluded from insights. Large files, duplicates and cold folders get the checks of a delete by hand.
- Cleaning commands name their own location, quote placeholders once per shell, run only where their shell reaches, and unsafe ones are withheld.
- The cleanup history is never wiped on a read error, is locked across windows, and records a cleanup cut off by closing Strata.
- Unique, rescan-stable ids for orphaned WSL disks, Docker disks and per-profile cards.
- Size threshold applies to a group before it is split per side.
- Counts and totals: safety totals include items nested in a deleting folder, "of X" shows only where hard links are known, cards sort by the size they show, large files and duplicates count only inside the sidebar scope, a stopped cleanup counts the items the dialog listed.
- Clean dialog keeps its place and height while ticking and fits short windows.
- The playwright-go folder is treated as holding its driver, not browsers.

### Performance

- Children of big folders are looked up by a name index when the view is carried across a rescan.
- Kept items are sized only when a folder around them is swept.

## [1.0.0] - 2026-10-20

Initial release.

- MFT scan: when elevated, NTFS volumes are read raw with concurrent readers and a pool of record parsers. Without elevation, or on ReFS, exFAT and network shares, a parallel directory walker takes over.
- WSL: each WSL 2 distro is scanned from inside by an embedded static Linux helper and grafted into the Windows tree under its `ext4.vhdx`, together with the disk's trapped free space.
- Treemap: squarified cushion treemap rendered on worker threads, colored by file type or age.
- Tree table sortable by size, name, file count and modification time.
- Insights: ranked, hard-link-aware suggestions in 13 categories (dev artifacts, package caches, AI models, app caches, system, WSL, downloads, duplicates, cold data, growth, large files, virtual machines, games), each stating what the location is and how to clean it.
- Duplicates: size groups, sampled hashes, then full BLAKE3 within a read budget, across the WSL boundary.
- History: scan snapshots under `%LOCALAPPDATA%\Strata\history` (40 by default), compared to show what grew.
- Cleanup: Recycle Bin or permanent delete, deletes inside WSL through the helper, cleaning commands (one terminal per shell), optional WSL disk compaction with `diskpart`.
- Search with name, glob, extension, type, size, age, path and WSL/Windows filters.
- Command line: scan given folders, `--demo`, `--no-scan`, `--no-elevate`, `--bench`, `--bench-demo`.
- CI, build and release workflows.

[1.4.0]: https://github.com/aliciusschroeder/strata-disc/compare/v1.3.0...v1.4.0
[1.3.0]: https://github.com/aliciusschroeder/strata-disc/compare/v1.2.0...v1.3.0
[1.2.0]: https://github.com/aliciusschroeder/strata-disc/compare/v1.1.0...v1.2.0
[1.1.0]: https://github.com/aliciusschroeder/strata-disc/compare/v1.0.0...v1.1.0
[1.0.0]: https://github.com/aliciusschroeder/strata-disc/releases/tag/v1.0.0
