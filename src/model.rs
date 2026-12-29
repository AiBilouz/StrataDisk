use std::collections::HashMap;
use std::fs::File;
use std::io::{BufWriter, Write};

use crate::category::{classify_extension, extract_extension_lower, FileCategory};
use crate::format::{csv_escape, json_escape};
use crate::query::NO_EXTENSION;
use crate::win32::format_filetime_local;

pub const NO_PARENT: u32 = u32::MAX;
pub const MAX_LARGEST: usize = 500;

#[derive(Clone, Debug)]
pub struct FsNode {
    pub name: Box<str>,
    pub ext: Box<str>,
    pub parent: u32,
    pub size: u64,
    pub file_count: u64,
    pub dir_count: u64,
    pub modified: u64,
    pub children_start: u32,
    pub children_len: u32,
    pub category: FileCategory,
    pub is_dir: bool,
    pub deleted: bool,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct CategoryStat {
    pub bytes: u64,
    pub files: u64,
}

#[derive(Clone, Debug)]
pub struct ExtStat {
    pub ext: String,
    pub category: FileCategory,
    pub bytes: u64,
    pub files: u64,
}

#[derive(Clone, Debug)]
pub struct FsTree {
    pub root_path: String,
    pub nodes: Vec<FsNode>,
    pub children_pool: Vec<u32>,
    pub scan_duration_ms: u64,
    pub errors_skipped: u64,
    pub largest_files: Vec<u32>,
    pub ext_stats: Vec<ExtStat>,
    pub category_totals: [CategoryStat; 9],
}

/// One entry as found by the scanner, before sizes are added up.
pub struct RawNode {
    pub name: String,
    pub parent: u32,
    pub size: u64,
    pub modified: u64,
    pub is_dir: bool,
}

impl FsTree {
    /// Builds the tree from raw scan entries.
    /// Requirement: `raw[0]` is root, and for every `i > 0`, `raw[i].parent < i`.
    pub fn from_raw(
        root_path: String,
        raw: Vec<RawNode>,
        scan_duration_ms: u64,
        errors_skipped: u64,
    ) -> Self {
        let count = raw.len();
        let mut nodes = Vec::with_capacity(count);
        let mut child_counts = vec![0u32; count];

        for (idx, r) in raw.into_iter().enumerate() {
            let (ext, category) = if r.is_dir {
                (String::new(), FileCategory::Other)
            } else {
                let e = extract_extension_lower(&r.name);
                let cat = classify_extension(&e);
                (e, cat)
            };
            if idx > 0 && (r.parent as usize) < count {
                child_counts[r.parent as usize] += 1;
            }
            nodes.push(FsNode {
                name: r.name.into_boxed_str(),
                ext: ext.into_boxed_str(),
                parent: r.parent,
                size: if r.is_dir { 0 } else { r.size },
                file_count: if r.is_dir { 0 } else { 1 },
                dir_count: 0,
                modified: r.modified,
                children_start: 0,
                children_len: 0,
                category,
                is_dir: r.is_dir,
                deleted: false,
            });
        }

        // All child lists share one pool; each directory owns a contiguous slice of it
        let mut total_edges = 0u32;
        for i in 0..count {
            nodes[i].children_start = total_edges;
            nodes[i].children_len = child_counts[i];
            total_edges += child_counts[i];
        }
        let mut children_pool = vec![0u32; total_edges as usize];
        let mut write_cursors: Vec<u32> = nodes.iter().map(|n| n.children_start).collect();

        for idx in 1..count {
            let p = nodes[idx].parent as usize;
            if p < count {
                let pos = write_cursors[p] as usize;
                children_pool[pos] = idx as u32;
                write_cursors[p] += 1;
            }
        }

        // Children come after parents, so walking backwards adds each subtree up before its parent
        for idx in (1..count).rev() {
            let p = nodes[idx].parent as usize;
            if p < count {
                let sz = nodes[idx].size;
                let fc = nodes[idx].file_count;
                let dc = nodes[idx].dir_count + if nodes[idx].is_dir { 1 } else { 0 };
                let mt = nodes[idx].modified;
                nodes[p].size = nodes[p].size.saturating_add(sz);
                nodes[p].file_count = nodes[p].file_count.saturating_add(fc);
                nodes[p].dir_count = nodes[p].dir_count.saturating_add(dc);
                if mt > nodes[p].modified {
                    nodes[p].modified = mt;
                }
            }
        }

        // Sort each directory's child slice descending by size (ties broken by name)
        for i in 0..count {
            let start = nodes[i].children_start as usize;
            let len = nodes[i].children_len as usize;
            if len > 1 {
                let slice = &mut children_pool[start..start + len];
                slice.sort_unstable_by(|&a, &b| {
                    let na = &nodes[a as usize];
                    let nb = &nodes[b as usize];
                    nb.size
                        .cmp(&na.size)
                        .then_with(|| na.name.cmp(&nb.name))
                });
            }
        }

        // A collapsed folder tile takes the colour of its largest child
        for i in (0..count).rev() {
            if nodes[i].is_dir {
                let start = nodes[i].children_start as usize;
                let len = nodes[i].children_len as usize;
                if len > 0 {
                    let top_child = children_pool[start] as usize;
                    nodes[i].category = nodes[top_child].category;
                }
            }
        }

        let mut tree = Self {
            root_path,
            nodes,
            children_pool,
            scan_duration_ms,
            errors_skipped,
            largest_files: Vec::new(),
            ext_stats: Vec::new(),
            category_totals: [CategoryStat::default(); 9],
        };
        tree.rebuild_aggregates();
        tree
    }

