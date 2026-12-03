#!/usr/bin/env python3
"""Generate the packed fold table for ontology entity search:

    python3 scripts/gen-search-fold-table.py

Writes ``crates/sparkles/src/handles/ontology/search/fold_table.bin`` by default
(override with ``--out PATH``).

Every character of Unicode is folded to its NFKD decomposition without the marks of the
combining diacritical mark blocks, recomposed with NFC and lowercased. NFC keeps Hangul
syllables and kana with voicing marks as they are, since their decompositions are not
diacritics. A few letters that do not decompose are folded by hand.

Binary format (``SFT1``, little-endian):
  - Header (12 bytes):
      [0..4]  magic b"SFT1"
      [4..8]  entry_count: u32
      [8..12] pool_len: u32
  - Index (entry_count * 7 bytes, strictly sorted by codepoint):
      [0..4]  codepoint: u32
      [4..6]  pool_offset: u16
      [6]     byte_len: u8
  - Pool (pool_len bytes):
      Concatenated deduplicated UTF-8 replacement strings.
"""

import argparse
from pathlib import Path
import struct
import unicodedata

MAGIC = b"SFT1"
DEFAULT_OUT = Path("crates/sparkles/src/handles/ontology/search/fold_table.bin")

# the blocks whose marks folding drops, as `combining` in search/text.rs drops them
DIACRITICS = [
    (0x0300, 0x036F),
    (0x1AB0, 0x1AFF),
    (0x1DC0, 0x1DFF),
    (0x20D0, 0x20FF),
    (0xFE20, 0xFE2F),
]
MANUAL = {
    "ß": "ss",
    "ẞ": "ss",
    "æ": "ae",
    "Æ": "ae",
    "ø": "o",
    "Ø": "o",
    "œ": "oe",
    "Œ": "oe",
    "ł": "l",
    "Ł": "l",
    "đ": "d",
    "Đ": "d",
    "þ": "th",
    "Þ": "th",
    "ð": "d",
    "Ð": "d",
    "ı": "i",
    "ħ": "h",
    "Ħ": "h",
    "ŧ": "t",
    "Ŧ": "t",
    "ŀ": "l",
    "Ŀ": "l",
    "ŉ": "n",
}


def diacritic(c: str) -> bool:
    code = ord(c)
    return any(lo <= code <= hi for lo, hi in DIACRITICS)


def fold(c: str) -> str:
    if c in MANUAL:
        return MANUAL[c]
    d = unicodedata.normalize("NFKD", c)
    return unicodedata.normalize("NFC", "".join(x for x in d if not diacritic(x))).lower()


def build_entries() -> list[tuple[int, str]]:
    entries: list[tuple[int, str]] = []
    for cp in range(0x110000):
        if 0xD800 <= cp <= 0xDFFF:
            continue
        c = chr(cp)
        if unicodedata.category(c).startswith("M"):
            continue
        r = fold(c)
        if r == c.lower() or r == "":
            continue
        entries.append((cp, r))
    return entries


def encode_table(entries: list[tuple[int, str]]) -> bytes:
    pool = bytearray()
    offsets: dict[str, tuple[int, int]] = {}
    for s in sorted({val for _, val in entries}):
        encoded = s.encode("utf-8")
        if not encoded or len(encoded) > 0xFF:
            raise ValueError(f"replacement byte length out of u8 range: {len(encoded)}")
        offset = len(pool)
        if offset > 0xFFFF or offset + len(encoded) > 0xFFFF:
            raise ValueError(f"UTF-8 pool offset out of u16 range: {offset}")
        pool.extend(encoded)
        offsets[s] = (offset, len(encoded))

    index = bytearray()
    prev_cp = -1
    for cp, val in entries:
        if cp <= prev_cp:
            raise ValueError(f"entries must be strictly sorted: {cp:#x} <= {prev_cp:#x}")
        prev_cp = cp
        offset, length = offsets[val]
        index.extend(struct.pack("<IHB", cp, offset, length))

    header = struct.pack("<4sII", MAGIC, len(entries), len(pool))
    return header + bytes(index) + bytes(pool)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--out",
        type=Path,
        default=DEFAULT_OUT,
        help="Destination path for the packed binary fold table.",
    )
    args = parser.parse_args()
    entries = build_entries()
    payload = encode_table(entries)
    args.out.write_bytes(payload)
    print(
        f"Wrote {args.out} ({len(payload)} bytes: {len(entries)} entries, "
        f"Unicode {unicodedata.unidata_version})"
    )


if __name__ == "__main__":
    main()
