//! Structural check of an LMDB data file, read straight from the file.
//!
//! LMDB trusts the bytes of the pages it reaches: a page header or a node
//! pointer that was changed makes it read or move bytes outside the page,
//! which ends the process with `SIGSEGV` or `SIGBUS` and is not reported as an
//! error. Two entry points share the field parsing, `truncated_store` and
//! [`walk`]:
//!
//! - [`check_file`] keeps the daemon's start-time rules: page size is read
//!   only from page 0, either meta page with matching magic and version is
//!   accepted, and unreadable, short, or unrecognized files return `Ok(())`
//!   (left to LMDB in the verification child).
//! - [`inspect_open_file`] and [`check_bytes`] apply the stricter rules used
//!   by `emfor store-check`: both meta pages must carry `P_META`, matching
//!   magic and version, and the same valid page size; unreadable/unrecognized
//!   files are never reported as `Valid`.
//!
//! Both walk the two trees the file has (the free list and the one database
//! emfor uses) from the newer meta page and check that every page they reach
//! is what LMDB would write: its own page number, its type, `lower` and
//! `upper` in order, every node pointer and node inside the page, every child
//! and overflow page inside the file, and no page reached twice. A file
//! shorter than the meta page records is reported first. Pages nobody reaches
//! are not looked at (a page freed before has any old content). Values are
//! not interpreted.
//!
//! The format is LMDB's on-disk format as of `lmdb-master-sys` 0.2 (data
//! format version 1, `mdb.c`: `MDB_page`, `MDB_node`, `MDB_meta`).

use std::collections::HashSet;
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::Path;

const META_MAGIC: u32 = 0xBEEF_C0DE;
const DATA_VERSION: u32 = 1;
const P_BRANCH: u16 = 0x01;
const P_LEAF: u16 = 0x02;
const P_OVERFLOW: u16 = 0x04;
const P_META: u16 = 0x08;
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

/// A parsed LMDB meta page.
struct Meta {
    txnid: u64,
    last_page: u64,
    free_root: u64,
    main_root: u64,
    psize: usize,
}

fn valid_page_size(psize: usize) -> bool {
    (512..=65536).contains(&psize) && psize.is_power_of_two()
}

/// Parse meta page fields as the daemon's start check does: magic and format
/// version must match.
fn parse_meta_fields(page: &[u8]) -> Option<Meta> {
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
        psize: u32_at(page, free) as usize,
    })
}

/// Parse a meta page under the strict rules of `emfor store-check`: `P_META`
/// flag, magic, format version, and a power-of-two page size in `512..=65536`.
fn parse_meta_strict(page: &[u8]) -> Option<Meta> {
    if page.len() < PAGE_HEADER + 160 {
        return None;
    }
    let flags = u16_at(page, 10) as u16;
    if flags & P_META == 0 {
        return None;
    }
    let meta = parse_meta_fields(page)?;
    valid_page_size(meta.psize).then_some(meta)
}

/// Choose the newer of two optional meta pages.
fn newer_meta(a: Option<Meta>, b: Option<Meta>) -> Option<Meta> {
    match (a, b) {
        (Some(x), Some(y)) => {
            if y.txnid > x.txnid {
                Some(y)
            } else {
                Some(x)
            }
        }
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
}

/// Outcome of the strict check used by `emfor store-check`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckOutcome {
    /// Both meta pages are valid with matching page sizes, and every
    /// reachable page passed validation.
    Valid,
    /// The file is truncated, one meta page is invalid/damaged, or a
    /// reachable page is damaged.
    Damaged(String),
    /// The file is empty, too short to hold a meta page, not in a supported
    /// LMDB format, or both meta pages are invalid.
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

fn file_reader(file: &File) -> impl Fn(u64, &mut [u8]) -> Result<(), ReadErr> + '_ {
    move |off: u64, buf: &mut [u8]| {
        file.read_exact_at(buf, off).map_err(|e| {
            if e.kind() == std::io::ErrorKind::UnexpectedEof {
                ReadErr::Damaged(format!("offset {off}: {e}"))
            } else {
                ReadErr::Io(format!("offset {off}: {e}"))
            }
        })
    }
}