    /// Recomputes largest files, extension stats, and category totals (called after build or deletion).
    pub fn rebuild_aggregates(&mut self) {
        let mut cat_totals = [CategoryStat::default(); 9];
        let mut ext_map: HashMap<&str, (FileCategory, u64, u64)> = HashMap::with_capacity(256);
        let mut all_files: Vec<u32> = Vec::with_capacity(self.nodes.len() / 2 + 16);

        for (idx, node) in self.nodes.iter().enumerate() {
            if node.deleted || node.is_dir {
                continue;
            }
            let cidx = node.category.index();
            cat_totals[cidx].bytes = cat_totals[cidx].bytes.saturating_add(node.size);
            cat_totals[cidx].files += 1;

            let ext_key: &str = if node.ext.is_empty() {
                NO_EXTENSION
            } else {
                &node.ext
            };
            let entry = ext_map
                .entry(ext_key)
                .or_insert((node.category, 0, 0));
            entry.1 = entry.1.saturating_add(node.size);
            entry.2 += 1;

            all_files.push(idx as u32);
        }

        self.keep_largest(&mut all_files, MAX_LARGEST);

        let mut ext_stats: Vec<ExtStat> = ext_map
            .into_iter()
            .map(|(ext, (category, bytes, files))| ExtStat {
                ext: if ext == NO_EXTENSION {
                    ext.to_string()
                } else {
                    format!(".{}", ext)
                },
                category,
                bytes,
                files,
            })
            .collect();
        ext_stats.sort_unstable_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| b.files.cmp(&a.files)));

