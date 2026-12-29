use std::path::Path;
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;

use crate::category::FileCategory;
use crate::dupes::{find_duplicates, DuplicateReport};
use crate::format::{
    format_bytes, format_bytes_compact, format_count, format_duration_ms, format_percent,
};
use crate::gfx::{Canvas, FontCache, Surface};
use crate::model::{CategoryStat, FsTree, MAX_LARGEST, NO_PARENT};
use crate::query::{contains_ci, largest_matching, Query};
use crate::scanner::{
    enumerate_drives_async, normalize_root_path, start_scan_async, DriveInfo, ScanHandle,
};
use crate::theme::{self, dim_color, dp, fade_to_paper, with_alpha};
use crate::treemap::{compute_treemap, TreemapLayout};
use crate::win32::{
    apply_dark_window_chrome, browse_for_folder, confirm_dialog, copy_to_clipboard,
    extract_dropped_path, format_filetime_local, get_window_dpi, hiword, hiword_wparam,
    is_key_down, lacks_recycle_bin, loword, move_to_recycle_bin, paste_from_clipboard,
    reveal_in_explorer, save_file_dialog, to_wide, AppendMenuW, BeginPaint, ClientToScreen,
    CreatePopupMenu, DefWindowProcW, DestroyMenu, DestroyWindow, DragAcceptFiles, EndPaint,
    GetClientRect, GetWindowLongPtrW, InvalidateRect, KillTimer, LoadCursorW, PostMessageW,
    PostQuitMessage, RecycleOutcome, ReleaseCapture, SetCapture, SetCursor, SetTimer,
    SetWindowLongPtrW, SetWindowPos, SetWindowTextW, TrackMouseEvent, TrackPopupMenu,
    GWLP_USERDATA, HDC, HDROP, HTCLIENT, HWND, IDC_ARROW, IDC_HAND, IDC_IBEAM, LPARAM, LRESULT,
    MF_GRAYED, MF_SEPARATOR, MF_STRING, MINMAXINFO, PAINTSTRUCT, POINT, RECT, RectF, TME_LEAVE,
    TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TRACKMOUSEEVENT, UINT, VK_BACK, VK_CONTROL,
    VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F5, VK_HOME, VK_LEFT, VK_MENU, VK_NEXT, VK_PRIOR,
    VK_RETURN, VK_UP, WM_APP_DRIVES_READY, WM_APP_DUPES_DONE, WM_APP_SCAN_DONE, WM_CHAR, WM_CLOSE,
    WM_CREATE, WM_DESTROY, WM_DPICHANGED, WM_DROPFILES, WM_ERASEBKGND, WM_GETMINMAXINFO, WM_KEYDOWN,
    WM_KILLFOCUS, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSELEAVE, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_PAINT, WM_RBUTTONUP, WM_SETCURSOR, WM_SIZE, WM_SYSKEYDOWN, WM_TIMER, WPARAM,
};

const TIMER_ANIM: usize = 1;

const CMD_ZOOM: i32 = 1001;
const CMD_REVEAL: i32 = 1002;
const CMD_COPY_PATH: i32 = 1003;
const CMD_RECYCLE: i32 = 1004;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ViewTab {
    Treemap,
    Folders,
    LargestFiles,
    FileTypes,
    Duplicates,
}

