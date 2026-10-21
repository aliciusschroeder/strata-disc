# Changelog

## Unreleased

### Added

- `--bench-delete DIR [FILES]` (with `--threads N` and `--like SRC`) times deleting a node_modules-like folder with std, the 1.1 way and the current way.
- Cleanup progress names how many more items are being deleted along with the one shown.
- Crash dumps & error reports covers WSL's crash dumps (`%TEMP%\wsl-crashes`), crash dumps of Windows services and per-user error reports (previously under Temporary files).

### Fixed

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

[1.1.0]: https://github.com/aliciusschroeder/strata-disc/compare/v1.0.0...v1.1.0
[1.0.0]: https://github.com/aliciusschroeder/strata-disc/releases/tag/v1.0.0
