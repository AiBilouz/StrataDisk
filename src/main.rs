#![windows_subsystem = "windows"]

mod app;
mod category;
mod dupes;
mod format;
mod gfx;
mod model;
mod query;
mod scanner;
mod theme;
mod treemap;
mod win32;

use std::ptr::{null, null_mut};

use app::{wnd_proc, LaunchConfig, ViewTab};
use gfx::GdiPlusGuard;
use win32::{
    enable_per_monitor_dpi, to_wide, CoInitializeEx, CoUninitialize, CreateWindowExW,
    DispatchMessageW, GetMessageW, GetModuleHandleW, GetSystemMetrics, LoadCursorW, LoadIconW,
    RegisterClassExW, SetErrorMode, ShowWindow, TranslateMessage, UpdateWindow, CS_DBLCLKS, CS_HREDRAW,
    CS_VREDRAW, IDC_ARROW, MSG, SEM_FAILCRITICALERRORS, SM_CXSCREEN, SM_CYSCREEN, SW_SHOW, WNDCLASSEXW, WS_CLIPCHILDREN,
    WS_EX_ACCEPTFILES, WS_EX_APPWINDOW, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};

fn parse_launch_args() -> LaunchConfig {
    let mut cfg = LaunchConfig::default();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--path" | "-p" => {
                if let Some(val) = args.next() {
                    cfg.initial_path = Some(val);
                }
            }
            "--tab" | "-t" => {
                if let Some(val) = args.next() {
                    if let Some(tab) = ViewTab::from_str_opt(&val) {
                        cfg.initial_tab = tab;
                    }
                }
            }
            "--search" | "-s" => {
                if let Some(val) = args.next() {
                    cfg.initial_search = Some(val);
                }
            }
            "--screenshot" => {
                if let Some(val) = args.next() {
                    cfg.screenshot_path = Some(val);
                }
            }
            "--hover-first" => {
                cfg.hover_first_tile = true;
            }
            other if !other.starts_with('-') && cfg.initial_path.is_none() => {
                cfg.initial_path = Some(other.to_string());
            }
            _ => {}
        }
    }
    cfg
}