fn slice_reader(data: &[u8]) -> impl Fn(u64, &mut [u8]) -> Result<(), ReadErr> + '_ {
    move |off: u64, buf: &mut [u8]| {
        let start = usize::try_from(off)
            .map_err(|_| ReadErr::Damaged(format!("offset {off}: offset overflow")))?;
        let end = start
            .checked_add(buf.len())
            .ok_or_else(|| ReadErr::Damaged(format!("offset {off}: length overflow")))?;
        let src = data
            .get(start..end)
            .ok_or_else(|| ReadErr::Damaged(format!("offset {off}: unexpected EOF")))?;
        buf.copy_from_slice(src);
        Ok(())
    }
}

/// Shared tree verification for both entry points: checks `truncated_store`,
/// then walks the free list and data trees, stopping immediately on the first
/// error so callers map `ReadErr::Io` and `ReadErr::Damaged` consistently.
fn check_trees(meta: &Meta, len: u64, read_at: &ReadAt<'_>) -> Result<(), ReadErr> {
    let psize = meta.psize;
    if let Some(why) = emfor_format::truncated_store(len, meta.last_page, psize as u64) {
        return Err(ReadErr::Damaged(why));
    }
    let read_page = |n: u64| -> Result<Vec<u8>, ReadErr> {
        let off = n
            .checked_mul(psize as u64)
            .ok_or_else(|| ReadErr::Damaged(format!("page {n}: offset overflow")))?;
        let mut b = vec![0u8; psize];
        read_at(off, &mut b).map_err(|e| match e {
            ReadErr::Damaged(_) => ReadErr::Damaged(format!("page {n}: unexpected EOF")),
            ReadErr::Io(msg) => ReadErr::Io(format!("page {n}: {msg}")),
        })?;
        Ok(b)
    };
    let pages = len / psize as u64;
    let mut seen: HashSet<u64> = HashSet::new();
    for (name, root) in [("free list", meta.free_root), ("data", meta.main_root)] {
        if root == P_INVALID {
            continue;
        }
        walk(root, name, psize, pages, &read_page, &mut seen)?;
    }
    Ok(())
}

/// Check the file at `path` for the daemon's start-time verification.
///
/// Keeps the original start-check rules: page size is read only from page 0,
/// either meta page with matching magic and version is accepted, and
/// unreadable, short, or unrecognized files return `Ok(())` (left to LMDB).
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
    check_file_with(meta.len(), &file_reader(&file))
}

fn check_file_with(len: u64, read_at: &ReadAt<'_>) -> Result<(), String> {
    let mut head = vec![0u8; 4096];
    if read_at(0, &mut head).is_err() {
        return Ok(());
    }
    // The page size is in the first meta page (`mm_dbs[0].md_pad`).
    let psize = u32_at(&head, PAGE_HEADER + 24) as usize;
    if !valid_page_size(psize) || len < 2 * psize as u64 {
        return Ok(());
    }
    let read_meta_page = |n: u64| -> Result<Vec<u8>, ReadErr> {
        let off = n
            .checked_mul(psize as u64)
            .ok_or_else(|| ReadErr::Damaged(format!("page {n}: offset overflow")))?;
        let mut b = vec![0u8; psize];
        read_at(off, &mut b).map_err(|e| match e {
            ReadErr::Damaged(_) => ReadErr::Damaged(format!("page {n}: unexpected EOF")),
            ReadErr::Io(msg) => ReadErr::Io(format!("page {n}: {msg}")),
        })?;
        Ok(b)
    };
    let p0 = match read_meta_page(0) {
        Ok(b) => b,
        Err(ReadErr::Io(_)) => return Ok(()),
        Err(ReadErr::Damaged(why)) => return Err(why),
    };
    let p1 = match read_meta_page(1) {
        Ok(b) => b,
        Err(ReadErr::Io(_)) => return Ok(()),
        Err(ReadErr::Damaged(why)) => return Err(why),
    };
    let Some(mut meta) = newer_meta(parse_meta_fields(&p0), parse_meta_fields(&p1)) else {
        return Ok(());
    };
    meta.psize = psize;
    match check_trees(&meta, len, read_at) {
        Ok(()) | Err(ReadErr::Io(_)) => Ok(()),
        Err(ReadErr::Damaged(why)) => Err(why),
    }
}

/// Strictly check an already-opened store file handle for `emfor store-check`.
pub fn inspect_open_file(file: &File) -> CheckOutcome {
    let meta = match file.metadata() {
        Ok(m) => m,
        Err(e) => return CheckOutcome::IoError(format!("metadata: {e}")),
    };
    inspect_with(meta.len(), &file_reader(file))
}

