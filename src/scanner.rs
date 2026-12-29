use std::collections::VecDeque;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Instant;

use crate::model::{FsTree, RawNode, NO_PARENT};
use crate::win32::{
    to_wide, FindClose, FindFirstFileExW, FindNextFileW, GetDiskFreeSpaceExW, GetDriveTypeW,
    GetLogicalDriveStringsW, PostMessageW, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_REPARSE_POINT, FIND_EX_INFO_BASIC, FIND_EX_SEARCH_NAME_MATCH,
    FIND_FIRST_EX_LARGE_FETCH, HWND, INVALID_HANDLE_VALUE, WIN32_FIND_DATAW, WM_APP_DRIVES_READY,
    WM_APP_SCAN_DONE,
};

/// Set on reparse tags that stand in for another location (junctions, symlinks, mount points).
const REPARSE_TAG_NAME_SURROGATE: u32 = 0x2000_0000;

#[derive(Clone, Debug)]
pub struct DriveInfo {
    pub root: String,   // "C:\\"
    pub letter: String, // "C:"
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub used_bytes: u64,
}

impl DriveInfo {
    pub fn used_fraction(&self) -> f32 {
        if self.total_bytes == 0 {
            0.0
        } else {
            (self.used_bytes as f64 / self.total_bytes as f64).clamp(0.0, 1.0) as f32
        }
    }
}

/// Lists mounted drives with their capacity. Can block for a long time on a dead network drive, so
/// the UI goes through `enumerate_drives_async`.
pub fn enumerate_drives() -> Vec<DriveInfo> {
    let mut buf = [0u16; 256];
    let len = unsafe { GetLogicalDriveStringsW(buf.len() as u32, buf.as_mut_ptr()) } as usize;
    if len == 0 || len > buf.len() {
        return Vec::new();
    }

    let mut drives = Vec::new();
    let mut start = 0usize;
    while start < len {
        let mut end = start;
        while end < len && buf[end] != 0 {
            end += 1;
        }
        if end == start {
            break;
        }
        let root_slice = &buf[start..end];
        let root = String::from_utf16_lossy(root_slice);
        start = end + 1;

        let wide = to_wide(&root);
        let dtype = unsafe { GetDriveTypeW(wide.as_ptr()) };
        // 2=Removable, 3=Fixed, 4=Network, 6=RAMDisk
        if dtype != 2 && dtype != 3 && dtype != 4 && dtype != 6 {
            continue;
        }

        let mut avail = 0u64;
        let mut total = 0u64;
        let mut free = 0u64;
        let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, &mut total, &mut free) };
        if ok == 0 || total == 0 {
            continue;
        }

        let letter = root.trim_end_matches('\\').to_string();

        drives.push(DriveInfo {
            root,
            letter,
            total_bytes: total,
            free_bytes: free,
            used_bytes: total.saturating_sub(free),
        });
    }
    drives
}

/// Enumerates drives on a worker thread and posts `WM_APP_DRIVES_READY` once `slot` is filled.
pub fn enumerate_drives_async(slot: Arc<Mutex<Option<Vec<DriveInfo>>>>, hwnd: HWND) {
    let hwnd_raw = hwnd as usize;
    thread::spawn(move || {
        let drives = enumerate_drives();
        if let Ok(mut guard) = slot.lock() {
            *guard = Some(drives);
        }
        unsafe {
            PostMessageW(hwnd_raw as HWND, WM_APP_DRIVES_READY, 0, 0);
        }
    });
}

/// Live progress and synchronization handle for an in-flight background scan.
pub struct ScanHandle {
    pub target_path: String,
    pub files_scanned: AtomicU64,
    pub dirs_scanned: AtomicU64,
    pub bytes_scanned: AtomicU64,
    pub errors_skipped: AtomicU64,
    pub cancelled: AtomicBool,
    pub started_at: Instant,
    pub result: Mutex<Option<FsTree>>,
}

impl ScanHandle {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn take_result(&self) -> Option<FsTree> {
        self.result.lock().ok()?.take()
    }
}

struct WorkItem {
    path: String,
    parent_id: u32,
}

struct SharedState {
    queue: VecDeque<WorkItem>,
    active_workers: usize,
    raw_nodes: Vec<RawNode>,
}

/// Turns user input into an absolute path without a trailing separator (drive roots keep theirs).
///
/// The scanner uses the `\\?\` prefix, which switches off Windows' own path normalisation, so `.`,
/// `..`, relative paths and forward slashes all have to be resolved here.
pub fn normalize_root_path(path: &str) -> String {
    let cleaned = path.trim().trim_matches('"').replace('/', "\\");
    let is_bare_drive = cleaned.len() == 2 && cleaned.as_bytes()[1] == b':';
    let absolute = if is_bare_drive {
        format!("{}\\", cleaned)
    } else if cleaned.starts_with(r"\\?\") {
        cleaned
    } else {
        std::path::absolute(&cleaned)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or(cleaned)
    };

    let trimmed = absolute.trim_end_matches('\\');
    if trimmed.ends_with(':') {
        format!("{}\\", trimmed)
    } else {
        trimmed.to_string()
    }
}

