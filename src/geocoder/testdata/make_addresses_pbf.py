#!/usr/bin/env python3
"""Writes addresses.osm.pbf: a tiny OSM PBF for the geocoder extract tests.

Standard library only; the protobuf messages are encoded by hand. One header block
(with a replication timestamp) and one zlib data block holding a plain-node group and
a dense-node group. Regenerate with:

    python3 -I src/geocoder/testdata/make_addresses_pbf.py src/geocoder/testdata/addresses.osm.pbf
"""

import struct
import sys
import zlib

REPLICATION_TIMESTAMP = 1_763_683_200  # 2025-11-21T00:00:00Z

# (id, lat, lon, tags): plain nodes
PLAIN = [
    (101, 49.6116, 6.1319, [("addr:housenumber", "12"), ("addr:street", "Rue du Fossé"),
                            ("addr:postcode", "1536"), ("addr:city", "Luxembourg")]),
    (102, 49.6120, 6.1300, [("amenity", "bench")]),
]
# dense nodes
DENSE = [
    (201, 49.5000, 6.0000, [("addr:postcode", " l-4002 ")]),
    (202, 49.5001, 6.0001, [("addr:street", "Street Only")]),
    (203, 49.5002, 6.0002, [("addr:housenumber", "3a"), ("addr:street", "  "),
                            ("addr:city", "Esch-sur-Alzette")]),
    (204, 49.5003, 6.0003, []),
]


def varint(n):
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        if n:
            out.append(b | 0x80)
        else:
            out.append(b)
            return bytes(out)


def zigzag(n):
    return (n << 1) ^ (n >> 63)


def key(field, wire):
    return varint((field << 3) | wire)


def f_varint(field, n):
    return key(field, 0) + varint(n)


def f_bytes(field, data):
    return key(field, 2) + varint(len(data)) + data


def packed(field, values):
    return f_bytes(field, b"".join(varint(v) for v in values))


def blob(kind, payload, compress):
    if compress:
        body = f_varint(2, len(payload)) + f_bytes(3, zlib.compress(payload))
    else:
        body = f_bytes(1, payload)
    header = f_bytes(1, kind.encode()) + f_varint(3, len(body))
    return struct.pack(">I", len(header)) + header + body


def header_block():
    return (
        f_bytes(4, b"OsmSchema-V0.6")
        + f_bytes(4, b"DenseNodes")
        + f_bytes(16, b"make_addresses_pbf.py")
        + f_varint(32, REPLICATION_TIMESTAMP)
    )


def data_block():
    strings = [""]

    def sid(s):
        if s not in strings:
            strings.append(s)
        return strings.index(s)

    def raw(deg):  # granularity 100 nanodegrees
        return round(deg * 10_000_000)

    nodes = b""
    for nid, lat, lon, tags in PLAIN:
        node = f_varint(1, zigzag(nid))
        node += packed(2, [sid(k) for k, _ in tags]) + packed(3, [sid(v) for _, v in tags])
        node += f_varint(8, zigzag(raw(lat))) + f_varint(9, zigzag(raw(lon)))
        nodes += f_bytes(1, node)

    ids, lats, lons, kv = [], [], [], []
    prev = (0, 0, 0)
    for nid, lat, lon, tags in DENSE:
        cur = (nid, raw(lat), raw(lon))
        ids.append(zigzag(cur[0] - prev[0]))
        lats.append(zigzag(cur[1] - prev[1]))
        lons.append(zigzag(cur[2] - prev[2]))
        prev = cur
        for k, v in tags:
            kv += [sid(k), sid(v)]
        kv.append(0)
    dense = packed(1, ids) + packed(8, lats) + packed(9, lons) + packed(10, kv)

    groups = f_bytes(2, nodes) + f_bytes(2, f_bytes(2, dense))
    table = f_bytes(1, b"".join(f_bytes(1, s.encode()) for s in strings))
    return table + groups


def main(path):
    with open(path, "wb") as out:
        out.write(blob("OSMHeader", header_block(), compress=False))
        out.write(blob("OSMData", data_block(), compress=True))


if __name__ == "__main__":
    main(sys.argv[1])
