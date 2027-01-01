#!/usr/bin/env python3
"""Decode GA10x 768-row fuse dumps from ga104m-preos-diag (11-bit FF pool + IFF op-stream)."""
import re
import sys
from pathlib import Path


def parse_rows(text: str) -> dict[int, int]:
    rows: dict[int, int] = {}
    for line in text.splitlines():
        m = re.match(r"^\s*ROW 0x([0-9a-fA-F]+):\s*(.*)$", line)
        if not m:
            continue
        base = int(m.group(1), 16)
        for i, tok in enumerate(m.group(2).split()):
            rows[base + i] = int(tok, 16)
    return rows


def decode_dump(path: Path) -> None:
    text = path.read_text(encoding="utf-8", errors="replace")
    rows = parse_rows(text)
    assert len(rows) == 768, f"Expected 768 rows, parsed {len(rows)}"

    # Parse IFF range first from header (or fallback 0x21e..0x23f) so FF pool is dynamically bounded
    m_iff = re.search(r"IFF_RECORD\s+0x00820050\s*=\s*0x([0-9a-fA-F]{8})", text)
    iff_start, iff_end = (0x21E, 0x23F)
    if m_iff:
        iff_val = int(m_iff.group(1), 16)
        iff_start, iff_end = iff_val & 0xFFF, (iff_val >> 16) & 0xFFF

    # Dynamically locate first valid FF-pool record (skipping pre-FF OTP header rows like 0x00010001)
    def is_valid_ff(w: int) -> bool:
        return w != 0 and ((w >> 5) & 1) == 0 and (((w >> 16) & 0xC007) == 0)

    ff_start = next(
        (r for r in range(0x0E0, iff_start) if is_valid_ff(rows.get(r, 0)) and is_valid_ff(rows.get(r + 1, 0))),
        0x0ED,
    )
    ff_end = ff_start
    while ff_end < iff_start and rows.get(ff_end, 0) != 0:
        ff_end += 1

    chains: dict[int, dict[int, tuple[int, int]]] = {}
    anomalies = []
    for r in range(ff_start, ff_end):
        w = rows[r]
        ftype = (w >> 5) & 1
        chain = w & 0x1F
        idx = (w >> 6) & 0x3FF
        data16 = (w >> 16) & 0xFFFF
        if ftype != 0 or (data16 & 0xC007) != 0:
            anomalies.append((r, w, ftype, chain, idx, data16))
        else:
            chains.setdefault(chain, {})[idx] = (r, (data16 >> 3) & 0x7FF)

    print(f"Loaded {len(rows)} rows | FF window 0x{ff_start:03x}..0x{ff_end - 1:03x} ({ff_end - ff_start} records, {len(anomalies)} anomalies)")
    for r, w, ft, ch, ix, d16 in anomalies:
        print(f"  [anomaly] row 0x{r:03x}: raw=0x{w:08x} type={ft} chain={ch} idx=0x{ix:x} data16=0x{d16:04x}")

    def read_bits(bits: list[int], start: int, width: int) -> int:
        val = 0
        for b in range(width):
            if start + b < len(bits):
                val |= bits[start + b] << b
        return val

    for ch in sorted(chains):
        max_idx = max(chains[ch])
        bits = [0] * ((max_idx + 1) * 11)
        for idx, (_, c11) in chains[ch].items():
            for b in range(11):
                bits[idx * 11 + b] = (c11 >> b) & 1
        if ch == 1:
            print(f"\nChain 1 ({len(chains[ch])} entries):")
            for idx, (r, c11) in sorted(chains[ch].items()):
                print(f"  ROW 0x{r:03x}: idx={idx:2d} (bits {idx*11:3d}..{idx*11+10:3d}) chunk11=0x{c11:03x} ({c11:011b}) raw=0x{rows[r]:08x}")
            print(f"  OPT_GPC_DISABLE (bit 66, 6b)  = 0x{read_bits(bits, 66, 6):02x}")
            for g in range(6):
                print(f"  OPT_TPC_GPC{g}    (bit {117 + g*6:3d}, 6b) = 0x{read_bits(bits, 117 + g*6, 6):02x}")
        elif ch == 2:
            print(f"\nChain 2 ({len(chains[ch])} entries):")
            print(f"  PCI DEVID       (bit 522, 16b) = 0x{read_bits(bits, 522, 16):04x}")
            print(f"  OPT_TPC_DEF/CP  (bit 358, 36b) = 0x{read_bits(bits, 358, 36):09x}")

    print(f"\nFree zeroed FF rows (0x{ff_end:03x}..0x{iff_start - 1:03x}): {iff_start - ff_end}")
    print(f"\nIFF Op-Stream (0x{iff_start:03x}..0x{iff_end:03x}):")
    i = iff_start
    while i <= iff_end:
        w = rows[i]
        op = w & 0x3F
        addr = (w & 0xFFFF_FFC0) >> 4
        if op == 0x3D and i + 1 <= iff_end:
            print(f"  0x{i:03x}: WRITE_IMM  0x{addr:08x} <- 0x{rows[i+1]:08x}")
            i += 2
        elif op == 0x3C and i + 2 <= iff_end:
            print(f"  0x{i:03x}: RMW_MODIFY 0x{addr:08x} = (x & 0x{rows[i+1]:08x}) | 0x{rows[i+2]:08x}")
            i += 3
        else:
            print(f"  0x{i:03x}: RAW        op=0x{op:02x} w=0x{w:08x}")
            i += 1


if __name__ == "__main__":
    if len(sys.argv) != 2:
        print("Usage: python decode_fuserows.py <ga104m_preos_dump.txt>")
        sys.exit(1)
    decode_dump(Path(sys.argv[1]))
