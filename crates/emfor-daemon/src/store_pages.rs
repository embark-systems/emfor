//! Structural check of an LMDB data file, read straight from the file.
//!
//! LMDB trusts the bytes of the pages it reaches: a page header or a node
//! pointer that was changed makes it read or move bytes outside the page,
//! which ends the process with `SIGSEGV` or `SIGBUS` and is not reported as an
//! error. [`check_file`] walks the two trees the file has (the free list and
//! the one database emfor uses) from the newer meta page and checks that
//! every page it reaches is what LMDB would write: its own page number, its
//! type, `lower` and `upper` in order, every node pointer and node inside the
//! page, every child and overflow page inside the file, and no page reached
//! twice. A file shorter than the meta page records is reported first. Pages nobody reaches are not looked at (a page freed before has any
//! old content). Values are not interpreted.
//!
//! The format is LMDB's on-disk format as of `lmdb-master-sys` 0.2 (data
//! format version 1, `mdb.c`: `MDB_page`, `MDB_node`, `MDB_meta`). A newer
//! LMDB with another format fails the magic or version test and the file is
//! left to LMDB.

use std::collections::HashSet;
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::Path;

const META_MAGIC: u32 = 0xBEEF_C0DE;
const DATA_VERSION: u32 = 1;
const P_BRANCH: u16 = 0x01;
const P_LEAF: u16 = 0x02;
const P_OVERFLOW: u16 = 0x04;
const P_DIRTY: u16 = 0x10;
const PAGE_HEADER: usize = 16;
const NODE_HEADER: usize = 8;
const F_BIGDATA: u16 = 0x01;
const MAX_KEY: usize = 511;
/// `MDB_meta.mm_dbs[0].md_root` of an empty tree.
const P_INVALID: u64 = u64::MAX;

fn u16_at(b: &[u8], at: usize) -> usize {
    usize::from(u16::from_le_bytes([b[at], b[at + 1]]))
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().expect("four bytes"))
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().expect("eight bytes"))
}

/// A meta page that LMDB would accept: its magic and version, the last page
/// it records, and the root of both trees.
struct Meta {
    txnid: u64,
    last_page: u64,
    free_root: u64,
    main_root: u64,
}

fn parse_meta(page: &[u8]) -> Option<Meta> {
    // After the 16-byte page header: magic, version, address, map size, then
    // two `MDB_db` of 48 bytes (pad, flags, depth, four counters, root).
    if page.len() < PAGE_HEADER + 160 || u32_at(page, PAGE_HEADER) != META_MAGIC {
        return None;
    }
    if u32_at(page, PAGE_HEADER + 4) != DATA_VERSION {
        return None;
    }
    let free = PAGE_HEADER + 24;
    let main = free + 48;
    Some(Meta {
        txnid: u64_at(page, main + 48 + 8),
        last_page: u64_at(page, main + 48),
        free_root: u64_at(page, free + 40),
        main_root: u64_at(page, main + 40),
    })
}

/// Check the file at `path`. `Ok(())` when every reachable page is sound or
/// the file is not in the format this check knows (then LMDB decides);
/// `Err` names the first page that is not.
pub fn check_file(path: &Path) -> Result<(), String> {
    // A file that cannot be read (permission, too many open files, a disk
    // error) is not a file that is damaged: the check is skipped and
    // `Store::open` reports what it always did.
    let Ok(file) = File::open(path) else {
        return Ok(());
    };
    let Ok(meta) = file.metadata() else {
        return Ok(());
    };
    let len = meta.len();
    let mut head = vec![0u8; 4096];
    if file.read_exact_at(&mut head, 0).is_err() {
        return Ok(());
    }
    // The page size is in the first meta page (`mm_dbs[0].md_pad`).
    let psize = u32_at(&head, PAGE_HEADER + 24) as usize;
    if !(512..=65536).contains(&psize) || !psize.is_power_of_two() || len < 2 * psize as u64 {
        return Ok(());
    }
    let io_failed_cell = std::cell::Cell::new(false);
    let read_page = |n: u64| -> Result<Vec<u8>, String> {
        let mut b = vec![0u8; psize];
        file.read_exact_at(&mut b, n * psize as u64).map_err(|e| {
            // Only a page past the end of the file is damage; any other
            // read error says nothing about the file.
            if e.kind() != std::io::ErrorKind::UnexpectedEof {
                io_failed_cell.set(true);
            }
            format!("page {n}: {e}")
        })?;
        Ok(b)
    };
    let result = check_trees(&read_page, psize, len);
    if io_failed_cell.get() { Ok(()) } else { result }
}