        self.category_totals = cat_totals;
        self.largest_files = all_files;
        self.ext_stats = ext_stats;
    }

    /// Reduces `files` to its `limit` largest entries, sorted by size descending.
    pub fn keep_largest(&self, files: &mut Vec<u32>, limit: usize) {
        let by_size_desc = |&a: &u32, &b: &u32| {
            let (na, nb) = (self.node(a), self.node(b));
            nb.size.cmp(&na.size).then_with(|| na.name.cmp(&nb.name))
        };
        if files.len() > limit {
            files.select_nth_unstable_by(limit, by_size_desc);
            files.truncate(limit);
        }
        files.sort_unstable_by(by_size_desc);
    }

    /// Follows folder names down from the scan root, stopping at the deepest one that still exists.
    pub fn resolve_dir(&self, relative: &str) -> u32 {
        let mut current = 0u32;
        for segment in relative.split('\\').filter(|s| !s.is_empty()) {
            let next = self.children_of(current).iter().copied().find(|&id| {
                let n = self.node(id);
                n.is_dir && !n.deleted && n.name.as_ref() == segment
            });
            match next {
                Some(id) => current = id,
                None => break,
            }
        }
        current
    }

    #[inline]
    pub fn node(&self, id: u32) -> &FsNode {
        &self.nodes[id as usize]
    }

    #[inline]
    pub fn children_of(&self, id: u32) -> &[u32] {
        let n = &self.nodes[id as usize];
        let start = n.children_start as usize;
        let len = n.children_len as usize;
        &self.children_pool[start..start + len]
    }

    /// Computes category totals specifically for the subtree rooted at `dir_id`.
    pub fn subtree_category_totals(&self, dir_id: u32) -> [CategoryStat; 9] {
        if dir_id == 0 {
            return self.category_totals;
        }
        let mut totals = [CategoryStat::default(); 9];
        let mut stack = vec![dir_id];
        while let Some(id) = stack.pop() {
            let n = &self.nodes[id as usize];
            if n.deleted {
                continue;
            }
            if n.is_dir {
                for &child in self.children_of(id) {
                    stack.push(child);
                }
            } else {
                let ci = n.category.index();
                totals[ci].bytes = totals[ci].bytes.saturating_add(n.size);
                totals[ci].files += 1;
            }
        }
        totals
    }

    /// Reconstructs the full Windows filesystem path for `id`.
    pub fn full_path(&self, id: u32) -> String {
        if id == 0 {
            return self.root_path.clone();
        }
        let mut segments: Vec<&str> = Vec::new();
        let mut cur = id;
        while cur != 0 && cur != NO_PARENT {
            let n = &self.nodes[cur as usize];
            segments.push(&n.name);
            cur = n.parent;
        }
        let mut path = self.root_path.clone();
        for seg in segments.into_iter().rev() {
            if !path.ends_with('\\') {
                path.push('\\');
            }
            path.push_str(seg);
        }
        path
    }

    /// Reconstructs a clean relative path from `base_id` down to `id`.
    pub fn relative_path(&self, id: u32, base_id: u32) -> String {
        if id == base_id {
            return self.nodes[id as usize].name.to_string();
        }
        let mut segments: Vec<&str> = Vec::new();
        let mut cur = id;
        while cur != base_id && cur != 0 && cur != NO_PARENT {
            let n = &self.nodes[cur as usize];
            segments.push(&n.name);
            cur = n.parent;
        }
        segments.reverse();
        segments.join("\\")
    }

    /// Returns breadcrumb chain from root (`0`) down to `dir_id`.
    pub fn breadcrumbs(&self, dir_id: u32) -> Vec<(u32, String)> {
        let mut chain = Vec::new();
        let mut cur = dir_id;
        while cur != NO_PARENT {
            let label = if cur == 0 {
                self.root_path.clone()
            } else {
                self.nodes[cur as usize].name.to_string()
            };
            chain.push((cur, label));
            if cur == 0 {
                break;
            }
            cur = self.nodes[cur as usize].parent;
        }
        chain.reverse();
        chain
    }

    /// Marks `id` and everything below it as deleted, and updates sizes and counts up to the root.
    pub fn mark_deleted(&mut self, id: u32) {
        if id == 0 || (id as usize) >= self.nodes.len() || self.nodes[id as usize].deleted {
            return;
        }
        let removed_size = self.nodes[id as usize].size;
        let removed_files = self.nodes[id as usize].file_count;
        let removed_dirs = self.nodes[id as usize].dir_count
            + if self.nodes[id as usize].is_dir { 1 } else { 0 };

        // Mark entire subtree deleted iteratively
        let mut stack = vec![id];
        while let Some(cur) = stack.pop() {
            if self.nodes[cur as usize].deleted {
                continue;
            }
            self.nodes[cur as usize].deleted = true;
            if self.nodes[cur as usize].is_dir {
                let start = self.nodes[cur as usize].children_start as usize;
                let len = self.nodes[cur as usize].children_len as usize;
                for i in start..start + len {
                    stack.push(self.children_pool[i]);
                }
            }
        }

        // Propagate reductions upward & re-sort affected ancestors
        let mut p = self.nodes[id as usize].parent;
        while p != NO_PARENT {
            let pn = &mut self.nodes[p as usize];
            pn.size = pn.size.saturating_sub(removed_size);
            pn.file_count = pn.file_count.saturating_sub(removed_files);
            pn.dir_count = pn.dir_count.saturating_sub(removed_dirs);

            let start = pn.children_start as usize;
            let len = pn.children_len as usize;
            let next_p = pn.parent;
            if len > 1 {
                let nodes_ref = &self.nodes;
                self.children_pool[start..start + len].sort_unstable_by(|&a, &b| {
                    let na = &nodes_ref[a as usize];
                    let nb = &nodes_ref[b as usize];
                    na.deleted
                        .cmp(&nb.deleted)
                        .then_with(|| nb.size.cmp(&na.size))
                });
            }
            p = next_p;
        }

        self.rebuild_aggregates();
    }

    /// Exports direct & nested breakdown of `dir_id` as CSV or JSON depending on file extension.
    pub fn export_report(&self, out_path: &str, dir_id: u32) -> std::io::Result<()> {
        let file = File::create(out_path)?;
        let mut w = BufWriter::new(file);

        let is_json = out_path.to_ascii_lowercase().ends_with(".json");
        let dir_size = self.nodes[dir_id as usize].size.max(1);

        if is_json {
            writeln!(w, "{{")?;
            writeln!(w, "  \"root\": {},", json_escape(&self.full_path(dir_id)))?;
            writeln!(w, "  \"total_bytes\": {},", self.nodes[dir_id as usize].size)?;
            writeln!(w, "  \"total_files\": {},", self.nodes[dir_id as usize].file_count)?;
            writeln!(w, "  \"total_dirs\": {},", self.nodes[dir_id as usize].dir_count)?;
            writeln!(w, "  \"scan_duration_ms\": {},", self.scan_duration_ms)?;
            writeln!(w, "  \"entries\": [")?;
            let children: Vec<u32> = self
                .children_of(dir_id)
                .iter()
                .copied()
                .filter(|&cid| !self.nodes[cid as usize].deleted)
                .collect();
            for (i, cid) in children.iter().enumerate() {
                let n = &self.nodes[*cid as usize];
                let pct = (n.size as f64 / dir_size as f64) * 100.0;
                let comma = if i + 1 < children.len() { "," } else { "" };
                writeln!(
                    w,
                    "    {{\"name\": {}, \"path\": {}, \"type\": {}, \"category\": {}, \"bytes\": {}, \"percent\": {:.2}, \"files\": {}, \"modified\": {}}}{}",
                    json_escape(&n.name),
                    json_escape(&self.full_path(*cid)),
                    if n.is_dir { "\"Folder\"" } else { "\"File\"" },
                    json_escape(n.category.label()),
                    n.size,
                    pct,
                    n.file_count,
                    json_escape(&format_filetime_local(n.modified)),
                    comma
                )?;
            }
            writeln!(w, "  ]")?;
            writeln!(w, "}}")?;
        } else {
            // The BOM makes Excel read accented file names as UTF-8.
            writeln!(
                w,
                "\u{FEFF}Name,Path,Type,Category,Bytes,Percent,Files,Folders,Modified"
            )?;
            for &cid in self.children_of(dir_id) {
                let n = &self.nodes[cid as usize];
                if n.deleted {
                    continue;
                }
                let pct = (n.size as f64 / dir_size as f64) * 100.0;
                writeln!(
                    w,
                    "{},{},{},{},{},{:.2},{},{},{}",
                    csv_escape(&n.name),
                    csv_escape(&self.full_path(cid)),
                    if n.is_dir { "Folder" } else { "File" },
                    csv_escape(n.category.label()),
                    n.size,
                    pct,
                    n.file_count,
                    n.dir_count,
                    csv_escape(&format_filetime_local(n.modified)),
                )?;
            }
        }
        w.flush()
    }
}
