#!/usr/bin/env python3
"""
Windows 7 SP1 x64 PE Import Table & Subsystem Gate (pure Python stdlib, zero pip deps).

Parses PE32 / PE32+ headers, Optional Header OS/Subsystem versions, standard Import Directory
Table (Data Directory #1), and Delay-Load Import Directory Table (Data Directory #13).
Exits non-zero if any Windows 8/10/11-only DLL, API symbol, or Subsystem > 6.01 is detected.
"""
from __future__ import annotations

import argparse
import json
import struct
import sys
from pathlib import Path

# DLLs that do NOT exist on vanilla Windows 7 SP1 (exact lowercase match or prefix match)
DENIED_DLL_EXACT = {
    "combase.dll",
    "api-ms-win-core-synch-l1-2-0.dll",
    "bcryptprimitives.dll",
    "shcore.dll",
    "webview2loader.dll",
}

DENIED_DLL_PREFIXES = (
    "api-ms-win-core-winrt-",
    "api-ms-win-crt-",
    "vcruntime140",
    "ucrtbase",
)

# API symbols absent from Windows 7 SP1 system DLLs (case-insensitive)
DENIED_SYMBOLS = {
    "processprng",
    "waitonaddress",
    "wakebyaddressall",
    "wakebyaddresssingle",
    "coincrementmtausage",
    "codecrementmtausage",
    "getsystemtimepreciseasfiletime",
    "gethostnamew",
    "eventsetinformation",
    "setthreaddpiawarenesscontext",
    "setprocessdpiawarenesscontext",
    "setprocessdpiawareness",
    "getdpiforwindow",
    "getdpiformonitor",
    "getdpiforsystem",
    "createpseudoconsole",
    "resizepseudoconsole",
    "closepseudoconsole",
    "rooriginateerrorw",
    "rooriginateerror",
    "rogetactivationfactory",
    "roinitialize",
    "rouninitialize",
    "rogetagilereference",
    "createdirect3d11devicefromdxgidevice",
}

MACHINE_NAMES = {
    0x014C: "x86 (i386)",
    0x8664: "x64 (AMD64)",
    0xAA64: "ARM64",
}

SUBSYSTEM_NAMES = {
    1: "NATIVE",
    2: "WINDOWS_GUI",
    3: "WINDOWS_CUI",
}


