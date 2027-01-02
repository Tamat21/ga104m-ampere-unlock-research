#!/usr/bin/env python3
"""Offline analyzer for read-only NV_FUSE (0x820000..0x825BFC) & PGC6 (0x118000..0x1183FC) dumps.

Supports:
  1. Single-file Section Q live diff dumps (`DIFF_FUSE` / `DIFF_PGC6` from `[Q]` in ga104m-preos-diag).
  2. Two-file comparison of any two `[D]` dumps (e.g. cold stock vs DSOV=0, or desktop vs laptop).
  3. `--self-test` built-in regression test (zero hardware required).
"""
from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

KNOWN_REGS: dict[int, str] = {
    0x00820000: "FUSE_CTRL",
    0x00820004: "FUSE_ADDR",
    0x00820008: "FUSE_RDATA",
    0x0082000C: "FUSE_WDATA",
    0x00820050: "FUSE_IFF_RECORD",
    0x00820060: "FUSE_DEBUGCTRL",
    0x00820084: "FUSE_DISABLESWOVERRIDE (DSOV)",
    0x00820088: "FUSE_IFF_SW_FUSING",
    0x008200D0: "FUSE_PRIV_LEVEL_MASK_D0",
    0x008200D4: "FUSE_PRIV_LEVEL_MASK_D4",
    0x008200D8: "FUSE_RECONFIG_PLM",
    0x008200DC: "FUSE_PRIV_LEVEL_MASK_DC",
    0x008200E0: "FUSE_DEBUGCTRL_PLM",
    0x008200F0: "FUSE_OPTB_F0_PLM",
    0x00820350: "OPT_GPC_DISABLE",
    0x00820378: "OPT_NVDEC_DISABLE",
    0x008203F0: "OPT_FEATURE_FUSES_OVR_DIS",
    0x008203F4: "APP08_GATE_Q1",
    0x00820434: "OPT_PRIV_SEC_EN",
    0x008204D8: "OPT_PCIE_DEVIDA",
    0x008204E4: "APP08_GATE_Q5",
    0x0082056C: "OPT_PCIE_DEVIDB",
    0x00820684: "OPT_NVLINK_DISABLE",
    0x00820760: "OPT_TPC_DISABLE_GPC0",
    0x00820838: "CTRL_OPT_TPC_GPC0",
    0x00820A40: "OVR_TPC_GPC0",
    0x00820B7C: "FUSE_CMD_SENSE_CTRL",
    0x00820C00: "STATUS_OPT_FBIO",
    0x00820C14: "STATUS_OPT_FBP",
    0x00820C1C: "STATUS_OPT_GPC",
    0x00820C38: "STATUS_OPT_TPC_GPC0",
    0x00821058: "FUSE_RESENSE_DIS",
    0x00822800: "FUSE_RECONFIG_TPC_GPC0",
    0x00823804: "FEAT_OVR_PLM",
    0x00823B00: "FUSE_PLM_3B00",
    0x00823B1C: "FUSE_SEC_MON_PLM",
    0x00825800: "SEC_MON (0x825800)",
    0x001180F4: "PGC6_BSI_SCRATCH_F4",
    0x001180FC: "PGC6_BSI_SCRATCH15",
    0x00118128: "PGC6_GFW_PLM",
    0x00118234: "PGC6_GFW_BOOT",
    0x001182AC: "PGC6_BSI_OVR_0_3",
    0x001182B0: "PGC6_BSI_OVR_4_5",
    0x0011839C: "PGC6_GC6_AON_39C (FWSEC 0xBA gate)",
    0x001183A4: "PGC6_AON_FB_SIZE_MB",
}

DIFF_RE = re.compile(
    r"^\s*DIFF_(FUSE|PGC6)\s+0x([0-9a-fA-F]{8}):\s+cold=0x([0-9a-fA-F]{8})\s+->\s+dsov0=0x([0-9a-fA-F]{8})\s+\[(\w+)\]"
)
WIN_RE = re.compile(
    r"^\s*(FUSE|PGC6)_WIN\[([^\]]+)\]\s+0x([0-9a-fA-F]{8})\s*=\s*0x([0-9a-fA-F]{8})"
)


def classify_bank(off: int) -> str:
    if 0x00820000 <= off <= 0x008200FC:
        return "0x8200xx_FUSE_CTRL_PLM"
    if 0x00820100 <= off <= 0x00820FFF:
        return "0x820xxx_OPT_OVR_STAT"
    if 0x00821000 <= off <= 0x00823FFF:
        return "0x821xxx_3xxx_RECONF_FEAT_PLM"
    if 0x00824000 <= off < 0x00825C00:
        return "0x824xxx_5Bxx_FPF_SECMON"
    if 0x00118000 <= off < 0x00118400:
        return "0x118xxx_PGC6_AON_BSI"
    return "OTHER"


def parse_live_diff(text: str) -> list[tuple[str, int, int, int, str]]:
    out = []
    for line in text.splitlines():
        m = DIFF_RE.match(line)
        if m:
            domain, off_s, cold_s, gl_s, kind = m.groups()
            out.append((domain, int(off_s, 16), int(cold_s, 16), int(gl_s, 16), kind))
    return out