impl ViewTab {
    pub fn from_str_opt(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "treemap" | "map" => Some(Self::Treemap),
            "folders" | "tree" | "explorer" => Some(Self::Folders),
            "largest" | "files" => Some(Self::LargestFiles),
            "types" | "extensions" | "ext" => Some(Self::FileTypes),
            "duplicates" | "dupes" | "dup" => Some(Self::Duplicates),
            _ => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            ViewTab::Treemap => "Treemap",
            ViewTab::Folders => "Folders",
            ViewTab::LargestFiles => "Largest Files",
            ViewTab::FileTypes => "File Types",
            ViewTab::Duplicates => "Duplicates",
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SortCol {
    Name,
    Size,
    Items,
    Category,
    Modified,
    AvgSize,
}

#[derive(Clone, Debug)]
pub struct LaunchConfig {
    pub initial_path: Option<String>,
    pub initial_tab: ViewTab,
    pub screenshot_path: Option<String>,
    pub initial_search: Option<String>,
    pub hover_first_tile: bool,
}

impl Default for LaunchConfig {
    fn default() -> Self {
        Self {
            initial_path: None,
            initial_tab: ViewTab::Treemap,
            screenshot_path: None,
            initial_search: None,
            hover_first_tile: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum HitAction {
    Drive(usize),
    Browse,
    RescanOrCancel,
    Export,
    SearchBox,
    SearchClear,
    NavUp,
    Breadcrumb(u32),
    Tab(ViewTab),
    CategoryFilter(Option<FileCategory>),
    ActionZoom(u32),
    ActionReveal(u32),
    ActionCopy(u32),
    ActionRecycle(u32),
    SortHeader(SortCol),
    TableNodeRow(u32),
    TableExtRow(String),
    DupeGroupRow(usize),
    RescanDupes,
    ScrollbarTrack,
}

/// Work that opens a modal window (dialog, menu, shell prompt).
///
/// Modal windows run their own message loop, which calls back into `wnd_proc`. They are therefore
/// started by `run_deferred` after the current message is done and `AppState` is no longer borrowed.
enum Deferred {
    Browse,
    Export,
    Reveal(String),
    NodeMenu { node: u32, x: i32, y: i32 },
    Recycle(u32),
}

/// Everything needed to recycle an item, captured before the confirmation dialog opens.
struct RecycleRequest {
    node: u32,
    tree_version: u64,
    path: String,
    name: String,
    size: String,
    is_dir: bool,
}

/// The inputs a table's row list depends on. The list is rebuilt only when one of them changes.
#[derive(Clone, PartialEq)]
struct RowKey {
    tree_version: u64,
    tab: ViewTab,
    dir: u32,
    query: Query,
    category: Option<FileCategory>,
    sort_col: SortCol,
    sort_desc: bool,
}

#[derive(Clone)]
struct HitZone {
    rect: RectF,
    action: HitAction,
    pointer: bool,
    ibeam: bool,
}

struct Toast {
    message: String,
    color: u32,
    created: Instant,
}

#[derive(Copy, Clone, Default)]
struct ScrollInfo {
    track: RectF,
    thumb: RectF,
    max_scroll: f32,
    view_height: f32,
}

pub struct AppState {
    hwnd: HWND,
    config: LaunchConfig,
    width: i32,
    height: i32,
    dpi: u32,
    scale: f32,

    // Surfaces & fonts
    frame_surface: Surface,
    treemap_surface: Surface,
    treemap_dirty: bool,
    fonts: FontCache,

    // Storage & scan state
    drives: Vec<DriveInfo>,
    drives_slot: Arc<Mutex<Option<Vec<DriveInfo>>>>,
    tree: Option<Rc<FsTree>>,
    /// Bumped whenever node ids or sizes change, so stale ids and caches can be recognised.
    tree_version: u64,
    active_scan: Option<Arc<ScanHandle>>,
    scan_generation: usize,
    last_target: Option<String>,
    /// Folder to return to after rescanning the same root, relative to that root.
    restore_dir: Option<String>,
    current_dir: u32,
    selected_node: Option<u32>,

    // Navigation & view state
    active_tab: ViewTab,
    search_query: String,
    search_focused: bool,
    category_filter: Option<FileCategory>,
    sort_col: SortCol,
    sort_desc: bool,
    scroll_y: f32,
    scroll_info: ScrollInfo,
    dragging_scroll: bool,
    drag_scroll_offset: f32,

    // Treemap & hover state
    treemap_layout: TreemapLayout,
    mouse_x: f32,
    mouse_y: f32,
    mouse_inside: bool,
    hovered_tile: Option<usize>,
    hovered_group: Option<u32>,
    hovered_zone: Option<HitZone>,
    hit_zones: Vec<HitZone>,
    /// The last click changed folder, so the second half of a double-click must not act on
    /// whatever has moved under the cursor.
    click_navigated: bool,
    deferred: Option<Deferred>,

    // Derived data, rebuilt when its inputs change
    row_cache: Option<(RowKey, Rc<Vec<u32>>)>,
    category_cache: Option<(u64, u32, [CategoryStat; 9])>,
    dupes_report: Option<DuplicateReport>,
    dupes_slot: Arc<Mutex<Option<DuplicateReport>>>,
    dupes_scanning: bool,
    selected_dupe_group: Option<usize>,

    // Feedback & animation
    timer_running: bool,
    anim_started: Instant,
    toast: Option<Toast>,
    screenshot_captured: bool,
}

impl AppState {
    pub fn new(hwnd: HWND, config: LaunchConfig) -> Self {
        let dpi = get_window_dpi(hwnd);
        let scale = dpi as f32 / 96.0;
        let initial_tab = config.initial_tab;
        let initial_search = config.initial_search.clone().unwrap_or_default();

        Self {
            hwnd,
            config,
            width: 1320,
            height: 840,
            dpi,
            scale,
            frame_surface: Surface::new(),
            treemap_surface: Surface::new(),
            treemap_dirty: true,
            fonts: FontCache::new(scale),
            drives: Vec::new(),
            drives_slot: Arc::new(Mutex::new(None)),
            tree: None,
            tree_version: 0,
            active_scan: None,
            scan_generation: 0,
            last_target: None,
            restore_dir: None,
            current_dir: 0,
            selected_node: None,
            active_tab: initial_tab,
            search_query: initial_search,
            search_focused: false,
            category_filter: None,
            sort_col: SortCol::Size,
            sort_desc: true,
            scroll_y: 0.0,
            scroll_info: ScrollInfo::default(),
            dragging_scroll: false,
            drag_scroll_offset: 0.0,
            treemap_layout: TreemapLayout::default(),
            mouse_x: -1.0,
            mouse_y: -1.0,
            mouse_inside: false,
            hovered_tile: None,
            hovered_group: None,
            hovered_zone: None,
            hit_zones: Vec::with_capacity(128),
            click_navigated: false,
            deferred: None,
            row_cache: None,
            category_cache: None,
            dupes_report: None,
            dupes_slot: Arc::new(Mutex::new(None)),
            dupes_scanning: false,
            selected_dupe_group: None,
            timer_running: false,
            anim_started: Instant::now(),
            toast: None,
            screenshot_captured: false,
        }
    }

    pub fn initialize(&mut self) {
        apply_dark_window_chrome(self.hwnd, theme::CAPTION_RGB, theme::CAPTION_TEXT_RGB);
        unsafe {
            DragAcceptFiles(self.hwnd, 1);
        }
        let target = self
            .config
            .initial_path
            .clone()
            .or_else(|| std::env::var("USERPROFILE").ok())
            .unwrap_or_else(|| String::from("C:\\"));
        self.begin_scan(target);
    }

    fn begin_scan(&mut self, path: String) {
        let normalized = normalize_root_path(&path);
        if !Path::new(&normalized).exists() {
            self.set_toast(format!("Path not found: {}", normalized), theme::ACCENT_DANGER);
            return;
        }
        if let Some(prev) = self.active_scan.take() {
            prev.cancel();
        }
        self.scan_generation += 1;
        self.refresh_drives();
        self.restore_dir = self
            .tree
            .as_ref()
            .filter(|t| t.root_path == normalized && self.current_dir != 0)
            .map(|t| t.relative_path(self.current_dir, 0));
        self.last_target = Some(normalized.clone());
        let handle = start_scan_async(normalized.clone(), self.hwnd, self.scan_generation);
        self.active_scan = Some(handle);
        self.anim_started = Instant::now();
        self.update_window_title(&format!("StrataDisk \u{2014} Scanning {}...", normalized));
        self.sync_timer();
        self.invalidate();
    }

    fn refresh_drives(&self) {
        enumerate_drives_async(Arc::clone(&self.drives_slot), self.hwnd);
    }

    fn on_drives_ready(&mut self) {
        if let Some(drives) = self.drives_slot.lock().ok().and_then(|mut g| g.take()) {
            self.drives = drives;
            self.invalidate();
        }
    }

    fn rescan(&mut self) {
        let root = self.tree.as_ref().map(|t| t.root_path.clone());
        if let Some(path) = root.or_else(|| self.last_target.clone()) {
            self.begin_scan(path);
        }
    }

    fn query(&self) -> Query {
        Query::parse(&self.search_query)
    }

    fn set_search(&mut self, text: String) {
        self.search_query = text;
        self.treemap_dirty = true;
        self.scroll_y = 0.0;
        self.invalidate();
    }

    fn cancel_scan(&mut self) {
        if let Some(prev) = self.active_scan.take() {
            prev.cancel();
            self.set_toast("Scan cancelled".to_string(), theme::ACCENT_WARNING);
            if let Some(t) = &self.tree {
                self.update_window_title(&format!("StrataDisk \u{2014} {}", t.root_path));
            } else {
                self.update_window_title("StrataDisk");
            }
            self.sync_timer();
            self.invalidate();
        }
    }

    fn on_scan_done(&mut self, gen: usize) {
        if gen != self.scan_generation {
            return;
        }
        if let Some(handle) = self.active_scan.take() {
            if let Some(tree) = handle.take_result() {
                let title = format!(
                    "StrataDisk \u{2014} {} ({})",
                    tree.root_path,
                    format_bytes(tree.node(0).size)
                );
                let msg = format!(
                    "Scanned {} files in {}",
                    format_count(tree.node(0).file_count),
                    format_duration_ms(tree.scan_duration_ms)
                );
                self.current_dir = self
                    .restore_dir
                    .take()
                    .map_or(0, |relative| tree.resolve_dir(&relative));
                self.tree = Some(Rc::new(tree));
                self.tree_version += 1;
                self.dupes_report = None;
                self.dupes_scanning = false;
                self.selected_dupe_group = None;
                self.selected_node = None;
                self.hovered_tile = None;
                self.hovered_group = None;
                self.scroll_y = 0.0;
                self.treemap_dirty = true;
                self.update_window_title(&title);
                if self.active_tab == ViewTab::Duplicates {
                    self.start_dupes_scan();
                }
                if self.config.screenshot_path.is_none() {
                    self.set_toast(msg, theme::ACCENT_SUCCESS);
                }
            }
        }
        self.sync_timer();
        self.invalidate();
    }

    fn start_dupes_scan(&mut self) {
        if self.dupes_scanning {
            return;
        }
        let Some(tree_rc) = &self.tree else {
            return;
        };
        self.dupes_scanning = true;
        let tree_clone = (**tree_rc).clone();
        let ver = self.tree_version;
        let slot = Arc::clone(&self.dupes_slot);
        let hwnd_raw = self.hwnd as usize;
        thread::spawn(move || {
            let report = find_duplicates(&tree_clone, ver);
            if let Ok(mut g) = slot.lock() {
                *g = Some(report);
            }
            unsafe {
                PostMessageW(hwnd_raw as HWND, WM_APP_DUPES_DONE, 0, 0);
            }
        });
        self.sync_timer();
        self.invalidate();
    }

    fn on_dupes_done(&mut self) {
        self.dupes_scanning = false;
        let rep_opt = self.dupes_slot.lock().ok().and_then(|mut g| g.take());
        if let Some(mut rep) = rep_opt {
            if let Some(tree) = &self.tree {
                if rep.tree_version != self.tree_version {
                    rep.prune_deleted(tree, self.tree_version);
                }
            }
            let msg = format!(
                "Verified {} duplicate groups ({} wasted) in {}",
                rep.groups.len(),
                format_bytes(rep.wasted_bytes),
                format_duration_ms(rep.duration_ms)
            );
            self.dupes_report = Some(rep);
            self.selected_dupe_group = Some(0);
            if self.config.screenshot_path.is_none() {
                self.set_toast(msg, theme::ACCENT_PRIMARY);
            }
        }
        self.sync_timer();
        self.invalidate();
    }

    fn set_toast(&mut self, message: String, color: u32) {
        self.toast = Some(Toast {
            message,
            color,
            created: Instant::now(),
        });
        self.sync_timer();
    }

    fn update_window_title(&self, title: &str) {
        let w = to_wide(title);
        unsafe {
            SetWindowTextW(self.hwnd, w.as_ptr());
        }
    }

    fn sync_timer(&mut self) {
        let need_timer = self.active_scan.is_some()
            || self.dupes_scanning
            || self.search_focused
            || self.toast.is_some();
        if need_timer && !self.timer_running {
            unsafe {
                SetTimer(self.hwnd, TIMER_ANIM, 33, null());
            }
            self.timer_running = true;
        } else if !need_timer && self.timer_running {
            unsafe {
                KillTimer(self.hwnd, TIMER_ANIM);
            }
            self.timer_running = false;
        }
    }

    fn invalidate(&self) {
        unsafe {
            InvalidateRect(self.hwnd, null(), 0);
        }
    }

    fn navigate_to_dir(&mut self, dir_id: u32) {
        if let Some(tree) = &self.tree {
            if (dir_id as usize) < tree.nodes.len() && tree.node(dir_id).is_dir {
                self.current_dir = dir_id;
                self.selected_node = None;
                self.hovered_tile = None;
                self.hovered_group = None;
                self.scroll_y = 0.0;
                self.treemap_dirty = true;
                self.invalidate();
            }
        }
    }

    fn navigate_up(&mut self) {
        if let Some(tree) = &self.tree {
            let parent = tree.node(self.current_dir).parent;
            if parent != NO_PARENT {
                self.navigate_to_dir(parent);
            }
        }
    }

    fn switch_tab(&mut self, tab: ViewTab) {
        if self.active_tab != tab {
            self.active_tab = tab;
            self.scroll_y = 0.0;
            self.hovered_tile = None;
            self.hovered_group = None;
            if tab == ViewTab::Treemap {
                self.treemap_dirty = true;
            } else if tab == ViewTab::Duplicates && self.dupes_report.is_none() && self.tree.is_some() {
                self.start_dupes_scan();
            }
            self.invalidate();
        }
    }

    fn action_copy_path(&mut self, node_id: u32) {
        if let Some(tree) = &self.tree {
            let path = tree.full_path(node_id);
            if copy_to_clipboard(self.hwnd, &path) {
                self.set_toast(format!("Copied path: {}", path), theme::ACCENT_PRIMARY);
                self.invalidate();
            }
        }
    }

    fn action_reveal(&mut self, node_id: u32) {
        self.deferred = self
            .tree
            .as_ref()
            .map(|tree| Deferred::Reveal(tree.full_path(node_id)));
    }

    fn recycle_request(&self, node_id: u32) -> Option<RecycleRequest> {
        let tree = self.tree.as_ref()?;
        if node_id == 0 {
            return None;
        }
        let node = tree.node(node_id);
        Some(RecycleRequest {
            node: node_id,
            tree_version: self.tree_version,
            path: tree.full_path(node_id),
            name: node.name.to_string(),
            size: format_bytes(node.size),
            is_dir: node.is_dir,
        })
    }

    fn finish_recycle(&mut self, request: RecycleRequest, outcome: RecycleOutcome) {
        let (message, color) = match outcome {
            RecycleOutcome::Done => {
                if request.tree_version == self.tree_version {
                    self.forget_node(request.node);
                }
                self.refresh_drives();
                (
                    format!("Removed '{}' ({})", request.name, request.size),
                    theme::ACCENT_SUCCESS,
                )
            }
            RecycleOutcome::Cancelled => ("Nothing was deleted".to_string(), theme::ACCENT_WARNING),
            RecycleOutcome::PathTooLong => (
                format!("'{}' is too deep for the Recycle Bin (path over 259 characters)", request.name),
                theme::ACCENT_DANGER,
            ),
            RecycleOutcome::Failed => (
                format!("Could not remove '{}': it is in use or access is denied", request.name),
                theme::ACCENT_DANGER,
            ),
        };
        self.set_toast(message, color);
        self.invalidate();
    }

    /// Drops a deleted item from the tree and leaves its folder if that was the one on screen.
    fn forget_node(&mut self, node_id: u32) {
        let Some(tree) = self.tree.as_mut().map(Rc::make_mut) else {
            return;
        };
        tree.mark_deleted(node_id);
        while tree.node(self.current_dir).deleted {
            self.current_dir = tree.node(self.current_dir).parent;
        }
        if self.selected_node.is_some_and(|id| tree.node(id).deleted) {
            self.selected_node = None;
        }
        self.tree_version += 1;
        if let Some(rep) = &mut self.dupes_report {
            if let Some(t) = &self.tree {
                rep.prune_deleted(t, self.tree_version);
            }
        }
        self.hovered_tile = None;
        self.hovered_group = None;
        self.treemap_dirty = true;
    }

    // ---------- Layout & Rendering ----------

    fn layout_rects(&self) -> LayoutMetrics {
        let s = self.scale;
        let w = self.width.max(1) as f32;
        let h = self.height.max(1) as f32;

        let top_h = dp(56.0, s);
        let nav_h = dp(42.0, s);
        let status_h = dp(28.0, s);
        let pad = dp(12.0, s);

        let top_bar = RectF::new(0.0, 0.0, w, top_h);
        let nav_bar = RectF::new(0.0, top_h, w, nav_h);
        let status_bar = RectF::new(0.0, (h - status_h).max(top_h + nav_h), w, status_h);
        let body = RectF::new(
            0.0,
            top_h + nav_h,
            w,
            (status_bar.y - (top_h + nav_h)).max(0.0),
        );

        let sidebar_w = dp(312.0, s).min(w * 0.34).max(dp(250.0, s));
        let treemap_frame = RectF::new(
            pad,
            body.y + pad,
            (body.width - sidebar_w - pad * 3.0).max(60.0),
            (body.height - pad * 2.0).max(60.0),
        );
        let treemap_inner = treemap_frame.inset(dp(6.0, s), dp(6.0, s));
        let sidebar = RectF::new(
            treemap_frame.right() + pad,
            body.y + pad,
            sidebar_w,
            treemap_frame.height,
        );

        LayoutMetrics {
            top_bar,
            nav_bar,
            body,
            status_bar,
            treemap_frame,
            treemap_inner,
            sidebar,
            pad,
        }
    }

    fn ensure_treemap_cache(&mut self, ref_hdc: HDC, metrics: &LayoutMetrics) {
        if self.active_tab != ViewTab::Treemap {
            return;
        }
        let Some(tree) = &self.tree else {
            return;
        };

        let tw = (metrics.treemap_inner.width.round() as i32).max(1);
        let th = (metrics.treemap_inner.height.round() as i32).max(1);
        let resized = self.treemap_surface.ensure_size(ref_hdc, tw, th);

        let bounds_changed = (self.treemap_layout.bounds.x - metrics.treemap_inner.x).abs() > 0.5
            || (self.treemap_layout.bounds.y - metrics.treemap_inner.y).abs() > 0.5
            || (self.treemap_layout.bounds.width - metrics.treemap_inner.width).abs() > 0.5
            || (self.treemap_layout.bounds.height - metrics.treemap_inner.height).abs() > 0.5;

        if !self.treemap_dirty && !resized && !bounds_changed {
            return;
        }

        let query = Query::parse(&self.search_query);
        self.treemap_layout = compute_treemap(
            tree,
            self.current_dir,
            metrics.treemap_inner,
            self.scale,
            &query,
            self.category_filter,
        );

        if let Some(canvas) = Canvas::from_hdc(self.treemap_surface.hdc) {
            let s = self.scale;
            let ox = metrics.treemap_inner.x;
            let oy = metrics.treemap_inner.y;
            canvas.clear(theme::BG_BASE);

            // 1. Folder frames and headers
            for grp in &self.treemap_layout.groups {
                let local_r = RectF::new(grp.rect.x - ox, grp.rect.y - oy, grp.rect.width, grp.rect.height);
                let local_hdr = RectF::new(
                    grp.header_rect.x - ox,
                    grp.header_rect.y - oy,
                    grp.header_rect.width,
                    grp.header_rect.height,
                );
                let rad = dp(4.0, s);
                canvas.fill_round_rect(local_r, rad, theme::BG_GROUP);
                canvas.fill_rect(local_hdr, theme::BG_GROUP_HEADER);
                canvas.stroke_round_rect(local_r, rad, theme::BORDER_SUBTLE, 1.0);

                // Category accent pip on left of folder header
                let pip = RectF::new(
                    local_hdr.x + dp(5.0, s),
                    local_hdr.y + dp(4.5, s),
                    dp(3.0, s),
                    (local_hdr.height - dp(9.0, s)).max(4.0),
                );
                canvas.fill_round_rect(pip, dp(1.5, s), grp.category.accent());

                let node = tree.node(grp.node_id);
                let sz_txt = format_bytes_compact(grp.size);
                let sz_w = dp(54.0, s);
                if local_hdr.width > dp(115.0, s) {
                    let name_r = RectF::new(
                        local_hdr.x + dp(12.0, s),
                        local_hdr.y,
                        (local_hdr.width - sz_w - dp(16.0, s)).max(10.0),
                        local_hdr.height,
                    );
                    let size_r = RectF::new(
                        local_hdr.right() - sz_w - dp(4.0, s),
                        local_hdr.y,
                        sz_w,
                        local_hdr.height,
                    );
                    canvas.draw_text(
                        &node.name,
                        name_r,
                        self.fonts.small_bold,
                        self.fonts.fmt_left_mid,
                        theme::TEXT_PRIMARY,
                    );
                    canvas.draw_text(
                        &sz_txt,
                        size_r,
                        self.fonts.tiny,
                        self.fonts.fmt_right_mid,
                        theme::TEXT_SECONDARY,
                    );
                } else {
                    let name_r = RectF::new(
                        local_hdr.x + dp(11.0, s),
                        local_hdr.y,
                        (local_hdr.width - dp(14.0, s)).max(10.0),
                        local_hdr.height,
                    );
                    canvas.draw_text(
                        &node.name,
                        name_r,
                        self.fonts.small_bold,
                        self.fonts.fmt_left_mid,
                        theme::TEXT_PRIMARY,
                    );
                }
            }

            // 2. Tiles
            let filtering = self.treemap_layout.has_active_filter;
            for tile in &self.treemap_layout.tiles {
                let lr = RectF::new(
                    tile.rect.x - ox,
                    tile.rect.y - oy,
                    tile.rect.width,
                    tile.rect.height,
                );
                let (mut top_c, mut bot_c, _accent) = if tile.is_aggregate {
                    (0xFFD6CFC2, 0xFFC7BFB1, 0xFF8C857B)
                } else {
                    tile.category.colors()
                };

                if tile.is_dir && !tile.is_aggregate {
                    // Subtle deeper mineral tone for collapsed directories so individual files lead
                    top_c = dim_color(top_c, 0.88);
                    bot_c = dim_color(bot_c, 0.84);
                }

                if filtering && !tile.matches_filter {
                    top_c = fade_to_paper(top_c, 0.78);
                    bot_c = fade_to_paper(bot_c, 0.78);
                }

                let rad = if lr.width > dp(16.0, s) && lr.height > dp(16.0, s) {
                    dp(4.0, s)
                } else {
                    0.0
                };
                canvas.fill_round_gradient_v(lr, rad, top_c, bot_c);

                if lr.width >= dp(8.0, s) && lr.height >= dp(8.0, s) {
                    let rim_col = if filtering && tile.matches_filter {
                        theme::TEXT_PRIMARY
                    } else if filtering && !tile.matches_filter {
                        0x221C1917
                    } else {
                        0x33FDFBF7
                    };
                    let rim_w = if filtering && tile.matches_filter { 1.6 } else { 0.8 };
                    canvas.stroke_round_rect(lr.inset(0.5, 0.5), rad, rim_col, rim_w);
                }

                if lr.width >= dp(46.0, s) && lr.height >= dp(20.0, s) {
                    let label = if tile.is_aggregate {
                        format!("+{} small items", tile.aggregate_count)
                    } else {
                        let n = tree.node(tile.node_id);
                        if n.is_dir {
                            format!("{}/", n.name)
                        } else {
                            n.name.to_string()
                        }
                    };
                    let (txt_col, sub_col) = if tile.is_aggregate {
                        (theme::TEXT_SECONDARY, theme::TEXT_MUTED)
                    } else if filtering && !tile.matches_filter {
                        (with_alpha(theme::TEXT_SECONDARY, 145), with_alpha(theme::TEXT_MUTED, 130))
                    } else {
                        (theme::TEXT_ON_TILE, with_alpha(0xFFFDFBF7, 215))
                    };
                    let pad_x = dp(5.0, s);
                    let pad_y = dp(3.0, s);

                    canvas.set_clip(lr.inset(1.0, 1.0));
                    if lr.height >= dp(38.0, s) && lr.width >= dp(64.0, s) {
                        let title_r = RectF::new(
                            lr.x + pad_x,
                            lr.y + pad_y,
                            lr.width - pad_x * 2.0,
                            dp(16.0, s),
                        );
                        let sz_r = RectF::new(
                            lr.x + pad_x,
                            lr.y + pad_y + dp(16.0, s),
                            lr.width - pad_x * 2.0,
                            dp(15.0, s),
                        );
                        // Shadow keeps white text readable on the amber and green tiles
                        if !filtering || tile.matches_filter {
                            canvas.draw_text(
                                &label,
                                RectF::new(title_r.x + 1.0, title_r.y + 1.0, title_r.width, title_r.height),
                                self.fonts.small_bold,
                                self.fonts.fmt_left_top,
                                theme::TEXT_SHADOW,
                            );
                        }
                        canvas.draw_text(
                            &label,
                            title_r,
                            self.fonts.small_bold,
                            self.fonts.fmt_left_top,
                            txt_col,
                        );
                        canvas.draw_text(
                            &format_bytes_compact(tile.size),
                            sz_r,
                            self.fonts.tiny,
                            self.fonts.fmt_left_top,
                            sub_col,
                        );
                    } else {
                        let single_r = RectF::new(
                            lr.x + pad_x,
                            lr.y + dp(1.0, s),
                            lr.width - pad_x * 2.0,
                            lr.height - dp(2.0, s),
                        );
                        canvas.draw_text(
                            &label,
                            single_r,
                            self.fonts.tiny,
                            self.fonts.fmt_left_mid,
                            txt_col,
                        );
                    }
                    canvas.reset_clip();
                }
            }
        }

        self.treemap_dirty = false;
    }

    fn paint(&mut self) {
        let mut ps = PAINTSTRUCT {
            hdc: null_mut(),
            fErase: 0,
            rcPaint: RECT::default(),
            fRestore: 0,
            fIncUpdate: 0,
            rgbReserved: [0; 32],
        };
        let screen_hdc = unsafe { BeginPaint(self.hwnd, &mut ps) };
        if screen_hdc.is_null() {
            return;
        }

        let mut rc = RECT::default();
        unsafe {
            GetClientRect(self.hwnd, &mut rc);
        }
        let w = (rc.right - rc.left).max(1);
        let h = (rc.bottom - rc.top).max(1);
        self.width = w;
        self.height = h;
        self.fonts.ensure_scale(self.scale);
        self.frame_surface.ensure_size(screen_hdc, w, h);

        let metrics = self.layout_rects();
        self.ensure_treemap_cache(screen_hdc, &metrics);

        // Optional QA demo hover on first tile for screenshot inspection
        if self.config.hover_first_tile
            && self.hovered_tile.is_none()
            && self.active_tab == ViewTab::Treemap
            && !self.treemap_layout.tiles.is_empty()
        {
            let t = self.treemap_layout.tiles[0].rect;
            self.hovered_tile = Some(0);
            self.mouse_x = t.x + t.width * 0.48;
            self.mouse_y = t.y + t.height * 0.45;
            self.mouse_inside = true;
        }

        self.hit_zones.clear();

        if let Some(canvas) = Canvas::from_hdc(self.frame_surface.hdc) {
            canvas.clear(theme::BG_BASE);

            // Top Chrome & Navigation Bar
            self.draw_top_bar(&canvas, &metrics);
            self.draw_nav_bar(&canvas, &metrics);

            // Main Content
            if self.tree.is_none() && self.active_scan.is_some() {
                self.draw_initial_scan_view(&canvas, &metrics);
            } else {
                match self.active_tab {
                    ViewTab::Treemap => self.draw_treemap_view(&canvas, &metrics),
                    ViewTab::Folders => self.draw_folders_view(&canvas, &metrics),
                    ViewTab::LargestFiles => self.draw_largest_files_view(&canvas, &metrics),
                    ViewTab::FileTypes => self.draw_file_types_view(&canvas, &metrics),
                    ViewTab::Duplicates => self.draw_duplicates_view(&canvas, &metrics),
                }
            }

            // Live indeterminate scanning bar along top of body while rescanning
            if self.active_scan.is_some() || self.dupes_scanning {
                self.draw_scanning_ribbon(&canvas, &metrics);
            }

            // Status Bar
            self.draw_status_bar(&canvas, &metrics);

            // Floating Treemap HUD Tooltip (always painted topmost)
            if self.active_tab == ViewTab::Treemap && self.mouse_inside {
                self.draw_treemap_tooltip(&canvas, &metrics);
            }
        }

        self.frame_surface.blit_to(screen_hdc, 0, 0);
        unsafe {
            EndPaint(self.hwnd, &ps);
        }

        // The layout may have moved under a still cursor (scrolling, new tab, new data)
        if self.mouse_inside && self.update_hovered_zone() {
            self.invalidate();
        }

        // Handle automated visual QA screenshot capture once scan finishes
        if let Some(shot_path) = self.config.screenshot_path.clone() {
            let dupes_ready = self.active_tab != ViewTab::Duplicates
                || (!self.dupes_scanning && self.dupes_report.is_some());
            if !self.screenshot_captured
                && self.active_scan.is_none()
                && self.tree.is_some()
                && dupes_ready
            {
                self.screenshot_captured = true;
                let _ = self.frame_surface.save_bmp(&shot_path);
                unsafe {
                    PostQuitMessage(0);
                }
            }
        }
    }

    fn is_hovered_action(&self, target: &HitAction) -> bool {
        self.hovered_zone.as_ref().is_some_and(|z| &z.action == target)
    }

    /// Looks up the zone under the cursor and reports whether it changed.
    fn update_hovered_zone(&mut self) -> bool {
        let zone = self
            .hit_test_zone(self.mouse_x, self.mouse_y)
            .map(|i| self.hit_zones[i].clone());
        let changed = zone.as_ref().map(|z| &z.action) != self.hovered_zone.as_ref().map(|z| &z.action);
        self.hovered_zone = zone;
        changed
    }

    /// Row ids for the Folders and Largest Files tables, filtered and sorted.
    fn table_rows(&mut self, tree: &FsTree) -> Rc<Vec<u32>> {
        let key = RowKey {
            tree_version: self.tree_version,
            tab: self.active_tab,
            dir: self.current_dir,
            query: self.query(),
            category: self.category_filter,
            sort_col: self.sort_col,
            sort_desc: self.sort_desc,
        };
        if let Some((cached_key, rows)) = &self.row_cache {
            if *cached_key == key {
                return Rc::clone(rows);
            }
        }

        let mut rows: Vec<u32> = if key.tab == ViewTab::Folders {
            tree.children_of(key.dir)
                .iter()
                .copied()
                .filter(|&id| {
                    let n = tree.node(id);
                    !n.deleted
                        && key.category.is_none_or(|cat| n.is_dir || n.category == cat)
                        && key.query.matches_name(tree, id)
                })
                .collect()
        } else {
            largest_matching(tree, &key.query, key.category, MAX_LARGEST)
        };

        if key.sort_col == SortCol::Name {
            rows.sort_by_cached_key(|&id| tree.node(id).name.to_lowercase());
        } else {
            rows.sort_by(|&a, &b| {
                let (na, nb) = (tree.node(a), tree.node(b));
                match key.sort_col {
                    SortCol::Items => (na.file_count + na.dir_count).cmp(&(nb.file_count + nb.dir_count)),
                    SortCol::Category => na.category.label().cmp(nb.category.label()),
                    SortCol::Modified => na.modified.cmp(&nb.modified),
                    _ => na.size.cmp(&nb.size),
                }
            });
        }
        if key.sort_desc {
            rows.reverse();
        }

        let rows = Rc::new(rows);
        self.row_cache = Some((key, Rc::clone(&rows)));
        rows
    }

    fn category_totals(&mut self, tree: &FsTree) -> [CategoryStat; 9] {
        match self.category_cache {
            Some((version, dir, totals)) if (version, dir) == (self.tree_version, self.current_dir) => totals,
            _ => {
                let totals = tree.subtree_category_totals(self.current_dir);
                self.category_cache = Some((self.tree_version, self.current_dir, totals));
                totals
            }
        }
    }

    fn push_zone(&mut self, rect: RectF, action: HitAction, pointer: bool, ibeam: bool) {
        self.hit_zones.push(HitZone {
            rect,
            action,
            pointer,
            ibeam,
        });
    }

    fn draw_top_bar(&mut self, c: &Canvas, m: &LayoutMetrics) {
        let s = self.scale;
        c.fill_rect(m.top_bar, theme::BG_CHROME);
        c.draw_line(
            0.0,
            m.top_bar.bottom() - 1.0,
            m.top_bar.width,
            m.top_bar.bottom() - 1.0,
            theme::BORDER_SUBTLE,
            1.0,
        );

        // Brand Logo + Title
        let logo_sz = dp(28.0, s);
        let logo_x = dp(14.0, s);
        let logo_y = (m.top_bar.height - logo_sz) * 0.5;
        c.draw_app_logo(logo_x, logo_y, logo_sz);

        let brand_r = RectF::new(
            logo_x + logo_sz + dp(10.0, s),
            dp(8.0, s),
            dp(106.0, s),
            dp(22.0, s),
        );
        c.draw_text(
            "StrataDisk",
            brand_r,
            self.fonts.title,
            self.fonts.fmt_left_mid,
            theme::TEXT_PRIMARY,
        );
        let sub_r = RectF::new(
            brand_r.x,
            dp(29.0, s),
            dp(106.0, s),
            dp(15.0, s),
        );
        c.draw_text(
            "Disk space map",
            sub_r,
            self.fonts.tiny,
            self.fonts.fmt_left_mid,
            theme::TEXT_MUTED,
        );

        // Right-aligned controls first so we know exact remaining width for drive pills
        let btn_h = dp(32.0, s);
        let btn_y = (m.top_bar.height - btn_h) * 0.5;
        let gap = dp(8.0, s);
        let mut rx = m.top_bar.width - dp(14.0, s);

        // Export button
        let exp_w = dp(76.0, s);
        rx -= exp_w;
        let exp_r = RectF::new(rx, btn_y, exp_w, btn_h);
        self.draw_button(c, exp_r, "Export", &HitAction::Export, false, false);
        rx -= gap;

        // Rescan / Stop button
        let is_scanning = self.active_scan.is_some();
        let scan_w = dp(82.0, s);
        rx -= scan_w;
        let scan_r = RectF::new(rx, btn_y, scan_w, btn_h);
        self.draw_button(
            c,
            scan_r,
            if is_scanning { "Stop" } else { "Rescan" },
            &HitAction::RescanOrCancel,
            !is_scanning,
            is_scanning,
        );
        rx -= gap;

        // Browse Folder button
        let browse_w = dp(92.0, s);
        rx -= browse_w;
        let browse_r = RectF::new(rx, btn_y, browse_w, btn_h);
        self.draw_button(c, browse_r, "Browse...", &HitAction::Browse, false, false);
        rx -= gap;

        // Search input box
        let search_w = dp(236.0, s).min((m.top_bar.width * 0.24).max(dp(150.0, s)));
        rx -= search_w;
        let search_r = RectF::new(rx, btn_y, search_w, btn_h);
        self.draw_search_box(c, search_r);
        rx -= dp(14.0, s);

        // Drive Quick-Pills between brand and search box
        let mut dx = brand_r.right() + dp(12.0, s);
        let drives_snapshot = self.drives.clone();
        let active_root = self
            .tree
            .as_ref()
            .map(|t| t.root_path.to_ascii_uppercase())
            .unwrap_or_default();

        for (i, d) in drives_snapshot.iter().enumerate() {
            let pill_w = dp(148.0, s);
            if dx + pill_w > rx {
                break;
            }
            let pr = RectF::new(dx, btn_y, pill_w, btn_h);
            let act = HitAction::Drive(i);
            let hovered = self.is_hovered_action(&act);
            let is_active = active_root.starts_with(&d.letter.to_ascii_uppercase());

            let bg = if is_active {
                theme::BG_SELECTED
            } else if hovered {
                theme::BG_ELEVATED
            } else {
                theme::BG_SURFACE
            };
            let border = if is_active {
                theme::ACCENT_PRIMARY
            } else if hovered {
                theme::BORDER_STRONG
            } else {
                theme::BORDER_SUBTLE
            };

            c.fill_round_rect(pr, dp(6.0, s), bg);
            c.stroke_round_rect(pr, dp(6.0, s), border, 1.0);
            c.draw_drive_icon(
                pr.x + dp(8.0, s),
                pr.y + dp(6.0, s),
                dp(15.0, s),
                if is_active {
                    theme::ACCENT_PRIMARY
                } else {
                    theme::TEXT_SECONDARY
                },
            );

            let top_lbl = format!("{}  {} free", d.letter, format_bytes_compact(d.free_bytes));
            c.draw_text(
                &top_lbl,
                RectF::new(
                    pr.x + dp(27.0, s),
                    pr.y + dp(3.0, s),
                    pr.width - dp(33.0, s),
                    dp(16.0, s),
                ),
                self.fonts.small_bold,
                self.fonts.fmt_left_mid,
                theme::TEXT_PRIMARY,
            );

            // Mini capacity usage bar along bottom of drive pill
            let bar_r = RectF::new(
                pr.x + dp(27.0, s),
                pr.bottom() - dp(7.5, s),
                pr.width - dp(35.0, s),
                dp(3.5, s),
            );
            c.fill_round_rect(bar_r, dp(2.0, s), theme::BORDER_SUBTLE);
            let frac = d.used_fraction();
            let fill_col = if frac >= 0.90 {
                theme::ACCENT_DANGER
            } else if frac >= 0.75 {
                theme::ACCENT_WARNING
            } else {
                theme::ACCENT_PRIMARY
            };
            let fill_r = RectF::new(bar_r.x, bar_r.y, (bar_r.width * frac).max(dp(3.0, s)), bar_r.height);
            c.fill_round_rect(fill_r, dp(2.0, s), fill_col);

            self.push_zone(pr, act, true, false);
            dx += pill_w + dp(6.0, s);
        }
    }

    fn draw_button(
        &mut self,
        c: &Canvas,
        rect: RectF,
        label: &str,
        action: &HitAction,
        primary: bool,
        danger: bool,
    ) {
        let s = self.scale;
        let hovered = self.is_hovered_action(action);
        let (bg, border, fg) = if danger {
            (
                if hovered { 0xFF991B1B } else { theme::ACCENT_DANGER },
                theme::ACCENT_DANGER,
                theme::TEXT_ON_TILE,
            )
        } else if primary {
            (
                if hovered { 0xFF312C28 } else { theme::TEXT_PRIMARY },
                theme::TEXT_PRIMARY,
                theme::TEXT_ON_TILE,
            )
        } else {
            (
                if hovered {
                    theme::BG_ELEVATED
                } else {
                    theme::BG_SURFACE
                },
                if hovered {
                    theme::BORDER_STRONG
                } else {
                    theme::BORDER_SUBTLE
                },
                theme::TEXT_PRIMARY,
            )
        };
        c.fill_round_rect(rect, dp(8.0, s), bg);
        c.stroke_round_rect(rect, dp(8.0, s), border, 1.0);
        c.draw_text(
            label,
            rect,
            self.fonts.small_bold,
            self.fonts.fmt_center_mid,
            fg,
        );
        self.push_zone(rect, action.clone(), true, false);
    }

    fn draw_search_box(&mut self, c: &Canvas, rect: RectF) {
        let s = self.scale;
        let hovered = self.is_hovered_action(&HitAction::SearchBox);
        let bg = if self.search_focused {
            theme::BG_SURFACE
        } else if hovered {
            theme::BG_ELEVATED
        } else {
            theme::BG_SURFACE
        };
        let border = if self.search_focused {
            theme::BORDER_FOCUS
        } else if hovered {
            theme::BORDER_STRONG
        } else {
            theme::BORDER_SUBTLE
        };

        c.fill_round_rect(rect, dp(8.0, s), bg);
        c.stroke_round_rect(rect, dp(8.0, s), border, if self.search_focused { 1.4 } else { 1.0 });

        c.draw_search_icon(
            rect.x + dp(14.0, s),
            rect.y + rect.height * 0.5,
            dp(13.0, s),
            if self.search_focused {
                theme::ACCENT_PRIMARY
            } else {
                theme::TEXT_MUTED
            },
        );

        let has_text = !self.search_query.is_empty();
        let clear_space = if has_text { dp(24.0, s) } else { dp(8.0, s) };
        let txt_r = RectF::new(
            rect.x + dp(27.0, s),
            rect.y,
            (rect.width - dp(27.0, s) - clear_space).max(20.0),
            rect.height,
        );

        if has_text {
            c.draw_text(
                &self.search_query,
                txt_r,
                self.fonts.small,
                self.fonts.fmt_left_mid,
                theme::TEXT_PRIMARY,
            );
        } else {
            c.draw_text(
                "Search name, .ext, >10MB",
                txt_r,
                self.fonts.small,
                self.fonts.fmt_left_mid,
                theme::TEXT_MUTED,
            );
        }

        // Blinking caret when focused
        if self.search_focused {
            let phase = (self.anim_started.elapsed().as_millis() / 530) % 2;
            if phase == 0 {
                let text_w = if has_text {
                    c.measure_text_width(&self.search_query, self.fonts.small, self.fonts.fmt_left_mid)
                } else {
                    0.0
                };
                let cx = (txt_r.x + text_w + dp(1.0, s)).min(txt_r.right() - 1.0);
                c.draw_line(
                    cx,
                    rect.y + dp(7.0, s),
                    cx,
                    rect.bottom() - dp(7.0, s),
                    theme::ACCENT_PRIMARY,
                    1.5,
                );
            }
        }

        self.push_zone(rect, HitAction::SearchBox, false, true);

        if has_text {
            let clear_r = RectF::new(
                rect.right() - dp(22.0, s),
                rect.y + dp(5.0, s),
                dp(18.0, s),
                rect.height - dp(10.0, s),
            );
            let chov = self.is_hovered_action(&HitAction::SearchClear);
            c.draw_text(
                "x",
                clear_r,
                self.fonts.small_bold,
                self.fonts.fmt_center_mid,
                if chov {
                    theme::TEXT_PRIMARY
                } else {
                    theme::TEXT_MUTED
                },
            );
            self.push_zone(clear_r, HitAction::SearchClear, true, false);
        }
    }

    fn draw_nav_bar(&mut self, c: &Canvas, m: &LayoutMetrics) {
        let s = self.scale;
        c.fill_rect(m.nav_bar, theme::BG_NAV);
        c.draw_line(
            0.0,
            m.nav_bar.bottom() - 1.0,
            m.nav_bar.width,
            m.nav_bar.bottom() - 1.0,
            theme::BORDER_SUBTLE,
            1.0,
        );

        // Right-aligned 5 Segmented View Tabs
        let tabs = [
            ViewTab::Treemap,
            ViewTab::Folders,
            ViewTab::LargestFiles,
            ViewTab::FileTypes,
            ViewTab::Duplicates,
        ];
        let tab_h = dp(28.0, s);
        let tab_y = m.nav_bar.y + (m.nav_bar.height - tab_h) * 0.5;
        let tab_widths = [
            dp(80.0, s),
            dp(72.0, s),
            dp(100.0, s),
            dp(82.0, s),
            dp(86.0, s),
        ];
        let track_pad = dp(3.0, s);
        let total_tabs_w: f32 = tab_widths.iter().sum::<f32>() + track_pad * 2.0;
        let track_x = m.nav_bar.width - dp(14.0, s) - total_tabs_w;
        let track_r = RectF::new(track_x, tab_y - dp(1.0, s), total_tabs_w, tab_h + dp(2.0, s));
        c.fill_round_rect(track_r, dp(7.0, s), theme::BG_SURFACE);
        c.stroke_round_rect(track_r, dp(7.0, s), theme::BORDER_SUBTLE, 1.0);

        let mut tx = track_x + track_pad;
        for (tab, &tw) in tabs.iter().zip(tab_widths.iter()) {
            let tr = RectF::new(tx, tab_y + dp(1.0, s), tw, tab_h - dp(2.0, s));
            let act = HitAction::Tab(*tab);
            let active = self.active_tab == *tab;
            let hov = self.is_hovered_action(&act);
            if active {
                c.fill_round_rect(tr, dp(6.0, s), theme::BG_SURFACE);
                c.stroke_round_rect(tr, dp(6.0, s), theme::BORDER_STRONG, 1.0);
            } else if hov {
                c.fill_round_rect(tr, dp(6.0, s), theme::BG_ELEVATED);
            }
            c.draw_text(
                tab.label(),
                tr,
                if active {
                    self.fonts.small_bold
                } else {
                    self.fonts.small
                },
                self.fonts.fmt_center_mid,
                if active {
                    theme::TEXT_PRIMARY
                } else if hov {
                    theme::TEXT_PRIMARY
                } else {
                    theme::TEXT_SECONDARY
                },
            );
            self.push_zone(tr, act, true, false);
            tx += tw;
        }

        // Left: Up button + Interactive Breadcrumbs
        let mut bx = dp(14.0, s);
        let can_up = self
            .tree
            .as_ref()
            .map(|t| t.node(self.current_dir).parent != NO_PARENT)
            .unwrap_or(false);

        let up_w = dp(56.0, s);
        let up_r = RectF::new(bx, tab_y, up_w, tab_h);
        let up_hov = can_up && self.is_hovered_action(&HitAction::NavUp);
        c.fill_round_rect(
            up_r,
            dp(5.0, s),
            if up_hov {
                theme::BG_ELEVATED
            } else {
                theme::BG_SURFACE
            },
        );
        c.stroke_round_rect(
            up_r,
            dp(5.0, s),
            if up_hov {
                theme::BORDER_STRONG
            } else {
                theme::BORDER_SUBTLE
            },
            1.0,
        );
        let up_col = if can_up {
            theme::TEXT_PRIMARY
        } else {
            theme::TEXT_MUTED
        };
        c.draw_up_icon(up_r.x + dp(14.0, s), up_r.y + up_r.height * 0.5, dp(12.0, s), up_col);
        c.draw_text(
            "Up",
            RectF::new(up_r.x + dp(23.0, s), up_r.y, up_r.width - dp(26.0, s), up_r.height),
            self.fonts.small_bold,
            self.fonts.fmt_left_mid,
            up_col,
        );
        if can_up {
            self.push_zone(up_r, HitAction::NavUp, true, false);
        }
        bx += up_w + dp(10.0, s);

        let crumb_max_x = track_x - dp(16.0, s);
        let crumbs = self
            .tree
            .as_ref()
            .map(|t| t.breadcrumbs(self.current_dir))
            .unwrap_or_default();

        if !crumbs.is_empty() && bx < crumb_max_x {
            // Measure and collapse middle segments cleanly if too wide
            let sep_w = dp(14.0, s);
            let mut widths: Vec<f32> = crumbs
                .iter()
                .map(|(_, lbl)| {
                    (c.measure_text_width(lbl, self.fonts.small_bold, self.fonts.fmt_left_mid)
                        + dp(14.0, s))
                    .clamp(dp(32.0, s), dp(220.0, s))
                })
                .collect();

            let total_w: f32 =
                widths.iter().sum::<f32>() + sep_w * (crumbs.len().saturating_sub(1) as f32);
            let avail_w = crumb_max_x - bx;

            let display_indices: Vec<Option<usize>> = if total_w <= avail_w || crumbs.len() <= 2 {
                (0..crumbs.len()).map(Some).collect()
            } else {
                let mut kept = vec![Some(0), None];
                let mut used = widths[0] + dp(26.0, s) + sep_w * 2.0;
                let mut tail = Vec::new();
                for i in (1..crumbs.len()).rev() {
                    let need = widths[i] + if tail.is_empty() { 0.0 } else { sep_w };
                    if used + need <= avail_w || tail.is_empty() {
                        used += need;
                        tail.push(Some(i));
                    } else {
                        break;
                    }
                }
                tail.reverse();
                kept.extend(tail);
                kept
            };

            for (pos, idx_opt) in display_indices.iter().enumerate() {
                if pos > 0 {
                    let sr = RectF::new(bx, tab_y, sep_w, tab_h);
                    c.draw_text(
                        ">",
                        sr,
                        self.fonts.small,
                        self.fonts.fmt_center_mid,
                        theme::TEXT_MUTED,
                    );
                    bx += sep_w;
                }
                match idx_opt {
                    None => {
                        let er = RectF::new(bx, tab_y, dp(22.0, s), tab_h);
                        c.draw_text(
                            "...",
                            er,
                            self.fonts.small,
                            self.fonts.fmt_center_mid,
                            theme::TEXT_MUTED,
                        );
                        bx += er.width;
                    }
                    Some(ci) => {
                        let ci = *ci;
                        let (nid, ref lbl) = crumbs[ci];
                        let is_last = ci + 1 == crumbs.len();
                        let w_seg = widths[ci].min((crumb_max_x - bx).max(dp(32.0, s)));
                        widths[ci] = w_seg;
                        let seg_r = RectF::new(bx, tab_y, w_seg, tab_h);
                        let act = HitAction::Breadcrumb(nid);
                        let hov = self.is_hovered_action(&act);
                        if hov && !is_last {
                            c.fill_round_rect(seg_r, dp(5.0, s), theme::BG_ELEVATED);
                        }
                        c.draw_text(
                            lbl,
                            seg_r.inset(dp(5.0, s), 0.0),
                            if is_last {
                                self.fonts.small_bold
                            } else {
                                self.fonts.small
                            },
                            self.fonts.fmt_left_mid,
                            if is_last {
                                theme::TEXT_PRIMARY
                            } else if hov {
                                theme::ACCENT_PRIMARY
                            } else {
                                theme::TEXT_SECONDARY
                            },
                        );
                        if !is_last {
                            self.push_zone(seg_r, act, true, false);
                        }
                        bx += w_seg;
                    }
                }
            }
        }
    }

    fn draw_scanning_ribbon(&self, c: &Canvas, m: &LayoutMetrics) {
        let s = self.scale;
        let bar_h = dp(3.0, s);
        let y = m.body.y;
        c.fill_rect(RectF::new(0.0, y, m.body.width, bar_h), theme::BORDER_SUBTLE);

        let elapsed = self.anim_started.elapsed().as_secs_f32();
        let cycle = (elapsed * 0.85) % 1.0;
        let seg_w = m.body.width * 0.28;
        let sx = -seg_w + cycle * (m.body.width + seg_w);
        c.fill_gradient_h(
            RectF::new(sx, y, seg_w, bar_h),
            with_alpha(theme::ACCENT_PRIMARY, 0),
            theme::ACCENT_PRIMARY,
        );
    }

    fn draw_initial_scan_view(&self, c: &Canvas, m: &LayoutMetrics) {
        let s = self.scale;
        let Some(scan) = &self.active_scan else {
            return;
        };
        let card_w = dp(480.0, s).min(m.body.width - dp(40.0, s));
        let card_h = dp(208.0, s);
        let card = RectF::new(
            (m.body.width - card_w) * 0.5,
            m.body.y + (m.body.height - card_h) * 0.44,
            card_w,
            card_h,
        );
        c.fill_round_rect(card, dp(12.0, s), theme::BG_SURFACE);
        c.stroke_round_rect(card, dp(12.0, s), theme::BORDER_STRONG, 1.0);

        let pad = dp(22.0, s);
        c.draw_app_logo(card.x + pad, card.y + pad, dp(34.0, s));
        c.draw_text(
            "Scanning...",
            RectF::new(
                card.x + pad + dp(46.0, s),
                card.y + pad,
                card.width - pad * 2.0 - dp(46.0, s),
                dp(20.0, s),
            ),
            self.fonts.title,
            self.fonts.fmt_left_mid,
            theme::TEXT_PRIMARY,
        );
        c.draw_text(
            &scan.target_path,
            RectF::new(
                card.x + pad + dp(46.0, s),
                card.y + pad + dp(20.0, s),
                card.width - pad * 2.0 - dp(46.0, s),
                dp(16.0, s),
            ),
            self.fonts.small,
            self.fonts.fmt_path_mid,
            theme::TEXT_SECONDARY,
        );

        let files = scan.files_scanned.load(Ordering::Relaxed);
        let dirs = scan.dirs_scanned.load(Ordering::Relaxed);
        let bytes = scan.bytes_scanned.load(Ordering::Relaxed);
        let secs = scan.started_at.elapsed().as_secs_f64().max(0.05);
        let rate = (files as f64 / secs) as u64;

        let stats_y = card.y + dp(82.0, s);
        let col_w = (card.width - pad * 2.0) / 3.0;
        let items = [
            ("Files scanned", format_count(files)),
            ("Folders", format_count(dirs)),
            ("Total size", format_bytes(bytes)),
        ];
        for (i, (lbl, val)) in items.iter().enumerate() {
            let x = card.x + pad + col_w * i as f32;
            c.draw_text(
                lbl,
                RectF::new(x, stats_y, col_w, dp(14.0, s)),
                self.fonts.tiny,
                self.fonts.fmt_left_mid,
                theme::TEXT_MUTED,
            );
            c.draw_text(
                val,
                RectF::new(x, stats_y + dp(16.0, s), col_w, dp(26.0, s)),
                self.fonts.title,
                self.fonts.fmt_left_mid,
                theme::ACCENT_PRIMARY,
            );
        }

        // Animated bar inside card
        let bar_r = RectF::new(
            card.x + pad,
            card.bottom() - dp(48.0, s),
            card.width - pad * 2.0,
            dp(6.0, s),
        );
        c.fill_round_rect(bar_r, dp(3.0, s), theme::BG_BASE);
        let phase = (self.anim_started.elapsed().as_secs_f32() * 0.9) % 1.0;
        let chunk_w = bar_r.width * 0.34;
        let cx = bar_r.x + (bar_r.width - chunk_w) * (0.5 - 0.5 * (phase * std::f32::consts::TAU).cos());
        c.fill_round_rect(RectF::new(cx, bar_r.y, chunk_w, bar_r.height), dp(3.0, s), theme::ACCENT_PRIMARY);

        let foot = format!(
            "{} files per second",
            format_count(rate)
        );
        c.draw_text(
            &foot,
            RectF::new(card.x + pad, card.bottom() - dp(32.0, s), card.width - pad * 2.0, dp(18.0, s)),
            self.fonts.small,
            self.fonts.fmt_left_mid,
            theme::TEXT_SECONDARY,
        );
    }

    fn draw_treemap_view(&mut self, c: &Canvas, m: &LayoutMetrics) {
        let s = self.scale;

        // Outer treemap container frame
        c.fill_round_rect(m.treemap_frame, dp(10.0, s), theme::BG_SURFACE);
        c.stroke_round_rect(m.treemap_frame, dp(10.0, s), theme::BORDER_SUBTLE, 1.0);

        let has_tiles = !self.treemap_layout.tiles.is_empty();
        if has_tiles {
            // The treemap itself only changes with its layout; hover and selection are drawn on top
            self.treemap_surface.blit_to(
                self.frame_surface.hdc,
                m.treemap_inner.x.round() as i32,
                m.treemap_inner.y.round() as i32,
            );

            // Overlay hovered group header highlight
            if let Some(gid) = self.hovered_group {
                if let Some(grp) = self.treemap_layout.groups.iter().find(|g| g.node_id == gid) {
                    c.stroke_round_rect(grp.rect, dp(4.0, s), theme::ACCENT_PRIMARY, 2.0);
                    c.fill_rect(grp.header_rect, with_alpha(theme::ACCENT_PRIMARY, 42));
                }
            }

            // Overlay selected tile outline
            if let Some(sel_id) = self.selected_node {
                for tile in &self.treemap_layout.tiles {
                    if tile.node_id == sel_id {
                        c.stroke_round_rect(tile.rect, dp(3.0, s), theme::ACCENT_PRIMARY, 2.2);
                        break;
                    }
                }
            }

            // Overlay hovered tile crisp warm ink outline
            if let Some(ti) = self.hovered_tile {
                if let Some(tile) = self.treemap_layout.tiles.get(ti) {
                    c.fill_round_rect(tile.rect, dp(4.0, s), 0x1EFFFFFF);
                    c.stroke_round_rect(tile.rect, dp(4.0, s), theme::TEXT_PRIMARY, 2.0);
                }
            }
        } else {
            c.draw_text(
                if self.tree.is_some() {
                    "This folder contains no non-empty files"
                } else {
                    "Nothing scanned yet. Pick a drive, browse, or drop a folder here."
                },
                m.treemap_inner,
                self.fonts.heading,
                self.fonts.fmt_center_mid,
                theme::TEXT_MUTED,
            );
        }

        // Right Sidebar: Inspector + Category Breakdown
        self.draw_sidebar(c, m.sidebar);
    }

    fn draw_sidebar(&mut self, c: &Canvas, area: RectF) {
        let s = self.scale;
        let gap = dp(10.0, s);
        let pad = dp(14.0, s);

        let inspect_id = self
            .hovered_tile
            .and_then(|ti| self.treemap_layout.tiles.get(ti))
            .filter(|t| !t.is_aggregate)
            .map(|t| t.node_id)
            .or(self.hovered_group)
            .or(self.selected_node)
            .unwrap_or(self.current_dir);

        let inspector_h = dp(264.0, s).min((area.height - dp(128.0, s)).max(dp(220.0, s)));
        let card1 = RectF::new(area.x, area.y, area.width, inspector_h);
        c.fill_round_rect(card1, dp(10.0, s), theme::BG_SURFACE);
        c.stroke_round_rect(card1, dp(10.0, s), theme::BORDER_SUBTLE, 1.0);

        if let Some(tree) = self.tree.clone() {
            let cur_dir_size = tree.node(self.current_dir).size.max(1);
            let node = tree.node(inspect_id);
            let is_hover_preview = self.hovered_tile.is_some() || self.hovered_group.is_some();

            // Header label (sentence case)
            let hdr_lbl = if is_hover_preview {
                "Inspecting"
            } else if self.selected_node.is_some() {
                "Selected item"
            } else {
                "Current folder"
            };
            c.draw_text(
                hdr_lbl,
                RectF::new(card1.x + pad, card1.y + dp(11.0, s), card1.width * 0.55, dp(14.0, s)),
                self.fonts.tiny,
                self.fonts.fmt_left_mid,
                theme::TEXT_MUTED,
            );

            // Category pill top-right
            let cat_lbl = if node.is_dir {
                "Folder"
            } else {
                node.category.short_label()
            };
            let cat_col = if node.is_dir {
                theme::ACCENT_PRIMARY
            } else {
                node.category.accent()
            };
            let pill_w = dp(68.0, s);
            let pill_r = RectF::new(
                card1.right() - pad - pill_w,
                card1.y + dp(9.0, s),
                pill_w,
                dp(19.0, s),
            );
            c.fill_round_rect(pill_r, dp(9.0, s), with_alpha(cat_col, 38));
            c.stroke_round_rect(pill_r, dp(9.0, s), with_alpha(cat_col, 140), 1.0);
            c.draw_text(
                cat_lbl,
                pill_r,
                self.fonts.tiny,
                self.fonts.fmt_center_mid,
                cat_col,
            );

            // Item name + icon
            let ny = card1.y + dp(32.0, s);
            if node.is_dir {
                c.draw_folder_icon(card1.x + pad, ny + dp(2.0, s), dp(15.0, s), theme::ACCENT_WARNING);
            } else {
                c.draw_file_icon(card1.x + pad, ny + dp(1.0, s), dp(15.0, s), cat_col);
            }
            c.draw_text(
                &node.name,
                RectF::new(
                    card1.x + pad + dp(21.0, s),
                    ny,
                    card1.width - pad * 2.0 - dp(21.0, s),
                    dp(20.0, s),
                ),
                self.fonts.heading,
                self.fonts.fmt_left_mid,
                theme::TEXT_PRIMARY,
            );

            // Full path line
            let full_p = tree.full_path(inspect_id);
            c.draw_text(
                &full_p,
                RectF::new(
                    card1.x + pad,
                    ny + dp(21.0, s),
                    card1.width - pad * 2.0,
                    dp(16.0, s),
                ),
                self.fonts.tiny,
                self.fonts.fmt_path_mid,
                theme::TEXT_MUTED,
            );

            // Hero Size + Percentage
            let hy = ny + dp(44.0, s);
            c.draw_text(
                &format_bytes(node.size),
                RectF::new(card1.x + pad, hy, card1.width * 0.62, dp(30.0, s)),
                self.fonts.hero,
                self.fonts.fmt_left_mid,
                theme::TEXT_PRIMARY,
            );
            c.draw_text(
                &format_percent(node.size, cur_dir_size),
                RectF::new(
                    card1.right() - pad - dp(76.0, s),
                    hy + dp(4.0, s),
                    dp(76.0, s),
                    dp(22.0, s),
                ),
                self.fonts.mono_bold,
                self.fonts.fmt_right_mid,
                theme::ACCENT_PRIMARY,
            );

            // Exact bytes + share progress bar
            let by = hy + dp(32.0, s);
            let bar_r = RectF::new(card1.x + pad, by, card1.width - pad * 2.0, dp(5.0, s));
            c.fill_round_rect(bar_r, dp(2.5, s), theme::BG_BASE);
            let frac = (node.size as f64 / cur_dir_size as f64).clamp(0.0, 1.0) as f32;
            c.fill_round_rect(
                RectF::new(bar_r.x, bar_r.y, (bar_r.width * frac).max(dp(3.0, s)), bar_r.height),
                dp(2.5, s),
                cat_col,
            );

            // 2x2 Mini Stat Grid \u{2014} adapts smoothly if viewport is short
            let gy = by + dp(12.0, s);
            let act_h = dp(26.0, s);
            let act_y = card1.bottom() - act_h - dp(10.0, s);
            let avail_grid_h = (act_y - gy - dp(10.0, s)).max(dp(48.0, s));
            let row_h = ((avail_grid_h - dp(4.0, s)) * 0.5).clamp(dp(26.0, s), dp(34.0, s));
            let half_w = (card1.width - pad * 2.0 - dp(8.0, s)) * 0.5;
            let stats = [
                ("Files", format_count(node.file_count)),
                ("Folders", format_count(node.dir_count)),
                ("Modified", format_filetime_local(node.modified)),
                ("Exact bytes", format_count(node.size)),
            ];
            for (i, (k, v)) in stats.iter().enumerate() {
                let col = (i % 2) as f32;
                let row = (i / 2) as f32;
                let sr = RectF::new(
                    card1.x + pad + col * (half_w + dp(8.0, s)),
                    gy + row * (row_h + dp(4.0, s)),
                    half_w,
                    row_h,
                );
                c.fill_round_rect(sr, dp(5.0, s), theme::BG_BASE);
                c.draw_text(
                    k,
                    RectF::new(sr.x + dp(7.0, s), sr.y + dp(2.0, s), sr.width - dp(12.0, s), dp(12.0, s)),
                    self.fonts.tiny,
                    self.fonts.fmt_left_mid,
                    theme::TEXT_MUTED,
                );
                c.draw_text(
                    v,
                    RectF::new(sr.x + dp(7.0, s), sr.y + row_h * 0.44, sr.width - dp(12.0, s), row_h * 0.52),
                    self.fonts.small_bold,
                    self.fonts.fmt_left_mid,
                    theme::TEXT_PRIMARY,
                );
            }

            // Quick Action Buttons along bottom of Inspector card
            let target_id = self.selected_node.unwrap_or(self.current_dir);
            let target_node = tree.node(target_id);
            let btn_gap = dp(6.0, s);
            let inner_w = card1.width - pad * 2.0;

            let can_zoom = target_node.is_dir && target_id != self.current_dir;
            let can_recycle = target_id != 0;
            let btn_count = 2 + usize::from(can_zoom) + usize::from(can_recycle);
            let bw = (inner_w - btn_gap * (btn_count.saturating_sub(1) as f32)) / btn_count as f32;
            let mut ax = card1.x + pad;

            if can_zoom {
                self.draw_button(
                    c,
                    RectF::new(ax, act_y, bw, act_h),
                    "Zoom",
                    &HitAction::ActionZoom(target_id),
                    true,
                    false,
                );
                ax += bw + btn_gap;
            }
            self.draw_button(
                c,
                RectF::new(ax, act_y, bw, act_h),
                "Reveal",
                &HitAction::ActionReveal(target_id),
                false,
                false,
            );
            ax += bw + btn_gap;
            self.draw_button(
                c,
                RectF::new(ax, act_y, bw, act_h),
                "Copy",
                &HitAction::ActionCopy(target_id),
                false,
                false,
            );
            ax += bw + btn_gap;
            if can_recycle {
                self.draw_button(
                    c,
                    RectF::new(ax, act_y, bw, act_h),
                    "Recycle",
                    &HitAction::ActionRecycle(target_id),
                    false,
                    true,
                );
            }

            // Card 2: Interactive Category Breakdown
            let card2_y = card1.bottom() + gap;
            let card2 = RectF::new(area.x, card2_y, area.width, (area.bottom() - card2_y).max(60.0));
            c.fill_round_rect(card2, dp(10.0, s), theme::BG_SURFACE);
            c.stroke_round_rect(card2, dp(10.0, s), theme::BORDER_SUBTLE, 1.0);

            c.draw_text(
                "Category breakdown",
                RectF::new(card2.x + pad, card2.y + dp(11.0, s), card2.width * 0.65, dp(15.0, s)),
                self.fonts.small_bold,
                self.fonts.fmt_left_mid,
                theme::TEXT_SECONDARY,
            );

            if self.category_filter.is_some() {
                let clr_r = RectF::new(
                    card2.right() - pad - dp(66.0, s),
                    card2.y + dp(9.0, s),
                    dp(66.0, s),
                    dp(19.0, s),
                );
                let act = HitAction::CategoryFilter(None);
                let hov = self.is_hovered_action(&act);
                c.fill_round_rect(
                    clr_r,
                    dp(6.0, s),
                    if hov { theme::TEXT_PRIMARY } else { theme::BG_SELECTED },
                );
                c.draw_text(
                    "Reset",
                    clr_r,
                    self.fonts.tiny,
                    self.fonts.fmt_center_mid,
                    if hov { theme::TEXT_ON_TILE } else { theme::TEXT_PRIMARY },
                );
                self.push_zone(clr_r, act, true, false);
            }

            let totals = self.category_totals(&tree);
            let mut ranked: Vec<(FileCategory, u64, u64)> = FileCategory::ALL
                .iter()
                .map(|&cat| {
                    let st = totals[cat.index()];
                    (cat, st.bytes, st.files)
                })
                .filter(|&(_, b, f)| b > 0 || f > 0)
                .collect();
            ranked.sort_unstable_by(|a, b| b.1.cmp(&a.1));

            let sub_total: u64 = ranked.iter().map(|r| r.1).sum::<u64>().max(1);
            let mut cy = card2.y + dp(34.0, s);
            let row_step = dp(38.0, s);

            for (cat, bytes, files) in ranked {
                if cy + dp(32.0, s) > card2.bottom() - dp(8.0, s) {
                    break;
                }
                let rr = RectF::new(card2.x + dp(8.0, s), cy, card2.width - dp(16.0, s), dp(34.0, s));
                let act = HitAction::CategoryFilter(Some(cat));
                let active = self.category_filter == Some(cat);
                let hov = self.is_hovered_action(&act);

                if active {
                    c.fill_round_rect(rr, dp(6.0, s), theme::BG_SELECTED);
                    c.stroke_round_rect(rr, dp(6.0, s), with_alpha(cat.accent(), 180), 1.0);
                } else if hov {
                    c.fill_round_rect(rr, dp(6.0, s), theme::BG_ELEVATED);
                }

                c.fill_circle(rr.x + dp(11.0, s), rr.y + dp(12.0, s), dp(4.5, s), cat.accent());
                c.draw_text(
                    cat.label(),
                    RectF::new(rr.x + dp(21.0, s), rr.y + dp(3.0, s), rr.width * 0.52, dp(17.0, s)),
                    self.fonts.small_bold,
                    self.fonts.fmt_left_mid,
                    theme::TEXT_PRIMARY,
                );
                let right_txt = format!("{}  ({})", format_bytes_compact(bytes), format_count(files));
                c.draw_text(
                    &right_txt,
                    RectF::new(rr.x + rr.width * 0.48, rr.y + dp(3.0, s), rr.width * 0.52 - dp(8.0, s), dp(17.0, s)),
                    self.fonts.tiny,
                    self.fonts.fmt_right_mid,
                    theme::TEXT_SECONDARY,
                );

                // Bar track
                let br = RectF::new(rr.x + dp(21.0, s), rr.y + dp(23.0, s), rr.width - dp(29.0, s), dp(4.5, s));
                c.fill_round_rect(br, dp(2.0, s), theme::BG_BASE);
                let frac = (bytes as f64 / sub_total as f64).clamp(0.0, 1.0) as f32;
                c.fill_round_rect(
                    RectF::new(br.x, br.y, (br.width * frac).max(dp(3.0, s)), br.height),
                    dp(2.0, s),
                    cat.accent(),
                );

                self.push_zone(rr, act, true, false);
                cy += row_step;
            }
        }
    }

    fn draw_folders_view(&mut self, c: &Canvas, m: &LayoutMetrics) {
        let s = self.scale;
        let panel = RectF::new(
            m.pad,
            m.body.y + m.pad,
            m.body.width - m.pad * 2.0,
            m.body.height - m.pad * 2.0,
        );
        c.fill_round_rect(panel, dp(10.0, s), theme::BG_SURFACE);
        c.stroke_round_rect(panel, dp(10.0, s), theme::BORDER_SUBTLE, 1.0);

        let Some(tree) = self.tree.clone() else {
            return;
        };

        let parent_size = tree.node(self.current_dir).size.max(1);
        let rows = self.table_rows(&tree);

        let sb_w = dp(12.0, s);
        let table_w = panel.width - sb_w - dp(4.0, s);
        let hdr_h = dp(34.0, s);
        let row_h = dp(32.0, s);
        let hdr_r = RectF::new(panel.x + 1.0, panel.y + 1.0, panel.width - 2.0, hdr_h);
        c.fill_rect(hdr_r, theme::BG_CHROME);
        c.draw_line(panel.x, hdr_r.bottom(), panel.right(), hdr_r.bottom(), theme::BORDER_SUBTLE, 1.0);

        // Column layout \u{2014} compute right-hand columns first so Modified is never clipped at any DPI
        let c_size = dp(98.0, s);
        let c_share = dp(138.0, s);
        let c_items = dp(90.0, s);
        let c_cat = dp(94.0, s);
        let c_mod = dp(134.0, s);
        let fixed_right = c_size + c_share + c_items + c_cat + c_mod + dp(16.0, s);
        let c_name = (table_w - fixed_right).max(dp(140.0, s));

        let cols = [
            ("Name", c_name, Some(SortCol::Name), false),
            ("Size", c_size, Some(SortCol::Size), true),
            ("Share", c_share, None, false),
            ("Files / Dirs", c_items, Some(SortCol::Items), true),
            ("Category", c_cat, Some(SortCol::Category), false),
            ("Modified", c_mod, Some(SortCol::Modified), true),
        ];

        let mut cx = panel.x + dp(8.0, s);
        for (title, cw, col_opt, right_align) in cols {
            let hr = RectF::new(cx, hdr_r.y, cw - dp(8.0, s), hdr_h);
            let is_sorted = col_opt == Some(self.sort_col);
            let chevron_space = if is_sorted { dp(14.0, s) } else { 0.0 };
            let txt_r = if right_align {
                RectF::new(hr.x, hr.y, (hr.width - chevron_space).max(10.0), hr.height)
            } else {
                hr
            };
            c.draw_text(
                title,
                txt_r,
                self.fonts.small_bold,
                if right_align {
                    self.fonts.fmt_right_mid
                } else {
                    self.fonts.fmt_left_mid
                },
                if is_sorted {
                    theme::ACCENT_PRIMARY
                } else {
                    theme::TEXT_SECONDARY
                },
            );
            if is_sorted {
                let chev_x = if right_align {
                    hr.right() - dp(5.0, s)
                } else {
                    let tw = c.measure_text_width(title, self.fonts.small_bold, self.fonts.fmt_left_mid);
                    (hr.x + tw + dp(8.0, s)).min(hr.right() - dp(5.0, s))
                };
                c.draw_sort_chevron(
                    chev_x,
                    hr.y + hr.height * 0.5,
                    dp(9.0, s),
                    self.sort_desc,
                    theme::ACCENT_PRIMARY,
                );
            }
            if let Some(col_key) = col_opt {
                self.push_zone(hr, HitAction::SortHeader(col_key), true, false);
            }
            cx += cw;
        }

        // Scrollable rows
        let list_r = RectF::new(
            panel.x + 1.0,
            hdr_r.bottom() + 1.0,
            table_w,
            (panel.bottom() - hdr_r.bottom() - 2.0).max(10.0),
        );
        let total_content = rows.len() as f32 * row_h;
        self.update_scroll_metrics(list_r, panel.right() - sb_w - dp(2.0, s), sb_w, total_content);

        c.set_clip(list_r);
        let first_row = (self.scroll_y / row_h).floor().max(0.0) as usize;
        let visible_rows = (list_r.height / row_h).ceil() as usize + 2;

        for (i, &nid) in rows.iter().enumerate().skip(first_row).take(visible_rows) {
            let y = list_r.y + (i as f32) * row_h - self.scroll_y;
            let rr = RectF::new(list_r.x, y, list_r.width, row_h);
            let act = HitAction::TableNodeRow(nid);
            let selected = self.selected_node == Some(nid);
            let hovered = self.is_hovered_action(&act);

            let bg = if selected {
                theme::BG_SELECTED
            } else if hovered {
                theme::BG_ELEVATED
            } else if i % 2 == 1 {
                theme::BG_SURFACE_ALT
            } else {
                theme::BG_SURFACE
            };
            c.fill_rect(rr, bg);

            let n = tree.node(nid);
            let mut x = panel.x + dp(8.0, s);

            // Name + vector icon
            if n.is_dir {
                c.draw_folder_icon(x + dp(2.0, s), y + dp(9.0, s), dp(14.0, s), theme::ACCENT_WARNING);
            } else {
                c.draw_file_icon(x + dp(2.0, s), y + dp(8.5, s), dp(14.0, s), n.category.accent());
            }
            c.draw_text(
                &n.name,
                RectF::new(x + dp(22.0, s), y, c_name - dp(28.0, s), row_h),
                if n.is_dir {
                    self.fonts.body_bold
                } else {
                    self.fonts.body
                },
                self.fonts.fmt_left_mid,
                theme::TEXT_PRIMARY,
            );
            x += c_name;

            // Size
            c.draw_text(
                &format_bytes(n.size),
                RectF::new(x, y, c_size - dp(8.0, s), row_h),
                self.fonts.mono,
                self.fonts.fmt_right_mid,
                theme::TEXT_PRIMARY,
            );
            x += c_size;

            // Share bar + %
            let pct_w = dp(46.0, s);
            let bar_w = (c_share - pct_w - dp(14.0, s)).max(dp(24.0, s));
            let br = RectF::new(x + dp(4.0, s), y + (row_h - dp(6.0, s)) * 0.5, bar_w, dp(6.0, s));
            c.fill_round_rect(br, dp(3.0, s), theme::BG_BASE);
            if n.size > 0 {
                let frac = (n.size as f64 / parent_size as f64).clamp(0.0, 1.0) as f32;
                let bar_col = if n.is_dir {
                    theme::ACCENT_PRIMARY
                } else {
                    n.category.accent()
                };
                c.fill_round_rect(
                    RectF::new(br.x, br.y, (br.width * frac).max(dp(2.5, s)), br.height),
                    dp(3.0, s),
                    bar_col,
                );
            }
            c.draw_text(
                &format_percent(n.size, parent_size),
                RectF::new(br.right() + dp(4.0, s), y, pct_w, row_h),
                self.fonts.mono,
                self.fonts.fmt_right_mid,
                theme::TEXT_SECONDARY,
            );
            x += c_share;

            // Items
            let items_str = if n.is_dir {
                format!("{} / {}", format_count(n.file_count), format_count(n.dir_count))
            } else {
                String::from("1 file")
            };
            c.draw_text(
                &items_str,
                RectF::new(x, y, c_items - dp(8.0, s), row_h),
                self.fonts.small,
                self.fonts.fmt_right_mid,
                theme::TEXT_SECONDARY,
            );
            x += c_items;

            // Category badge
            let cat_txt = if n.is_dir {
                "Folder"
            } else {
                n.category.short_label()
            };
            let cat_col = if n.is_dir {
                theme::ACCENT_PRIMARY
            } else {
                n.category.accent()
            };
            let badge = RectF::new(x + dp(4.0, s), y + dp(7.0, s), dp(72.0, s), dp(18.0, s));
            c.fill_round_rect(badge, dp(9.0, s), with_alpha(cat_col, 34));
            c.draw_text(
                cat_txt,
                badge,
                self.fonts.tiny,
                self.fonts.fmt_center_mid,
                cat_col,
            );
            x += c_cat;

            // Modified
            c.draw_text(
                &format_filetime_local(n.modified),
                RectF::new(x, y, c_mod - dp(12.0, s), row_h),
                self.fonts.mono,
                self.fonts.fmt_right_mid,
                theme::TEXT_MUTED,
            );

            // Clamped hit zone inside list viewport
            let hit_y0 = rr.y.max(list_r.y);
            let hit_y1 = rr.bottom().min(list_r.bottom());
            if hit_y1 > hit_y0 {
                self.push_zone(
                    RectF::new(rr.x, hit_y0, rr.width, hit_y1 - hit_y0),
                    act,
                    true,
                    false,
                );
            }
        }
        c.reset_clip();

        if rows.is_empty() {
            c.draw_text(
                "No items match the current filter",
                list_r,
                self.fonts.heading,
                self.fonts.fmt_center_mid,
                theme::TEXT_MUTED,
            );
        }

        self.draw_scrollbar(c);
    }

    fn draw_largest_files_view(&mut self, c: &Canvas, m: &LayoutMetrics) {
        let s = self.scale;
        let pill_bar_h = dp(36.0, s);
        let pill_bar = RectF::new(m.pad, m.body.y + m.pad, m.body.width - m.pad * 2.0, pill_bar_h);

        // Top Category Filter Pill Bar
        let mut px = pill_bar.x;
        let py = pill_bar.y + dp(4.0, s);
        let ph = dp(26.0, s);

        let mut draw_pill = |app: &mut Self, label: &str, cat: Option<FileCategory>, accent: u32| {
            let pw = (c.measure_text_width(label, app.fonts.small_bold, app.fonts.fmt_center_mid)
                + dp(22.0, s))
            .max(dp(54.0, s));
            if px + pw > pill_bar.right() {
                return;
            }
            let r = RectF::new(px, py, pw, ph);
            let act = HitAction::CategoryFilter(cat);
            let active = app.category_filter == cat;
            let hov = app.is_hovered_action(&act);
            let bg = if active {
                theme::TEXT_PRIMARY
            } else if hov {
                theme::BG_ELEVATED
            } else {
                theme::BG_SURFACE
            };
            let bdr = if active {
                theme::TEXT_PRIMARY
            } else {
                theme::BORDER_SUBTLE
            };
            c.fill_round_rect(r, dp(6.0, s), bg);
            c.stroke_round_rect(r, dp(6.0, s), bdr, 1.0);
            if !active && cat.is_some() {
                c.fill_circle(r.x + dp(10.0, s), r.y + r.height * 0.5, dp(3.0, s), accent);
            }
            c.draw_text(
                label,
                if !active && cat.is_some() {
                    RectF::new(r.x + dp(8.0, s), r.y, r.width - dp(8.0, s), r.height)
                } else {
                    r
                },
                if active {
                    app.fonts.small_bold
                } else {
                    app.fonts.small
                },
                app.fonts.fmt_center_mid,
                if active { theme::TEXT_ON_TILE } else { theme::TEXT_SECONDARY },
            );
            app.push_zone(r, act, true, false);
            px += pw + dp(6.0, s);
        };

        draw_pill(self, "All Files", None, theme::ACCENT_PRIMARY);
        for cat in FileCategory::ALL {
            draw_pill(self, cat.short_label(), Some(cat), cat.accent());
        }

        let panel_y = pill_bar.bottom() + dp(6.0, s);
        let panel = RectF::new(
            m.pad,
            panel_y,
            m.body.width - m.pad * 2.0,
            (m.body.bottom() - panel_y - m.pad).max(60.0),
        );
        c.fill_round_rect(panel, dp(10.0, s), theme::BG_SURFACE);
        c.stroke_round_rect(panel, dp(10.0, s), theme::BORDER_SUBTLE, 1.0);

        let Some(tree) = self.tree.clone() else {
            return;
        };

        let total_size = tree.node(0).size.max(1);
        let rows = self.table_rows(&tree);

        let sb_w = dp(12.0, s);
        let table_w = panel.width - sb_w - dp(4.0, s);
        let hdr_h = dp(34.0, s);
        let row_h = dp(32.0, s);
        let hdr_r = RectF::new(panel.x + 1.0, panel.y + 1.0, panel.width - 2.0, hdr_h);
        c.fill_rect(hdr_r, theme::BG_CHROME);
        c.draw_line(panel.x, hdr_r.bottom(), panel.right(), hdr_r.bottom(), theme::BORDER_SUBTLE, 1.0);

        let c_rank = dp(42.0, s);
        let c_name = (table_w * 0.24).max(dp(150.0, s));
        let c_size = dp(104.0, s);
        let c_share = dp(124.0, s);
        let c_cat = dp(96.0, s);
        let c_mod = dp(138.0, s);
        let c_loc = (table_w - c_rank - c_name - c_size - c_share - c_cat - c_mod).max(dp(110.0, s));

        let headers = [
            ("#", c_rank, None, false),
            ("File Name", c_name, Some(SortCol::Name), false),
            ("Location", c_loc, None, false),
            ("Size", c_size, Some(SortCol::Size), true),
            ("% of Scan", c_share, None, false),
            ("Category", c_cat, Some(SortCol::Category), false),
            ("Modified", c_mod, Some(SortCol::Modified), true),
        ];
        let mut cx = panel.x + dp(8.0, s);
        for (lbl, cw, col_opt, right) in headers {
            let hr = RectF::new(cx, hdr_r.y, cw - dp(8.0, s), hdr_h);
            let is_sorted = col_opt == Some(self.sort_col);
            let chev_sp = if is_sorted { dp(14.0, s) } else { 0.0 };
            let txt_r = if right {
                RectF::new(hr.x, hr.y, (hr.width - chev_sp).max(10.0), hr.height)
            } else {
                hr
            };
            c.draw_text(
                lbl,
                txt_r,
                self.fonts.small_bold,
                if right {
                    self.fonts.fmt_right_mid
                } else {
                    self.fonts.fmt_left_mid
                },
                if is_sorted {
                    theme::ACCENT_PRIMARY
                } else {
                    theme::TEXT_SECONDARY
                },
            );
            if is_sorted {
                let chev_x = if right {
                    hr.right() - dp(5.0, s)
                } else {
                    let tw = c.measure_text_width(lbl, self.fonts.small_bold, self.fonts.fmt_left_mid);
                    (hr.x + tw + dp(8.0, s)).min(hr.right() - dp(5.0, s))
                };
                c.draw_sort_chevron(chev_x, hr.y + hr.height * 0.5, dp(9.0, s), self.sort_desc, theme::ACCENT_PRIMARY);
            }
            if let Some(ck) = col_opt {
                self.push_zone(hr, HitAction::SortHeader(ck), true, false);
            }
            cx += cw;
        }

        let list_r = RectF::new(
            panel.x + 1.0,
            hdr_r.bottom() + 1.0,
            table_w,
            (panel.bottom() - hdr_r.bottom() - 2.0).max(10.0),
        );
        self.update_scroll_metrics(
            list_r,
            panel.right() - sb_w - dp(2.0, s),
            sb_w,
            rows.len() as f32 * row_h,
        );

        let max_file_size = rows
            .iter()
            .map(|&id| tree.node(id).size)
            .max()
            .unwrap_or(1)
            .max(1);

        c.set_clip(list_r);
        let first_row = (self.scroll_y / row_h).floor().max(0.0) as usize;
        let visible = (list_r.height / row_h).ceil() as usize + 2;

        for (i, &fid) in rows.iter().enumerate().skip(first_row).take(visible) {
            let y = list_r.y + i as f32 * row_h - self.scroll_y;
            let rr = RectF::new(list_r.x, y, list_r.width, row_h);
            let act = HitAction::TableNodeRow(fid);
            let selected = self.selected_node == Some(fid);
            let hovered = self.is_hovered_action(&act);

            let bg = if selected {
                theme::BG_SELECTED
            } else if hovered {
                theme::BG_ELEVATED
            } else if i % 2 == 1 {
                theme::BG_SURFACE_ALT
            } else {
                theme::BG_SURFACE
            };
            c.fill_rect(rr, bg);

            let n = tree.node(fid);
            let mut x = panel.x + dp(8.0, s);

            // Rank
            c.draw_text(
                &(i + 1).to_string(),
                RectF::new(x, y, c_rank - dp(6.0, s), row_h),
                self.fonts.mono,
                self.fonts.fmt_left_mid,
                if i < 3 {
                    theme::ACCENT_WARNING
                } else {
                    theme::TEXT_MUTED
                },
            );
            x += c_rank;

            // Name
            c.draw_file_icon(x, y + dp(8.5, s), dp(14.0, s), n.category.accent());
            c.draw_text(
                &n.name,
                RectF::new(x + dp(19.0, s), y, c_name - dp(24.0, s), row_h),
                self.fonts.body_bold,
                self.fonts.fmt_left_mid,
                theme::TEXT_PRIMARY,
            );
            x += c_name;

            // Relative parent folder location
            let parent_rel = if n.parent == 0 || n.parent == NO_PARENT {
                String::from(".")
            } else {
                tree.relative_path(n.parent, 0)
            };
            c.draw_text(
                &parent_rel,
                RectF::new(x, y, c_loc - dp(10.0, s), row_h),
                self.fonts.small,
                self.fonts.fmt_path_mid,
                theme::TEXT_SECONDARY,
            );
            x += c_loc;

            // Size
            c.draw_text(
                &format_bytes(n.size),
                RectF::new(x, y, c_size - dp(8.0, s), row_h),
                self.fonts.mono_bold,
                self.fonts.fmt_right_mid,
                theme::TEXT_PRIMARY,
            );
            x += c_size;

            // Relative visual bar + %
            let pct_w = dp(44.0, s);
            let bar_w = (c_share - pct_w - dp(10.0, s)).max(dp(20.0, s));
            let br = RectF::new(x + dp(4.0, s), y + (row_h - dp(6.0, s)) * 0.5, bar_w, dp(6.0, s));
            c.fill_round_rect(br, dp(3.0, s), theme::BG_BASE);
            let frac = (n.size as f64 / max_file_size as f64).clamp(0.0, 1.0) as f32;
            c.fill_round_rect(
                RectF::new(br.x, br.y, (br.width * frac).max(dp(2.0, s)), br.height),
                dp(3.0, s),
                n.category.accent(),
            );
            c.draw_text(
                &format_percent(n.size, total_size),
                RectF::new(br.right() + dp(4.0, s), y, pct_w, row_h),
                self.fonts.mono,
                self.fonts.fmt_right_mid,
                theme::TEXT_SECONDARY,
            );
            x += c_share;

            // Category pill
            let badge = RectF::new(x + dp(4.0, s), y + dp(7.0, s), dp(72.0, s), dp(18.0, s));
            c.fill_round_rect(badge, dp(9.0, s), with_alpha(n.category.accent(), 34));
            c.draw_text(
                n.category.short_label(),
                badge,
                self.fonts.tiny,
                self.fonts.fmt_center_mid,
                n.category.accent(),
            );
            x += c_cat;

            // Modified
            c.draw_text(
                &format_filetime_local(n.modified),
                RectF::new(x, y, c_mod - dp(12.0, s), row_h),
                self.fonts.mono,
                self.fonts.fmt_right_mid,
                theme::TEXT_MUTED,
            );

            let hit_y0 = rr.y.max(list_r.y);
            let hit_y1 = rr.bottom().min(list_r.bottom());
            if hit_y1 > hit_y0 {
                self.push_zone(
                    RectF::new(rr.x, hit_y0, rr.width, hit_y1 - hit_y0),
                    act,
                    true,
                    false,
                );
            }
        }
        c.reset_clip();

        if rows.is_empty() {
            c.draw_text(
                "No files match the current filter",
                list_r,
                self.fonts.heading,
                self.fonts.fmt_center_mid,
                theme::TEXT_MUTED,
            );
        }

        self.draw_scrollbar(c);
    }

    fn draw_file_types_view(&mut self, c: &Canvas, m: &LayoutMetrics) {
        let s = self.scale;
        let Some(tree) = self.tree.clone() else {
            return;
        };

        // Top Stacked Proportional Storage Ribbon Card
        let ribbon_h = dp(92.0, s);
        let ribbon = RectF::new(m.pad, m.body.y + m.pad, m.body.width - m.pad * 2.0, ribbon_h);
        c.fill_round_rect(ribbon, dp(10.0, s), theme::BG_SURFACE);
        c.stroke_round_rect(ribbon, dp(10.0, s), theme::BORDER_SUBTLE, 1.0);

        let pad = dp(16.0, s);
        let total_bytes = tree.node(0).size.max(1);
        c.draw_text(
            &format!(
                "Storage composition  \u{2022}  {} across {} extensions",
                format_bytes(tree.node(0).size),
                format_count(tree.ext_stats.len() as u64)
            ),
            RectF::new(ribbon.x + pad, ribbon.y + dp(10.0, s), ribbon.width - pad * 2.0, dp(16.0, s)),
            self.fonts.small_bold,
            self.fonts.fmt_left_mid,
            theme::TEXT_SECONDARY,
        );

        let mut cats: Vec<(FileCategory, u64, u64)> = FileCategory::ALL
            .iter()
            .map(|&cat| {
                let st = tree.category_totals[cat.index()];
                (cat, st.bytes, st.files)
            })
            .filter(|&(_, b, _)| b > 0)
            .collect();
        cats.sort_unstable_by(|a, b| b.1.cmp(&a.1));

        let bar_r = RectF::new(
            ribbon.x + pad,
            ribbon.y + dp(32.0, s),
            ribbon.width - pad * 2.0,
            dp(18.0, s),
        );
        c.fill_round_rect(bar_r, dp(5.0, s), theme::BG_BASE);
        let mut bx = bar_r.x;
        let seg_gap = dp(2.0, s);
        for (idx, &(cat, bytes, _)) in cats.iter().enumerate() {
            let frac = (bytes as f64 / total_bytes as f64) as f32;
            let sw = if idx + 1 == cats.len() {
                (bar_r.right() - bx).max(0.0)
            } else {
                (bar_r.width * frac - seg_gap).max(dp(3.0, s))
            };
            if sw >= 1.5 && bx < bar_r.right() {
                let clamped_w = sw.min(bar_r.right() - bx);
                let (top_c, bot_c, _) = cat.colors();
                c.fill_round_gradient_v(RectF::new(bx, bar_r.y, clamped_w, bar_r.height), dp(3.0, s), top_c, bot_c);
                bx += clamped_w + seg_gap;
            }
        }

        // Legend row beneath stacked bar
        let mut lx = ribbon.x + pad;
        let ly = bar_r.bottom() + dp(12.0, s);
        for &(cat, bytes, _) in cats.iter().take(7) {
            let item_txt = format!("{}  {}", cat.short_label(), format_percent(bytes, total_bytes));
            let iw = c.measure_text_width(&item_txt, self.fonts.small, self.fonts.fmt_left_mid)
                + dp(24.0, s);
            if lx + iw > ribbon.right() - pad {
                break;
            }
            c.fill_circle(lx + dp(5.0, s), ly + dp(9.0, s), dp(4.5, s), cat.accent());
            c.draw_text(
                &item_txt,
                RectF::new(lx + dp(14.0, s), ly, iw - dp(14.0, s), dp(18.0, s)),
                self.fonts.small,
                self.fonts.fmt_left_mid,
                theme::TEXT_SECONDARY,
            );
            lx += iw + dp(8.0, s);
        }

        // Extension Breakdown Table
        let panel_y = ribbon.bottom() + dp(10.0, s);
        let panel = RectF::new(
            m.pad,
            panel_y,
            m.body.width - m.pad * 2.0,
            (m.body.bottom() - panel_y - m.pad).max(60.0),
        );
        c.fill_round_rect(panel, dp(10.0, s), theme::BG_SURFACE);
        c.stroke_round_rect(panel, dp(10.0, s), theme::BORDER_SUBTLE, 1.0);

        let search_lower = self.search_query.trim().to_lowercase();
        let mut rows: Vec<_> = tree
            .ext_stats
            .iter()
            .filter(|st| {
                if let Some(cat) = self.category_filter {
                    if st.category != cat {
                        return false;
                    }
                }
                if !contains_ci(&st.ext, &search_lower) {
                    return false;
                }
                true
            })
            .cloned()
            .collect();

        rows.sort_unstable_by(|a, b| {
            let avg_a = if a.files > 0 { a.bytes / a.files } else { 0 };
            let avg_b = if b.files > 0 { b.bytes / b.files } else { 0 };
            let ord = match self.sort_col {
                SortCol::Name => a.ext.cmp(&b.ext),
                SortCol::Category => a.category.label().cmp(b.category.label()),
                SortCol::Items => a.files.cmp(&b.files),
                SortCol::AvgSize => avg_a.cmp(&avg_b),
                _ => a.bytes.cmp(&b.bytes),
            };
            if self.sort_desc { ord.reverse() } else { ord }
        });

        let sb_w = dp(12.0, s);
        let table_w = panel.width - sb_w - dp(4.0, s);
        let hdr_h = dp(34.0, s);
        let row_h = dp(32.0, s);
        let hdr_r = RectF::new(panel.x + 1.0, panel.y + 1.0, panel.width - 2.0, hdr_h);
        c.fill_rect(hdr_r, theme::BG_CHROME);
        c.draw_line(panel.x, hdr_r.bottom(), panel.right(), hdr_r.bottom(), theme::BORDER_SUBTLE, 1.0);

        let c_ext = dp(126.0, s);
        let c_cat = dp(136.0, s);
        let c_files = dp(104.0, s);
        let c_total = dp(122.0, s);
        let c_avg = dp(118.0, s);
        let c_share = (table_w - c_ext - c_cat - c_files - c_total - c_avg).max(dp(160.0, s));

        let headers = [
            ("Extension", c_ext, Some(SortCol::Name), false),
            ("Category", c_cat, Some(SortCol::Category), false),
            ("Files", c_files, Some(SortCol::Items), true),
            ("Total Size", c_total, Some(SortCol::Size), true),
            ("Avg File Size", c_avg, Some(SortCol::AvgSize), true),
            ("Share of Usage (Click to filter)", c_share, None, false),
        ];
        let mut cx = panel.x + dp(12.0, s);
        for (lbl, cw, col_opt, right) in headers {
            let hr = RectF::new(cx, hdr_r.y, cw - dp(10.0, s), hdr_h);
            let is_sorted = col_opt == Some(self.sort_col);
            let chev_sp = if is_sorted { dp(14.0, s) } else { 0.0 };
            let txt_r = if right {
                RectF::new(hr.x, hr.y, (hr.width - chev_sp).max(10.0), hr.height)
            } else {
                hr
            };
            c.draw_text(
                lbl,
                txt_r,
                self.fonts.small_bold,
                if right {
                    self.fonts.fmt_right_mid
                } else {
                    self.fonts.fmt_left_mid
                },
                if is_sorted {
                    theme::ACCENT_PRIMARY
                } else {
                    theme::TEXT_SECONDARY
                },
            );
            if is_sorted {
                let chev_x = if right {
                    hr.right() - dp(5.0, s)
                } else {
                    let tw = c.measure_text_width(lbl, self.fonts.small_bold, self.fonts.fmt_left_mid);
                    (hr.x + tw + dp(8.0, s)).min(hr.right() - dp(5.0, s))
                };
                c.draw_sort_chevron(chev_x, hr.y + hr.height * 0.5, dp(9.0, s), self.sort_desc, theme::ACCENT_PRIMARY);
            }
            if let Some(ck) = col_opt {
                self.push_zone(hr, HitAction::SortHeader(ck), true, false);
            }
            cx += cw;
        }

        let list_r = RectF::new(
            panel.x + 1.0,
            hdr_r.bottom() + 1.0,
            table_w,
            (panel.bottom() - hdr_r.bottom() - 2.0).max(10.0),
        );
        self.update_scroll_metrics(
            list_r,
            panel.right() - sb_w - dp(2.0, s),
            sb_w,
            rows.len() as f32 * row_h,
        );

        let max_ext_bytes = rows.iter().map(|r| r.bytes).max().unwrap_or(1).max(1);

        c.set_clip(list_r);
        let first_row = (self.scroll_y / row_h).floor().max(0.0) as usize;
        let visible = (list_r.height / row_h).ceil() as usize + 2;

        for (i, st) in rows.iter().enumerate().skip(first_row).take(visible) {
            let y = list_r.y + i as f32 * row_h - self.scroll_y;
            let rr = RectF::new(list_r.x, y, list_r.width, row_h);
            let act = HitAction::TableExtRow(st.ext.clone());
            let hov = self.is_hovered_action(&act);
            let bg = if hov {
                theme::BG_ELEVATED
            } else if i % 2 == 1 {
                theme::BG_SURFACE_ALT
            } else {
                theme::BG_SURFACE
            };
            c.fill_rect(rr, bg);

            let mut x = panel.x + dp(12.0, s);
            c.fill_circle(x + dp(6.0, s), y + row_h * 0.5, dp(4.0, s), st.category.accent());
            c.draw_text(
                &st.ext,
                RectF::new(x + dp(16.0, s), y, c_ext - dp(20.0, s), row_h),
                self.fonts.mono_bold,
                self.fonts.fmt_left_mid,
                theme::TEXT_PRIMARY,
            );
            x += c_ext;

            let badge = RectF::new(x, y + dp(7.0, s), dp(96.0, s), dp(18.0, s));
            c.fill_round_rect(badge, dp(9.0, s), with_alpha(st.category.accent(), 34));
            c.draw_text(
                st.category.label(),
                badge,
                self.fonts.tiny,
                self.fonts.fmt_center_mid,
                st.category.accent(),
            );
            x += c_cat;

            c.draw_text(
                &format_count(st.files),
                RectF::new(x, y, c_files - dp(10.0, s), row_h),
                self.fonts.mono,
                self.fonts.fmt_right_mid,
                theme::TEXT_SECONDARY,
            );
            x += c_files;

            c.draw_text(
                &format_bytes(st.bytes),
                RectF::new(x, y, c_total - dp(10.0, s), row_h),
                self.fonts.mono_bold,
                self.fonts.fmt_right_mid,
                theme::TEXT_PRIMARY,
            );
            x += c_total;

            let avg = if st.files > 0 { st.bytes / st.files } else { 0 };
            c.draw_text(
                &format_bytes(avg),
                RectF::new(x, y, c_avg - dp(10.0, s), row_h),
                self.fonts.mono,
                self.fonts.fmt_right_mid,
                theme::TEXT_MUTED,
            );
            x += c_avg;

            let pct_w = dp(52.0, s);
            let bar_w = (c_share - pct_w - dp(26.0, s)).max(dp(40.0, s));
            let br = RectF::new(x + dp(6.0, s), y + (row_h - dp(7.0, s)) * 0.5, bar_w, dp(7.0, s));
            c.fill_round_rect(br, dp(3.5, s), theme::BG_BASE);
            if st.bytes > 0 {
                let frac = (st.bytes as f64 / max_ext_bytes as f64).clamp(0.0, 1.0) as f32;
                c.fill_round_rect(
                    RectF::new(br.x, br.y, (br.width * frac).max(dp(3.0, s)), br.height),
                    dp(3.5, s),
                    st.category.accent(),
                );
            }
            c.draw_text(
                &format_percent(st.bytes, total_bytes),
                RectF::new(br.right() + dp(6.0, s), y, pct_w, row_h),
                self.fonts.mono,
                self.fonts.fmt_right_mid,
                theme::TEXT_SECONDARY,
            );

            let hit_y0 = rr.y.max(list_r.y);
            let hit_y1 = rr.bottom().min(list_r.bottom());
            if hit_y1 > hit_y0 {
                self.push_zone(
                    RectF::new(rr.x, hit_y0, rr.width, hit_y1 - hit_y0),
                    act,
                    true,
                    false,
                );
            }
        }
        c.reset_clip();

        self.draw_scrollbar(c);
    }

    fn draw_duplicates_view(&mut self, c: &Canvas, m: &LayoutMetrics) {
        let s = self.scale;
        let Some(tree) = self.tree.clone() else {
            return;
        };

        // Top Summary Card
        let sum_h = dp(76.0, s);
        let sum_r = RectF::new(m.pad, m.body.y + m.pad, m.body.width - m.pad * 2.0, sum_h);
        c.fill_round_rect(sum_r, dp(10.0, s), theme::BG_SURFACE);
        c.stroke_round_rect(sum_r, dp(10.0, s), theme::BORDER_SUBTLE, 1.0);

        let pad = dp(16.0, s);
        let btn_w = dp(128.0, s);
        let btn_h = dp(30.0, s);
        let btn_r = RectF::new(
            sum_r.right() - pad - btn_w,
            sum_r.y + (sum_r.height - btn_h) * 0.5,
            btn_w,
            btn_h,
        );
        self.draw_button(
            c,
            btn_r,
            if self.dupes_scanning { "Hashing..." } else { "Rescan Dupes" },
            &HitAction::RescanDupes,
            !self.dupes_scanning,
            false,
        );

        let stats_w = (sum_r.width - pad * 2.0 - btn_w - dp(16.0, s)).max(200.0);
        let col_w = stats_w / 4.0;
        let (wasted_s, groups_s, copies_s, meta_s) = if let Some(rep) = &self.dupes_report {
            (
                format_bytes(rep.wasted_bytes),
                format_count(rep.groups.len() as u64),
                format_count(rep.redundant_files as u64),
                format!("{} hashed in {}", format_count(rep.hashed_files as u64), format_duration_ms(rep.duration_ms)),
            )
        } else {
            (
                String::from("\u{2014}"),
                String::from("\u{2014}"),
                String::from("\u{2014}"),
                String::from("Verifying exact SHA-256 matches..."),
            )
        };

        let kpis = [
            ("Reclaimable space", wasted_s, theme::ACCENT_PRIMARY),
            ("Duplicate groups", groups_s, theme::TEXT_PRIMARY),
            ("Redundant copies", copies_s, theme::TEXT_PRIMARY),
            ("SHA-256 verification", meta_s, theme::TEXT_SECONDARY),
        ];
        for (i, (lbl, val, col)) in kpis.iter().enumerate() {
            let kx = sum_r.x + pad + i as f32 * col_w;
            c.draw_text(
                lbl,
                RectF::new(kx, sum_r.y + dp(12.0, s), col_w - dp(12.0, s), dp(16.0, s)),
                self.fonts.small,
                self.fonts.fmt_left_mid,
                theme::TEXT_MUTED,
            );
            c.draw_text(
                val,
                RectF::new(kx, sum_r.y + dp(32.0, s), col_w - dp(12.0, s), dp(26.0, s)),
                if i < 3 { self.fonts.title } else { self.fonts.small_bold },
                self.fonts.fmt_left_mid,
                *col,
            );
        }

        // Split Body: Left = Duplicate Groups table, Right = Copies Inspector
        let content_y = sum_r.bottom() + dp(10.0, s);
        let content_h = (m.body.bottom() - m.pad - content_y).max(100.0);
        let side_w = dp(352.0, s).min(m.body.width * 0.36).max(dp(268.0, s));
        let table_p = RectF::new(
            m.pad,
            content_y,
            (m.body.width - side_w - m.pad * 3.0).max(220.0),
            content_h,
        );
        let side_p = RectF::new(table_p.right() + m.pad, content_y, side_w, content_h);

        c.fill_round_rect(table_p, dp(10.0, s), theme::BG_SURFACE);
        c.stroke_round_rect(table_p, dp(10.0, s), theme::BORDER_SUBTLE, 1.0);

        let query = self.query();
        let cat_filter = self.category_filter;
        let groups: Vec<(usize, crate::dupes::DuplicateGroup)> = self
            .dupes_report
            .as_ref()
            .map(|rep| {
                rep.groups
                    .iter()
                    .enumerate()
                    .filter(|(_, g)| {
                        if let Some(cat) = cat_filter {
                            if g.category != cat {
                                return false;
                            }
                        }
                        if query.is_any() {
                            return true;
                        }
                        g.nodes.iter().any(|&nid| query.matches_path(&tree, nid))
                    })
                    .map(|(i, g)| (i, g.clone()))
                    .collect()
            })
            .unwrap_or_default();

        let sb_w = dp(12.0, s);
        let tw = table_p.width - sb_w - dp(4.0, s);
        let hdr_h = dp(34.0, s);
        let row_h = dp(34.0, s);
        let hdr_r = RectF::new(table_p.x + 1.0, table_p.y + 1.0, table_p.width - 2.0, hdr_h);
        c.fill_rect(hdr_r, theme::BG_CHROME);
        c.draw_line(table_p.x, hdr_r.bottom(), table_p.right(), hdr_r.bottom(), theme::BORDER_SUBTLE, 1.0);

        let c_wasted = dp(96.0, s);
        let c_size = dp(88.0, s);
        let c_copies = dp(64.0, s);
        let c_sha = dp(116.0, s);
        let c_name = (tw - c_wasted - c_size - c_copies - c_sha - dp(16.0, s)).max(dp(140.0, s));

        let mut hx = table_p.x + dp(10.0, s);
        for (lbl, cw, right) in [
            ("Duplicate File", c_name, false),
            ("Copies", c_copies, true),
            ("File Size", c_size, true),
            ("Wasted", c_wasted, true),
            ("SHA-256", c_sha, true),
        ] {
            c.draw_text(
                lbl,
                RectF::new(hx, hdr_r.y, cw - dp(8.0, s), hdr_h),
                self.fonts.small_bold,
                if right { self.fonts.fmt_right_mid } else { self.fonts.fmt_left_mid },
                theme::TEXT_SECONDARY,
            );
            hx += cw;
        }

        let list_r = RectF::new(
            table_p.x + 1.0,
            hdr_r.bottom() + 1.0,
            tw,
            (table_p.bottom() - hdr_r.bottom() - 2.0).max(10.0),
        );
        self.update_scroll_metrics(
            list_r,
            table_p.right() - sb_w - dp(2.0, s),
            sb_w,
            groups.len() as f32 * row_h,
        );

        let active_orig_idx = self
            .selected_dupe_group
            .filter(|sel| groups.iter().any(|(idx, _)| idx == sel))
            .or_else(|| groups.first().map(|(idx, _)| *idx));

        c.set_clip(list_r);
        let first_row = (self.scroll_y / row_h).floor().max(0.0) as usize;
        let visible = (list_r.height / row_h).ceil() as usize + 2;

        for (i, (orig_idx, g)) in groups.iter().enumerate().skip(first_row).take(visible) {
            let y = list_r.y + i as f32 * row_h - self.scroll_y;
            let rr = RectF::new(list_r.x, y, list_r.width, row_h);
            let act = HitAction::DupeGroupRow(*orig_idx);
            let selected = active_orig_idx == Some(*orig_idx);
            let hovered = self.is_hovered_action(&act);

            let bg = if selected {
                theme::BG_SELECTED
            } else if hovered {
                theme::BG_ELEVATED
            } else if i % 2 == 1 {
                theme::BG_SURFACE_ALT
            } else {
                theme::BG_SURFACE
            };
            c.fill_rect(rr, bg);

            let sample_node = tree.node(g.nodes[0]);
            let mut x = table_p.x + dp(10.0, s);
            c.draw_file_icon(x, y + dp(9.5, s), dp(14.0, s), g.category.accent());
            c.draw_text(
                &sample_node.name,
                RectF::new(x + dp(20.0, s), y, c_name - dp(26.0, s), row_h),
                self.fonts.body_bold,
                self.fonts.fmt_left_mid,
                theme::TEXT_PRIMARY,
            );
            x += c_name;

            c.draw_text(
                &format!("{}x", g.nodes.len()),
                RectF::new(x, y, c_copies - dp(8.0, s), row_h),
                self.fonts.mono_bold,
                self.fonts.fmt_right_mid,
                theme::TEXT_SECONDARY,
            );
            x += c_copies;

            c.draw_text(
                &format_bytes(g.size),
                RectF::new(x, y, c_size - dp(8.0, s), row_h),
                self.fonts.mono,
                self.fonts.fmt_right_mid,
                theme::TEXT_SECONDARY,
            );
            x += c_size;

            c.draw_text(
                &format_bytes(g.wasted_bytes()),
                RectF::new(x, y, c_wasted - dp(8.0, s), row_h),
                self.fonts.mono_bold,
                self.fonts.fmt_right_mid,
                theme::ACCENT_PRIMARY,
            );
            x += c_wasted;

            let sha_short = &g.sha256[..g.sha256.len().min(12)];
            c.draw_text(
                sha_short,
                RectF::new(x, y, c_sha - dp(10.0, s), row_h),
                self.fonts.mono,
                self.fonts.fmt_right_mid,
                theme::TEXT_MUTED,
            );

            let y0 = rr.y.max(list_r.y);
            let y1 = rr.bottom().min(list_r.bottom());
            if y1 > y0 {
                self.push_zone(RectF::new(rr.x, y0, rr.width, y1 - y0), act, true, false);
            }
        }
        c.reset_clip();

        if groups.is_empty() {
            let empty_msg = if self.dupes_scanning {
                "Scanning exact SHA-256 duplicates..."
            } else {
                "No exact duplicate files found"
            };
            c.draw_text(
                empty_msg,
                list_r,
                self.fonts.heading,
                self.fonts.fmt_center_mid,
                theme::TEXT_MUTED,
            );
        }
        self.draw_scrollbar(c);

        // Right Inspector: Exact Copies in Selected Group
        c.fill_round_rect(side_p, dp(10.0, s), theme::BG_SURFACE);
        c.stroke_round_rect(side_p, dp(10.0, s), theme::BORDER_SUBTLE, 1.0);
        let sp = dp(14.0, s);
        c.draw_text(
            "Verified copies",
            RectF::new(side_p.x + sp, side_p.y + dp(12.0, s), side_p.width - sp * 2.0, dp(16.0, s)),
            self.fonts.small_bold,
            self.fonts.fmt_left_mid,
            theme::TEXT_SECONDARY,
        );

        let sel_group = active_orig_idx.and_then(|oi| {
            groups.iter().find(|(idx, _)| *idx == oi).map(|(_, g)| g.clone())
        });
        if let Some(g) = sel_group {
            let w = side_p.width - sp * 2.0;
            let mut y = side_p.y + dp(34.0, s);
            c.draw_text(
                &format!("{}  \u{2022}  {} copies  ({} wasted)", format_bytes(g.size), g.nodes.len(), format_bytes(g.wasted_bytes())),
                RectF::new(side_p.x + sp, y, w, dp(18.0, s)),
                self.fonts.small_bold,
                self.fonts.fmt_left_mid,
                theme::TEXT_PRIMARY,
            );
            y += dp(20.0, s);
            c.draw_text(
                &format!("SHA-256: {}", g.sha256),
                RectF::new(side_p.x + sp, y, w, dp(16.0, s)),
                self.fonts.tiny,
                self.fonts.fmt_left_mid,
                theme::TEXT_MUTED,
            );
            y += dp(24.0, s);

            let card_h = dp(68.0, s);
            for (ci, &nid) in g.nodes.iter().enumerate() {
                if y + card_h > side_p.bottom() - dp(10.0, s) {
                    break;
                }
                let node = tree.node(nid);
                let full_p = tree.full_path(nid);
                let cr = RectF::new(side_p.x + sp, y, w, card_h);
                c.fill_round_rect(cr, dp(8.0, s), theme::BG_BASE);
                c.stroke_round_rect(cr, dp(8.0, s), theme::BORDER_SUBTLE, 1.0);

                // Tag: Original vs Copy
                let tag_lbl = if ci == 0 { "Original" } else { "Copy" };
                let tag_col = if ci == 0 { theme::ACCENT_SUCCESS } else { theme::ACCENT_PRIMARY };
                let tag_r = RectF::new(cr.x + dp(8.0, s), cr.y + dp(7.0, s), dp(54.0, s), dp(17.0, s));
                c.fill_round_rect(tag_r, dp(4.0, s), with_alpha(tag_col, 28));
                c.draw_text(tag_lbl, tag_r, self.fonts.tiny, self.fonts.fmt_center_mid, tag_col);

                c.draw_text(
                    &node.name,
                    RectF::new(tag_r.right() + dp(7.0, s), cr.y + dp(6.0, s), cr.width - dp(76.0, s), dp(18.0, s)),
                    self.fonts.small_bold,
                    self.fonts.fmt_left_mid,
                    theme::TEXT_PRIMARY,
                );
                c.draw_text(
                    &full_p,
                    RectF::new(cr.x + dp(8.0, s), cr.y + dp(26.0, s), cr.width - dp(16.0, s), dp(15.0, s)),
                    self.fonts.tiny,
                    self.fonts.fmt_path_mid,
                    theme::TEXT_MUTED,
                );

                // Inline per-copy actions: Reveal | Copy | Recycle
                let ay = cr.bottom() - dp(24.0, s);
                let ah = dp(20.0, s);
                let bw = dp(58.0, s);
                let mut ax = cr.x + dp(8.0, s);
                self.draw_button(c, RectF::new(ax, ay, bw, ah), "Reveal", &HitAction::ActionReveal(nid), false, false);
                ax += bw + dp(6.0, s);
                self.draw_button(c, RectF::new(ax, ay, bw, ah), "Copy", &HitAction::ActionCopy(nid), false, false);
                ax += bw + dp(6.0, s);
                self.draw_button(c, RectF::new(ax, ay, dp(64.0, s), ah), "Recycle", &HitAction::ActionRecycle(nid), false, ci > 0);

                y += card_h + dp(8.0, s);
            }
        } else {
            c.draw_text(
                "Select a duplicate group to compare and reclaim copies",
                RectF::new(side_p.x + sp, side_p.y + dp(40.0, s), side_p.width - sp * 2.0, dp(36.0, s)),
                self.fonts.small,
                self.fonts.fmt_left_mid,
                theme::TEXT_MUTED,
            );
        }
    }

    fn update_scroll_metrics(&mut self, list_r: RectF, sb_x: f32, sb_w: f32, content_h: f32) {
        let max_scroll = (content_h - list_r.height).max(0.0);
        self.scroll_y = self.scroll_y.clamp(0.0, max_scroll);

        let track = RectF::new(sb_x, list_r.y + 4.0, sb_w - 2.0, (list_r.height - 8.0).max(16.0));
        let thumb = if max_scroll > 0.5 {
            let ratio = (list_r.height / content_h).clamp(0.08, 1.0);
            let th = (track.height * ratio).max(dp(28.0, self.scale));
            let travel = (track.height - th).max(1.0);
            let ty = track.y + (self.scroll_y / max_scroll) * travel;
            RectF::new(track.x + 1.0, ty, (track.width - 2.0).max(4.0), th)
        } else {
            RectF::default()
        };

        self.scroll_info = ScrollInfo {
            track,
            thumb,
            max_scroll,
            view_height: list_r.height,
        };
    }

    fn draw_scrollbar(&mut self, c: &Canvas) {
        let s = self.scale;
        if self.scroll_info.max_scroll <= 0.5 {
            return;
        }
        c.fill_round_rect(self.scroll_info.track, dp(4.0, s), theme::BG_CHROME);
        let col = if self.dragging_scroll {
            theme::ACCENT_PRIMARY
        } else if self.is_hovered_action(&HitAction::ScrollbarTrack) {
            theme::TEXT_MUTED
        } else {
            theme::BORDER_STRONG
        };
        c.fill_round_rect(self.scroll_info.thumb, dp(4.0, s), col);
        self.push_zone(self.scroll_info.track, HitAction::ScrollbarTrack, true, false);
    }

    fn draw_treemap_tooltip(&self, c: &Canvas, m: &LayoutMetrics) {
        let s = self.scale;
        let Some(tree) = &self.tree else {
            return;
        };

        let (title, sub_path, size_val, pct_str, extra, accent) =
            if let Some(ti) = self.hovered_tile {
                let Some(tile) = self.treemap_layout.tiles.get(ti) else {
                    return;
                };
                let cur_size = tree.node(self.current_dir).size.max(1);
                if tile.is_aggregate {
                    (
                        format!("{} smaller items", tile.aggregate_count),
                        String::from("Open the Folders view to see each of them"),
                        format_bytes(tile.size),
                        format_percent(tile.size, cur_size),
                        String::from("Too small to draw one by one"),
                        theme::TEXT_SECONDARY,
                    )
                } else {
                    let n = tree.node(tile.node_id);
                    let rel = tree.relative_path(tile.node_id, self.current_dir);
                    let extra = if n.is_dir {
                        format!(
                            "{} files  \u{2022}  {} folders  \u{2022}  Dbl-click to zoom",
                            format_count(n.file_count),
                            format_count(n.dir_count)
                        )
                    } else {
                        format!(
                            "{}  \u{2022}  {}  \u{2022}  Dbl-click to reveal",
                            n.category.label(),
                            format_filetime_local(n.modified)
                        )
                    };
                    (
                        n.name.to_string(),
                        rel,
                        format_bytes(n.size),
                        format_percent(n.size, cur_size),
                        extra,
                        if n.is_dir {
                            theme::ACCENT_WARNING
                        } else {
                            n.category.accent()
                        },
                    )
                }
            } else if let Some(gid) = self.hovered_group {
                let n = tree.node(gid);
                let cur_size = tree.node(self.current_dir).size.max(1);
                (
                    format!("{}/", n.name),
                    tree.relative_path(gid, self.current_dir),
                    format_bytes(n.size),
                    format_percent(n.size, cur_size),
                    format!(
                        "{} files  \u{2022}  {} folders  \u{2022}  Click header to zoom in",
                        format_count(n.file_count),
                        format_count(n.dir_count)
                    ),
                    theme::ACCENT_PRIMARY,
                )
            } else {
                return;
            };

        let tip_w = dp(382.0, s);
        let tip_h = dp(82.0, s);
        let offset = dp(16.0, s);

        let mut tx = self.mouse_x + offset;
        let mut ty = self.mouse_y + offset;
        if tx + tip_w > m.treemap_frame.right() - dp(6.0, s) {
            tx = (self.mouse_x - tip_w - offset).max(dp(10.0, s));
        }
        if ty + tip_h > m.status_bar.y - dp(6.0, s) {
            ty = (self.mouse_y - tip_h - offset).max(m.body.y + dp(6.0, s));
        }

        let tip_r = RectF::new(tx, ty, tip_w, tip_h);
        // Subtle light-mode floating elevation shadow
        c.fill_round_rect(
            RectF::new(tip_r.x + dp(2.0, s), tip_r.y + dp(4.0, s), tip_r.width, tip_r.height),
            dp(10.0, s),
            0x221C1917,
        );
        c.fill_round_rect(tip_r, dp(10.0, s), theme::BG_TOOLTIP);
        c.stroke_round_rect(tip_r, dp(10.0, s), theme::BORDER_STRONG, 1.0);

        // Left vertical accent stripe
        c.fill_round_rect(
            RectF::new(tip_r.x + dp(6.0, s), tip_r.y + dp(8.0, s), dp(3.5, s), tip_r.height - dp(16.0, s)),
            dp(2.0, s),
            accent,
        );

        let ix = tip_r.x + dp(16.0, s);
        let iw = tip_r.width - dp(26.0, s);
        let sz_w = dp(134.0, s);

        c.draw_text(
            &title,
            RectF::new(ix, tip_r.y + dp(8.0, s), iw - sz_w, dp(19.0, s)),
            self.fonts.body_bold,
            self.fonts.fmt_left_mid,
            theme::TEXT_PRIMARY,
        );
        c.draw_text(
            &format!("{} ({})", size_val, pct_str),
            RectF::new(ix + iw - sz_w, tip_r.y + dp(8.0, s), sz_w, dp(19.0, s)),
            self.fonts.mono_bold,
            self.fonts.fmt_right_mid,
            accent,
        );
        c.draw_text(
            &sub_path,
            RectF::new(ix, tip_r.y + dp(30.0, s), iw, dp(16.0, s)),
            self.fonts.tiny,
            self.fonts.fmt_path_mid,
            theme::TEXT_SECONDARY,
        );
        c.draw_text(
            &extra,
            RectF::new(ix, tip_r.y + dp(52.0, s), iw, dp(17.0, s)),
            self.fonts.tiny,
            self.fonts.fmt_left_mid,
            theme::TEXT_MUTED,
        );
    }

    fn draw_status_bar(&self, c: &Canvas, m: &LayoutMetrics) {
        let s = self.scale;
        c.fill_rect(m.status_bar, theme::BG_CHROME);
        c.draw_line(
            0.0,
            m.status_bar.y,
            m.status_bar.width,
            m.status_bar.y,
            theme::BORDER_SUBTLE,
            1.0,
        );

        let pad = dp(14.0, s);
        let left_w = m.status_bar.width * 0.56;

        if let Some(toast) = &self.toast {
            c.fill_circle(
                pad + dp(4.0, s),
                m.status_bar.y + m.status_bar.height * 0.5,
                dp(4.0, s),
                toast.color,
            );
            c.draw_text(
                &toast.message,
                RectF::new(pad + dp(14.0, s), m.status_bar.y, left_w, m.status_bar.height),
                self.fonts.small_bold,
                self.fonts.fmt_left_mid,
                toast.color,
            );
        } else if let Some(scan) = &self.active_scan {
            let f = scan.files_scanned.load(Ordering::Relaxed);
            let d = scan.dirs_scanned.load(Ordering::Relaxed);
            let b = scan.bytes_scanned.load(Ordering::Relaxed);
            let status = format!(
                "Scanning {}  \u{2022}  {} files  \u{2022}  {} folders  \u{2022}  {}",
                scan.target_path,
                format_count(f),
                format_count(d),
                format_bytes(b)
            );
            c.draw_text(
                &status,
                RectF::new(pad, m.status_bar.y, left_w, m.status_bar.height),
                self.fonts.small,
                self.fonts.fmt_left_mid,
                theme::ACCENT_PRIMARY,
            );
        } else if let Some(tree) = &self.tree {
            let cur = tree.node(self.current_dir);
            let mut summary = format!(
                "{}  \u{2022}  {} files  \u{2022}  {} folders  \u{2022}  {}  \u{2022}  Scanned in {}",
                tree.full_path(self.current_dir),
                format_count(cur.file_count),
                format_count(cur.dir_count),
                format_bytes(cur.size),
                format_duration_ms(tree.scan_duration_ms)
            );
            if tree.errors_skipped > 0 {
                summary.push_str(&format!("  \u{2022}  {} unreadable folder(s)", tree.errors_skipped));
            }
            if self.active_tab == ViewTab::Treemap && self.treemap_layout.has_active_filter {
                summary.push_str(&format!(
                    "  \u{2022}  Filter: {} tiles highlighted",
                    self.treemap_layout.matched_tile_count
                ));
            }
            c.draw_text(
                &summary,
                RectF::new(pad, m.status_bar.y, left_w, m.status_bar.height),
                self.fonts.small,
                self.fonts.fmt_left_mid,
                theme::TEXT_SECONDARY,
            );
        }

        let hints = "Dbl-Click: Zoom / Reveal  \u{2022}  Right-Click: Actions  \u{2022}  Backspace: Up  \u{2022}  Drop any folder";
        c.draw_text(
            hints,
            RectF::new(
                m.status_bar.width * 0.56,
                m.status_bar.y,
                m.status_bar.width * 0.44 - pad,
                m.status_bar.height,
            ),
            self.fonts.tiny,
            self.fonts.fmt_right_mid,
            theme::TEXT_MUTED,
        );
    }

    // ---------- Input Handling ----------

    fn hit_test_zone(&self, x: f32, y: f32) -> Option<usize> {
        for (i, z) in self.hit_zones.iter().enumerate().rev() {
            if z.rect.contains(x, y) {
                return Some(i);
            }
        }
        None
    }

    fn on_mouse_move(&mut self, x: f32, y: f32) {
        if !self.mouse_inside {
            self.mouse_inside = true;
            let mut tme = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.hwnd,
                dwHoverTime: 0,
            };
            unsafe {
                TrackMouseEvent(&mut tme);
            }
        }

        self.mouse_x = x;
        self.mouse_y = y;

        if self.dragging_scroll && self.scroll_info.max_scroll > 0.5 {
            let travel = (self.scroll_info.track.height - self.scroll_info.thumb.height).max(1.0);
            let rel = ((y - self.scroll_info.track.y - self.drag_scroll_offset) / travel).clamp(0.0, 1.0);
            self.scroll_y = rel * self.scroll_info.max_scroll;
            self.invalidate();
            return;
        }

        let mut need_repaint = self.update_hovered_zone();

        if self.active_tab == ViewTab::Treemap {
            let new_group = self.treemap_layout.hit_test_group_header(x, y);
            let new_tile = if new_group.is_some() {
                None
            } else {
                self.treemap_layout.hit_test_tile(x, y)
            };
            if new_tile != self.hovered_tile || new_group != self.hovered_group {
                self.hovered_tile = new_tile;
                self.hovered_group = new_group;
                need_repaint = true;
            } else if new_tile.is_some() || new_group.is_some() {
                // The tooltip follows the cursor
                need_repaint = true;
            }
        }

        if need_repaint {
            self.invalidate();
        }
    }

    fn on_mouse_leave(&mut self) {
        self.mouse_inside = false;
        self.hovered_tile = None;
        self.hovered_group = None;
        self.hovered_zone = None;
        self.invalidate();
    }

    fn on_left_down(&mut self, x: f32, y: f32) {
        self.mouse_x = x;
        self.mouse_y = y;
        self.click_navigated = false;

        if let Some(zi) = self.hit_test_zone(x, y) {
            let action = self.hit_zones[zi].action.clone();
            if action != HitAction::SearchBox && self.search_focused {
                self.search_focused = false;
                self.sync_timer();
            }

            match action {
                HitAction::Drive(idx) => {
                    if let Some(d) = self.drives.get(idx).cloned() {
                        self.begin_scan(d.root);
                    }
                }
                HitAction::Browse => self.deferred = Some(Deferred::Browse),
                HitAction::RescanOrCancel => {
                    if self.active_scan.is_some() {
                        self.cancel_scan();
                    } else {
                        self.rescan();
                    }
                }
                HitAction::Export => self.deferred = Some(Deferred::Export),
                HitAction::SearchBox => {
                    self.search_focused = true;
                    self.anim_started = Instant::now();
                    self.sync_timer();
                    self.invalidate();
                }
                HitAction::SearchClear => self.set_search(String::new()),
                HitAction::NavUp => self.navigate_up(),
                HitAction::Breadcrumb(nid) => self.navigate_to_dir(nid),
                HitAction::Tab(tab) => self.switch_tab(tab),
                HitAction::CategoryFilter(cat) => {
                    if self.category_filter == cat {
                        self.category_filter = None;
                    } else {
                        self.category_filter = cat;
                    }
                    self.scroll_y = 0.0;
                    self.treemap_dirty = true;
                    self.invalidate();
                }
                HitAction::ActionZoom(nid) => self.navigate_to_dir(nid),
                HitAction::ActionReveal(nid) => self.action_reveal(nid),
                HitAction::ActionCopy(nid) => self.action_copy_path(nid),
                HitAction::ActionRecycle(nid) => self.deferred = Some(Deferred::Recycle(nid)),
                HitAction::SortHeader(col) => {
                    if self.sort_col == col {
                        self.sort_desc = !self.sort_desc;
                    } else {
                        self.sort_col = col;
                        self.sort_desc = col != SortCol::Name;
                    }
                    self.scroll_y = 0.0;
                    self.invalidate();
                }
                HitAction::TableNodeRow(nid) => {
                    self.selected_node = Some(nid);
                    self.invalidate();
                }
                HitAction::TableExtRow(ext) => {
                    self.category_filter = None;
                    self.set_search(ext);
                    self.switch_tab(ViewTab::LargestFiles);
                }
                HitAction::DupeGroupRow(idx) => {
                    self.selected_dupe_group = Some(idx);
                    self.invalidate();
                }
                HitAction::RescanDupes => {
                    self.dupes_report = None;
                    self.start_dupes_scan();
                }
                HitAction::ScrollbarTrack => {
                    if self.scroll_info.max_scroll > 0.5 {
                        // Keep receiving moves while the button is down, even outside the window
                        unsafe {
                            SetCapture(self.hwnd);
                        }
                        if self.scroll_info.thumb.contains(x, y) {
                            self.dragging_scroll = true;
                            self.drag_scroll_offset = y - self.scroll_info.thumb.y;
                        } else {
                            let travel = (self.scroll_info.track.height - self.scroll_info.thumb.height).max(1.0);
                            let rel = ((y - self.scroll_info.track.y - self.scroll_info.thumb.height * 0.5) / travel).clamp(0.0, 1.0);
                            self.scroll_y = rel * self.scroll_info.max_scroll;
                            self.dragging_scroll = true;
                            self.drag_scroll_offset = self.scroll_info.thumb.height * 0.5;
                            self.invalidate();
                        }
                    }
                }
            }
            return;
        }

        if self.search_focused {
            self.search_focused = false;
            self.sync_timer();
        }

        // Treemap interactions
        if self.active_tab == ViewTab::Treemap {
            if let Some(gid) = self.treemap_layout.hit_test_group_header(x, y) {
                self.navigate_to_dir(gid);
                self.click_navigated = true;
                return;
            }
            if let Some(ti) = self.treemap_layout.hit_test_tile(x, y) {
                let tile = &self.treemap_layout.tiles[ti];
                if !tile.is_aggregate {
                    self.selected_node = Some(tile.node_id);
                    self.invalidate();
                }
            }
        }
    }

    fn on_left_up(&mut self) {
        if self.dragging_scroll {
            self.dragging_scroll = false;
            unsafe {
                ReleaseCapture();
            }
            self.invalidate();
        }
    }

    fn on_left_dblclk(&mut self, x: f32, y: f32) {
        if self.click_navigated {
            self.click_navigated = false;
            return;
        }
        if let Some(zi) = self.hit_test_zone(x, y) {
            match self.hit_zones[zi].action {
                HitAction::TableNodeRow(nid) => self.open_node(nid),
                // Windows reports the second of two quick clicks as a double-click; these controls
                // are clicked repeatedly, so it has to count as a click.
                HitAction::NavUp
                | HitAction::SortHeader(_)
                | HitAction::ScrollbarTrack
                | HitAction::SearchBox => self.on_left_down(x, y),
                _ => {}
            }
            return;
        }

        if self.active_tab == ViewTab::Treemap {
            if let Some(ti) = self.treemap_layout.hit_test_tile(x, y) {
                let tile = &self.treemap_layout.tiles[ti];
                if !tile.is_aggregate {
                    self.open_node(tile.node_id);
                }
            }
        }
    }

    /// Double-click action: enter a folder, or show a file in Explorer.
    fn open_node(&mut self, node_id: u32) {
        let is_dir = self.tree.as_ref().is_some_and(|t| t.node(node_id).is_dir);
        if is_dir {
            self.navigate_to_dir(node_id);
        } else {
            self.action_reveal(node_id);
        }
    }

    fn open_node_menu(&mut self, node: u32, x: i32, y: i32) {
        self.selected_node = Some(node);
        self.deferred = Some(Deferred::NodeMenu { node, x, y });
        self.invalidate();
    }

    fn on_right_up(&mut self, x: i32, y: i32) {
        let (fx, fy) = (x as f32, y as f32);
        if let Some(zi) = self.hit_test_zone(fx, fy) {
            if let HitAction::TableNodeRow(nid) = self.hit_zones[zi].action {
                self.open_node_menu(nid, x, y);
                return;
            }
        }
        if self.active_tab == ViewTab::Treemap {
            if let Some(gid) = self.treemap_layout.hit_test_group_header(fx, fy) {
                self.open_node_menu(gid, x, y);
            } else if let Some(ti) = self.treemap_layout.hit_test_tile(fx, fy) {
                let tile = &self.treemap_layout.tiles[ti];
                if !tile.is_aggregate {
                    self.open_node_menu(tile.node_id, x, y);
                }
            }
        }
    }

    fn on_mouse_wheel(&mut self, delta: i16) {
        if self.active_tab != ViewTab::Treemap && self.scroll_info.max_scroll > 0.5 {
            let step = dp(76.0, self.scale);
            let lines = -(delta as f32 / 120.0) * step;
            self.scroll_y = (self.scroll_y + lines).clamp(0.0, self.scroll_info.max_scroll);
            self.invalidate();
        }
    }

    fn on_key_down(&mut self, vk: usize) {
        let ctrl = is_key_down(VK_CONTROL);
        let alt = is_key_down(VK_MENU);

        if ctrl {
            match vk {
                0x46 => {
                    // Ctrl+F -> focus search
                    self.search_focused = true;
                    self.anim_started = Instant::now();
                    self.sync_timer();
                    self.invalidate();
                    return;
                }
                0x4F => {
                    // Ctrl+O -> browse folder
                    self.deferred = Some(Deferred::Browse);
                    return;
                }
                0x43 => {
                    // Ctrl+C -> copy selected path (when not typing in search)
                    if !self.search_focused {
                        let target = self.selected_node.unwrap_or(self.current_dir);
                        self.action_copy_path(target);
                        return;
                    }
                }
                0x56 => {
                    // Ctrl+V -> paste into search box
                    if self.search_focused {
                        if let Some(clip) = paste_from_clipboard(self.hwnd) {
                            let clean: String = clip
                                .chars()
                                .filter(|c| !c.is_control())
                                .take(64)
                                .collect();
                            self.set_search(format!("{}{}", self.search_query, clean));
                        }
                        return;
                    }
                }
                _ => {}
            }
        }

        if alt && vk == VK_LEFT {
            self.navigate_up();
            return;
        }

        if self.search_focused {
            match vk {
                VK_ESCAPE => {
                    if !self.search_query.is_empty() {
                        self.set_search(String::new());
                    } else {
                        self.search_focused = false;
                        self.sync_timer();
                        self.invalidate();
                    }
                }
                VK_RETURN => {
                    self.search_focused = false;
                    self.sync_timer();
                    self.invalidate();
                }
                VK_BACK => {
                    let mut text = std::mem::take(&mut self.search_query);
                    text.pop();
                    self.set_search(text);
                }
                _ => {}
            }
            return;
        }

        match vk {
            VK_F5 => self.rescan(),
            VK_BACK => self.navigate_up(),
            VK_ESCAPE => {
                if !self.search_query.is_empty() || self.category_filter.is_some() {
                    self.category_filter = None;
                    self.set_search(String::new());
                }
            }
            VK_DELETE => {
                self.deferred = self.selected_node.map(Deferred::Recycle);
            }
            0x31 => self.switch_tab(ViewTab::Treemap),
            0x32 => self.switch_tab(ViewTab::Folders),
            0x33 => self.switch_tab(ViewTab::LargestFiles),
            0x34 => self.switch_tab(ViewTab::FileTypes),
            0x35 => self.switch_tab(ViewTab::Duplicates),
            VK_DOWN => {
                if self.active_tab != ViewTab::Treemap {
                    self.scroll_y = (self.scroll_y + dp(48.0, self.scale)).clamp(0.0, self.scroll_info.max_scroll);
                    self.invalidate();
                }
            }
            VK_UP => {
                if self.active_tab != ViewTab::Treemap {
                    self.scroll_y = (self.scroll_y - dp(48.0, self.scale)).clamp(0.0, self.scroll_info.max_scroll);
                    self.invalidate();
                }
            }
            VK_NEXT => {
                if self.active_tab != ViewTab::Treemap {
                    self.scroll_y = (self.scroll_y + self.scroll_info.view_height * 0.85)
                        .clamp(0.0, self.scroll_info.max_scroll);
                    self.invalidate();
                }
            }
            VK_PRIOR => {
                if self.active_tab != ViewTab::Treemap {
                    self.scroll_y = (self.scroll_y - self.scroll_info.view_height * 0.85)
                        .clamp(0.0, self.scroll_info.max_scroll);
                    self.invalidate();
                }
            }
            VK_HOME => {
                if self.active_tab != ViewTab::Treemap {
                    self.scroll_y = 0.0;
                    self.invalidate();
                }
            }
            VK_END => {
                if self.active_tab != ViewTab::Treemap {
                    self.scroll_y = self.scroll_info.max_scroll;
                    self.invalidate();
                }
            }
            _ => {}
        }
    }

    fn on_char(&mut self, ch_code: u32) {
        if !self.search_focused {
            return;
        }
        if ch_code >= 0x20 && ch_code != 0x7F {
            if let Some(ch) = char::from_u32(ch_code) {
                if self.search_query.len() < 80 {
                    self.set_search(format!("{}{}", self.search_query, ch));
                }
            }
        }
    }

    fn on_timer(&mut self) {
        let mut repaint = false;
        if self.active_scan.is_some() {
            repaint = true;
        }
        if self.search_focused {
            repaint = true;
        }
        if let Some(toast) = &self.toast {
            if toast.created.elapsed().as_secs_f32() >= 3.8 {
                self.toast = None;
                self.sync_timer();
                repaint = true;
            }
        }
        if repaint {
            self.invalidate();
        }
    }

    fn on_set_cursor(&self) -> bool {
        let cursor_id = if let Some(z) = &self.hovered_zone {
            if z.ibeam {
                IDC_IBEAM
            } else if z.pointer {
                IDC_HAND
            } else {
                IDC_ARROW
            }
        } else if self.active_tab == ViewTab::Treemap
            && (self.hovered_tile.is_some() || self.hovered_group.is_some())
        {
            IDC_HAND
        } else {
            IDC_ARROW
        };
        unsafe {
            let hcur = LoadCursorW(null_mut(), cursor_id);
            if !hcur.is_null() {
                SetCursor(hcur);
                return true;
            }
        }
        false
    }

    fn on_drop_files(&mut self, hdrop: HDROP) {
        if let Some(path) = extract_dropped_path(hdrop) {
            let p = Path::new(&path);
            let target = if p.is_file() {
                p.parent()
                    .map(|par| par.to_string_lossy().into_owned())
                    .unwrap_or(path)
            } else {
                path
            };
            self.begin_scan(target);
        }
    }
}

struct LayoutMetrics {
    top_bar: RectF,
    nav_bar: RectF,
    body: RectF,
    status_bar: RectF,
    treemap_frame: RectF,
    treemap_inner: RectF,
    sidebar: RectF,
    pad: f32,
}

/// Global Win32 Window Procedure routing messages to `AppState` stored in `GWLP_USERDATA`.
pub unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: UINT,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let result = handle_message(hwnd, msg, wparam, lparam);
    run_deferred(hwnd);
    result
}

/// Borrows the window's state for one short step. Never hold the result across a modal call.
unsafe fn with_state<R>(hwnd: HWND, f: impl FnOnce(&mut AppState) -> R) -> Option<R> {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppState;
    if ptr.is_null() {
        None
    } else {
        Some(f(&mut *ptr))
    }
}

unsafe fn run_deferred(hwnd: HWND) {
    let Some(action) = with_state(hwnd, |s| s.deferred.take()).flatten() else {
        return;
    };
    match action {
        Deferred::Reveal(path) => reveal_in_explorer(hwnd, &path),
        Deferred::Browse => {
            if let Some(folder) = browse_for_folder(hwnd, "Select a folder to analyze with StrataDisk") {
                with_state(hwnd, |s| s.begin_scan(folder));
            }
        }
        Deferred::Export => export_report(hwnd),
        Deferred::NodeMenu { node, x, y } => show_node_menu(hwnd, node, x, y),
        Deferred::Recycle(node) => recycle_node(hwnd, node),
    }
}

unsafe fn export_report(hwnd: HWND) {
    let snapshot = with_state(hwnd, |s| {
        if s.tree.is_none() {
            s.set_toast("Nothing to export yet".to_string(), theme::ACCENT_WARNING);
            s.invalidate();
        }
        s.tree.clone().map(|tree| (tree, s.current_dir))
    })
    .flatten();
    let Some((tree, dir)) = snapshot else {
        return;
    };
    let folder = tree
        .node(dir)
        .name
        .replace(['\\', '/', ':', '*', '?', '"', '<', '>', '|'], "_");
    let Some(out_path) = save_file_dialog(hwnd, &format!("stratadisk_{}.csv", folder)) else {
        return;
    };
    let (message, color) = match tree.export_report(&out_path, dir) {
        Ok(()) => (format!("Exported report to {}", out_path), theme::ACCENT_SUCCESS),
        Err(e) => (format!("Export failed: {}", e), theme::ACCENT_DANGER),
    };
    with_state(hwnd, |s| {
        s.set_toast(message, color);
        s.invalidate();
    });
}

unsafe fn show_node_menu(hwnd: HWND, node: u32, x: i32, y: i32) {
    let Some((is_dir, version)) =
        with_state(hwnd, |s| s.tree.as_ref().map(|t| (t.node(node).is_dir, s.tree_version))).flatten()
    else {
        return;
    };
    let menu = CreatePopupMenu();
    if menu.is_null() {
        return;
    }
    let add = |flags: u32, id: i32, label: &str| {
        let text = to_wide(label);
        AppendMenuW(menu, flags, id as usize, text.as_ptr());
    };
    if is_dir {
        add(MF_STRING, CMD_ZOOM, "Open Folder Here");
    }
    add(MF_STRING, CMD_REVEAL, "Reveal in Explorer");
    add(MF_STRING, CMD_COPY_PATH, "Copy Full Path");
    AppendMenuW(menu, MF_SEPARATOR, 0, null());
    let recycle_flags = if node == 0 { MF_STRING | MF_GRAYED } else { MF_STRING };
    add(recycle_flags, CMD_RECYCLE, "Move to Recycle Bin...");

    let mut pt = POINT { x, y };
    ClientToScreen(hwnd, &mut pt);
    let cmd = TrackPopupMenu(
        menu,
        TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
        pt.x,
        pt.y,
        0,
        hwnd,
        null(),
    );
    DestroyMenu(menu);
    if cmd == 0 {
        return;
    }

    with_state(hwnd, |s| {
        if s.tree_version != version {
            // A scan finished while the menu was open: this id now belongs to another item.
            s.set_toast(
                "The scan finished while the menu was open. Please pick the item again.".to_string(),
                theme::ACCENT_WARNING,
            );
            s.invalidate();
            return;
        }
        match cmd {
            CMD_ZOOM => s.navigate_to_dir(node),
            CMD_REVEAL => s.action_reveal(node),
            CMD_COPY_PATH => s.action_copy_path(node),
            CMD_RECYCLE => s.deferred = Some(Deferred::Recycle(node)),
            _ => {}
        }
    });
    run_deferred(hwnd);
}

unsafe fn recycle_node(hwnd: HWND, node: u32) {
    let Some(request) = with_state(hwnd, |s| s.recycle_request(node)).flatten() else {
        return;
    };
    let kind = if request.is_dir { "folder" } else { "file" };
    let details = format!("{}\nSize: {}\n\n{}", request.name, request.size, request.path);
    let (title, message) = if lacks_recycle_bin(&request.path) {
        (
            "Delete Permanently",
            format!(
                "This drive usually has no Recycle Bin, so this {} may be deleted permanently.\n\nContinue?\n\n{}",
                kind, details
            ),
        )
    } else {
        (
            "Move to Recycle Bin",
            format!("Move this {} to the Recycle Bin?\n\n{}", kind, details),
        )
    };
    if !confirm_dialog(hwnd, title, &message) {
        return;
    }
    let outcome = move_to_recycle_bin(hwnd, &request.path);
    with_state(hwnd, |s| s.finish_recycle(request, outcome));
}

unsafe fn handle_message(hwnd: HWND, msg: UINT, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_CREATE {
        let cs = lparam as *const CreateStructPrefix;
        if !cs.is_null() {
            let cfg_ptr = (*cs).lp_create_params as *mut LaunchConfig;
            let cfg = if !cfg_ptr.is_null() {
                *Box::from_raw(cfg_ptr)
            } else {
                LaunchConfig::default()
            };
            let mut state = Box::new(AppState::new(hwnd, cfg));
            state.initialize();
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
        }
        return 0;
    }

    let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppState;
    if state_ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *state_ptr;

    match msg {
        WM_ERASEBKGND => 1,
        WM_GETMINMAXINFO => {
            let mmi = lparam as *mut MINMAXINFO;
            if !mmi.is_null() {
                (*mmi).ptMinTrackSize.x = (960.0 * state.scale) as i32;
                (*mmi).ptMinTrackSize.y = (620.0 * state.scale) as i32;
            }
            0
        }
        WM_SIZE => {
            state.treemap_dirty = true;
            state.invalidate();
            0
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam & 0xFFFF) as u32;
            if new_dpi >= 72 {
                state.dpi = new_dpi;
                state.scale = new_dpi as f32 / 96.0;
                state.fonts.ensure_scale(state.scale);
                state.treemap_dirty = true;
            }
            let suggested = lparam as *const RECT;
            if !suggested.is_null() {
                let r = *suggested;
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    0x0014, // SWP_NOZORDER | SWP_NOACTIVATE
                );
            }
            state.invalidate();
            0
        }
        WM_PAINT => {
            state.paint();
            0
        }
        WM_MOUSEMOVE => {
            state.on_mouse_move(loword(lparam) as f32, hiword(lparam) as f32);
            0
        }
        WM_MOUSELEAVE => {
            state.on_mouse_leave();
            0
        }
        WM_LBUTTONDOWN => {
            state.on_left_down(loword(lparam) as f32, hiword(lparam) as f32);
            0
        }
        WM_LBUTTONUP => {
            state.on_left_up();
            0
        }
        WM_LBUTTONDBLCLK => {
            state.on_left_dblclk(loword(lparam) as f32, hiword(lparam) as f32);
            0
        }
        WM_RBUTTONUP => {
            state.on_right_up(loword(lparam) as i32, hiword(lparam) as i32);
            0
        }
        WM_MOUSEWHEEL => {
            state.on_mouse_wheel(hiword_wparam(wparam));
            0
        }
        WM_KEYDOWN => {
            state.on_key_down(wparam);
            0
        }
        // Everything else with Alt held (Alt+F4, Alt+Space) belongs to Windows.
        WM_SYSKEYDOWN if wparam == VK_LEFT => {
            state.on_key_down(wparam);
            0
        }
        WM_CHAR => {
            state.on_char(wparam as u32);
            0
        }
        WM_KILLFOCUS => {
            if state.search_focused {
                state.search_focused = false;
                state.sync_timer();
                state.invalidate();
            }
            0
        }
        WM_TIMER => {
            state.on_timer();
            0
        }
        WM_SETCURSOR => {
            if (lparam & 0xFFFF) as isize == HTCLIENT && state.on_set_cursor() {
                1
            } else {
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
        WM_DROPFILES => {
            state.on_drop_files(wparam as HDROP);
            0
        }
        WM_APP_SCAN_DONE => {
            state.on_scan_done(wparam);
            0
        }
        WM_APP_DRIVES_READY => {
            state.on_drives_ready();
            0
        }
        WM_APP_DUPES_DONE => {
            state.on_dupes_done();
            0
        }
        WM_CLOSE => {
            if let Some(scan) = state.active_scan.take() {
                scan.cancel();
            }
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            if state.timer_running {
                KillTimer(hwnd, TIMER_ANIM);
            }
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(state_ptr));
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// First field of Win32 `CREATESTRUCTW` (`lpCreateParams` at offset 0).
#[repr(C)]
struct CreateStructPrefix {
    lp_create_params: *mut std::ffi::c_void,
}
