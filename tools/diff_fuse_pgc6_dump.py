#!/usr/bin/env python3
"""Offline analyzer for read-only NV_FUSE (0x820000..0x825BFC) & PGC6 (0x118000..0x1183FC) dumps.

Supports:
  1. Single-file Section Q live diff dumps (`DIFF_FUSE` / `DIFF_PGC6` from `[Q]` in ga104m-preos-diag).
  2. Two-file comparison of any two `[D]` dumps (e.g. cold stock vs DSOV=0, or desktop vs laptop).
  3. `--self-test` built-in regression test (zero hardware required).
"""
from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

FWSEC_SCR21_CODES: dict[int, str] = {
    0x0000: "OK(0x0000)",
    0x00B3: "ERR_0x00B3(0x137090_BIT17_CLEAR)",
    0x00B7: "ERR_0x00B7(PRE_HANDOFF_100CE0_1180F4_1FA800)",
    0x00B8: "ERR_0x00B8(STAGE0_205C_CHECK)",
    0x00BA: "ERR_0x00BA(AON_0x11839C_NEITHER_01_NOR_FF)",
    0x00BB: "ERR_0x00BB(REG_0x1728_NONZERO)",
    0x0213: "ERR_0x0213(PRIV_SEC_EN_0x820434_ZERO)",
    0x02E9: "ERR_0x02E9(SEC_MON_0x825800_BIT0)",
    0x02EF: "ERR_0x02EF(SEC_MON_0x825800_BIT1_FUSE_SCPM)",
    0x02F0: "ERR_0x02F0(SEC_MON_0x825800_BIT2)",
}


def decode_fwsec_scr21(val: int) -> str:
    return FWSEC_SCR21_CODES.get(val & 0xFFFF, f"UNKNOWN_SCR21(0x{val & 0xFFFF:04x})")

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
    0x00823B24: "APP08_WRITE_GATE_A",
    0x00823B28: "APP08_WRITE_GATE_B",
    0x00825800: "SEC_MON (0x825800)",
    0x00825894: "SCPM_CTRL",
    0x00825898: "SCPM_MON",
    0x0082589C: "POD_CTRL",
    0x008258A0: "POD_MON",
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
DIFF_UZ_OTHER_RE = re.compile(r"^\s*DIFF_FUSE_UZ_OTHER:\s*(.+)$")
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
            continue
        mu = DIFF_UZ_OTHER_RE.match(line)
        if mu:
            for tok in mu.group(1).split():
                if tok.lower().startswith("0x"):
                    out.append(("FUSE", int(tok, 16), 0xBADF5040, 0x00000000, "UNLOCKED_ZERO"))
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


def load_bar0_json(path: Path) -> dict[int, int]:
    """Load desktop BAR0 JSON snapshots (e.g. nv-uefi-unlocker p47.json / shadow1.json)."""
    raw = json.loads(path.read_text(encoding="utf-8", errors="replace"))
    if isinstance(raw, dict):
        for key in ("registers", "regs", "bar0", "dump"):
            if isinstance(raw.get(key), dict):
                raw = raw[key]
                break
    out: dict[int, int] = {}
    if isinstance(raw, dict):
        for k, v in raw.items():
            try:
                off = int(k, 16) if isinstance(k, str) else int(k)
                val = int(v, 16) if isinstance(v, str) else int(v)
                if 0x00820000 <= off < 0x00825C00 or 0x00118000 <= off < 0x00118400:
                    out[off] = val
            except (ValueError, TypeError):
                continue
    return out


def diff_dump_against_json(dump_text: str, json_map: dict[int, int]) -> list[tuple[str, int, int, int, str]]:
    entries: list[tuple[str, int, int, int, str]] = []
    # Explicit UNLOCKED_ZERO offsets from Section Q (`DIFF_FUSE` / `DIFF_FUSE_UZ_OTHER`)
    live_uz: dict[str, set[int]] = {"FUSE": set(), "PGC6": set()}
    for dom, off, _cv, gv, kind in parse_live_diff(dump_text):
        if gv == 0 and kind in ("UNLOCKED_ZERO", "UNLOCKED"):
            live_uz[dom].add(off)
    # Prefer DSOV0 tag if present, otherwise first available tag
    for dom in ("FUSE", "PGC6"):
        d_map = parse_window_tag(dump_text, dom, "DSOV0") or parse_window_tag(dump_text, dom)
        lo, hi = (0x00820000, 0x00825C00) if dom == "FUSE" else (0x00118000, 0x00118400)
        j_sub = {k: v for k, v in json_map.items() if lo <= k < hi}
        for off in sorted(set(d_map) | set(j_sub)):
            jv = j_sub.get(off, 0)
            in_d = off in d_map
            is_known_uz = off in live_uz[dom]
            dv = d_map[off] if in_d else 0
            if jv == dv:
                continue
            if (jv & 0xFFFF0000) == 0xBADF0000:
                # FUSE_WIN/PGC6_WIN omits both 0xbadfxxxx and 0x00000000, so an absent offset
                # cannot prove an unlock unless Section Q explicitly logged it as UNLOCKED_ZERO.
                if in_d or is_known_uz:
                    entries.append((dom, off, jv, dv, "UNLOCKED_VS_JSON"))
                continue
            entries.append((dom, off, jv, dv, "DIFF_VS_JSON"))
    return entries