fn main() {
    enable_per_monitor_dpi();
    // No "insert a disk" popups when probing empty card readers and optical drives
    unsafe {
        SetErrorMode(SEM_FAILCRITICALERRORS);
    }

    // Initialize COM (STA) for SHBrowseForFolderW / Shell dialogs
    unsafe {
        CoInitializeEx(null_mut(), 0x2); // COINIT_APARTMENTTHREADED
    }

    let _gdip = match GdiPlusGuard::init() {
        Some(g) => g,
        None => {
            unsafe {
                CoUninitialize();
            }
            return;
        }
    };

    let cfg = parse_launch_args();
    let hinstance = unsafe { GetModuleHandleW(null()) };
    let class_name = to_wide("StrataDiskMainWindowClass");
    let window_title = to_wide("StrataDisk");

    let app_icon = unsafe { LoadIconW(hinstance, 1 as *const u16) };
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
        lpfnWndProc: Some(wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinstance,
        hIcon: app_icon,
        hCursor: unsafe { LoadCursorW(null_mut(), IDC_ARROW) },
        hbrBackground: null_mut(),
        lpszMenuName: null(),
        lpszClassName: class_name.as_ptr(),
        hIconSm: app_icon,
    };

    if unsafe { RegisterClassExW(&wc) } == 0 {
        unsafe {
            CoUninitialize();
        }
        return;
    }

    let scr_w = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(1024);
    let scr_h = unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(700);
    // Scale initial window nicely on HiDPI displays while fitting comfortably inside the screen
    let dpi_hint = win32::get_system_dpi() as f32 / 96.0;
    let win_w = ((1320.0 * dpi_hint).round() as i32).min((scr_w as f32 * 0.92) as i32);
    let win_h = ((840.0 * dpi_hint).round() as i32).min((scr_h as f32 * 0.90) as i32);
    let pos_x = ((scr_w - win_w) / 2).max(0);
    let pos_y = ((scr_h - win_h) / 2).max(0);

    let cfg_ptr = Box::into_raw(Box::new(cfg)) as *mut std::ffi::c_void;
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_APPWINDOW | WS_EX_ACCEPTFILES,
            class_name.as_ptr(),
            window_title.as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN | WS_VISIBLE,
            pos_x,
            pos_y,
            win_w,
            win_h,
            null_mut(),
            null_mut(),
            hinstance,
            cfg_ptr,
        )
    };

    if hwnd.is_null() {
        unsafe {
            CoUninitialize();
        }
        return;
    }

    unsafe {
        ShowWindow(hwnd, SW_SHOW);
        UpdateWindow(hwnd);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        CoUninitialize();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use category::{classify_extension, extract_extension_lower, FileCategory};
    use format::{csv_escape, format_bytes, format_count, format_duration_ms, format_percent};
    use model::{FsTree, RawNode, NO_PARENT};
    use query::{largest_matching, Query};
    use scanner::{normalize_root_path, scan_directory_sync};
    use treemap::compute_treemap;
    use win32::RectF;

    fn build_sample_tree() -> FsTree {
        let raw = vec![
            RawNode { name: "root".into(), parent: NO_PARENT, size: 0, modified: 100, is_dir: true },
            RawNode { name: "src".into(), parent: 0, size: 0, modified: 200, is_dir: true },
            RawNode { name: "assets".into(), parent: 0, size: 0, modified: 300, is_dir: true },
            RawNode { name: "main.rs".into(), parent: 1, size: 40_000, modified: 250, is_dir: false },
            RawNode { name: "engine.rs".into(), parent: 1, size: 60_000, modified: 260, is_dir: false },
            RawNode { name: "video.mp4".into(), parent: 2, size: 500_000, modified: 350, is_dir: false },
            RawNode { name: "logo.png".into(), parent: 2, size: 150_000, modified: 340, is_dir: false },
            RawNode { name: "backup.zip".into(), parent: 0, size: 250_000, modified: 400, is_dir: false },
        ];
        FsTree::from_raw("C:\\sample".into(), raw, 12, 0)
    }

    #[test]
    fn test_formatting_helpers() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(999), "999 B");
        assert_eq!(format_bytes(1024), "1.0 KB");
        assert_eq!(format_bytes(1024 * 1024), "1.00 MB");
        assert_eq!(format_bytes(5 * 1024 * 1024 * 1024), "5.00 GB");
        assert_eq!(format_count(1234567), "1,234,567");
        assert_eq!(format_percent(250, 1000), "25.0%");
        assert_eq!(format_duration_ms(450), "450 ms");
        assert_eq!(format_duration_ms(2500), "2.50 s");
        assert_eq!(csv_escape("a,b\"c"), "\"a,b\"\"c\"");
    }

    #[test]
    fn test_category_classification() {
        assert_eq!(extract_extension_lower("Main.RS"), "rs");
        assert_eq!(extract_extension_lower(".gitignore"), "");
        assert_eq!(classify_extension("rs"), FileCategory::Code);
        assert_eq!(classify_extension("mp4"), FileCategory::Media);
        assert_eq!(classify_extension("png"), FileCategory::Images);
        assert_eq!(classify_extension("zip"), FileCategory::Archives);
        assert_eq!(classify_extension("exe"), FileCategory::Executables);
        assert_eq!(classify_extension("pdf"), FileCategory::Documents);
        assert_eq!(classify_extension("stl"), FileCategory::DataAnd3D);
        assert_eq!(classify_extension("unknownxyz"), FileCategory::Other);
    }

    #[test]
    fn test_arena_aggregation_sorting_and_deletion() {
        let mut tree = build_sample_tree();
        // Total = 40k + 60k + 500k + 150k + 250k = 1_000_000
        assert_eq!(tree.node(0).size, 1_000_000);
        assert_eq!(tree.node(0).file_count, 5);
        assert_eq!(tree.node(0).dir_count, 2);

        // Children of root sorted descending: assets (650k), backup.zip (250k), src (100k)
        let root_children = tree.children_of(0);
        assert_eq!(tree.node(root_children[0]).name.as_ref(), "assets");
        assert_eq!(tree.node(root_children[1]).name.as_ref(), "backup.zip");
        assert_eq!(tree.node(root_children[2]).name.as_ref(), "src");

        // Largest file is video.mp4
        assert_eq!(tree.node(tree.largest_files[0]).name.as_ref(), "video.mp4");
        assert_eq!(tree.full_path(5), "C:\\sample\\assets\\video.mp4");

        // Delete assets folder (650k, 2 files, 1 dir)
        tree.mark_deleted(2);
        assert_eq!(tree.node(0).size, 350_000);
        assert_eq!(tree.node(0).file_count, 3);
        assert_eq!(tree.node(0).dir_count, 1);
        assert_eq!(tree.node(tree.largest_files[0]).name.as_ref(), "backup.zip");
    }

    #[test]
    fn test_squarified_treemap_invariants() {
        let tree = build_sample_tree();
        let bounds = RectF::new(10.0, 20.0, 900.0, 600.0);
        let layout = compute_treemap(&tree, 0, bounds, 1.0, &Query::Any, None);

        assert!(!layout.tiles.is_empty());
        // Every tile strictly inside bounds with positive dimensions
        for t in &layout.tiles {
            assert!(t.rect.width > 0.0 && t.rect.height > 0.0);
            assert!(t.rect.x >= bounds.x - 0.5);
            assert!(t.rect.y >= bounds.y - 0.5);
            assert!(t.rect.right() <= bounds.right() + 0.5);
            assert!(t.rect.bottom() <= bounds.bottom() + 0.5);
        }

        // Pairwise non-overlap invariant across all leaf tiles
        for i in 0..layout.tiles.len() {
            for j in (i + 1)..layout.tiles.len() {
                let a = layout.tiles[i].rect;
                let b = layout.tiles[j].rect;
                let overlap_x = a.x < b.right() - 0.25 && a.right() > b.x + 0.25;
                let overlap_y = a.y < b.bottom() - 0.25 && a.bottom() > b.y + 0.25;
                assert!(
                    !(overlap_x && overlap_y),
                    "overlapping tiles: {:?} vs {:?}",
                    a,
                    b
                );
            }
        }
    }

    #[test]
    fn test_exact_extension_search_spotlight() {
        let raw = vec![
            RawNode { name: "root".into(), parent: NO_PARENT, size: 0, modified: 1, is_dir: true },
            RawNode { name: "main.rs".into(), parent: 0, size: 100_000, modified: 1, is_dir: false },
            RawNode { name: "weights.safetensors".into(), parent: 0, size: 100_000, modified: 1, is_dir: false },
        ];
        let tree = FsTree::from_raw("C:\\test".into(), raw, 1, 0);
        let layout = compute_treemap(&tree, 0, RectF::new(0.0, 0.0, 600.0, 400.0), 1.0, &Query::parse(".RS"), None);
        assert_eq!(layout.matched_tile_count, 1);
        let matched: Vec<&str> = layout
            .tiles
            .iter()
            .filter(|t| t.matches_filter)
            .map(|t| tree.node(t.node_id).name.as_ref())
            .collect();
        assert_eq!(matched, vec!["main.rs"]);
    }

    #[test]
    fn test_query_filters_agree_across_views() {
        let raw = |name: &str, parent, size, is_dir| RawNode { name: name.into(), parent, size, modified: 1, is_dir };
        let tree = FsTree::from_raw(
            "C:\\test".into(),
            vec![
                raw("test", NO_PARENT, 0, true),
                raw("Été", 0, 0, true),
                raw("main.rs", 1, 10, false),
                raw("notes.rst", 0, 20, false),
                raw("LICENSE", 0, 30, false),
                raw("backup.tar.gz", 0, 40, false),
            ],
            1,
            0,
        );
        let names = |q: &str| -> Vec<&str> {
            largest_matching(&tree, &Query::parse(q), None, 500)
                .into_iter()
                .map(|id| tree.node(id).name.as_ref())
                .collect()
        };
        assert_eq!(names(".rs"), ["main.rs"]); // not notes.rst
        assert_eq!(names(".tar.gz"), ["backup.tar.gz"]);
        assert_eq!(names("(no ext)"), ["LICENSE"]);
        assert_eq!(names("été"), ["main.rs"]); // folder name, accented, other case
        assert_eq!(names("ÉTÉ"), ["main.rs"]);
        assert_eq!(names("").len(), 4);
        assert!(names("test").is_empty()); // the scan root itself doesn't count
    }

    #[test]
    fn test_filter_reaches_beyond_the_500_largest() {
        let mut raw = vec![RawNode { name: "root".into(), parent: NO_PARENT, size: 0, modified: 1, is_dir: true }];
        for i in 0..600u64 {
            raw.push(RawNode { name: format!("big{}.bin", i), parent: 0, size: 1_000 + i, modified: 1, is_dir: false });
        }
        raw.push(RawNode { name: "tiny.ini".into(), parent: 0, size: 1, modified: 1, is_dir: false });
        let tree = FsTree::from_raw("C:\\r".into(), raw, 1, 0);
        assert_eq!(tree.largest_files.len(), 500);
        assert_eq!(largest_matching(&tree, &Query::parse(".ini"), None, 500).len(), 1);
    }

    #[test]
    fn test_root_path_normalization() {
        assert_eq!(normalize_root_path("C:"), "C:\\");
        assert_eq!(normalize_root_path("C:\\"), "C:\\");
        assert_eq!(normalize_root_path("\"C:/Users/me/\""), "C:\\Users\\me");
        assert_eq!(normalize_root_path("C:\\a\\..\\b\\."), "C:\\b");
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(normalize_root_path("."), cwd.to_string_lossy().trim_end_matches('\\'));
    }

    #[test]
    fn test_resolve_dir_after_rescan() {
        let tree = build_sample_tree();
        assert_eq!(tree.resolve_dir("assets"), 2);
        assert_eq!(tree.resolve_dir("assets\\gone\\deeper"), 2);
        assert_eq!(tree.resolve_dir("missing"), 0);
    }

    #[test]
    fn test_live_parallel_win32_scanner() {
        let manifest_dir = env!("CARGO_MANIFEST_DIR");
        let tree = scan_directory_sync(manifest_dir, None);
        assert!(tree.node(0).file_count >= 8);
        assert!(tree.node(0).size > 10_000);
        assert!(tree.ext_stats.iter().any(|e| e.ext == ".rs"));
    }
}