def parse_window_tag(text: str, domain: str, tag: str | None = None) -> dict[int, int]:
    out: dict[int, int] = {}
    chosen_tag = tag
    for line in text.splitlines():
        m = WIN_RE.match(line)
        if not m:
            continue
        dom, t, off_s, val_s = m.groups()
        if dom != domain:
            continue
        if chosen_tag is None:
            chosen_tag = t
        if t == chosen_tag:
            out[int(off_s, 16)] = int(val_s, 16)
    return out


def format_markdown_report(entries: list[tuple[str, int, int, int, str]]) -> str:
    by_bank: dict[str, list[tuple[str, int, int, int, str]]] = {}
    for e in entries:
        by_bank.setdefault(classify_bank(e[1]), []).append(e)

    lines = [f"### NV_FUSE + PGC6 Read-Only Window Diff ({len(entries)} entries)", ""]
    for bank in sorted(by_bank):
        rows = sorted(by_bank[bank], key=lambda x: x[1])
        lines.append(f"#### `{bank}` ({len(rows)} regs)")
        lines.append("| Offset | Cold Stock | DSOV=0 / Target | Kind | Known Name |")
        lines.append("| --- | --- | --- | --- | --- |")
        for _, off, cv, gv, kind in rows:
            name = KNOWN_REGS.get(off, "")
            lines.append(f"| `0x{off:08x}` | `0x{cv:08x}` | `0x{gv:08x}` | `{kind}` | {name} |")
        lines.append("")
    return "\n".join(lines)


def diff_two_dumps(cold_text: str, target_text: str) -> list[tuple[str, int, int, int, str]]:
    entries: list[tuple[str, int, int, int, str]] = []
    for dom in ("FUSE", "PGC6"):
        c_map = parse_window_tag(cold_text, dom)
        t_map = parse_window_tag(target_text, dom)
        for off in sorted(set(c_map) | set(t_map)):
            cv = c_map.get(off, 0)
            tv = t_map.get(off, 0)
            if cv != tv:
                kind = "ONLY_TARGET" if off not in c_map else ("ONLY_COLD" if off not in t_map else "CHANGED")
                entries.append((dom, off, cv, tv, kind))
    return entries


def self_test() -> None:
    sample = """
  DIFF_FUSE 0x00820084: cold=0x00000001 -> dsov0=0x00000000 [CHANGED]
  DIFF_FUSE 0x00820060: cold=0xbadf5040 -> dsov0=0x00000000 [UNLOCKED_ZERO]
  DIFF_FUSE 0x00820b7c: cold=0xbadf5040 -> dsov0=0x00000001 [UNLOCKED_NZ]
  DIFF_PGC6 0x0011839c: cold=0x00000001 -> dsov0=0x00000000 [CHANGED]
"""
    parsed = parse_live_diff(sample)
    assert len(parsed) == 4, parsed
    md = format_markdown_report(parsed)
    assert "FUSE_DISABLESWOVERRIDE (DSOV)" in md
    assert "FUSE_CMD_SENSE_CTRL" in md
    assert "PGC6_GC6_AON_39C" in md
    assert "0x8200xx_FUSE_CTRL_PLM" in md
    assert "0x118xxx_PGC6_AON_BSI" in md

    cold_d = "  FUSE_WIN[COLD_RO] 0x00820084 = 0x00000001\n  PGC6_WIN[COLD_RO] 0x00118234 = 0x000003ff\n"
    gl_d = "  FUSE_WIN[DSOV0] 0x00820b7c = 0x00000001\n  PGC6_WIN[DSOV0] 0x00118234 = 0x00000001\n"
    two = diff_two_dumps(cold_d, gl_d)
    assert len(two) == 3, two
    print("diff_fuse_pgc6_dump.py self-test PASSED")


def main() -> int:
    ap = argparse.ArgumentParser(description="Analyze read-only NV_FUSE + PGC6 dumps from ga104m-preos-diag.")
    ap.add_argument("files", nargs="*", type=Path, help="1 live-diff dump ([Q]) or 2 baseline dumps ([D])")
    ap.add_argument("--self-test", action="store_true", help="Run built-in unit tests")
    args = ap.parse_args()
    if args.self_test:
        self_test()
        return 0
    if len(args.files) == 1:
        entries = parse_live_diff(args.files[0].read_text(encoding="utf-8", errors="replace"))
        if not entries:
            print("No DIFF_FUSE / DIFF_PGC6 entries found (pass two [D] files to diff baselines).", file=sys.stderr)
            return 1
        print(format_markdown_report(entries))
        return 0
    if len(args.files) == 2:
        t1 = args.files[0].read_text(encoding="utf-8", errors="replace")
        t2 = args.files[1].read_text(encoding="utf-8", errors="replace")
        print(format_markdown_report(diff_two_dumps(t1, t2)))
        return 0
    ap.print_help()
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
