#!/usr/bin/env python3
"""
Assemble Nova Lite Windows 7 SP1 x64 portable packages:
  - release/nova-lite-win7-x64-lite-{version}.zip  (nova-lite.exe + ui/ + extensions/nova-chrome/)
  - release/nova-lite-win7-x64-full-{version}.zip  (+ portable Supermium x64 under supermium/)
"""
from __future__ import annotations

import argparse
import json
import os
import shutil
import sys
import tempfile
import urllib.request
import zipfile
from pathlib import Path

from check_win7_pe import parse_pe

ROOT = Path(__file__).resolve().parent.parent


def read_version() -> str:
    pkg = ROOT / "frontend" / "package.json"
    if pkg.is_file():
        try:
            ver = json.loads(pkg.read_text(encoding="utf-8")).get("version", "").strip()
            if ver:
                return ver
        except Exception:
            pass
    cargo = ROOT / "backend" / "Cargo.toml"
    if cargo.is_file():
        for line in cargo.read_text(encoding="utf-8").splitlines():
            s = line.strip()
            if s.startswith("version ="):
                return s.split("=", 1)[1].strip().strip('"')
    return "0.1.0"


def add_tree(zf: zipfile.ZipFile, src_dir: Path, arc_prefix: str) -> int:
    count = 0
    for path in sorted(src_dir.rglob("*")):
        if not path.is_file():
            continue
        rel = path.relative_to(src_dir).as_posix()
        arc = f"{arc_prefix}/{rel}" if arc_prefix else rel
        zf.write(path, arc)
        count += 1
    return count


def validate_zip(zip_path: Path) -> None:
    with zipfile.ZipFile(zip_path, "r") as zf:
        bad = zf.testzip()
        if bad is not None:
            raise ValueError(f"ZIP CRC error on member: {bad}")


def resolve_supermium_root(extracted: Path) -> Path:
    """Locate the directory containing chrome.exe inside an extracted Supermium portable archive."""
    if (extracted / "chrome.exe").is_file():
        return extracted
    for hit in sorted(extracted.rglob("chrome.exe")):
        return hit.parent
    raise FileNotFoundError(f"No chrome.exe found under {extracted}")


def download_latest_supermium(dest_dir: Path) -> Path:
    api_url = "https://api.github.com/repos/win32ss/supermium/releases/latest"
    req = urllib.request.Request(
        api_url,
        headers={"User-Agent": "nova-lite-packager", "Accept": "application/vnd.github+json"},
    )
    token = os.environ.get("GITHUB_TOKEN", "").strip()
    if token:
        req.add_header("Authorization", f"Bearer {token}")

    with urllib.request.urlopen(req, timeout=60) as resp:
        release = json.loads(resp.read().decode("utf-8"))

    assets = release.get("assets") or []
    asset = next(
        (
            a
            for a in assets
            if a.get("name", "").lower().endswith("_64_nonsetup.zip")
            or (
                "64" in a.get("name", "").lower()
                and "nonsetup" in a.get("name", "").lower()
                and a.get("name", "").lower().endswith(".zip")
            )
        ),
        None,
    )
    if not asset:
        names = [a.get("name") for a in assets]
        raise RuntimeError(f"Could not locate Supermium x64 portable zip in release assets: {names}")

    url = asset["browser_download_url"]
    name = asset["name"]
    print(f"Downloading Supermium x64 portable: {name} ({url})")
    dest_dir.mkdir(parents=True, exist_ok=True)
    archive = dest_dir / name

    dl_req = urllib.request.Request(url, headers={"User-Agent": "nova-lite-packager"})
    with urllib.request.urlopen(dl_req, timeout=300) as resp, archive.open("wb") as out:
        shutil.copyfileobj(resp, out, length=1024 * 1024)

    extract_dir = dest_dir / "extracted"
    if extract_dir.exists():
        shutil.rmtree(extract_dir)
    extract_dir.mkdir(parents=True)
    with zipfile.ZipFile(archive, "r") as zf:
        zf.extractall(extract_dir)

    return resolve_supermium_root(extract_dir)