fn check_trees(
    read_page: &dyn Fn(u64) -> Result<Vec<u8>, String>,
    psize: usize,
    len: u64,
) -> Result<(), String> {
    let mut best: Option<Meta> = None;
    for n in 0..2 {
        if let Some(m) = parse_meta(&read_page(n)?)
            && best.as_ref().is_none_or(|b| m.txnid > b.txnid)
        {
            best = Some(m);
        }
    }
    let Some(meta) = best else {
        return Ok(());
    };
    // Before the trees: a file cut short is reported as that, not as the
    // first page found missing.
    if let Some(why) = emfor_format::truncated_store(len, meta.last_page, psize as u64) {
        return Err(why);
    }
    let pages = len / psize as u64;
    let mut seen: HashSet<u64> = HashSet::new();
    for (name, root) in [("free list", meta.free_root), ("data", meta.main_root)] {
        if root == P_INVALID {
            continue;
        }
        walk(root, name, psize, pages, read_page, &mut seen)?;
    }
    Ok(())
}

fn walk(
    root: u64,
    tree: &str,
    psize: usize,
    pages: u64,
    read_page: &dyn Fn(u64) -> Result<Vec<u8>, String>,
    seen: &mut HashSet<u64>,
) -> Result<(), String> {
    let mut todo = vec![root];
    while let Some(n) = todo.pop() {
        let bad = |why: &str| Err(format!("{tree} tree, page {n}: {why}"));
        if n < 2 || n >= pages {
            return bad("outside the file");
        }
        if !seen.insert(n) {
            return bad("reached twice");
        }
        let p = read_page(n)?;
        if u64_at(&p, 0) != n {
            return bad("its page number is not its place in the file");
        }
        let flags = u16_at(&p, 10) as u16 & !P_DIRTY;
        if flags != P_BRANCH && flags != P_LEAF {
            return bad("not a branch or leaf page");
        }
        let (lower, upper) = (u16_at(&p, 12), u16_at(&p, 14));
        if lower < PAGE_HEADER || !lower.is_multiple_of(2) || lower > upper || upper > psize {
            return bad("lower and upper do not fit the page");
        }
        let keys = (lower - PAGE_HEADER) / 2;
        if keys == 0 || (flags == P_BRANCH && keys < 2 && n != root) {
            return bad("no keys");
        }
        // Nodes of a page are stored one after another from `upper` to the
        // end of the page, with no gap: LMDB moves them together on every
        // delete. `ends` collects (start, end) of each node to test that.
        let mut spans: Vec<(usize, usize)> = Vec::with_capacity(keys);
        for i in 0..keys {
            let ptr = u16_at(&p, PAGE_HEADER + 2 * i);
            if ptr < upper || !ptr.is_multiple_of(2) || ptr + NODE_HEADER > psize {
                return bad("a node pointer is outside the node area");
            }
            let (lo, hi, nflags, ksize) = (
                u16_at(&p, ptr),
                u16_at(&p, ptr + 2),
                u16_at(&p, ptr + 4) as u16,
                u16_at(&p, ptr + 6),
            );
            if ksize > MAX_KEY || ptr + NODE_HEADER + ksize > psize {
                return bad("a key does not fit");
            }
            if flags == P_BRANCH {
                // A branch node's `lo`, `hi` and `flags` hold the child.
                let child = lo as u64 | (hi as u64) << 16 | (nflags as u64) << 32;
                todo.push(child);
                spans.push((ptr, ptr + (NODE_HEADER + ksize).next_multiple_of(2)));
                continue;
            }
            // A leaf node: no sub-database, no duplicates.
            if nflags & !F_BIGDATA != 0 {
                return bad("a node has flags emfor's database never uses");
            }
            let data_at = ptr + NODE_HEADER + ksize;
            if nflags & F_BIGDATA != 0 {
                if data_at + 8 > psize {
                    return bad("an overflow reference does not fit");
                }
                let first = u64_at(&p, data_at);
                if first < 2 || first >= pages {
                    return bad("an overflow page is outside the file");
                }
                let o = read_page(first)?;
                let count = u32_at(&o, 12) as u64;
                let oflags = u16_at(&o, 10) as u16 & !P_DIRTY;
                if u64_at(&o, 0) != first
                    || oflags != P_OVERFLOW
                    || count == 0
                    || first + count > pages
                    || u64::from(lo as u32 | (hi as u32) << 16) + PAGE_HEADER as u64
                        > count * psize as u64
                {
                    return bad("an overflow page is not what its node says");
                }
                for k in first..first + count {
                    if !seen.insert(k) {
                        return bad("an overflow page is reached twice");
                    }
                }
                spans.push((ptr, ptr + (NODE_HEADER + ksize + 8).next_multiple_of(2)));
            } else {
                if data_at + (lo | hi << 16) > psize {
                    return bad("a value does not fit");
                }
                spans.push((
                    ptr,
                    ptr + (NODE_HEADER + ksize + (lo | hi << 16)).next_multiple_of(2),
                ));
            }
        }
        spans.sort_unstable();
        let mut at = upper;
        for (start, end) in spans {
            if start != at {
                return bad("the nodes do not follow one another from `upper`");
            }
            at = end;
        }
        if at != psize {
            return bad("the nodes do not end at the end of the page");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;
    use crate::store::tests::cfg;

    fn filled(dir: &Path, big: bool) -> std::path::PathBuf {
        let c = cfg(dir);
        let store = Store::open(&c).unwrap();
        for round in 0..6 {
            store
                .write(|txn, db| {
                    for i in 0..300 {
                        let size = if big && i % 17 == 0 {
                            9000
                        } else {
                            100 + i % 50
                        };
                        db.put(txn, &format!("svc/{i:04}"), &"x".repeat(size))?;
                        db.put(txn, &format!("hist/{i:04}"), &round.to_string())?;
                    }
                    for i in (round..300).step_by(3) {
                        db.delete(txn, &format!("svc/{i:04}"))?;
                    }
                    Ok(())
                })
                .unwrap();
        }
        c.path
    }

    // spectra-scenario: state-store / Intact store is kept
    #[test]
    fn stores_the_daemon_wrote_pass() {
        for big in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let path = filled(dir.path(), big);
            assert_eq!(check_file(&path), Ok(()), "big values: {big}");
        }
    }

    /// No false alarm on a store LMDB wrote in many different shapes: after
    /// each of 150 commits of the churn workload the file passes.
    #[test]
    fn every_commit_of_a_churning_store_passes() {
        let dir = tempfile::tempdir().unwrap();
        let c = crate::store::tests::churn_cfg(dir.path());
        let store = Store::open(&c).unwrap();
        for i in 0..150 {
            store
                .write(|txn, db| crate::store::tests::churn(i, txn, db))
                .unwrap();
            assert_eq!(check_file(&c.path), Ok(()), "after commit {i}");
        }
    }

    /// A file that cannot be opened is not a damaged file: the check is
    /// skipped and the usual open reports the error (as root, the file opens
    /// and is intact, which also gives `Ok`).
    #[test]
    fn unreadable_file_is_not_damage() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = filled(dir.path(), false);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        assert_eq!(check_file(&path), Ok(()));
        assert_eq!(check_file(&dir.path().join("missing.mdb")), Ok(()));
    }

    #[test]
    fn empty_store_and_missing_free_list_pass() {
        let dir = tempfile::tempdir().unwrap();
        let c = cfg(dir.path());
        drop(Store::open(&c).unwrap());
        assert_eq!(check_file(&c.path), Ok(()));
    }

    fn damage(path: &Path, how: impl Fn(&mut [u8], usize)) -> Result<(), String> {
        let psize = {
            let b = std::fs::read(path).unwrap();
            u32_at(&b, PAGE_HEADER + 24) as usize
        };
        let mut b = std::fs::read(path).unwrap();
        how(&mut b, psize);
        let dir = tempfile::tempdir().unwrap();
        let copy = dir.path().join("copy.mdb");
        std::fs::write(&copy, &b).unwrap();
        check_file(&copy)
    }

    fn page_size(path: &Path) -> usize {
        let b = std::fs::read(path).unwrap();
        u32_at(&b, PAGE_HEADER + 24) as usize
    }

    // spectra-scenario: state-store / Data page overwritten with zero bytes
    #[test]
    fn a_zeroed_tree_page_fails() {
        let dir = tempfile::tempdir().unwrap();
        let path = filled(dir.path(), false);
        let pages = std::fs::metadata(&path).unwrap().len() as usize / page_size(&path);
        let failed = (2..pages)
            .filter(|&k| damage(&path, |b, ps| b[k * ps..(k + 1) * ps].fill(0)).is_err())
            .count();
        assert!(failed > 2, "{failed} of {pages} zeroed pages were found");
    }

    // spectra-scenario: state-store / One byte of a page header changed
    #[test]
    fn a_changed_page_header_fails() {
        let dir = tempfile::tempdir().unwrap();
        let path = filled(dir.path(), false);
        let pages = std::fs::metadata(&path).unwrap().len() as usize / page_size(&path);
        let mut failed = 0;
        for k in 2..pages {
            // The low byte of `lower`, and of `upper`, as in the experiment.
            for off in [12, 14] {
                if damage(&path, |b, ps| b[k * ps + off] ^= 0xff).is_err() {
                    failed += 1;
                }
            }
        }
        assert!(failed > 2, "{failed} changed headers were found");
    }
}
