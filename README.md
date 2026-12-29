# StrataDisk

**Shows what is filling up a Windows drive — as a treemap, folder list, largest files, file types, and an exact SHA-256 duplicate finder. One small `.exe`, written in Rust without external crates.**

![Windows x64](https://img.shields.io/badge/Platform-Windows%2010%2F11%20x64-0284c7?style=flat-square)
![Pure Rust](https://img.shields.io/badge/Rust-Zero%20Crates-f97316?style=flat-square)
![Binary Size](https://img.shields.io/badge/Release%20Binary-under%201%20MB-10b981?style=flat-square)
![License](https://img.shields.io/badge/License-MIT-6366f1?style=flat-square)

![StrataDisk Squarified Treemap](docs/screenshots/treemap.png)

## Why StrataDisk?

StrataDisk uses the Win32, GDI+ and DWM APIs directly, with nothing but the Rust standard library. There is no installer, no runtime to download and no WebView. Copy the file to a Windows 10 or 11 machine and run it.

## Screenshots

### Live Search, Extension & Size Spotlighting
Type part of a file or folder name, an exact ending such as `.rs` or `.tar.gz`, `(no ext)` for extensionless files, or a size threshold such as `>10MB`, `>=500KB`, `<1.5GB`, or `<=256B`. Matching items stay bright while everything else dims, and the same query filters every other tab.

![StrataDisk Search Spotlighting](docs/screenshots/search-spotlight.png)

### Exact Duplicate Finder (SHA-256)
Reclaim wasted storage without false positives. StrataDisk groups files by exact byte size, runs a fast 8 KB head+tail fingerprint over collisions, and verifies true duplicates with native Windows CNG `SHA-256` (`bcrypt.dll`). Inspect every verified group, compare paths, reveal copies in Explorer, or send redundant copies straight to the Recycle Bin with live reclaimable-space updates.

![StrataDisk Duplicate Finder](docs/screenshots/duplicates.png)

### Sortable Folder Explorer
Inspect folder hierarchies with proportional usage bars, file/folder counts, category badges, and sortable headers (`Name`, `Size`, `Files / Dirs`, `Category`, `Modified`).

![StrataDisk Folders View](docs/screenshots/folders.png)

### Top 500 Largest Files
The largest files anywhere below the scanned folder, filterable by category (`Code`, `Media`, `Images`, `Archives`, `Binaries`, `Docs`, `Data/3D`, `System`, `Other`) or search. With a filter on, this is the top 500 of the matching files.

![StrataDisk Largest Files View](docs/screenshots/largest-files.png)

### File Types & Storage Composition
Stacked proportional storage ribbon paired with a sortable extension analytics table (`Extension`, `Category`, `Files`, `Total Size`, `Avg File Size`, `Share`). Click an extension to list its files.

![StrataDisk File Types View](docs/screenshots/file-types.png)

---

## How it works

| Layer | Implementation |
|---|---|
| **Parallel Win32 Scanner** | Up to 12 threads share one queue of folders and list them with `FindFirstFileExW` (`FindExInfoBasic`, `FIND_FIRST_EX_LARGE_FETCH`). Paths longer than 260 characters work. Junctions and symbolic links are not followed; other reparse points, such as OneDrive folders, are. |
| **Tree** | One flat `Vec<FsNode>` with child lists in a shared pool. Sizes are added up in a single backwards pass. Deleting an item updates the tree without a rescan. |
| **Squarified Treemap** | Nested squarified layout (Bruls, Huizing, van Wijk). Items too small to see share one tile. The map is drawn once and kept as a bitmap; hover and selection are painted on top. |
| **Duplicate Finder** | Three-stage verification on a background thread: exact byte-size bucketing, 4 KB head + 4 KB tail FNV-1a pre-filter, and streaming Windows CNG `SHA-256` (`bcrypt.dll`) hashing. Deleting a copy updates group counts and reclaimable totals live without rescanning. |
| **Window** | Light theme with a matching title bar, Per-Monitor V2 DPI scaling, double-buffered GDI+ drawing, and an icon and manifest generated in `build.rs`. |
| **Shell** | Drag-and-drop folder analysis (`WM_DROPFILES`), mounted drive quick-pills, native folder picker, Explorer reveal (`/select`), clipboard path copy, Recycle Bin (Windows asks first if an item can only be deleted permanently), right-click menus, and CSV/JSON export. |

## Keyboard Shortcuts

| Shortcut | Action |
|---|---|
| `1` – `5` | Switch between **Treemap**, **Folders**, **Largest Files**, **File Types**, and **Duplicates** |
| `Ctrl+F` | Focus live search (`name`, `.ext`, `(no ext)`, `>10MB`, `<500KB`) |
| `Ctrl+O` | Browse for a folder to scan |
| `Ctrl+C` | Copy selected item's full path |
| `Backspace` / `Alt+Left` | Navigate up one folder |
| `F5` | Rescan, staying in the current folder |
| `Delete` | Move selected item to the Recycle Bin, after confirmation |
| `Esc` | Clear active search or category filter |

## Command-Line Options

```powershell
StrataDisk.exe [--path <directory>] [--tab treemap|folders|largest|types|duplicates] [--search <query>]
```

`<directory>` can be relative, so `StrataDisk.exe .` scans the current folder.

Sizes are file sizes, not space on disk: compressed, sparse and cloud-only files take up less than shown.

## Build from Source

Requires Rust (`stable-x86_64-pc-windows-gnu` with MinGW64, or `msvc`) on Windows:

```powershell
git clone https://github.com/AiBilouz/StrataDisk.git
cd StrataDisk

# Run the tests
cargo test

# Build the release binary
cargo build --release
```

The executable is written to `target\release\StrataDisk.exe`.

## License

Released under the [MIT License](LICENSE).
