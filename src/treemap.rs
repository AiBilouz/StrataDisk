use crate::category::FileCategory;
use crate::model::FsTree;
use crate::win32::RectF;

/// Visual directory group container drawn behind its subdivided inner tiles.
#[derive(Clone, Debug)]
pub struct TreemapGroup {
    pub node_id: u32,
    pub rect: RectF,
    pub header_rect: RectF,
    pub size: u64,
    pub category: FileCategory,
}

/// Interactive leaf or collapsed-folder tile inside the treemap.
#[derive(Clone, Debug)]
pub struct TreemapTile {
    pub node_id: u32,        // `u32::MAX` for synthetic "Other small items" aggregate
    pub top_child_id: u32,   // Direct child of the currently displayed root directory
    pub rect: RectF,
    pub size: u64,
    pub category: FileCategory,
    pub is_dir: bool,
    pub is_aggregate: bool,
    pub aggregate_count: u32,
    pub matches_filter: bool,
}

#[derive(Clone, Debug, Default)]
pub struct TreemapLayout {
    pub bounds: RectF,
    pub groups: Vec<TreemapGroup>,
    pub tiles: Vec<TreemapTile>,
    pub has_active_filter: bool,
    pub matched_tile_count: usize,
}

impl TreemapLayout {
    pub fn hit_test_tile(&self, x: f32, y: f32) -> Option<usize> {
        // Iterate in reverse so topmost tiles win on tie
        for (i, t) in self.tiles.iter().enumerate().rev() {
            if t.rect.contains(x, y) {
                return Some(i);
            }
        }
        None
    }

    pub fn hit_test_group_header(&self, x: f32, y: f32) -> Option<u32> {
        for g in &self.groups {
            if g.header_rect.contains(x, y) {
                return Some(g.node_id);
            }
        }
        None
    }
}

#[derive(Copy, Clone)]
struct WeightItem {
    node_id: u32,
    size: u64,
    is_aggregate: bool,
    aggregate_count: u32,
}

/// Computes a nested Bruls-Huizing-van Wijk Squarified Treemap for `root_id` within `bounds`.
pub fn compute_treemap(
    tree: &FsTree,
    root_id: u32,
    bounds: RectF,
    scale: f32,
    search_lower: &str,
    category_filter: Option<FileCategory>,
) -> TreemapLayout {
    let has_active_filter = !search_lower.is_empty() || category_filter.is_some();
    let mut layout = TreemapLayout {
        bounds,
        groups: Vec::new(),
        tiles: Vec::new(),
        has_active_filter,
        matched_tile_count: 0,
    };

    if bounds.width < 12.0 || bounds.height < 12.0 || (root_id as usize) >= tree.nodes.len() {
        return layout;
    }

    layout_recursive(
        tree,
        root_id,
        u32::MAX,
        bounds,
        0,
        scale,
        search_lower,
        category_filter,
        has_active_filter,
        &mut layout,
    );

    layout
}

