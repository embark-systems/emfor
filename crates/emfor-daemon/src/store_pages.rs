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

/// Outcome of checking an LMDB store file's page structure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckOutcome {
    /// Both meta pages are valid and every reachable page passed validation.
    Valid,
    /// The file is truncated or a reachable page/meta page is damaged.
    Damaged(String),
    /// The file is empty, not in a supported LMDB format, or both meta pages
    /// are unrecognizable (for example, all zero).
    Unrecognized(String),
    /// Opening or reading the file failed with a non-EOF I/O error.
    IoError(String),
}

enum ReadErr {
    Damaged(String),
    Io(String),
}

impl ReadErr {
    fn into_outcome(self) -> CheckOutcome {
        match self {
            ReadErr::Damaged(why) => CheckOutcome::Damaged(why),
            ReadErr::Io(why) => CheckOutcome::IoError(why),
        }
    }
}

/// Check the file at `path` for the daemon's start-time verification.
/// `Ok(())` when every reachable page is sound or the file cannot be read or
/// recognized (left to LMDB in the verification child); `Err` names the first
/// page that is damaged.
pub fn check_file(path: &Path) -> Result<(), String> {
    match inspect_file(path) {
        CheckOutcome::Damaged(why) => Err(why),
        CheckOutcome::Valid | CheckOutcome::Unrecognized(_) | CheckOutcome::IoError(_) => Ok(()),
    }
}

/// Check the file at `path`, opening it once via `emfor_tls::open_regular`
/// (follows symlinks, does not block on FIFOs, rejects directories and other
/// non-regular files).
pub fn inspect_file(path: &Path) -> CheckOutcome {
    let (file, _) = match emfor_tls::open_regular(path) {
        Ok(opened) => opened,
        Err(e) => return CheckOutcome::IoError(format!("{}: {e}", path.display())),
    };
    inspect_open_file(&file)
}

/// Check an already-opened regular store file handle, returning the full
/// [`CheckOutcome`].
pub fn inspect_open_file(file: &File) -> CheckOutcome {
    let meta = match file.metadata() {
        Ok(m) => m,
        Err(e) => return CheckOutcome::IoError(format!("metadata: {e}")),
    };
    let len = meta.len();
    if len == 0 {
        return CheckOutcome::Unrecognized("file is empty".into());
    }
    let probe_len = (len as usize).min(4096);
    let mut head = vec![0u8; probe_len];
    if let Err(e) = file.read_exact_at(&mut head, 0) {
        return if e.kind() == std::io::ErrorKind::UnexpectedEof {
            CheckOutcome::Damaged(format!("page 0: {e}"))
        } else {
            CheckOutcome::IoError(format!("page 0: {e}"))
        };
    }
    let psize = match determine_page_size(&head, len) {
        Ok(ps) => ps,
        Err(outcome) => return outcome,
    };
    let read_page = |n: u64| -> Result<Vec<u8>, ReadErr> {
        let off = n
            .checked_mul(psize as u64)
            .ok_or_else(|| ReadErr::Damaged(format!("page {n}: offset overflow")))?;
        let mut b = vec![0u8; psize];
        file.read_exact_at(&mut b, off).map_err(|e| {
            if e.kind() == std::io::ErrorKind::UnexpectedEof {
                ReadErr::Damaged(format!("page {n}: {e}"))
            } else {
                ReadErr::Io(format!("page {n}: {e}"))
            }
        })?;
        Ok(b)
    };
    check_trees(&read_page, psize, len)
}

/// Check an in-memory store image without touching the filesystem (used by
/// the `store_pages` fuzz target and unit tests).
pub fn check_bytes(data: &[u8]) -> CheckOutcome {
    let len = data.len() as u64;
    if len == 0 {
        return CheckOutcome::Unrecognized("file is empty".into());
    }
    let probe_len = data.len().min(4096);
    let psize = match determine_page_size(&data[..probe_len], len) {
        Ok(ps) => ps,
        Err(outcome) => return outcome,
    };
    let read_page = |n: u64| -> Result<Vec<u8>, ReadErr> {
        let off = n
            .checked_mul(psize as u64)
            .and_then(|o| usize::try_from(o).ok())
            .ok_or_else(|| ReadErr::Damaged(format!("page {n}: offset overflow")))?;
        let end = off
            .checked_add(psize)
            .ok_or_else(|| ReadErr::Damaged(format!("page {n}: length overflow")))?;
        let slice = data
            .get(off..end)
            .ok_or_else(|| ReadErr::Damaged(format!("page {n}: unexpected EOF")))?;
        Ok(slice.to_vec())
    };
    check_trees(&read_page, psize, len)
}

