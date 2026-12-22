#!/usr/bin/env python3
"""Path of Building's icon, from the Windows launcher in a PoB checkout
(runtime/Path{space}of{space}Building*.exe), as an .ico file.

    peicon.py --pob PathOfBuilding OUT.ico

PoB has no icon file of its own: the icon is a resource in that launcher, which
Rusted Spike packages leave out. Reads the PE resource table directly, so it
needs nothing beyond Python.
"""
import argparse
import struct
import sys
from pathlib import Path


def find_launcher(pob: Path) -> Path:
    """The PoB launcher in runtime/ (not Update.exe)."""
    found = sorted(p for p in (pob / "runtime").glob("*.exe") if p.name.lower() != "update.exe")
    if len(found) != 1:
        raise ValueError(f"{pob / 'runtime'}: expected one launcher .exe, found {[p.name for p in found]}")
    return found[0]


def extract_ico(exe: bytes) -> bytes:
    """Rebuild the first icon group of a Windows PE file as an .ico file."""
    pe = struct.unpack_from("<I", exe, 0x3C)[0]
    if exe[pe:pe + 4] != b"PE\0\0":
        raise ValueError("not a PE file")
    nsec, = struct.unpack_from("<H", exe, pe + 6)
    opt_size, = struct.unpack_from("<H", exe, pe + 20)
    opt = pe + 24
    magic, = struct.unpack_from("<H", exe, opt)
    dirs = opt + (96 if magic == 0x10B else 112)
    rsrc_rva, _ = struct.unpack_from("<II", exe, dirs + 2 * 8)
    sections = []
    for i in range(nsec):
        s = opt + opt_size + i * 40
        vsize, va, rsize, rptr = struct.unpack_from("<IIII", exe, s + 8)
        sections.append((va, max(vsize, rsize), rptr))

    def off(rva):
        for va, size, rptr in sections:
            if va <= rva < va + size:
                return rva - va + rptr
        raise ValueError(f"rva {rva:#x} outside sections")

    base = off(rsrc_rva)

    def entries(d):
        named, ids = struct.unpack_from("<HH", exe, base + d + 12)
        for i in range(named + ids):
            name, target = struct.unpack_from("<II", exe, base + d + 16 + i * 8)
            yield name, target

    def leaf(target):
        # Follow subdirectories (name, language) down to the first data entry.
        while target & 0x80000000:
            target = next(entries(target & 0x7FFFFFFF))[1]
        rva, size = struct.unpack_from("<II", exe, base + target)
        return exe[off(rva):off(rva) + size]

    types = dict(entries(0))
    if 3 not in types or 14 not in types:
        raise ValueError("no icon resources")
    icons = {name: t for name, t in entries(types[3] & 0x7FFFFFFF)}
    group = leaf(next(entries(types[14] & 0x7FFFFFFF))[1])
    _, _, count = struct.unpack_from("<HHH", group, 0)
    frames = []
    for i in range(count):
        w, h, colors, _, planes, bits, _, icon_id = struct.unpack_from("<BBBBHHIH", group, 6 + i * 14)
        frames.append(((w, h, colors, planes, bits), leaf(icons[icon_id])))
    out = bytearray(struct.pack("<HHH", 0, 1, len(frames)))
    data_at = 6 + 16 * len(frames)
    for (w, h, colors, planes, bits), data in frames:
        out += struct.pack("<BBBBHHII", w, h, colors, 0, planes, bits, len(data), data_at)
        data_at += len(data)
    for _, data in frames:
        out += data
    return bytes(out)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--pob", required=True, type=Path, help="Path of Building checkout")
    ap.add_argument("out", type=Path)
    args = ap.parse_args()
    try:
        args.out.write_bytes(extract_ico(find_launcher(args.pob).read_bytes()))
    except (OSError, ValueError) as e:
        sys.exit(f"peicon: {e}")


if __name__ == "__main__":
    main()