def build_zip(
    out_path: Path,
    exe_path: Path,
    ui_dir: Path,
    ext_dir: Path,
    supermium_dir: Path | None = None,
) -> None:
    out_path.parent.mkdir(parents=True, exist_ok=True)
    staged = out_path.with_suffix(".zip.tmp")
    if staged.exists():
        staged.unlink()

    with zipfile.ZipFile(staged, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=6) as zf:
        zf.write(exe_path, "nova-lite.exe")
        add_tree(zf, ui_dir, "ui")
        if ext_dir.is_dir():
            add_tree(zf, ext_dir, "extensions/nova-chrome")
        readme = ROOT / "README.md"
        if readme.is_file():
            zf.write(readme, "README.md")
        if supermium_dir is not None:
            sm_root = resolve_supermium_root(supermium_dir)
            add_tree(zf, sm_root, "supermium")

    validate_zip(staged)
    staged.replace(out_path)
    size_mb = out_path.stat().st_size / (1024 * 1024)
    print(f"[OK] Packaged {out_path} ({size_mb:.1f} MiB)")


def main() -> int:
    ap = argparse.ArgumentParser(description="Package Nova Lite Windows 7 SP1 x64 portable ZIPs")
    ap.add_argument(
        "--exe",
        type=Path,
        default=ROOT / "backend" / "target" / "x86_64-pc-windows-msvc" / "release" / "nova-lite.exe",
        help="Path to built nova-lite.exe",
    )
    ap.add_argument(
        "--ui-dir",
        type=Path,
        default=ROOT / "frontend" / "dist",
        help="Path to built frontend dist directory",
    )
    ap.add_argument(
        "--ext-dir",
        type=Path,
        default=ROOT / "extensions" / "nova-chrome",
        help="Path to nova-chrome extension directory",
    )
    ap.add_argument(
        "--out-dir",
        type=Path,
        default=ROOT / "release",
        help="Output directory for release ZIPs",
    )
    ap.add_argument("--version", default="", help="Override version string")
    ap.add_argument(
        "--supermium-dir",
        type=Path,
        default=None,
        help="Path to extracted portable Supermium x64 directory (produces -full ZIP)",
    )
    ap.add_argument(
        "--download-supermium",
        action="store_true",
        help="Download latest portable Supermium x64 from GitHub Releases to build -full ZIP",
    )
    args = ap.parse_args()

    if not args.exe.is_file():
        sys.exit(f"[FAIL] Executable not found: {args.exe}")
    if not (args.ui_dir / "index.html").is_file():
        sys.exit(f"[FAIL] Built frontend index.html not found under: {args.ui_dir}")

    pe_info = parse_pe(args.exe)
    if pe_info["machine"] != 0x8664:
        sys.exit(f"[FAIL] Expected x64 PE binary, got {pe_info['machine_name']}")

    version = args.version.strip() or read_version()
    lite_zip = args.out_dir / f"nova-lite-win7-x64-lite-{version}.zip"
    build_zip(lite_zip, args.exe, args.ui_dir, args.ext_dir, supermium_dir=None)

    if args.supermium_dir is not None:
        full_zip = args.out_dir / f"nova-lite-win7-x64-full-{version}.zip"
        build_zip(full_zip, args.exe, args.ui_dir, args.ext_dir, supermium_dir=args.supermium_dir)
    elif args.download_supermium:
        with tempfile.TemporaryDirectory(prefix="nova-lite-supermium-") as tmp:
            sm_root = download_latest_supermium(Path(tmp))
            full_zip = args.out_dir / f"nova-lite-win7-x64-full-{version}.zip"
            build_zip(full_zip, args.exe, args.ui_dir, args.ext_dir, supermium_dir=sm_root)

    return 0


if __name__ == "__main__":
    try:
        sys.stdout.reconfigure(encoding="utf-8")
    except Exception:
        pass
    raise SystemExit(main())