/// Validate page size from the first meta page header bytes.
///
/// For a file shorter than two pages, if meta page 0 is recognizable as a
/// supported LMDB meta page, return `Damaged` (truncated); otherwise return
/// `Unrecognized`.
fn determine_page_size(head: &[u8], len: u64) -> Result<usize, CheckOutcome> {
    if head.len() < PAGE_HEADER + 160 {
        return Err(CheckOutcome::Unrecognized(
            "file is too short to contain an LMDB meta page".into(),
        ));
    }
    // Check meta page 0 directly first.
    if let Some(psize) = meta_page_size(head) {
        if len < 2 * psize as u64 {
            return Err(CheckOutcome::Damaged(format!(
                "truncated: {len} bytes, LMDB needs at least {} bytes for two meta pages",
                2 * psize as u64
            )));
        }
        return Ok(psize);
    }
    // If page 0 is invalid/zeroed, we might still have a valid page 1 if the
    // file is large enough to hold two pages (for example, 4096-byte default).
    // Check whether the raw `md_pad` field looks like a valid page size so
    // `check_trees` can inspect page 1 and distinguish single-meta damage from
    // an unrecognizable file.
    let candidate = u32_at(head, PAGE_HEADER + 24) as usize;
    if (512..=65536).contains(&candidate)
        && candidate.is_power_of_two()
        && len >= 2 * candidate as u64
    {
        return Ok(candidate);
    }
    Err(CheckOutcome::Unrecognized(
        "not a supported LMDB store".into(),
    ))
}

fn meta_page_size(page: &[u8]) -> Option<usize> {
    if page.len() < PAGE_HEADER + 160
        || u32_at(page, PAGE_HEADER) != META_MAGIC
        || u32_at(page, PAGE_HEADER + 4) != DATA_VERSION
    {
        return None;
    }
    let psize = u32_at(page, PAGE_HEADER + 24) as usize;
    if (512..=65536).contains(&psize) && psize.is_power_of_two() {
        Some(psize)
    } else {
        None
    }
}

fn check_trees(
    read_page: &dyn Fn(u64) -> Result<Vec<u8>, ReadErr>,
    psize: usize,
    len: u64,
) -> CheckOutcome {
    let p0 = match read_page(0) {
        Ok(b) => b,
        Err(e) => return e.into_outcome(),
    };
    let p1 = match read_page(1) {
        Ok(b) => b,
        Err(e) => return e.into_outcome(),
    };
    let m0 = parse_meta(&p0);
    let m1 = parse_meta(&p1);
    let meta = match (m0, m1) {
        (None, None) => {
            return CheckOutcome::Unrecognized(
                "neither meta page is a supported LMDB meta page".into(),
            );
        }
        (None, Some(_)) => {
            return CheckOutcome::Damaged("meta page 0 is invalid or damaged".into());
        }
        (Some(_), None) => {
            return CheckOutcome::Damaged("meta page 1 is invalid or damaged".into());
        }
        (Some(a), Some(b)) => {
            if b.txnid > a.txnid {
                b
            } else {
                a
            }
        }
    };
    // Before the trees: a file cut short is reported as that, not as the
    // first page found missing.
    if let Some(why) = emfor_format::truncated_store(len, meta.last_page, psize as u64) {
        return CheckOutcome::Damaged(why);
    }
    let pages = len / psize as u64;
    let mut seen: HashSet<u64> = HashSet::new();
    for (name, root) in [("free list", meta.free_root), ("data", meta.main_root)] {
        if root == P_INVALID {
            continue;
        }
        if let Err(e) = walk(root, name, psize, pages, read_page, &mut seen) {
            return e.into_outcome();
        }
    }
    CheckOutcome::Valid
}