/// Strictly check an in-memory store image (used by the `store_pages` fuzz
/// target and unit tests).
pub fn check_bytes(data: &[u8]) -> CheckOutcome {
    inspect_with(data.len() as u64, &slice_reader(data))
}

type ReadAt<'a> = dyn Fn(u64, &mut [u8]) -> Result<(), ReadErr> + 'a;

fn inspect_with(len: u64, read_at: &ReadAt<'_>) -> CheckOutcome {
    if len == 0 {
        return CheckOutcome::Unrecognized("file is empty".into());
    }
    let probe_len = len.min(4096) as usize;
    let mut head = vec![0u8; probe_len];
    if let Err(e) = read_at(0, &mut head) {
        return match e {
            ReadErr::Damaged(why) => CheckOutcome::Damaged(format!("meta page 0: {why}")),
            ReadErr::Io(why) => CheckOutcome::IoError(format!("meta page 0: {why}")),
        };
    }
    if head.len() < PAGE_HEADER + 160 {
        return CheckOutcome::Unrecognized("file is too short to contain an LMDB meta page".into());
    }

    let m0 = parse_meta_strict(&head);

    // 1. Both page 0 and page 1 (at page 0's recorded page size) are valid
    //    and record the same page size.
    if let Some(ref a) = m0
        && len >= 2 * a.psize as u64
    {
        let mut p1 = vec![0u8; a.psize];
        if let Err(e) = read_at(a.psize as u64, &mut p1) {
            return match e {
                ReadErr::Damaged(why) => CheckOutcome::Damaged(format!("meta page 1: {why}")),
                ReadErr::Io(why) => CheckOutcome::IoError(format!("meta page 1: {why}")),
            };
        }
        if let Some(b) = parse_meta_strict(&p1)
            && b.psize == a.psize
        {
            let meta = newer_meta(m0, Some(b)).expect("both meta pages are valid");
            return match check_trees(&meta, len, read_at) {
                Ok(()) => CheckOutcome::Valid,
                Err(e) => e.into_outcome(),
            };
        }
    }

    // 2. Probe every power-of-two offset in 512..=65536 for a valid meta page 1
    //    whose recorded page size equals its offset.
    for exp in 9..=16 {
        let off = 1u64 << exp;
        if len < 2 * off {
            continue;
        }
        let mut buf = vec![0u8; off as usize];
        if let Err(e) = read_at(off, &mut buf) {
            return match e {
                ReadErr::Damaged(why) => CheckOutcome::Damaged(format!("meta page 1: {why}")),
                ReadErr::Io(why) => CheckOutcome::IoError(format!("meta page 1: {why}")),
            };
        }
        if let Some(m1) = parse_meta_strict(&buf)
            && m1.psize == off as usize
        {
            return CheckOutcome::Damaged(format!(
                "meta page 0 is invalid or damaged (found valid meta page 1 at offset {off})"
            ));
        }
    }

    // 3. Page 0 is valid, no valid page 1 found.
    if let Some(a) = m0 {
        if len < 2 * a.psize as u64 {
            return CheckOutcome::Damaged(format!(
                "truncated: {len} bytes, LMDB needs at least {} bytes for two meta pages",
                2 * a.psize as u64
            ));
        }
        return CheckOutcome::Damaged("meta page 1 is invalid or damaged".into());
    }

    // 4. Neither meta page is recognized.
    CheckOutcome::Unrecognized("not a supported LMDB store".into())
}