/// Formats a directory search wildcard using Win32 extended-length path prefix (`\\?\`)
/// so deeply nested directories > 260 chars are scanned reliably.
fn build_find_pattern(dir: &str) -> Vec<u16> {
    let mut pattern = String::with_capacity(dir.len() + 10);
    if dir.starts_with(r"\\?\") {
        pattern.push_str(dir);
    } else if let Some(unc) = dir.strip_prefix(r"\\") {
        pattern.push_str(r"\\?\UNC\");
        pattern.push_str(unc);
    } else {
        pattern.push_str(r"\\?\");
        pattern.push_str(dir);
    }
    if !pattern.ends_with('\\') {
        pattern.push('\\');
    }
    pattern.push('*');
    to_wide(&pattern)
}

/// Scans `root_path` on a pool of worker threads and returns once the tree is complete.
pub fn scan_directory_sync(root_path: &str, progress: Option<&Arc<ScanHandle>>) -> FsTree {
    let started = Instant::now();
    let root = normalize_root_path(root_path);
    let root_name = root
        .rsplit('\\')
        .find(|s| !s.is_empty())
        .unwrap_or(&root)
        .to_string();

    let mut initial_nodes = Vec::with_capacity(8192);
    initial_nodes.push(RawNode {
        name: root_name,
        parent: NO_PARENT,
        size: 0,
        modified: 0,
        is_dir: true,
    });

    let mut queue = VecDeque::with_capacity(256);
    queue.push_back(WorkItem {
        path: root.clone(),
        parent_id: 0,
    });

    let state = Arc::new((
        Mutex::new(SharedState {
            queue,
            active_workers: 0,
            raw_nodes: initial_nodes,
        }),
        Condvar::new(),
    ));

    let worker_count = thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(2, 12);

    let errors_counter = Arc::new(AtomicU64::new(0));
    let mut handles = Vec::with_capacity(worker_count);

    for _ in 0..worker_count {
        let st = Arc::clone(&state);
        let prog = progress.cloned();
        let errs = Arc::clone(&errors_counter);

        handles.push(thread::spawn(move || {
            let mut local_entries: Vec<(String, u64, u64, bool, bool)> = Vec::with_capacity(128);
            let mut find_data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };

            loop {
                if let Some(p) = &prog {
                    if p.cancelled.load(Ordering::Relaxed) {
                        let (lock, cvar) = &*st;
                        let mut guard = lock.lock().unwrap();
                        guard.queue.clear();
                        cvar.notify_all();
                        break;
                    }
                }

                // Pull next directory from work queue
                let item = {
                    let (lock, cvar) = &*st;
                    let mut guard = lock.lock().unwrap();
                    loop {
                        if let Some(p) = &prog {
                            if p.cancelled.load(Ordering::Relaxed) {
                                guard.queue.clear();
                                cvar.notify_all();
                                return;
                            }
                        }
                        if let Some(w) = guard.queue.pop_front() {
                            guard.active_workers += 1;
                            break Some(w);
                        }
                        if guard.active_workers == 0 {
                            cvar.notify_all();
                            break None;
                        }
                        guard = cvar.wait(guard).unwrap();
                    }
                };

                let Some(work) = item else {
                    break;
                };

                // List this directory without holding the lock
                local_entries.clear();
                let mut local_files = 0u64;
                let mut local_dirs = 0u64;
                let mut local_bytes = 0u64;
                let mut local_err = 0u64;

                let pattern = build_find_pattern(&work.path);
                let handle = unsafe {
                    FindFirstFileExW(
                        pattern.as_ptr(),
                        FIND_EX_INFO_BASIC,
                        &mut find_data,
                        FIND_EX_SEARCH_NAME_MATCH,
                        null_mut(),
                        FIND_FIRST_EX_LARGE_FETCH,
                    )
                };

                if handle == INVALID_HANDLE_VALUE {
                    local_err += 1;
                } else {
                    loop {
                        let c0 = find_data.cFileName[0];
                        let c1 = find_data.cFileName[1];
                        let c2 = find_data.cFileName[2];
                        let is_dot = (c0 == b'.' as u16 && c1 == 0)
                            || (c0 == b'.' as u16 && c1 == b'.' as u16 && c2 == 0);

                        if !is_dot {
                            let nlen = find_data
                                .cFileName
                                .iter()
                                .position(|&c| c == 0)
                                .unwrap_or(find_data.cFileName.len());
                            let name = String::from_utf16_lossy(&find_data.cFileName[..nlen]);
                            let attrs = find_data.dwFileAttributes;
                            let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0;
                            // Don't follow junctions and symlinks: they loop or count data twice.
                            // Other reparse points (OneDrive folders, for one) hold real content.
                            let is_link = (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0
                                && (find_data.dwReserved0 & REPARSE_TAG_NAME_SURROGATE) != 0;
                            let size = if is_dir {
                                0
                            } else {
                                ((find_data.nFileSizeHigh as u64) << 32)
                                    | (find_data.nFileSizeLow as u64)
                            };
                            let modified = ((find_data.ftLastWriteTime.dwHighDateTime as u64) << 32)
                                | (find_data.ftLastWriteTime.dwLowDateTime as u64);

                            if is_dir {
                                local_dirs += 1;
                            } else {
                                local_files += 1;
                                local_bytes = local_bytes.saturating_add(size);
                            }

                            local_entries.push((name, size, modified, is_dir, is_link));
                        }

                        if unsafe { FindNextFileW(handle, &mut find_data) } == 0 {
                            break;
                        }
                    }
                    unsafe {
                        FindClose(handle);
                    }
                }

                // Update live atomic counters
                if local_err > 0 {
                    errs.fetch_add(local_err, Ordering::Relaxed);
                }
                if let Some(p) = &prog {
                    if local_files > 0 {
                        p.files_scanned.fetch_add(local_files, Ordering::Relaxed);
                    }
                    if local_dirs > 0 {
                        p.dirs_scanned.fetch_add(local_dirs, Ordering::Relaxed);
                    }
                    if local_bytes > 0 {
                        p.bytes_scanned.fetch_add(local_bytes, Ordering::Relaxed);
                    }
                    if local_err > 0 {
                        p.errors_skipped.fetch_add(local_err, Ordering::Relaxed);
                    }
                }

                // Append the whole directory in one go, so a parent's index is always below its children's
                {
                    let (lock, cvar) = &*st;
                    let mut guard = lock.lock().unwrap();
                    let cancelled = prog
                        .as_ref()
                        .map(|p| p.cancelled.load(Ordering::Relaxed))
                        .unwrap_or(false);

                    if !cancelled {
                        for (name, size, modified, is_dir, is_link) in local_entries.drain(..) {
                            let new_id = guard.raw_nodes.len() as u32;
                            let child_path = if is_dir && !is_link {
                                let mut full = String::with_capacity(work.path.len() + name.len() + 2);
                                full.push_str(&work.path);
                                if !full.ends_with('\\') {
                                    full.push('\\');
                                }
                                full.push_str(&name);
                                Some(full)
                            } else {
                                None
                            };

                            guard.raw_nodes.push(RawNode {
                                name,
                                parent: work.parent_id,
                                size,
                                modified,
                                is_dir,
                            });

                            if let Some(path) = child_path {
                                guard.queue.push_back(WorkItem {
                                    path,
                                    parent_id: new_id,
                                });
                            }
                        }
                    }

                    guard.active_workers -= 1;
                    cvar.notify_all();
                }
            }
        }));
    }

    for h in handles {
        let _ = h.join();
    }

    let (lock, _) = &*state;
    let raw_nodes = {
        let mut guard = lock.lock().unwrap();
        std::mem::take(&mut guard.raw_nodes)
    };

    let elapsed_ms = started.elapsed().as_millis() as u64;
    let total_errors = errors_counter.load(Ordering::Relaxed);
    FsTree::from_raw(root, raw_nodes, elapsed_ms, total_errors)
}

/// Spawns an asynchronous background scan and posts `WM_APP_SCAN_DONE` to `hwnd` upon completion.
pub fn start_scan_async(root_path: String, hwnd: HWND, scan_generation: usize) -> Arc<ScanHandle> {
    let normalized = normalize_root_path(&root_path);
    let handle = Arc::new(ScanHandle {
        target_path: normalized.clone(),
        files_scanned: AtomicU64::new(0),
        dirs_scanned: AtomicU64::new(0),
        bytes_scanned: AtomicU64::new(0),
        errors_skipped: AtomicU64::new(0),
        cancelled: AtomicBool::new(false),
        started_at: Instant::now(),
        result: Mutex::new(None),
    });

    let bg = Arc::clone(&handle);
    let hwnd_raw = hwnd as usize;

    thread::spawn(move || {
        let tree = scan_directory_sync(&normalized, Some(&bg));
        if !bg.cancelled.load(Ordering::Relaxed) {
            if let Ok(mut slot) = bg.result.lock() {
                *slot = Some(tree);
            }
            unsafe {
                PostMessageW(hwnd_raw as HWND, WM_APP_SCAN_DONE, scan_generation, 0);
            }
        }
    });

    handle
}
