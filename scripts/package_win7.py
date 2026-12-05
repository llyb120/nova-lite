#!/usr/bin/env python3
"""
Assemble Nova Lite Windows 7 SP1 x64 portable packages & incremental update assets:
  - release/nova-lite-win7-x64-lite-{version}.zip
      nova-lite.exe + ui/ + extensions/nova-chrome/ + runtimes/bin/rg.exe (ripgrep 14.1.0) + README.md
  - release/nova-lite-win7-x64-full-{version}.zip
      above + supermium/ (portable Supermium x64) + runtimes/node/ (Node 12.22.12 LTS x64)
            + runtimes/python/ (Python 3.8.10 x64 + pip)
  - release/nova-lite-exe.zip       (nova-lite.exe)
  - release/nova-lite-ui.zip        (ui/...)
  - release/nova-lite-ext.zip       (extensions/nova-chrome/...)
  - release/nova-lite-delta-<old8>-to-<new8>.patch  (optional binary delta via `nova-lite.exe --make-delta`)
  - release/update-manifest.json    (schemaVersion 1 incremental update manifest)

Directory layout matches `backend/src/path_env.rs::bundled_runtime_path` (`runtimes/bin`,
`runtimes/node`, `runtimes/python`, `runtimes/python/Scripts`) and `backend/src/launcher.rs` (`supermium/`).
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import stat
import struct
import subprocess
import sys
import tempfile
import urllib.request
import zipfile
from datetime import datetime, timezone
from pathlib import Path

from check_win7_pe import audit_pe, parse_pe

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_REPO = "llyb120/nova-lite"

# Final official Windows 7 SP1 x64 runtimes & tools.
# ripgrep 14.1.0 MSVC x64: last official release before Rust 1.78+ Win8+ std imports;
# static CRT (zero vcruntime140 / zero api-ms-win-crt-*, strict Win7 PE 0 violations).
RG_VERSION = "14.1.0"
RG_URL = f"https://github.com/BurntSushi/ripgrep/releases/download/{RG_VERSION}/ripgrep-{RG_VERSION}-x86_64-pc-windows-msvc.zip"
RG_ZIP_SHA256 = "fe4f75edfaa50f0d4fecbf47696b7629f3449c9c2c5a4da828753139e5a2e203"
RG_EXE_SHA256 = "1dce02aae98c0a48c2644abd1849fb90406296d4e0c95e239f95242ee8480ff8"

NODE_VERSION = "12.22.12"
NODE_URL = f"https://nodejs.org/dist/v{NODE_VERSION}/node-v{NODE_VERSION}-win-x64.zip"
NODE_SHA256 = "09639bac66d4dc4dd52179968209413ad4b7360e917dcbe8834052a4b936a087"

PYTHON_VERSION = "3.8.10"
PYTHON_URL = f"https://api.nuget.org/v3-flatcontainer/python/{PYTHON_VERSION}/python.{PYTHON_VERSION}.nupkg"
PYTHON_SHA256 = "c63a2fc8fc62612b5abd391fda99ae1d90bad42ed8a9e99b1bd81c7ffdb4fefa"


def sha256_file(path: Path) -> str:
    sha = hashlib.sha256()
    with path.open("rb") as f:
        while chunk := f.read(1024 * 1024):
            sha.update(chunk)
    return sha.hexdigest().lower()


def tree_sha256(root_dir: Path) -> str:
    """
    Deterministic directory tree SHA-256 (byte-identical to `backend/src/updater.rs::tree_sha256`):
      1. Collect all regular files recursively; POSIX relative path with `/` (no leading `./` or `/`).
      2. Sort ascending by UTF-8 byte order (`rel_path.encode("utf-8")`).
      3. Feed `rel_path_utf8 + b"\\0" + u64_be(len(file_bytes)) + file_bytes` into a single SHA-256.
      4. Return lowercase 64-char hex.
    """
    if not root_dir.is_dir():
        raise FileNotFoundError(f"Directory not found for tree_sha256: {root_dir}")
    entries: list[tuple[str, Path]] = []
    for path in root_dir.rglob("*"):
        if path.is_file():
            rel = path.relative_to(root_dir).as_posix()
            entries.append((rel, path))
    entries.sort(key=lambda item: item[0].encode("utf-8"))

    sha = hashlib.sha256()
    for rel, path in entries:
        size = path.stat().st_size
        sha.update(rel.encode("utf-8"))
        sha.update(b"\x00")
        sha.update(struct.pack(">Q", size))
        read_total = 0
        with path.open("rb") as f:
            while chunk := f.read(1024 * 1024):
                sha.update(chunk)
                read_total += len(chunk)
        if read_total != size:
            raise IOError(f"File changed while hashing: {path} ({read_total} != {size})")
    return sha.hexdigest().lower()


def detect_commit_sha() -> str:
    env_sha = (os.environ.get("NOVA_BUILD_SHA") or os.environ.get("GITHUB_SHA") or "").strip()
    if env_sha:
        return env_sha
    try:
        res = subprocess.run(
            ["git", "rev-parse", "HEAD"],
            cwd=ROOT,
            capture_output=True,
            text=True,
            timeout=10,
        )
        if res.returncode == 0 and res.stdout.strip():
            return res.stdout.strip()
    except Exception:
        pass
    return "dev"


def utc_iso8601_now() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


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


def download_verified(url: str, destination: Path, expected_sha256: str | None = None) -> None:
    if expected_sha256 and destination.is_file():
        if sha256_file(destination) == expected_sha256.lower():
            print(f"[CACHE HIT] {destination.name} (SHA-256 verified)")
            return
    destination.parent.mkdir(parents=True, exist_ok=True)
    req = urllib.request.Request(url, headers={"User-Agent": "nova-lite-packager"})
    token = os.environ.get("GITHUB_TOKEN", "").strip()
    if token and "github.com" in url:
        req.add_header("Authorization", f"Bearer {token}")

    sha = hashlib.sha256()
    try:
        with urllib.request.urlopen(req, timeout=300) as resp, destination.open("wb") as out:
            if not resp.geturl().startswith("https://"):
                raise ValueError(f"Refusing non-HTTPS redirect: {resp.geturl()}")
            total = 0
            while chunk := resp.read(1024 * 1024):
                total += len(chunk)
                if total > 512 * 1024 * 1024:
                    raise ValueError("Download exceeds 512 MiB safety cap")
                sha.update(chunk)
                out.write(chunk)
        if expected_sha256 and sha.hexdigest().lower() != expected_sha256.lower():
            raise ValueError(
                f"SHA-256 mismatch for {url}: expected {expected_sha256}, got {sha.hexdigest()}"
            )
    except Exception:
        destination.unlink(missing_ok=True)
        raise


def extract_subtree(archive: Path, prefix: str, destination: Path) -> None:
    """Safely extract only `prefix` from a ZIP/nupkg into `destination`, rejecting unsafe paths."""
    destination.mkdir(parents=True, exist_ok=False)
    seen: set[str] = set()
    total = 0
    reserved = {
        "con", "prn", "aux", "nul",
        *(f"com{i}" for i in range(1, 10)),
        *(f"lpt{i}" for i in range(1, 10)),
    }
    with zipfile.ZipFile(archive, "r") as zf:
        for member in zf.infolist():
            name = member.filename
            parts = name.rstrip("/").split("/")
            if (
                not name
                or "\\" in name
                or any(
                    not p
                    or p in (".", "..")
                    or p.endswith((".", " "))
                    or any(c in p for c in ':<>"|?*')
                    or any(ord(c) < 32 for c in p)
                    or p.split(".")[0].lower() in reserved
                    for p in parts
                )
            ):
                raise ValueError(f"Unsafe ZIP member path: {name!r}")
            mode = member.external_attr >> 16
            if stat.S_IFMT(mode) not in (0, stat.S_IFREG, stat.S_IFDIR):
                raise ValueError(f"Unsupported ZIP entry mode for {name}")
            key = name.rstrip("/").casefold()
            if key in seen:
                raise ValueError(f"Duplicate ZIP entry: {name}")
            seen.add(key)
            total += member.file_size
            if total > 1024 * 1024 * 1024:
                raise ValueError("Expanded archive exceeds 1 GiB limit")
            if not name.startswith(prefix) or member.is_dir():
                continue
            relative = name[len(prefix):]
            if not relative:
                continue
            out_path = destination / relative
            out_path.parent.mkdir(parents=True, exist_ok=True)
            with zf.open(member) as src, out_path.open("xb") as dst:
                shutil.copyfileobj(src, dst)


def prepare_python_runtime(py_dir: Path) -> None:
    """Create relocatable python3.exe and Scripts/pip*.cmd wrappers for bundled Python 3.8.10."""
    py_exe = py_dir / "python.exe"
    if not py_exe.is_file():
        raise FileNotFoundError(f"Missing python.exe in {py_dir}")
    shutil.copyfile(py_exe, py_dir / "python3.exe")

    scripts_dir = py_dir / "Scripts"
    scripts_dir.mkdir(exist_ok=True)
    for name in ("pip", "pip3", "pip3.8"):
        (scripts_dir / f"{name}.exe").unlink(missing_ok=True)
        (scripts_dir / f"{name}.cmd").write_text(
            '@echo off\r\n"%~dp0..\\python.exe" -m pip %*\r\n',
            encoding="utf-8",
        )


def validate_runtimes(runtimes_dir: Path) -> None:
    node_dir = runtimes_dir / "node"
    py_dir = runtimes_dir / "python"

    required_node = (
        "node.exe",
        "npm.cmd",
        "npx.cmd",
        "node_modules/npm/bin/npm-cli.js",
        "node_modules/npm/bin/npx-cli.js",
    )
    for rel in required_node:
        p = node_dir / rel
        if not p.is_file() or not p.stat().st_size:
            raise ValueError(f"Incomplete bundled Node runtime: missing {rel}")

    required_py = (
        "python.exe",
        "python3.exe",
        "python3.dll",
        "python38.dll",
        "vcruntime140.dll",
        "Lib/os.py",
        "Lib/site-packages/pip/__init__.py",
        "Scripts/pip.cmd",
        "Scripts/pip3.cmd",
        "Scripts/pip3.8.cmd",
    )
    for rel in required_py:
        p = py_dir / rel
        if not p.is_file() or not p.stat().st_size:
            raise ValueError(f"Incomplete bundled Python runtime: missing {rel}")

    # Verify x64 architecture & Win7 SP1 PE compatibility (UCRT allowed; zero Win8+ symbols / subsys <= 6.01)
    key_binaries = [
        node_dir / "node.exe",
        py_dir / "python.exe",
        py_dir / "python3.exe",
        py_dir / "python38.dll",
        py_dir / "python3.dll",
        py_dir / "vcruntime140.dll",
    ]
    if (py_dir / "vcruntime140_1.dll").is_file():
        key_binaries.append(py_dir / "vcruntime140_1.dll")
    for bin_path in key_binaries:
        info = parse_pe(bin_path)
        viols = audit_pe(info, allow_ucrt=True, expected_machine=0x8664)
        if viols:
            raise ValueError(f"Bundled runtime {bin_path.name} failed Win7 PE check: {viols}")


def smoke_test_runtimes(runtimes_dir: Path) -> None:
    if os.name != "nt":
        print("[SKIP] Runtime smoke test requires Windows host")
        return

    # Copy/run from a path containing spaces to verify relocatability of .cmd wrappers.
    with tempfile.TemporaryDirectory(prefix="nova-rt-smoke-") as tmp:
        relocated = Path(tmp) / "portable check" / "runtimes"
        shutil.copytree(runtimes_dir, relocated)
        node_dir = relocated / "node"
        py_dir = relocated / "python"
        env = {
            k: v
            for k, v in os.environ.items()
            if not k.upper().startswith(("PYTHON", "PIP_")) and k.upper() != "PATH"
        }
        env["PATH"] = os.pathsep.join(
            (str(node_dir), str(py_dir / "Scripts"), str(py_dir), os.environ.get("PATH", ""))
        )
        # Match backend/src/path_env.rs defaults to confirm no ._pth isolation blocks UTF-8 mode.
        env["PYTHONIOENCODING"] = "utf-8"
        env["PYTHONUTF8"] = "1"
        commands = [
            [str(node_dir / "node.exe"), "--version"],
            ["cmd.exe", "/d", "/c", "npm.cmd", "--version"],
            ["cmd.exe", "/d", "/c", "npx.cmd", "--version"],
            [str(py_dir / "python.exe"), "-I", "--version"],
            [str(py_dir / "python3.exe"), "-I", "--version"],
            [
                str(py_dir / "python.exe"),
                "-c",
                "import sys; assert sys.flags.utf8_mode == 1, sys.flags; print('UTF8-OK:你好Win7')",
            ],
            [str(py_dir / "python.exe"), "-I", "-m", "pip", "--version"],
            ["cmd.exe", "/d", "/c", "pip.cmd", "--version"],
            ["cmd.exe", "/d", "/c", "pip3.cmd", "--version"],
        ]
        for cmd in commands:
            res = subprocess.run(
                cmd,
                cwd=relocated.parent,
                env=env,
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=120,
            )
            if res.returncode != 0:
                raise RuntimeError(
                    f"Bundled runtime smoke test failed: {cmd}\nSTDOUT: {res.stdout}\nSTDERR: {res.stderr}"
                )
            print(f"[SMOKE OK] {' '.join(cmd)} -> {res.stdout.strip()}")


def download_win7_runtimes(work_dir: Path) -> Path:
    runtimes_dir = work_dir / "runtimes"
    runtimes_dir.mkdir(parents=True, exist_ok=True)

    node_archive = work_dir / f"node-v{NODE_VERSION}-win-x64.zip"
    print(f"Downloading Win7 x64 Node.js v{NODE_VERSION}: {NODE_URL}")
    download_verified(NODE_URL, node_archive, NODE_SHA256)
    extract_subtree(node_archive, f"node-v{NODE_VERSION}-win-x64/", runtimes_dir / "node")

    py_archive = work_dir / f"python.{PYTHON_VERSION}.nupkg"
    print(f"Downloading Win7 x64 Python {PYTHON_VERSION} (PSF NuGet): {PYTHON_URL}")
    download_verified(PYTHON_URL, py_archive, PYTHON_SHA256)
    extract_subtree(py_archive, "tools/", runtimes_dir / "python")
    prepare_python_runtime(runtimes_dir / "python")

    validate_runtimes(runtimes_dir)
    smoke_test_runtimes(runtimes_dir)
    return runtimes_dir


def validate_rg_exe(rg_exe: Path, *, expected_sha256: str | None = None) -> None:
    if not rg_exe.is_file() or not rg_exe.stat().st_size:
        raise ValueError(f"Bundled rg.exe missing or empty: {rg_exe}")
    if expected_sha256 is not None:
        actual = sha256_file(rg_exe)
        if actual != expected_sha256.lower():
            raise ValueError(
                f"SHA-256 mismatch for {rg_exe.name}: expected {expected_sha256}, got {actual}"
            )
    # Strict Win7 SP1 x64 gate (allow_ucrt=False): static CRT, zero UCRT, zero Win8+ symbols, subsys <= 6.01.
    info = parse_pe(rg_exe)
    viols = audit_pe(info, allow_ucrt=False, expected_machine=0x8664)
    if viols:
        raise ValueError(f"Bundled {rg_exe.name} failed strict Win7 PE check: {viols}")

    if os.name != "nt":
        print("[SKIP] rg.exe smoke test requires Windows host")
        return

    with tempfile.TemporaryDirectory(prefix="nova-rg-smoke-") as tmp:
        relocated = Path(tmp) / "portable check" / "runtimes" / "bin" / "rg.exe"
        relocated.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(rg_exe, relocated)
        res = subprocess.run(
            [str(relocated), "--version"],
            cwd=relocated.parent,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=30,
        )
        if res.returncode != 0 or "ripgrep" not in res.stdout.lower():
            raise RuntimeError(
                f"Bundled rg.exe smoke test failed: rc={res.returncode}\nSTDOUT: {res.stdout}\nSTDERR: {res.stderr}"
            )
        first_line = res.stdout.strip().splitlines()[0]
        print(f"[SMOKE OK] {relocated} --version -> {first_line}")


def download_win7_rg(work_dir: Path, *, cache_dir: Path | None = None) -> Path:
    archive_dir = cache_dir if cache_dir is not None else work_dir
    archive = archive_dir / f"ripgrep-{RG_VERSION}-x86_64-pc-windows-msvc.zip"
    print(f"Downloading Win7 x64 ripgrep {RG_VERSION}: {RG_URL}")
    download_verified(RG_URL, archive, RG_ZIP_SHA256)
    extract_dir = work_dir / f"ripgrep-{RG_VERSION}"
    extract_subtree(archive, f"ripgrep-{RG_VERSION}-x86_64-pc-windows-msvc/", extract_dir)
    rg_exe = extract_dir / "rg.exe"
    validate_rg_exe(rg_exe, expected_sha256=RG_EXE_SHA256)
    return rg_exe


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


def validate_zip(
    zip_path: Path,
    *,
    expect_rg: bool = False,
    expect_runtimes: bool = False,
) -> None:
    with zipfile.ZipFile(zip_path, "r") as zf:
        bad = zf.testzip()
        if bad is not None:
            raise ValueError(f"ZIP CRC error on member: {bad}")
        names = set(zf.namelist())
        for req in ("nova-lite.exe", "ui/index.html"):
            if req not in names:
                raise ValueError(f"ZIP {zip_path.name} missing required entry: {req}")
        if expect_rg and "runtimes/bin/rg.exe" not in names:
            raise ValueError(f"ZIP {zip_path.name} missing required entry: runtimes/bin/rg.exe")
        if expect_runtimes:
            for req in (
                "runtimes/node/node.exe",
                "runtimes/python/python.exe",
                "runtimes/python/Scripts/pip.cmd",
            ):
                if req not in names:
                    raise ValueError(f"ZIP {zip_path.name} missing required runtime entry: {req}")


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
    download_verified(url, archive, expected_sha256=None)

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
    *,
    supermium_dir: Path | None = None,
    runtimes_dir: Path | None = None,
    rg_exe: Path | None = None,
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
        if runtimes_dir is not None:
            add_tree(zf, runtimes_dir, "runtimes")
        if rg_exe is not None and "runtimes/bin/rg.exe" not in set(zf.namelist()):
            zf.write(rg_exe, "runtimes/bin/rg.exe")

    validate_zip(
        staged,
        expect_rg=rg_exe is not None,
        expect_runtimes=runtimes_dir is not None,
    )
    staged.replace(out_path)
    size_mb = out_path.stat().st_size / (1024 * 1024)
    print(f"[OK] Packaged {out_path} ({size_mb:.1f} MiB)")


def release_asset_url(repo: str, release_tag: str, asset_name: str) -> str:
    return f"https://github.com/{repo}/releases/download/{release_tag}/{asset_name}"


def write_single_zip(out_path: Path, writer_fn, required_members: tuple[str, ...]) -> int:
    out_path.parent.mkdir(parents=True, exist_ok=True)
    staged = out_path.with_suffix(".zip.tmp")
    if staged.exists():
        staged.unlink()
    with zipfile.ZipFile(staged, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=6) as zf:
        writer_fn(zf)
    with zipfile.ZipFile(staged, "r") as zf:
        bad = zf.testzip()
        if bad is not None:
            raise ValueError(f"ZIP CRC error on member {bad} in {out_path.name}")
        names = set(zf.namelist())
        for req in required_members:
            if req not in names:
                raise ValueError(f"Component ZIP {out_path.name} missing required entry: {req}")
    staged.replace(out_path)
    size = out_path.stat().st_size
    print(f"[OK] Component {out_path} ({size / (1024 * 1024):.2f} MiB)")
    return size


def build_incremental_assets(
    out_dir: Path,
    exe_path: Path,
    ui_dir: Path,
    ext_dir: Path,
    *,
    version: str,
    commit_sha: str,
    release_tag: str,
    repo: str,
    release_notes: str,
    published_at: str,
    prev_exes: list[Path],
) -> Path:
    if not (ext_dir / "manifest.json").is_file():
        raise FileNotFoundError(f"Missing extension manifest.json under: {ext_dir}")

    exe_asset = "nova-lite-exe.zip"
    ui_asset = "nova-lite-ui.zip"
    ext_asset = "nova-lite-ext.zip"

    exe_zip_size = write_single_zip(
        out_dir / exe_asset,
        lambda zf: zf.write(exe_path, "nova-lite.exe"),
        ("nova-lite.exe",),
    )
    ui_zip_size = write_single_zip(
        out_dir / ui_asset,
        lambda zf: add_tree(zf, ui_dir, "ui"),
        ("ui/index.html",),
    )
    ext_zip_size = write_single_zip(
        out_dir / ext_asset,
        lambda zf: add_tree(zf, ext_dir, "extensions/nova-chrome"),
        ("extensions/nova-chrome/manifest.json",),
    )

    exe_sha = sha256_file(exe_path)
    ui_sha = tree_sha256(ui_dir)
    ext_sha = tree_sha256(ext_dir)

    deltas: list[dict[str, object]] = []
    seen_prev: set[str] = set()
    for prev_path in prev_exes:
        if not prev_path.is_file():
            print(f"[DELTA SKIP] Previous exe not found: {prev_path}")
            continue
        prev_sha = sha256_file(prev_path)
        if prev_sha == exe_sha:
            print(f"[DELTA SKIP] Previous exe SHA-256 equals current exe ({exe_sha[:8]})")
            continue
        if prev_sha in seen_prev:
            continue
        seen_prev.add(prev_sha)

        patch_asset = f"nova-lite-delta-{prev_sha[:8]}-to-{exe_sha[:8]}.patch"
        patch_path = out_dir / patch_asset
        staged_patch = patch_path.with_suffix(".patch.tmp")
        staged_patch.unlink(missing_ok=True)
        cmd = [str(exe_path), "--make-delta", str(prev_path), str(exe_path), str(staged_patch)]
        print(f"Generating binary delta: {patch_asset}")
        res = subprocess.run(
            cmd,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=300,
        )
        if res.returncode != 0 or not staged_patch.is_file() or not staged_patch.stat().st_size:
            staged_patch.unlink(missing_ok=True)
            raise RuntimeError(
                f"Failed to generate binary delta via {cmd} (rc={res.returncode})\n"
                f"STDOUT: {res.stdout}\nSTDERR: {res.stderr}"
            )
        staged_patch.replace(patch_path)
        patch_size = patch_path.stat().st_size
        patch_sha = sha256_file(patch_path)
        ratio = (patch_size / exe_zip_size * 100.0) if exe_zip_size else 0.0
        print(
            f"[OK] Delta {patch_path} ({patch_size / (1024 * 1024):.2f} MiB, "
            f"{ratio:.1f}% of {exe_asset})"
        )
        deltas.append(
            {
                "component": "exe",
                "fromSha256": prev_sha,
                "toSha256": exe_sha,
                "patchSha256": patch_sha,
                "size": patch_size,
                "asset": patch_asset,
                "url": release_asset_url(repo, release_tag, patch_asset),
            }
        )

    short_sha = commit_sha[:7] if commit_sha and commit_sha != "dev" else "dev"
    build_id = f"{version}+{short_sha}"
    manifest = {
        "schemaVersion": 1,
        "version": version,
        "buildId": build_id,
        "commitSha": commit_sha,
        "publishedAt": published_at,
        "releaseTag": release_tag,
        "releaseNotes": release_notes,
        "components": {
            "exe": {
                "sha256": exe_sha,
                "size": exe_zip_size,
                "asset": exe_asset,
                "url": release_asset_url(repo, release_tag, exe_asset),
            },
            "ui": {
                "sha256": ui_sha,
                "size": ui_zip_size,
                "asset": ui_asset,
                "url": release_asset_url(repo, release_tag, ui_asset),
            },
            "ext": {
                "sha256": ext_sha,
                "size": ext_zip_size,
                "asset": ext_asset,
                "url": release_asset_url(repo, release_tag, ext_asset),
            },
        },
        "deltas": deltas,
    }

    manifest_path = out_dir / "update-manifest.json"
    manifest_path.write_text(
        json.dumps(manifest, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
    )
    print(f"[OK] Manifest {manifest_path} (buildId={build_id}, deltas={len(deltas)})")
    return manifest_path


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
        "--prev-exe",
        type=Path,
        action="append",
        default=[],
        help="Path to previous nova-lite.exe for generating binary delta patch (repeatable)",
    )
    ap.add_argument(
        "--release-tag",
        default="latest",
        help="Target GitHub Release tag embedded in update-manifest.json asset URLs (default: latest)",
    )
    ap.add_argument(
        "--commit-sha",
        default="",
        help="Git commit SHA embedded in update-manifest.json (defaults to GITHUB_SHA or git rev-parse HEAD)",
    )
    ap.add_argument(
        "--repo",
        default=DEFAULT_REPO,
        help=f"GitHub owner/repo embedded in update-manifest.json URLs (default: {DEFAULT_REPO})",
    )
    ap.add_argument(
        "--release-notes",
        default="",
        help="Optional release notes string embedded in update-manifest.json",
    )
    ap.add_argument(
        "--published-at",
        default="",
        help="Optional ISO-8601 UTC timestamp embedded in update-manifest.json (default: now)",
    )
    ap.add_argument(
        "--rg-exe",
        type=Path,
        default=None,
        help="Path to pre-staged Win7 x64 rg.exe (included as runtimes/bin/rg.exe in -lite and -full ZIPs)",
    )
    ap.add_argument(
        "--download-rg",
        action="store_true",
        help=f"Download & verify official Win7 x64 ripgrep {RG_VERSION} MSVC for -lite and -full ZIPs (default unless --no-rg or --rg-exe)",
    )
    ap.add_argument(
        "--no-rg",
        action="store_true",
        help="Omit runtimes/bin/rg.exe from packaged ZIPs",
    )
    ap.add_argument(
        "--supermium-dir",
        type=Path,
        default=None,
        help="Path to extracted portable Supermium x64 directory (included in -full ZIP)",
    )
    ap.add_argument(
        "--download-supermium",
        action="store_true",
        help="Download latest portable Supermium x64 from GitHub Releases for -full ZIP",
    )
    ap.add_argument(
        "--runtimes-dir",
        type=Path,
        default=None,
        help="Path to pre-staged runtimes/ directory containing node/ and python/ (included in -full ZIP)",
    )
    ap.add_argument(
        "--download-runtimes",
        action="store_true",
        help=f"Download & verify Win7 x64 Node.js {NODE_VERSION} + Python {PYTHON_VERSION} for -full ZIP",
    )
    ap.add_argument(
        "--cache-dir",
        type=Path,
        default=None,
        help="Optional local cache directory for SHA-256 verified downloads (e.g., ripgrep ZIP)",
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
    commit_sha = args.commit_sha.strip() or detect_commit_sha()
    release_tag = args.release_tag.strip() or "latest"
    repo = args.repo.strip() or DEFAULT_REPO
    published_at = args.published_at.strip() or utc_iso8601_now()

    want_full = (
        args.supermium_dir is not None
        or args.download_supermium
        or args.runtimes_dir is not None
        or args.download_runtimes
    )

    with tempfile.TemporaryDirectory(prefix="nova-lite-pkg-") as tmp:
        work = Path(tmp)
        rg_exe: Path | None = None
        if args.no_rg:
            rg_exe = None
        elif args.rg_exe is not None:
            validate_rg_exe(args.rg_exe)
            rg_exe = args.rg_exe
        else:
            # Default (and explicit --download-rg): include official Win7 x64 ripgrep 14.1.0 in both -lite and -full.
            rg_exe = download_win7_rg(work / "rg", cache_dir=args.cache_dir)

        lite_zip = args.out_dir / f"nova-lite-win7-x64-lite-{version}.zip"
        build_zip(lite_zip, args.exe, args.ui_dir, args.ext_dir, rg_exe=rg_exe)

        if want_full:
            sm_root: Path | None = None
            if args.supermium_dir is not None:
                sm_root = resolve_supermium_root(args.supermium_dir)
            elif args.download_supermium:
                sm_root = download_latest_supermium(work / "supermium")

            rt_dir: Path | None = None
            if args.runtimes_dir is not None:
                validate_runtimes(args.runtimes_dir)
                smoke_test_runtimes(args.runtimes_dir)
                rt_dir = args.runtimes_dir
            elif args.download_runtimes:
                rt_dir = download_win7_runtimes(work / "rt")

            full_zip = args.out_dir / f"nova-lite-win7-x64-full-{version}.zip"
            build_zip(
                full_zip,
                args.exe,
                args.ui_dir,
                args.ext_dir,
                supermium_dir=sm_root,
                runtimes_dir=rt_dir,
                rg_exe=rg_exe,
            )

        build_incremental_assets(
            args.out_dir,
            args.exe,
            args.ui_dir,
            args.ext_dir,
            version=version,
            commit_sha=commit_sha,
            release_tag=release_tag,
            repo=repo,
            release_notes=args.release_notes,
            published_at=published_at,
            prev_exes=args.prev_exe,
        )

    return 0


if __name__ == "__main__":
    try:
        sys.stdout.reconfigure(encoding="utf-8")
    except Exception:
        pass
    raise SystemExit(main())