/// Fuzzing entry point (`fuzz/fuzz_targets/store_pages.rs`): run both rule
/// sets on the same bytes and assert that a strict `Valid` verdict implies
/// the daemon's start check returns `Ok(())`.
#[cfg(fuzzing)]
pub fn fuzz_check(data: &[u8]) {
    let reader = slice_reader(data);
    let strict = inspect_with(data.len() as u64, &reader);
    let daemon = check_file_with(data.len() as u64, &reader);
    if strict == CheckOutcome::Valid {
        assert_eq!(
            daemon,
            Ok(()),
            "strict check returned Valid but daemon check failed"
        );
    }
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
        // delete. `spans` collects (start, end) of each node to test that.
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

    /// Build a minimal valid synthetic LMDB store with the given page size.
    fn synthetic_store(psize: usize) -> Vec<u8> {
        let mut b = vec![0u8; 3 * psize];
        let write_meta = |buf: &mut [u8], pgno: u64, txnid: u64| {
            buf[0..8].copy_from_slice(&pgno.to_le_bytes());
            buf[10..12].copy_from_slice(&P_META.to_le_bytes());
            buf[PAGE_HEADER..PAGE_HEADER + 4].copy_from_slice(&META_MAGIC.to_le_bytes());
            buf[PAGE_HEADER + 4..PAGE_HEADER + 8].copy_from_slice(&DATA_VERSION.to_le_bytes());
            let free = PAGE_HEADER + 24;
            let main = free + 48;
            buf[free..free + 4].copy_from_slice(&(psize as u32).to_le_bytes());
            buf[free + 40..free + 48].copy_from_slice(&P_INVALID.to_le_bytes());
            buf[main + 40..main + 48].copy_from_slice(&2u64.to_le_bytes());
            buf[main + 48..main + 56].copy_from_slice(&2u64.to_le_bytes());
            buf[main + 56..main + 64].copy_from_slice(&txnid.to_le_bytes());
        };
        write_meta(&mut b[0..psize], 0, 1);
        write_meta(&mut b[psize..2 * psize], 1, 2);
        let p2 = &mut b[2 * psize..3 * psize];
        let key = b"k";
        let val = b"v";
        let node_len = NODE_HEADER + key.len() + val.len();
        let upper = psize - node_len;
        p2[0..8].copy_from_slice(&2u64.to_le_bytes());
        p2[10..12].copy_from_slice(&P_LEAF.to_le_bytes());
        p2[12..14].copy_from_slice(&((PAGE_HEADER + 2) as u16).to_le_bytes());
        p2[14..16].copy_from_slice(&(upper as u16).to_le_bytes());
        p2[PAGE_HEADER..PAGE_HEADER + 2].copy_from_slice(&(upper as u16).to_le_bytes());
        p2[upper..upper + 2].copy_from_slice(&(val.len() as u16).to_le_bytes());
        p2[upper + 2..upper + 4].copy_from_slice(&0u16.to_le_bytes());
        p2[upper + 4..upper + 6].copy_from_slice(&0u16.to_le_bytes());
        p2[upper + 6..upper + 8].copy_from_slice(&(key.len() as u16).to_le_bytes());
        p2[upper + 8..upper + 8 + key.len()].copy_from_slice(key);
        p2[upper + 8 + key.len()..upper + node_len].copy_from_slice(val);
        b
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
            for off in [12, 14] {
                if damage(&path, |b, ps| b[k * ps + off] ^= 0xff).is_err() {
                    failed += 1;
                }
            }
        }
        assert!(failed > 2, "{failed} changed headers were found");
    }

    // spectra-scenario: state-store / Start check keeps its own meta page rule
    #[test]
    fn check_file_keeps_0853bf3_rules() {
        let dir = tempfile::tempdir().unwrap();
        let path = filled(dir.path(), false);
        let ps = page_size(&path);
        let orig = std::fs::read(&path).unwrap();

        for (name, mutate) in [
            (
                "page 1 version mismatch",
                Box::new(|b: &mut [u8]| {
                    let off = ps + PAGE_HEADER + 4;
                    b[off..off + 4].copy_from_slice(&2u32.to_le_bytes());
                }) as Box<dyn Fn(&mut [u8])>,
            ),
            (
                "page 0 version mismatch",
                Box::new(|b: &mut [u8]| {
                    let off = PAGE_HEADER + 4;
                    b[off..off + 4].copy_from_slice(&2u32.to_le_bytes());
                }),
            ),
            (
                "page 1 P_META cleared",
                Box::new(|b: &mut [u8]| b[ps + 10] &= !P_META as u8),
            ),
            (
                "page 0 P_META cleared",
                Box::new(|b: &mut [u8]| b[10] &= !P_META as u8),
            ),
        ] {
            let mut b = orig.clone();
            mutate(&mut b);
            let p = dir.path().join(format!("{}.mdb", name.replace(' ', "-")));
            std::fs::write(&p, &b).unwrap();
            assert_eq!(check_file(&p), Ok(()), "{name}");
        }

        let p = dir.path().join("short.mdb");
        std::fs::write(&p, &orig[..ps]).unwrap();
        assert_eq!(check_file(&p), Ok(()), "fewer than two pages");
    }

    // spectra-scenario: state-store / Single damaged meta page fails offline check
    #[test]
    fn strict_one_bad_meta_page_table() {
        const PS: usize = 4096;
        let orig = synthetic_store(PS);
        assert_eq!(check_bytes(&orig), CheckOutcome::Valid);

        type Mutate = Box<dyn Fn(&mut [u8])>;
        let rows: Vec<(&str, Mutate, &str)> = vec![
            (
                "page 0 all zero",
                Box::new(|b| b[0..PS].fill(0)),
                "meta page 0",
            ),
            (
                "page 0 page size set to 0",
                Box::new(|b| b[PAGE_HEADER + 24..PAGE_HEADER + 28].fill(0)),
                "meta page 0",
            ),
            (
                "page 0 page size 8192",
                Box::new(|b| {
                    b[PAGE_HEADER + 24..PAGE_HEADER + 28].copy_from_slice(&8192u32.to_le_bytes())
                }),
                "meta page 0",
            ),
            (
                "page 0 meta page flag cleared",
                Box::new(|b| b[10] &= !P_META as u8),
                "meta page 0",
            ),
            (
                "page 1 all zero",
                Box::new(|b| b[PS..2 * PS].fill(0)),
                "meta page 1",
            ),
            (
                "page 1 meta page flag cleared",
                Box::new(|b| b[PS + 10] &= !P_META as u8),
                "meta page 1",
            ),
            (
                "page 1 format version 2",
                Box::new(|b| {
                    b[PS + PAGE_HEADER + 4..PS + PAGE_HEADER + 8]
                        .copy_from_slice(&2u32.to_le_bytes())
                }),
                "meta page 1",
            ),
            (
                "page 1 page size 8192",
                Box::new(|b| {
                    b[PS + PAGE_HEADER + 24..PS + PAGE_HEADER + 28]
                        .copy_from_slice(&8192u32.to_le_bytes())
                }),
                "meta page 1",
            ),
        ];

        for (label, mutate, expected_page) in rows {
            let mut b = orig.clone();
            mutate(&mut b);
            match check_bytes(&b) {
                CheckOutcome::Damaged(why) => {
                    assert!(
                        why.contains(expected_page),
                        "{label}: expected {expected_page:?} in {why:?}"
                    );
                }
                other => panic!("{label}: expected Damaged({expected_page}), got {other:?}"),
            }
        }

        // Both all zero -> Unrecognized (2).
        let mut both_zero = orig.clone();
        both_zero[0..2 * PS].fill(0);
        assert!(matches!(
            check_bytes(&both_zero),
            CheckOutcome::Unrecognized(_)
        ));

        // Both format version 2 -> Unrecognized (2).
        let mut both_v2 = orig;
        both_v2[PAGE_HEADER + 4..PAGE_HEADER + 8].copy_from_slice(&2u32.to_le_bytes());
        both_v2[PS + PAGE_HEADER + 4..PS + PAGE_HEADER + 8].copy_from_slice(&2u32.to_le_bytes());
        assert!(matches!(
            check_bytes(&both_v2),
            CheckOutcome::Unrecognized(_)
        ));
    }

    #[test]
    fn short_empty_and_unrecognized_outcomes() {
        assert!(matches!(check_bytes(&[]), CheckOutcome::Unrecognized(_)));
        assert!(matches!(
            check_bytes(b"short"),
            CheckOutcome::Unrecognized(_)
        ));
        assert!(matches!(
            check_bytes(b"not an lmdb store at all"),
            CheckOutcome::Unrecognized(_)
        ));
        assert!(matches!(
            check_bytes(&vec![0u8; 4 * 4096]),
            CheckOutcome::Unrecognized(_)
        ));
        let orig = synthetic_store(4096);
        assert!(matches!(
            check_bytes(&orig[..4096]),
            CheckOutcome::Damaged(why) if why.contains("truncated")
        ));
        let mut bad_short = vec![0x5a_u8; 4096];
        bad_short[PAGE_HEADER + 24..PAGE_HEADER + 28].copy_from_slice(&4096u32.to_le_bytes());
        assert!(matches!(
            check_bytes(&bad_short),
            CheckOutcome::Unrecognized(_)
        ));
    }

    // spectra-scenario: state-store / Mid-read I/O error exits 2
    #[test]
    fn injected_eio_returns_io_error() {
        let orig = synthetic_store(4096);
        let base = slice_reader(&orig);
        let fail_at = |target_off: u64| {
            let got = inspect_with(orig.len() as u64, &|off, buf| {
                if off == target_off {
                    return Err(ReadErr::Io("EIO".into()));
                }
                base(off, buf)
            });
            assert!(
                matches!(got, CheckOutcome::IoError(ref why) if why.contains("EIO")),
                "target offset {target_off}: got {got:?}"
            );
        };
        fail_at(0);
        fail_at(4096);
        fail_at(8192);
    }

    #[test]
    fn check_file_stops_on_first_io_error_without_checking_next_tree() {
        let mut b = synthetic_store(4096);
        // Extend to 4 pages: page 2 is main root (damaged), page 3 is free list root (returns EIO).
        b.resize(4 * 4096, 0);
        let free_root_off = PAGE_HEADER + 24 + 40;
        let last_pg_off = PAGE_HEADER + 24 + 48 + 48;
        for m in [0, 1] {
            let base = m * 4096;
            b[base + free_root_off..base + free_root_off + 8].copy_from_slice(&3u64.to_le_bytes());
            b[base + last_pg_off..base + last_pg_off + 8].copy_from_slice(&3u64.to_le_bytes());
        }
        // Corrupt data tree root (page 2).
        b[2 * 4096..3 * 4096].fill(0);
        let base = slice_reader(&b);
        let got = check_file_with(b.len() as u64, &|off, buf| {
            if off == 3 * 4096 {
                return Err(ReadErr::Io("EIO".into()));
            }
            base(off, buf)
        });
        assert_eq!(got, Ok(()));
    }

    #[test]
    fn cyclic_and_out_of_bounds_pointers_fail_without_looping() {
        let orig = synthetic_store(4096);
        let mut b = orig.clone();
        let main_root_off = PAGE_HEADER + 24 + 48 + 40;
        for m in [0, 1] {
            let at = m * 4096 + main_root_off;
            b[at..at + 8].copy_from_slice(&99u64.to_le_bytes());
        }
        assert!(matches!(
            check_bytes(&b),
            CheckOutcome::Damaged(why) if why.contains("outside the file")
        ));
        let free_root_off = PAGE_HEADER + 24 + 40;
        let main_root = u64_at(&orig, main_root_off);
        let mut cyclic = orig;
        for m in [0, 1] {
            let at = m * 4096 + free_root_off;
            cyclic[at..at + 8].copy_from_slice(&main_root.to_le_bytes());
        }
        assert!(matches!(
            check_bytes(&cyclic),
            CheckOutcome::Damaged(why) if why.contains("reached twice")
        ));
    }

    /// Every seed in `fuzz/seeds/store_pages/` must be `Valid`, and together
    /// they must cover a branch page, an overflow page, and a non-empty free
    /// list tree, with at least one such seed >= 8192 bytes so `check_file`
    /// reaches past its initial 4096-byte read.
    #[test]
    fn fuzz_seeds_pass_and_cover_all_tree_shapes() {
        let dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fuzz/seeds/store_pages");
        let mut files: Vec<_> = std::fs::read_dir(&dir)
            .expect("read fuzz/seeds/store_pages")
            .map(|e| e.unwrap().path())
            .filter(|p| p.is_file())
            .collect();
        files.sort();
        assert!(!files.is_empty(), "no seed files found");

        let mut any_big_complete = false;
        for file in files {
            let data = std::fs::read(&file).unwrap();
            assert_eq!(
                check_bytes(&data),
                CheckOutcome::Valid,
                "seed {} failed check_bytes",
                file.display()
            );
            let psize = u32_at(&data, PAGE_HEADER + 24) as usize;
            assert_eq!(
                psize,
                512,
                "seed {} should use 512-byte pages",
                file.display()
            );
            let mut has_branch = false;
            let mut has_overflow = false;
            let p0 = parse_meta_strict(&data[0..psize]).unwrap();
            let p1 = parse_meta_strict(&data[psize..2 * psize]).unwrap();
            let meta = if p1.txnid > p0.txnid { p1 } else { p0 };
            let has_free = meta.free_root != P_INVALID;
            let pages = data.len() / psize;
            for pg in 2..pages {
                let flags = u16_at(&data, pg * psize + 10) as u16 & !P_DIRTY;
                if flags == P_BRANCH {
                    has_branch = true;
                }
                if flags == P_OVERFLOW {
                    has_overflow = true;
                }
            }
            if has_branch && has_overflow && has_free && data.len() >= 8192 {
                any_big_complete = true;
            }
        }
        assert!(
            any_big_complete,
            "need at least one seed >= 8192 bytes with branch, overflow, and free list"
        );
    }
}