#[allow(clippy::too_many_arguments)]
fn layout_recursive(
    tree: &FsTree,
    dir_id: u32,
    enclosing_top_child: u32,
    bounds: RectF,
    depth: u8,
    scale: f32,
    search_lower: &str,
    category_filter: Option<FileCategory>,
    has_active_filter: bool,
    layout: &mut TreemapLayout,
) {
    let max_items = match depth {
        0 => 140,
        1 => 64,
        _ => 36,
    };
    let items = collect_sorted_children(tree, dir_id, bounds.width * bounds.height, max_items);
    if items.is_empty() {
        return;
    }

    let mut rects = Vec::with_capacity(items.len());
    squarify(&items, bounds, &mut rects);

    let gap = if depth == 0 {
        (2.0 * scale).max(1.5)
    } else {
        (1.5 * scale).max(1.0)
    };
    let header_h = (if depth == 0 { 20.0 } else { 18.0 } * scale).round();
    let inner_pad = (2.2 * scale).max(1.8);
    let (min_sub_w, min_sub_h) = if depth == 0 {
        (104.0 * scale, 74.0 * scale)
    } else {
        (210.0 * scale, 130.0 * scale)
    };

    for (item, raw_rect) in rects {
        let rect = inset_clamped(raw_rect, gap * 0.5);
        if rect.width < 1.3 || rect.height < 1.3 {
            continue;
        }

        let top_child = if depth == 0 {
            item.node_id
        } else {
            enclosing_top_child
        };

        if item.is_aggregate {
            layout.tiles.push(TreemapTile {
                node_id: u32::MAX,
                top_child_id: top_child,
                rect,
                size: item.size,
                category: FileCategory::Other,
                is_dir: false,
                is_aggregate: true,
                aggregate_count: item.aggregate_count,
                matches_filter: !has_active_filter,
            });
            continue;
        }

        let node = tree.node(item.node_id);
        let can_subdivide = depth < 2
            && node.is_dir
            && rect.width >= min_sub_w
            && rect.height >= min_sub_h
            && has_nonzero_child(tree, item.node_id);

        if can_subdivide {
            let header_rect = RectF::new(
                rect.x,
                rect.y,
                rect.width,
                header_h.min(rect.height * 0.32),
            );
            let content_rect = RectF::new(
                rect.x + inner_pad,
                rect.y + header_rect.height + inner_pad * 0.5,
                (rect.width - inner_pad * 2.0).max(0.0),
                (rect.height - header_rect.height - inner_pad * 1.5).max(0.0),
            );

            layout.groups.push(TreemapGroup {
                node_id: item.node_id,
                rect,
                header_rect,
                size: item.size,
                category: node.category,
            });

            if content_rect.width >= 6.0 && content_rect.height >= 6.0 {
                layout_recursive(
                    tree,
                    item.node_id,
                    top_child,
                    content_rect,
                    depth + 1,
                    scale,
                    search_lower,
                    category_filter,
                    has_active_filter,
                    layout,
                );
            }
        } else {
            let matched = node_matches(tree, item.node_id, search_lower, category_filter);
            if matched && has_active_filter {
                layout.matched_tile_count += 1;
            }
            layout.tiles.push(TreemapTile {
                node_id: item.node_id,
                top_child_id: top_child,
                rect,
                size: item.size,
                category: node.category,
                is_dir: node.is_dir,
                is_aggregate: false,
                aggregate_count: 0,
                matches_filter: matched,
            });
        }
    }
}

fn has_nonzero_child(tree: &FsTree, dir_id: u32) -> bool {
    tree.children_of(dir_id)
        .iter()
        .any(|&cid| {
            let n = tree.node(cid);
            !n.deleted && n.size > 0
        })
}

fn node_matches(
    tree: &FsTree,
    node_id: u32,
    search_lower: &str,
    category_filter: Option<FileCategory>,
) -> bool {
    let n = tree.node(node_id);
    if let Some(cat) = category_filter {
        if n.category != cat {
            return false;
        }
    }
    if search_lower.is_empty() {
        return true;
    }
    if let Some(ext_q) = search_lower.strip_prefix('.') {
        // Exact extension match for ".ext" queries (e.g. ".rs" won't match ".safetensors")
        return !n.is_dir && !ext_q.is_empty() && n.ext.as_ref() == ext_q;
    }
    if n.name.to_ascii_lowercase().contains(search_lower) {
        return true;
    }
    if !n.ext.is_empty() && n.ext.contains(search_lower) {
        return true;
    }
    // Check if parent folder name matches when searching for a folder
    if n.parent != crate::model::NO_PARENT {
        if tree.node(n.parent).name.to_ascii_lowercase().contains(search_lower) {
            return true;
        }
    }
    false
}

fn collect_sorted_children(
    tree: &FsTree,
    dir_id: u32,
    area_px: f32,
    max_individual: usize,
) -> Vec<WeightItem> {
    let children = tree.children_of(dir_id);
    let mut total: u64 = 0;
    for &cid in children {
        let n = tree.node(cid);
        if !n.deleted && n.size > 0 {
            total = total.saturating_add(n.size);
        }
    }
    if total == 0 {
        return Vec::new();
    }

    // Aggregate sub-pixel tiny slivers (< 24 sq px or beyond max_individual) cleanly
    let min_px_area = 26.0f64;
    let total_f = total as f64;
    let area_f = area_px as f64;

    let mut items = Vec::with_capacity(children.len().min(max_individual + 1));
    let mut agg_size = 0u64;
    let mut agg_count = 0u32;

    for &cid in children {
        let n = tree.node(cid);
        if n.deleted || n.size == 0 {
            continue;
        }
        let est_area = (n.size as f64 / total_f) * area_f;
        if items.len() < max_individual && (est_area >= min_px_area || items.len() < 8) {
            items.push(WeightItem {
                node_id: cid,
                size: n.size,
                is_aggregate: false,
                aggregate_count: 0,
            });
        } else {
            agg_size = agg_size.saturating_add(n.size);
            agg_count += 1;
        }
    }

    if agg_size > 0 {
        items.push(WeightItem {
            node_id: u32::MAX,
            size: agg_size,
            is_aggregate: true,
            aggregate_count: agg_count,
        });
    }

    items
}

