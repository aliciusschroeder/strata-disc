# Changelog

## Unreleased

### Changed

- Treemap: folders are drawn as boxes with a header (name, size), files as flat tiles in a calmer palette for both themes, and items too small to read are grouped into a dotted "+N more" tile. A folder that is most of its box shares that box's header ("Program Files (x86) › Steam › steamapps"), so a chain of them costs one line. Free and unaccounted space are hatched. Age colors step in lightness in both themes.
- Treemap: Levels (1 to 4, or All) sets how many folder levels deep the map goes; all but the deepest are boxes with a header. A folder that is nearly all of its box costs no level, so Steam › steamapps › common still opens down to the games. A header over the map holds Up, the location with its size and file count, Color and Levels.
- Treemap hover card: what a block mostly holds, its size and share of the location, a composition bar, files, age, cleanup safety, and what a click or the wheel does there. The selection and the item pointed at in the tree or sidebar get a ring, also inside a folder tile, and a name pill where their name is not on the map already.
- Treemap legend: each color shows its share in one row, the smallest under "+N more" (every file type, with the Types tab's exact shares); hover a chip to show only that color, click to pin it, Esc clears. In the Type coloring both light every block holding that type, and blocks mostly of another type show at half strength with an edge in its color. A type filter shows as "Showing …" in the other colorings.
- Treemap search keeps blocks lit that hold a match, and a type picked in the Types tab or the legend lights every block holding files of that type. A folder's type or age color follows most of the bytes in it, counted through all its subfolders; age no longer follows its newest file.

### Added

- Cleanup coloring: paths excluded from insights, and everything below them (also a folder scan inside one), get their own color close to "Not flagged", with a legend chip. Folder tiles holding several cleanup classes show each class where its subfolders are, or as stacked bands where that would hide one, as "+N more" tiles do.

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
