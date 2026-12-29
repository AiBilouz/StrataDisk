//! Three-stage exact duplicate file finder:
//! 1. Group non-empty files by exact byte size in memory.
//! 2. Compute a fast 4 KB head + 4 KB tail FNV-1a fingerprint for size collisions.
//! 3. Verify remaining candidates with full streaming CNG SHA-256 (`bcrypt.dll`).

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::ptr::{null, null_mut};
use std::time::Instant;

use crate::category::FileCategory;
use crate::model::FsTree;
use crate::win32::{
    to_wide, BCryptCloseAlgorithmProvider, BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash,
    BCryptHashData, BCryptOpenAlgorithmProvider,
};

#[derive(Clone, Debug)]
pub struct DuplicateGroup {
    pub size: u64,
    pub sha256: String,
    pub nodes: Vec<u32>,
    pub category: FileCategory,
}

impl DuplicateGroup {
    pub fn wasted_bytes(&self) -> u64 {
        self.size
            .saturating_mul(self.nodes.len().saturating_sub(1) as u64)
    }
}

#[derive(Clone, Debug)]
pub struct DuplicateReport {
    pub tree_version: u64,
    pub groups: Vec<DuplicateGroup>,
    pub wasted_bytes: u64,
    pub redundant_files: usize,
    pub hashed_files: usize,
    pub duration_ms: u64,
}

impl DuplicateReport {
    /// Removes deleted nodes from groups after an in-app Recycle Bin deletion and recalculates totals.
    pub fn prune_deleted(&mut self, tree: &FsTree, new_version: u64) {
        self.tree_version = new_version;
        for g in &mut self.groups {
            g.nodes.retain(|&id| {
                (id as usize) < tree.nodes.len() && !tree.node(id).deleted
            });
        }
        self.groups.retain(|g| g.nodes.len() >= 2);
        self.groups.sort_unstable_by(|a, b| {
            b.wasted_bytes()
                .cmp(&a.wasted_bytes())
                .then_with(|| b.size.cmp(&a.size))
        });
        self.wasted_bytes = self.groups.iter().map(|g| g.wasted_bytes()).sum();
        self.redundant_files = self
            .groups
            .iter()
            .map(|g| g.nodes.len().saturating_sub(1))
            .sum();
    }
}

/// Finds exact cryptographically verified duplicate files within `tree` (under `root_dir`, or entire scan if 0).
pub fn find_duplicates(tree: &FsTree, tree_version: u64) -> DuplicateReport {
    let started = Instant::now();

    // Stage 1: Group by exact non-zero byte size
    let mut by_size: HashMap<u64, Vec<u32>> = HashMap::with_capacity(1024);
    for (idx, node) in tree.nodes.iter().enumerate() {
        if node.deleted || node.is_dir || node.size == 0 {
            continue;
        }
        by_size.entry(node.size).or_default().push(idx as u32);
    }

    // Collect only size buckets with >= 2 candidates, largest wasted potential first
    let mut size_buckets: Vec<(u64, Vec<u32>)> = by_size
        .into_iter()
        .filter(|(_, ids)| ids.len() >= 2)
        .collect();
    size_buckets.sort_unstable_by(|a, b| {
        let wa = a.0.saturating_mul((a.1.len() - 1) as u64);
        let wb = b.0.saturating_mul((b.1.len() - 1) as u64);
        wb.cmp(&wa)
    });

    // Stage 2 & 3: Quick head+tail 4 KB fingerprint, then full CNG SHA-256
    let mut groups: Vec<DuplicateGroup> = Vec::new();
    let mut hashed_files = 0usize;
    let sha_alg = Sha256Alg::open();

    for (size, ids) in size_buckets {
        let mut by_quick: HashMap<u64, Vec<(u32, String)>> = HashMap::new();
        for id in ids {
            let path = tree.full_path(id);
            if let Some(fp) = quick_head_tail_fingerprint(&path, size) {
                by_quick.entry(fp).or_default().push((id, path));
            }
        }

        for (_, candidates) in by_quick {
            if candidates.len() < 2 {
                continue;
            }
            let mut by_sha: HashMap<String, Vec<u32>> = HashMap::new();
            for (id, path) in candidates {
                let hash = match &sha_alg {
                    Some(alg) => alg.hash_file(&path),
                    None => None,
                };
                if let Some(h) = hash {
                    hashed_files += 1;
                    by_sha.entry(h).or_default().push(id);
                }
            }

            for (sha256, mut nodes) in by_sha {
                if nodes.len() < 2 {
                    continue;
                }
                // Deterministic order: oldest modification time first, then shortest path ("Original" first)
                nodes.sort_by(|&a, &b| {
                    let na = tree.node(a);
                    let nb = tree.node(b);
                    na.modified
                        .cmp(&nb.modified)
                        .then_with(|| tree.full_path(a).len().cmp(&tree.full_path(b).len()))
                        .then_with(|| a.cmp(&b))
                });
                let category = tree.node(nodes[0]).category;
                groups.push(DuplicateGroup {
                    size,
                    sha256,
                    nodes,
                    category,
                });
            }
        }
    }

    groups.sort_unstable_by(|a, b| {
        b.wasted_bytes()
            .cmp(&a.wasted_bytes())
            .then_with(|| b.size.cmp(&a.size))
    });

    let wasted_bytes = groups.iter().map(|g| g.wasted_bytes()).sum();
    let redundant_files = groups
        .iter()
        .map(|g| g.nodes.len().saturating_sub(1))
        .sum();

    DuplicateReport {
        tree_version,
        groups,
        wasted_bytes,
        redundant_files,
        hashed_files,
        duration_ms: started.elapsed().as_millis() as u64,
    }
}