fn walk(
    root: u64,
    tree: &str,
    psize: usize,
    pages: u64,
    read_page: &dyn Fn(u64) -> Result<Vec<u8>, ReadErr>,
    seen: &mut HashSet<u64>,
) -> Result<(), ReadErr> {
    let mut todo = vec![root];
    while let Some(n) = todo.pop() {
        let bad = |why: &str| Err(ReadErr::Damaged(format!("{tree} tree, page {n}: {why}")));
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

    #[test]
    fn single_damaged_meta_page_is_damaged() {
        let dir = tempfile::tempdir().unwrap();
        let path = filled(dir.path(), false);
        let ps = page_size(&path);
        let orig = std::fs::read(&path).unwrap();
        // Damage only meta page 0.
        let mut p0_bad = orig.clone();
        p0_bad[PAGE_HEADER..PAGE_HEADER + 4].fill(0);
        // Keep `md_pad` (psize) readable so page 1 is checked.
        assert!(matches!(
            check_bytes(&p0_bad),
            CheckOutcome::Damaged(why) if why.contains("meta page 0")
        ));
        // Damage only meta page 1.
        let mut p1_bad = orig;
        p1_bad[ps..2 * ps].fill(0);
        assert!(matches!(
            check_bytes(&p1_bad),
            CheckOutcome::Damaged(why) if why.contains("meta page 1")
        ));
    }

    #[test]
    fn short_empty_and_unrecognized_outcomes() {
        assert!(matches!(check_bytes(&[]), CheckOutcome::Unrecognized(_)));
        assert!(matches!(
            check_bytes(b"not an lmdb store at all"),
            CheckOutcome::Unrecognized(_)
        ));
        assert!(matches!(
            check_bytes(&vec![0u8; 4 * 4096]),
            CheckOutcome::Unrecognized(_)
        ));
        // Short file with recognizable meta page 0 -> Damaged (truncated).
        let dir = tempfile::tempdir().unwrap();
        let path = filled(dir.path(), false);
        let ps = page_size(&path);
        let orig = std::fs::read(&path).unwrap();
        assert!(matches!(
            check_bytes(&orig[..ps]),
            CheckOutcome::Damaged(why) if why.contains("truncated")
        ));
        // Short file with unrecognizable meta page 0 -> Unrecognized.
        let mut bad_short = vec![0x5a_u8; ps];
        bad_short[PAGE_HEADER + 24..PAGE_HEADER + 28].copy_from_slice(&(ps as u32).to_le_bytes());
        assert!(matches!(
            check_bytes(&bad_short),
            CheckOutcome::Unrecognized(_)
        ));
    }

    #[test]
    fn cyclic_and_out_of_bounds_pointers_fail_without_looping() {
        let dir = tempfile::tempdir().unwrap();
        let path = filled(dir.path(), false);
        let ps = page_size(&path);
        let mut b = std::fs::read(&path).unwrap();
        let pages = (b.len() / ps) as u64;
        // Overwrite main_root on both meta pages to point past the end of file.
        let main_root_off = PAGE_HEADER + 24 + 48 + 40;
        for m in [0, 1] {
            let at = m * ps + main_root_off;
            b[at..at + 8].copy_from_slice(&(pages + 10).to_le_bytes());
        }
        assert!(matches!(
            check_bytes(&b),
            CheckOutcome::Damaged(why) if why.contains("outside the file")
        ));
        // Point free_root and main_root to the same page -> reached twice.
        let free_root_off = PAGE_HEADER + 24 + 40;
        let orig = std::fs::read(&path).unwrap();
        let main_root = u64_at(&orig, main_root_off);
        let mut cyclic = orig;
        for m in [0, 1] {
            let at = m * ps + free_root_off;
            cyclic[at..at + 8].copy_from_slice(&main_root.to_le_bytes());
        }
        assert!(matches!(
            check_bytes(&cyclic),
            CheckOutcome::Damaged(why) if why.contains("reached twice")
        ));
    }

    #[test]
    fn fuzz_seed_passes_check_bytes() {
        let seed = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fuzz/seeds/store_pages/branch-and-overflow.mdb");
        let bytes = std::fs::read(&seed).expect("read store_pages fuzz seed");
        assert_eq!(check_bytes(&bytes), CheckOutcome::Valid);
    }
}