#[inline]
fn inset_clamped(r: RectF, pad: f32) -> RectF {
    let dx = pad.min(r.width * 0.25);
    let dy = pad.min(r.height * 0.25);
    RectF::new(r.x + dx, r.y + dy, (r.width - dx * 2.0).max(0.0), (r.height - dy * 2.0).max(0.0))
}

/// Core Bruls-Huizing-van Wijk Squarified Treemap layout algorithm.
/// Expects `items` sorted descending by `size`. Produces non-overlapping rectangles filling `bounds`.
fn squarify(items: &[WeightItem], bounds: RectF, out: &mut Vec<(WeightItem, RectF)>) {
    let total_size: u64 = items.iter().map(|i| i.size).sum();
    if total_size == 0 || bounds.width <= 0.0 || bounds.height <= 0.0 {
        return;
    }

    let total_area = (bounds.width as f64) * (bounds.height as f64);
    let scale = total_area / (total_size as f64);

    let mut rem = bounds;
    let mut idx = 0usize;
    let mut row: Vec<(WeightItem, f64)> = Vec::with_capacity(16);

    while idx < items.len() && rem.width > 0.001 && rem.height > 0.001 {
        let short_side = (rem.width.min(rem.height)) as f64;
        row.clear();

        let first = items[idx];
        let first_area = (first.size as f64) * scale;
        row.push((first, first_area));
        let mut row_sum = first_area;
        let mut current_worst = worst_aspect(&row, row_sum, short_side);
        idx += 1;

        while idx < items.len() {
            let cand = items[idx];
            let cand_area = (cand.size as f64) * scale;
            let new_sum = row_sum + cand_area;
            row.push((cand, cand_area));
            let new_worst = worst_aspect(&row, new_sum, short_side);
            if new_worst <= current_worst {
                row_sum = new_sum;
                current_worst = new_worst;
                idx += 1;
            } else {
                row.pop();
                break;
            }
        }

        // Lay out finalized row along the short side of `rem`
        let horizontal_split = rem.width >= rem.height;
        if horizontal_split {
            // Vertical strip on left edge of `rem`
            let strip_w = ((row_sum / rem.height as f64) as f32).min(rem.width);
            let mut cy = rem.y;
            let mut used_h = 0.0f32;
            for (k, &(item, area)) in row.iter().enumerate() {
                let h = if k + 1 == row.len() {
                    (rem.height - used_h).max(0.0)
                } else if strip_w > 1e-5 {
                    ((area / strip_w as f64) as f32).min(rem.height - used_h)
                } else {
                    0.0
                };
                out.push((item, RectF::new(rem.x, cy, strip_w, h)));
                cy += h;
                used_h += h;
            }
            rem.x += strip_w;
            rem.width = (rem.width - strip_w).max(0.0);
        } else {
            // Horizontal strip along top edge of `rem`
            let strip_h = ((row_sum / rem.width as f64) as f32).min(rem.height);
            let mut cx = rem.x;
            let mut used_w = 0.0f32;
            for (k, &(item, area)) in row.iter().enumerate() {
                let w = if k + 1 == row.len() {
                    (rem.width - used_w).max(0.0)
                } else if strip_h > 1e-5 {
                    ((area / strip_h as f64) as f32).min(rem.width - used_w)
                } else {
                    0.0
                };
                out.push((item, RectF::new(cx, rem.y, w, strip_h)));
                cx += w;
                used_w += w;
            }
            rem.y += strip_h;
            rem.height = (rem.height - strip_h).max(0.0);
        }
    }
}

#[inline]
fn worst_aspect(row: &[(WeightItem, f64)], row_sum: f64, side: f64) -> f64 {
    if row.is_empty() || row_sum <= 0.0 || side <= 0.0 {
        return f64::INFINITY;
    }
    let s2 = row_sum * row_sum;
    let w2 = side * side;
    let mut max_a = 0.0f64;
    let mut min_a = f64::INFINITY;
    for &(_, a) in row {
        if a > max_a {
            max_a = a;
        }
        if a < min_a {
            min_a = a;
        }
    }
    if min_a <= 0.0 {
        return f64::INFINITY;
    }
    ((w2 * max_a) / s2).max(s2 / (w2 * min_a))
}