def parse_pe(path: Path) -> dict:
    data = path.read_bytes()
    if len(data) < 0x40 or data[:2] != b"MZ":
        raise ValueError(f"{path}: missing MZ DOS header")

    pe_off = struct.unpack_from("<I", data, 0x3C)[0]
    if pe_off + 24 > len(data) or data[pe_off : pe_off + 4] != b"PE\0\0":
        raise ValueError(f"{path}: invalid PE signature")

    machine, num_sections = struct.unpack_from("<HH", data, pe_off + 4)
    opt_size = struct.unpack_from("<H", data, pe_off + 20)[0]
    opt_off = pe_off + 24
    if opt_off + opt_size > len(data) or opt_size < 96:
        raise ValueError(f"{path}: truncated Optional Header")

    magic = struct.unpack_from("<H", data, opt_off)[0]
    if magic == 0x020B:
        is_pe64 = True
        dd_off = opt_off + 112
    elif magic == 0x010B:
        is_pe64 = False
        dd_off = opt_off + 96
    else:
        raise ValueError(f"{path}: unsupported Optional Header magic 0x{magic:04x}")

    maj_os, min_os = struct.unpack_from("<HH", data, opt_off + 40)
    maj_sub, min_sub = struct.unpack_from("<HH", data, opt_off + 48)
    subsystem = struct.unpack_from("<H", data, opt_off + 68)[0]

    num_rva = struct.unpack_from("<I", data, dd_off - 4)[0]
    imp_rva = imp_size = 0
    delay_rva = delay_size = 0
    if num_rva > 1 and dd_off + 16 <= opt_off + opt_size:
        imp_rva, imp_size = struct.unpack_from("<II", data, dd_off + 8 * 1)
    if num_rva > 13 and dd_off + 8 * 14 <= opt_off + opt_size:
        delay_rva, delay_size = struct.unpack_from("<II", data, dd_off + 8 * 13)

    sec_off = opt_off + opt_size
    sections: list[tuple[int, int, int]] = []
    for i in range(num_sections):
        o = sec_off + i * 40
        if o + 40 > len(data):
            raise ValueError(f"{path}: truncated section table")
        vsize, vrva, rsize, rptr = struct.unpack_from("<IIII", data, o + 8)
        sections.append((vrva, max(vsize, rsize), rptr))

    def rva_to_off(rva: int) -> int | None:
        if rva == 0:
            return None
        for vrva, span, rptr in sections:
            if vrva <= rva < vrva + span:
                off = rptr + (rva - vrva)
                if 0 <= off < len(data):
                    return off
        return None

    def read_cstr(off: int) -> str:
        end = data.find(b"\0", off)
        if end == -1:
            end = min(len(data), off + 256)
        return data[off:end].decode("ascii", errors="replace")

    def read_thunks(thunk_rva: int) -> list[str]:
        funcs: list[str] = []
        toff = rva_to_off(thunk_rva)
        if toff is None:
            return funcs
        step = 8 if is_pe64 else 4
        ord_flag = (1 << 63) if is_pe64 else (1 << 31)
        fmt = "<Q" if is_pe64 else "<I"
        while toff + step <= len(data):
            val = struct.unpack_from(fmt, data, toff)[0]
            if val == 0:
                break
            toff += step
            if val & ord_flag:
                funcs.append(f"#{val & 0xFFFF}")
            else:
                hint_off = rva_to_off(val & 0x7FFFFFFF)
                if hint_off is not None and hint_off + 2 < len(data):
                    funcs.append(read_cstr(hint_off + 2))
        return funcs

    imports: dict[str, list[str]] = {}
    if imp_rva:
        off = rva_to_off(imp_rva)
        while off is not None and off + 20 <= len(data):
            ilt, _ts, _fwd, name_rva, iat = struct.unpack_from("<IIIII", data, off)
            if not (ilt or name_rva or iat):
                break
            off += 20
            noff = rva_to_off(name_rva)
            if noff is None:
                continue
            dll = read_cstr(noff)
            funcs = read_thunks(ilt or iat)
            imports.setdefault(dll, []).extend(funcs)

    delay_imports: dict[str, list[str]] = {}
    if delay_rva:
        off = rva_to_off(delay_rva)
        while off is not None and off + 32 <= len(data):
            attrs, name_rva, _hmod, _iat, int_rva, _biat, _uiat, _ts = struct.unpack_from(
                "<IIIIIIII", data, off
            )
            if not name_rva:
                break
            off += 32
            # attrs bit 0 == 1 means RVA-based (standard PE32+); 0 means VA (legacy)
            if attrs & 1:
                noff = rva_to_off(name_rva)
                if noff is None:
                    continue
                dll = read_cstr(noff)
                funcs = read_thunks(int_rva)
                delay_imports.setdefault(dll, []).extend(funcs)

    return {
        "path": str(path),
        "machine": machine,
        "machine_name": MACHINE_NAMES.get(machine, f"0x{machine:04x}"),
        "pe64": is_pe64,
        "os_version": (maj_os, min_os),
        "subsystem_version": (maj_sub, min_sub),
        "subsystem": SUBSYSTEM_NAMES.get(subsystem, str(subsystem)),
        "imports": imports,
        "delay_imports": delay_imports,
    }


def audit_pe(
    info: dict,
    *,
    allow_ucrt: bool = False,
    allow_subsystem: bool = False,
    expected_machine: int | None = 0x8664,
) -> list[str]:
    violations: list[str] = []

    if expected_machine is not None and info["machine"] != expected_machine:
        violations.append(
            f"Architecture mismatch: expected 0x{expected_machine:04x}, got 0x{info['machine']:04x} ({info['machine_name']})"
        )

    sub_ver = info["subsystem_version"]
    if not allow_subsystem and sub_ver > (6, 1):
        violations.append(
            f"Subsystem version {sub_ver[0]}.{sub_ver[1]:02d} exceeds Windows 7 (6.01); Win7 loader will reject this binary"
        )

    def check_table(table: dict[str, list[str]], label: str) -> None:
        for dll, funcs in table.items():
            dll_low = dll.lower()
            if dll_low in DENIED_DLL_EXACT:
                violations.append(f"[{label}] Forbidden DLL: {dll} (symbols: {', '.join(funcs[:8])})")
            else:
                for prefix in DENIED_DLL_PREFIXES:
                    if dll_low.startswith(prefix):
                        if allow_ucrt and prefix in ("api-ms-win-crt-", "vcruntime140", "ucrtbase"):
                            continue
                        violations.append(
                            f"[{label}] Forbidden DLL ({prefix}*): {dll} (symbols: {', '.join(funcs[:8])})"
                        )
                        break

            for fn in funcs:
                if fn.lower() in DENIED_SYMBOLS:
                    violations.append(f"[{label}] Forbidden Win8/10+ symbol: {dll}!{fn}")

    check_table(info["imports"], "IMPORT")
    check_table(info["delay_imports"], "DELAY_IMPORT")
    return violations


