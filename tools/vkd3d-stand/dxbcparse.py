#!/usr/bin/env python3
import struct, sys

FOURCC = [
    b"SFI0",
    b"ISG1",
    b"ISG0",
    b"OSG1",
    b"OSG5",
    b"PSG1",
    b"PCSG",
    b"HASH",
    b"DXIL",
    b"RDEF",
    b"STAT",
    b"SPDB",
]


def parse(fn, verbose=True):
    d = open(fn, "rb").read()
    assert d[:4] == b"DXBC", d[:4]
    total = struct.unpack_from("<I", d, 24)[0]
    nchunks = struct.unpack_from("<I", d, 28)[0]
    if verbose:
        print(f"{fn}: size={len(d)} total={total} nchunks={nchunks}")
    out = {}
    for i in range(nchunks):
        off = struct.unpack_from("<I", d, 32 + 4 * i)[0]
        tag = d[off : off + 4]
        size = struct.unpack_from("<I", d, off + 4)[0]
        out[tag.decode("latin1")] = (off, size)
        if verbose:
            print(f"  chunk {tag!r} at {off:#x} size {size}")
    return d, out


if __name__ == "__main__":
    for fn in sys.argv[1:]:
        d, chunks = parse(fn)
        if "DXIL" in chunks:
            off, size = chunks["DXIL"]
            bc = d[off + 8 : off + 8 + size]
            print(f"  DXIL bitcode: {len(bc)} bytes, magic={bc[:4].hex()}")
            open("/tmp/dxil-" + fn.split("/")[-1] + ".bc", "wb").write(bc)
