//! The search box, parsed once and applied the same way in every view.
//! Supports text matching, exact extensions (`.rs`, `.tar.gz`), `(no ext)`,
//! and size thresholds (`>10MB`, `>=500KB`, `<1MB`, `<=200B`, `>1.5GB`).

use crate::category::FileCategory;
use crate::model::{FsTree, NO_PARENT};

/// Shown for files without an extension; also accepted as a query.
pub const NO_EXTENSION: &str = "(no ext)";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Query {
    Any,
    /// `.rs` or `.tar.gz`: files whose name ends exactly like that.
    Suffix(String),
    NoExtension,
    /// `>10MB`, `>=500KB`: files at least `n` bytes (or strictly greater when `strict`).
    MinSize { bytes: u64, strict: bool },
    /// `<1MB`, `<=500KB`: files at most `n` bytes (or strictly smaller when `strict`).
    MaxSize { bytes: u64, strict: bool },
    /// Anything else: part of the name, or of a parent folder's name.
    Text(String),
}

impl Query {
    pub fn parse(input: &str) -> Self {
        let text = input.trim().to_lowercase();
        if text.is_empty() {
            Query::Any
        } else if text == NO_EXTENSION {
            Query::NoExtension
        } else if let Some(size_q) = parse_size_query(&text) {
            size_q
        } else if text.starts_with('.') && text.len() > 1 {
            Query::Suffix(text)
        } else {
            Query::Text(text)
        }
    }

    pub fn is_any(&self) -> bool {
        *self == Query::Any
    }

    /// Matches the item on its own name or size only.
    pub fn matches_name(&self, tree: &FsTree, id: u32) -> bool {
        let node = tree.node(id);
        match self {
            Query::Any => true,
            Query::Suffix(suffix) => !node.is_dir && ends_with_ci(&node.name, suffix),
            Query::NoExtension => !node.is_dir && node.ext.is_empty(),
            Query::MinSize { bytes, strict } => {
                if *strict {
                    node.size > *bytes
                } else {
                    node.size >= *bytes
                }
            }
            Query::MaxSize { bytes, strict } => {
                if *strict {
                    node.size < *bytes
                } else {
                    node.size <= *bytes
                }
            }
            Query::Text(text) => contains_ci(&node.name, text),
        }
    }

    /// Matches the item, or for text queries any folder above it (below the scan root).
    pub fn matches_path(&self, tree: &FsTree, id: u32) -> bool {
        if self.matches_name(tree, id) {
            return true;
        }
        if !matches!(self, Query::Text(_)) {
            return false;
        }
        let mut current = tree.node(id).parent;
        while current != 0 && current != NO_PARENT {
            if self.matches_name(tree, current) {
                return true;
            }
            current = tree.node(current).parent;
        }
        false
    }
}

fn parse_size_query(text: &str) -> Option<Query> {
    let (is_min, strict, rest) = if let Some(r) = text.strip_prefix(">=") {
        (true, false, r)
    } else if let Some(r) = text.strip_prefix("<=") {
        (false, false, r)
    } else if let Some(r) = text.strip_prefix('>') {
        (true, true, r)
    } else if let Some(r) = text.strip_prefix('<') {
        (false, true, r)
    } else {
        return None;
    };

    let rest = rest.trim();
    if rest.is_empty() {
        return None;
    }

    let split = rest
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(rest.len());
    let num_part = &rest[..split];
    let unit_part = rest[split..].trim();
    let val: f64 = num_part.parse().ok()?;
    if !val.is_finite() || val < 0.0 {
        return None;
    }

    let mult: f64 = match unit_part {
        "" | "b" => 1.0,
        "k" | "kb" | "kib" => 1024.0,
        "m" | "mb" | "mib" => 1024.0 * 1024.0,
        "g" | "gb" | "gib" => 1024.0 * 1024.0 * 1024.0,
        "t" | "tb" | "tib" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };

    let bytes = (val * mult).round().min(u64::MAX as f64) as u64;
    Some(if is_min {
        Query::MinSize { bytes, strict }
    } else {
        Query::MaxSize { bytes, strict }
    })
}

/// The `limit` largest files under the scan root that match both filters, largest first.
pub fn largest_matching(
    tree: &FsTree,
    query: &Query,
    category: Option<FileCategory>,
    limit: usize,
) -> Vec<u32> {
    // Parents always come before their children, so one forward pass settles inherited matches.
    let inherits = matches!(query, Query::Text(_));
    let mut matched = vec![false; tree.nodes.len()];
    let mut files = Vec::new();
    for id in 0..tree.nodes.len() as u32 {
        let node = tree.node(id);
        let from_parent = inherits
            && node.parent != 0
            && node.parent != NO_PARENT
            && matched[node.parent as usize];
        let hit = from_parent || (id != 0 && query.matches_name(tree, id));
        matched[id as usize] = hit;
        if hit
            && !node.is_dir
            && !node.deleted
            && category.is_none_or(|wanted| node.category == wanted)
        {
            files.push(id);
        }
    }
    tree.keep_largest(&mut files, limit);
    files
}

/// `needle` must already be lowercase.
pub fn contains_ci(haystack: &str, needle: &str) -> bool {
    if haystack.is_ascii() && needle.is_ascii() {
        let (h, n) = (haystack.as_bytes(), needle.as_bytes());
        n.is_empty() || h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
    } else {
        haystack.to_lowercase().contains(needle)
    }
}

fn ends_with_ci(haystack: &str, needle: &str) -> bool {
    if haystack.is_ascii() && needle.is_ascii() {
        let (h, n) = (haystack.as_bytes(), needle.as_bytes());
        h.len() >= n.len() && h[h.len() - n.len()..].eq_ignore_ascii_case(n)
    } else {
        haystack.to_lowercase().ends_with(needle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_size_thresholds_and_units() {
        assert_eq!(
            Query::parse(">10MB"),
            Query::MinSize {
                bytes: 10 * 1024 * 1024,
                strict: true
            }
        );
        assert_eq!(
            Query::parse(">=500kb"),
            Query::MinSize {
                bytes: 500 * 1024,
                strict: false
            }
        );
        assert_eq!(
            Query::parse("<1.5GB"),
            Query::MaxSize {
                bytes: (1.5 * 1024.0 * 1024.0 * 1024.0) as u64,
                strict: true
            }
        );
        assert_eq!(
            Query::parse("<=256B"),
            Query::MaxSize {
                bytes: 256,
                strict: false
            }
        );
        assert_eq!(Query::parse(">notanumber"), Query::Text(">notanumber".into()));
    }
}