def self_test() -> None:
    sample = """
  DIFF_FUSE 0x00820084: cold=0x00000001 -> dsov0=0x00000000 [CHANGED]
  DIFF_FUSE 0x00820060: cold=0xbadf5040 -> dsov0=0x00000000 [UNLOCKED_ZERO]
  DIFF_FUSE 0x00820b7c: cold=0xbadf5040 -> dsov0=0x00000001 [UNLOCKED_NZ]
  DIFF_FUSE_UZ_OTHER: 0x00821234 0x00821238
  DIFF_PGC6 0x0011839c: cold=0x00000001 -> dsov0=0x00000000 [CHANGED]
"""
    parsed = parse_live_diff(sample)
    assert len(parsed) == 6, parsed
    assert any(e[1] == 0x00821238 and e[4] == "UNLOCKED_ZERO" for e in parsed), parsed
    md = format_markdown_report(parsed)
    assert "FUSE_DISABLESWOVERRIDE (DSOV)" in md
    assert "FUSE_CMD_SENSE_CTRL" in md
    assert "PGC6_GC6_AON_39C" in md
    assert "0x8200xx_FUSE_CTRL_PLM" in md
    assert "0x118xxx_PGC6_AON_BSI" in md

    cold_d = "  FUSE_WIN[COLD_RO] 0x00820084 = 0x00000001\n  PGC6_WIN[COLD_RO] 0x00118234 = 0x000003ff\n"
    gl_d = (
        "  DIFF_FUSE 0x00820060: cold=0xbadf5040 -> dsov0=0x00000000 [UNLOCKED_ZERO]\n"
        "  FUSE_WIN[DSOV0] 0x00820b7c = 0x00000001\n"
        "  PGC6_WIN[DSOV0] 0x00118234 = 0x00000001\n"
    )
    two = diff_two_dumps(cold_d, gl_d)
    assert len(two) == 3, two

    # 0x00820064 is 0xBADF5040 in JSON and omitted in FUSE_WIN -> must NOT falsely trigger UNLOCKED_VS_JSON
    jdiff = diff_dump_against_json(
        gl_d,
        {0x00820060: 0xBADF5040, 0x00820064: 0xBADF5040, 0x00820B7C: 0xBADF5040, 0x00118234: 0x000003FF},
    )
    assert any(e[1] == 0x00820B7C and e[4] == "UNLOCKED_VS_JSON" for e in jdiff), jdiff
    assert any(e[1] == 0x00820060 and e[4] == "UNLOCKED_VS_JSON" for e in jdiff), jdiff
    assert not any(e[1] == 0x00820064 for e in jdiff), jdiff
    assert decode_fwsec_scr21(0x000000BA) == "ERR_0x00BA(AON_0x11839C_NEITHER_01_NOR_FF)"
    assert decode_fwsec_scr21(0x000002EF) == "ERR_0x02EF(SEC_MON_0x825800_BIT1_FUSE_SCPM)"
    print("diff_fuse_pgc6_dump.py self-test PASSED")


def main() -> int:
    ap = argparse.ArgumentParser(description="Analyze read-only NV_FUSE + PGC6 dumps from ga104m-preos-diag.")
    ap.add_argument("files", nargs="*", type=Path, help="1 live-diff dump ([Q]) or 2 baseline dumps ([D])")
    ap.add_argument("--compare-json", type=Path, help="Compare a [D]/[Q] dump against a desktop BAR0 JSON baseline")
    ap.add_argument("--fwsec-decode", type=str, help="Decode a PBUS_SW_SCRATCH[21] (0x1454) hex/dec value")
    ap.add_argument("--self-test", action="store_true", help="Run built-in unit tests")
    args = ap.parse_args()
    if args.self_test:
        self_test()
        return 0
    if args.fwsec_decode is not None:
        v = int(args.fwsec_decode, 0)
        print(f"0x{v:08x} -> {decode_fwsec_scr21(v)}")
        return 0
    if args.compare_json is not None and len(args.files) == 1:
        dump_text = args.files[0].read_text(encoding="utf-8", errors="replace")
        entries = diff_dump_against_json(dump_text, load_bar0_json(args.compare_json))
        print(format_markdown_report(entries))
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