def format_report(info: dict, violations: list[str]) -> str:
    lines: list[str] = []
    os_v = info["os_version"]
    sub_v = info["subsystem_version"]
    lines.append(f"=== Win7 SP1 x64 PE Audit: {info['path']} ===")
    lines.append(
        f"Machine: {info['machine_name']} | PE64: {info['pe64']} | "
        f"Subsystem: {info['subsystem']} {sub_v[0]}.{sub_v[1]:02d} | "
        f"OS Version: {os_v[0]}.{os_v[1]:02d}"
    )

    total_dlls = len(info["imports"])
    total_syms = sum(len(v) for v in info["imports"].values())
    lines.append(f"\nStandard Imports: {total_dlls} DLLs, {total_syms} symbols")
    for dll in sorted(info["imports"], key=str.lower):
        syms = sorted(set(info["imports"][dll]))
        lines.append(f"  - {dll} ({len(syms)}): {', '.join(syms)}")

    if info["delay_imports"]:
        lines.append(f"\nDelay-Load Imports: {len(info['delay_imports'])} DLLs")
        for dll in sorted(info["delay_imports"], key=str.lower):
            syms = sorted(set(info["delay_imports"][dll]))
            lines.append(f"  - {dll} ({len(syms)}): {', '.join(syms)}")

    lines.append("")
    if violations:
        lines.append(f"[FAIL] {len(violations)} Win7 compatibility violation(s) found:")
        for v in violations:
            lines.append(f"  * {v}")
    else:
        lines.append("[PASS] Zero Win8/10/11-only DLLs, symbols, or invalid subsystem versions detected.")
    return "\n".join(lines)


def main() -> int:
    ap = argparse.ArgumentParser(description="Verify Windows 7 SP1 x64 PE import compatibility")
    ap.add_argument("binary", type=Path, help="Path to PE executable or DLL")
    ap.add_argument("--report", type=Path, default=None, help="Optional path to write audit report")
    ap.add_argument("--json", action="store_true", help="Print JSON result to stdout")
    ap.add_argument(
        "--allow-ucrt",
        action="store_true",
        help="Allow api-ms-win-crt-* / vcruntime140* / ucrtbase (for non-VC-LTL local diagnostic builds)",
    )
    ap.add_argument(
        "--allow-subsystem",
        action="store_true",
        help="Do not fail on Subsystem > 6.01 (diagnostic only)",
    )
    ap.add_argument(
        "--any-arch",
        action="store_true",
        help="Skip x64 machine check",
    )
    args = ap.parse_args()

    if not args.binary.is_file():
        print(f"[ERROR] File not found: {args.binary}", file=sys.stderr)
        return 2

    info = parse_pe(args.binary)
    violations = audit_pe(
        info,
        allow_ucrt=args.allow_ucrt,
        allow_subsystem=args.allow_subsystem,
        expected_machine=None if args.any_arch else 0x8664,
    )

    report_text = format_report(info, violations)
    if args.report:
        args.report.parent.mkdir(parents=True, exist_ok=True)
        args.report.write_text(report_text + "\n", encoding="utf-8")

    if args.json:
        print(
            json.dumps(
                {
                    "ok": len(violations) == 0,
                    "violations": violations,
                    "info": info,
                },
                ensure_ascii=False,
                indent=2,
            )
        )
    else:
        print(report_text)

    return 0 if not violations else 1


if __name__ == "__main__":
    try:
        sys.stdout.reconfigure(encoding="utf-8")
    except Exception:
        pass
    raise SystemExit(main())