/// Fast 64-bit FNV-1a hash of the first 4 KB and last 4 KB of a file.
fn quick_head_tail_fingerprint(path: &str, size: u64) -> Option<u64> {
    let mut f = File::open(path).ok()?;
    let mut buf = [0u8; 4096];
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let feed = |state: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *state ^= b as u64;
            *state = state.wrapping_mul(0x0000_0100_0000_01B3);
        }
    };

    let n1 = f.read(&mut buf).ok()?;
    feed(&mut h, &buf[..n1]);

    if size > 4096 {
        let tail_start = size.saturating_sub(4096);
        if f.seek(SeekFrom::Start(tail_start)).is_ok() {
            if let Ok(n2) = f.read(&mut buf) {
                feed(&mut h, &buf[..n2]);
            }
        }
    }
    Some(h)
}

struct Sha256Alg {
    handle: *mut std::ffi::c_void,
}

impl Sha256Alg {
    fn open() -> Option<Self> {
        let alg_w = to_wide("SHA256");
        let mut handle = null_mut();
        let st = unsafe { BCryptOpenAlgorithmProvider(&mut handle, alg_w.as_ptr(), null(), 0) };
        if st == 0 && !handle.is_null() {
            Some(Self { handle })
        } else {
            None
        }
    }

    fn hash_file(&self, path: &str) -> Option<String> {
        let mut file = File::open(path).ok()?;
        let mut hash_handle = null_mut();
        let st = unsafe {
            BCryptCreateHash(self.handle, &mut hash_handle, null_mut(), 0, null(), 0, 0)
        };
        if st != 0 || hash_handle.is_null() {
            return None;
        }

        let mut buf = [0u8; 65536];
        let mut ok = true;
        loop {
            match file.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if unsafe { BCryptHashData(hash_handle, buf.as_ptr(), n as u32, 0) } != 0 {
                        ok = false;
                        break;
                    }
                }
                Err(_) => {
                    ok = false;
                    break;
                }
            }
        }

        let mut digest = [0u8; 32];
        if ok && unsafe { BCryptFinishHash(hash_handle, digest.as_mut_ptr(), 32, 0) } != 0 {
            ok = false;
        }
        unsafe {
            BCryptDestroyHash(hash_handle);
        }
        if !ok {
            return None;
        }

        let mut hex = String::with_capacity(64);
        for b in digest {
            use std::fmt::Write;
            let _ = write!(&mut hex, "{:02x}", b);
        }
        Some(hex)
    }
}

impl Drop for Sha256Alg {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                BCryptCloseAlgorithmProvider(self.handle, 0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scanner::scan_directory_sync;
    use std::fs;

    #[test]
    fn finds_exact_sha256_duplicates_and_rejects_same_size_mismatches() {
        let dir = std::env::temp_dir().join(format!(
            "stratadisk_dupe_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("sub")).unwrap();

        let payload_a = vec![0x42u8; 16_384];
        let mut payload_b = vec![0x42u8; 16_384];
        payload_b[8_192] = 0x99; // Same size and identical first/last 4KB, different middle!

        fs::write(dir.join("orig.bin"), &payload_a).unwrap();
        fs::write(dir.join("sub").join("copy.bin"), &payload_a).unwrap();
        fs::write(dir.join("different_middle.bin"), &payload_b).unwrap();
        fs::write(dir.join("unique.txt"), b"hello").unwrap();

        let root = dir.to_string_lossy().into_owned();
        let tree = scan_directory_sync(&root, None);
        let mut rep = find_duplicates(&tree, 1);

        assert_eq!(rep.groups.len(), 1, "only exact SHA-256 matches should form a group");
        assert_eq!(rep.groups[0].nodes.len(), 2);
        assert_eq!(rep.wasted_bytes, 16_384);
        assert_eq!(rep.redundant_files, 1);
        assert_eq!(rep.groups[0].sha256.len(), 64);

        // Pruning a deleted duplicate drops the group cleanly
        let mut tree_mut = tree;
        let dup_node = rep.groups[0].nodes[1];
        tree_mut.mark_deleted(dup_node);
        rep.prune_deleted(&tree_mut, 2);
        assert!(rep.groups.is_empty());
        assert_eq!(rep.wasted_bytes, 0);

        let _ = fs::remove_dir_all(&dir);
    }
}
