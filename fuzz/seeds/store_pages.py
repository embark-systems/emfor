#!/usr/bin/env python3
"""Generate fixed 512-byte-page LMDB seed files for fuzz/fuzz_targets/store_pages.rs.

Produces a valid store >= 8192 bytes (so `check_file` reads past its initial
4096-byte probe) containing:
- a branch page (P_BRANCH),
- an overflow page (P_OVERFLOW), and
- a non-empty free list tree (free_root != P_INVALID).
"""

import os
import struct

PSIZE = 512
META_MAGIC = 0xBEEF_C0DE
DATA_VERSION = 1
P_BRANCH = 0x01
P_LEAF = 0x02
P_OVERFLOW = 0x04
P_META = 0x08
F_BIGDATA = 0x01
P_INVALID = (1 << 64) - 1
PAGE_HEADER = 16


def pack_meta(pgno: int, last_pgno: int, txnid: int, free_root: int, main_root: int) -> bytes:
    buf = bytearray(PSIZE)
    struct.pack_into("<QHHH", buf, 0, pgno, 0, P_META, 0)
    struct.pack_into("<IIQQ", buf, PAGE_HEADER, META_MAGIC, DATA_VERSION, 0, 64 * 1024 * 1024)
    # free db @ 40 (48 bytes)
    struct.pack_into("<I", buf, PAGE_HEADER + 24, PSIZE)
    struct.pack_into("<Q", buf, PAGE_HEADER + 24 + 40, free_root)
    # main db @ 88 (48 bytes)
    struct.pack_into("<Q", buf, PAGE_HEADER + 24 + 48 + 40, main_root)
    # last_pgno @ 136, txnid @ 144
    struct.pack_into("<QQ", buf, PAGE_HEADER + 24 + 96, last_pgno, txnid)
    return bytes(buf)


def align2(n: int) -> int:
    return (n + 1) & ~1


def pack_page(pgno: int, flags: int, nodes: list[bytes]) -> bytes:
    buf = bytearray(PSIZE)
    upper = PSIZE
    ptrs = []
    for node in nodes:
        sz = align2(len(node))
        upper -= sz
        buf[upper : upper + len(node)] = node
        ptrs.append(upper)
    lower = PAGE_HEADER + 2 * len(ptrs)
    struct.pack_into("<QHHHH", buf, 0, pgno, 0, flags, lower, upper)
    for i, ptr in enumerate(ptrs):
        struct.pack_into("<H", buf, PAGE_HEADER + 2 * i, ptr)
    return bytes(buf)


def branch_node(child: int, key: bytes) -> bytes:
    lo = child & 0xFFFF
    hi = (child >> 16) & 0xFFFF
    flags = (child >> 32) & 0xFFFF
    return struct.pack("<HHHH", lo, hi, flags, len(key)) + key


def leaf_node(key: bytes, val: bytes) -> bytes:
    vlen = len(val)
    return struct.pack("<HHHH", vlen & 0xFFFF, (vlen >> 16) & 0xFFFF, 0, len(key)) + key + val


def leaf_bigdata_node(key: bytes, vlen: int, overflow_pgno: int) -> bytes:
    return (
        struct.pack("<HHHH", vlen & 0xFFFF, (vlen >> 16) & 0xFFFF, F_BIGDATA, len(key))
        + key
        + struct.pack("<Q", overflow_pgno)
    )


def overflow_pages(first_pgno: int, count: int, payload: bytes) -> bytes:
    buf = bytearray(count * PSIZE)
    struct.pack_into("<QHHI", buf, 0, first_pgno, 0, P_OVERFLOW, count)
    buf[PAGE_HEADER : PAGE_HEADER + len(payload)] = payload
    return bytes(buf)


def build_branch_overflow_freelist() -> bytes:
    # Page layout (512 bytes per page, 18 pages = 9216 bytes >= 8192):
    #   0: meta page 0 (txnid 1)
    #   1: meta page 1 (txnid 2)
    #   2: main branch page -> leaf 3, leaf 4
    #   3: main leaf page (small key/value)
    #   4: main leaf page (bigdata -> overflow pages 5..16, 12 pages)
    #   5..16: overflow pages (count=12, holds 5500 bytes)
    #   17: free list leaf page (txnid 1 -> 1 freed page)
    big_val = b"x" * 5500
    ovf_count = 12  # 12 * 512 = 6144 >= 5500 + 16
    free_pgno = 5 + ovf_count  # 17
    last_pgno = free_pgno

    meta0 = pack_meta(0, last_pgno=last_pgno, txnid=1, free_root=free_pgno, main_root=2)
    meta1 = pack_meta(1, last_pgno=last_pgno, txnid=2, free_root=free_pgno, main_root=2)
    branch = pack_page(2, P_BRANCH, [branch_node(3, b""), branch_node(4, b"svc/big")])
    leaf_small = pack_page(3, P_LEAF, [leaf_node(b"meta/heartbeat", b"123")])
    leaf_big = pack_page(4, P_LEAF, [leaf_bigdata_node(b"svc/big", len(big_val), 5)])
    ovf = overflow_pages(5, ovf_count, big_val)
    # Free list entry: key is txnid (8 bytes LE), value is count (u64) + pgno (u64).
    free_key = struct.pack("<Q", 1)
    free_val = struct.pack("<QQ", 1, 99)
    free_leaf = pack_page(free_pgno, P_LEAF, [leaf_node(free_key, free_val)])
    return meta0 + meta1 + branch + leaf_small + leaf_big + ovf + free_leaf


def main() -> None:
    out_dir = os.path.join(os.path.dirname(__file__), "store_pages")
    os.makedirs(out_dir, exist_ok=True)
    # Remove any old seed file from earlier revisions.
    for name in os.listdir(out_dir):
        if name.endswith(".mdb"):
            os.remove(os.path.join(out_dir, name))
    path = os.path.join(out_dir, "branch-overflow-freelist.mdb")
    data = build_branch_overflow_freelist()
    assert len(data) >= 8192
    with open(path, "wb") as f:
        f.write(data)
    print(f"wrote {path} ({len(data)} bytes, {len(data) // PSIZE} pages)")


if __name__ == "__main__":
    main()
