# StrataDisk

**Ultra-fast, native Windows disk space and nested squarified treemap analyzer written in pure Rust — zero external crate dependencies, ~588 KB standalone `.exe`.**

![Windows x64](https://img.shields.io/badge/Platform-Windows%2010%2F11%20x64-0284c7?style=flat-square)
![Pure Rust](https://img.shields.io/badge/Rust-Zero%20Crates-f97316?style=flat-square)
![Binary Size](https://img.shields.io/badge/Release%20Binary-~588%20KB-10b981?style=flat-square)
![License](https://img.shields.io/badge/License-MIT-6366f1?style=flat-square)

![StrataDisk Squarified Treemap](docs/screenshots/treemap.png)

## Why StrataDisk?

StrataDisk is engineered directly on the Win32, GDI+, and DWM APIs using only the Rust standard library (`std`) — no Electron, no WebView, no 200-crate dependency graph, and no external runtime DLLs. Drop it onto any Windows 10/11 machine and analyze folders or full drives in milliseconds.

## Screenshots

### Live Search & Extension Spotlighting
Type any filename or exact extension (like `.rs`, `.mp4`, or `.zip`) to dim non-matching blocks and spotlight matching files directly inside the treemap.

![StrataDisk Search Spotlighting](docs/screenshots/search-spotlight.png)

### Sortable Folder Explorer
Inspect folder hierarchies with proportional usage bars, file/folder counts, category badges, and sortable headers (`Name`, `Size`, `Files / Dirs`, `Category`, `Modified`).

![StrataDisk Folders View](docs/screenshots/folders.png)

### Top 500 Largest Files
Instantly locate space hogs across an entire directory tree, filterable by semantic category pills (`Code`, `Media`, `Images`, `Archives`, `Binaries`, `Docs`, `Data/3D`, `System`, `Other`) or search query.

![StrataDisk Largest Files View](docs/screenshots/largest-files.png)

### File Types & Storage Composition
Stacked proportional storage ribbon paired with a sortable extension analytics table (`Extension`, `Category`, `Files`, `Total Size`, `Avg File Size`, `Share`). Click any extension row to immediately filter and inspect matching files.

![StrataDisk File Types View](docs/screenshots/file-types.png)

---

## Architecture & Performance Optimizations

| Layer | Implementation |
|---|---|
| **Parallel Win32 Scanner** | Multi-threaded work-stealing pool calling `FindFirstFileExW` with `FindExInfoBasic` and `FIND_FIRST_EX_LARGE_FETCH`, extended-length (`\\?\`) path support, reparse-point loop protection, and lock-free per-directory batching. |
| **Cache-Friendly Arena** | Flat `Vec<FsNode>` index arena with a single contiguous `children_pool`, O(N) iterative bottom-up aggregation (zero recursion), partial O(N) top-500 selection (`select_nth_unstable`), and instant in-memory pruning on Recycle Bin deletion. |
| **Squarified Treemap** | 2-level nested Bruls-Huizing-van Wijk squarified layout with sub-pixel aggregation and a retained offscreen DIB cache — mouse hover, selection highlights, and floating HUD tooltips redraw in **< 1 ms**. |
| **Native Windows 11 Chrome** | Warm alabaster architectural light theme (`#F5F1E8`) with matching light DWM titlebar & rounded corners, Swiss editorial mineral treemap palette, Per-Monitor V2 DPI scaling, double-buffered anti-aliased GDI+ rendering, and a multi-resolution `.ico` + manifest generated in `build.rs`. |
| **Native Shell Actions** | Drag-and-drop folder analysis (`WM_DROPFILES`), mounted drive quick-pills, native folder picker, Explorer reveal (`/select`), clipboard path copy, safe Recycle Bin move (`SHFileOperationW` + `FOF_ALLOWUNDO`), right-click context menus, and CSV/JSON export. |

## Keyboard Shortcuts

| Shortcut | Action |
|---|---|
| `1` – `4` | Switch between **Treemap**, **Folders**, **Largest Files**, and **File Types** |
| `Ctrl+F` | Focus live search / extension filter |
| `Ctrl+O` | Browse for a folder to scan |
| `Ctrl+C` | Copy selected item's full path |
| `Backspace` / `Alt+Left` | Navigate up one folder |
| `F5` | Rescan current root |
| `Delete` | Move selected item to Recycle Bin (with confirmation) |
| `Esc` | Clear active search or category filter |

## Command-Line Options

```powershell
StrataDisk.exe [--path <directory>] [--tab treemap|folders|largest|types] [--search <query>]
```

## Build from Source

Requires Rust (`stable-x86_64-pc-windows-gnu` with MinGW64, or `msvc`) on Windows:

```powershell
git clone https://github.com/AiBilouz/StrataDisk.git
cd StrataDisk

# Run unit & integration tests
cargo test

# Build optimized standalone binary (LTO + stripped)
cargo build --release
```

The portable executable is emitted at `target\release\StrataDisk.exe`.

## License

Released under the [MIT License](LICENSE).
