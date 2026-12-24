#!/usr/bin/env python3
"""Generate fixed 4096-byte-page LMDB seed files for fuzz/fuzz_targets/store_pages.rs."""

import os
import struct

PSIZE = 4096
META_MAGIC = 0xBEEF_C0DE
DATA_VERSION = 1
P_BRANCH = 0x01
P_LEAF = 0x02
P_OVERFLOW = 0x04
F_BIGDATA = 0x01
P_INVALID = (1 << 64) - 1
PAGE_HEADER = 16


def pack_meta(pgno: int, last_pgno: int, txnid: int, free_root: int, main_root: int) -> bytes:
    buf = bytearray(PSIZE)
    struct.pack_into("<QHHH", buf, 0, pgno, 0, 0x08, 0)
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


def build_branch_and_overflow() -> bytes:
    meta0 = pack_meta(0, last_pgno=6, txnid=1, free_root=P_INVALID, main_root=2)
    meta1 = pack_meta(1, last_pgno=6, txnid=2, free_root=P_INVALID, main_root=2)
    branch = pack_page(2, P_BRANCH, [branch_node(3, b""), branch_node(4, b"svc/big")])
    leaf_small = pack_page(3, P_LEAF, [leaf_node(b"meta/heartbeat", b"123")])
    big_val = b"x" * 5000
    leaf_big = pack_page(4, P_LEAF, [leaf_bigdata_node(b"svc/big", len(big_val), 5)])
    ovf = overflow_pages(5, 2, big_val)
    return meta0 + meta1 + branch + leaf_small + leaf_big + ovf


def main() -> None:
    out_dir = os.path.join(os.path.dirname(__file__), "store_pages")
    os.makedirs(out_dir, exist_ok=True)
    path = os.path.join(out_dir, "branch-and-overflow.mdb")
    data = build_branch_and_overflow()
    with open(path, "wb") as f:
        f.write(data)
    print(f"wrote {path} ({len(data)} bytes, {len(data) // PSIZE} pages)")


if __name__ == "__main__":
    main()
