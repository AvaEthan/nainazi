#!/usr/bin/env python3
"""Best-effort Nova incremental patches (schema 2 / O2PATCH2) for Android prereleases.

Uses the repository's own portable residual patch codec (tools/release/updates/patch.py)
so the in-app updater's existing Rust decoder can apply patches without any client change.
Unlike APK schema 4, schema 2 diffs the compressed APK container directly and never
re-compresses entries with zlib level 6, avoiding Flutter/AGP level-1 DEFLATE mismatches.

Every published patch is verified by reconstructing the target APK and comparing SHA-256.
Any base download, hash or reconstruction failure skips only that base; failure of all
bases produces no manifest, leaving the full APK update untouched.
"""
from __future__ import annotations

import argparse
import hashlib
import io
import json
import os
import re
from pathlib import Path
import platform
import shutil
import sys
import tempfile
import urllib.error
import urllib.request
import zipfile

BUILD_SCRIPTS = Path(__file__).resolve().parent
ROOT = BUILD_SCRIPTS.parents[1]
sys.path.insert(0, str(BUILD_SCRIPTS))

APK_PREFIX = "operit2-app-android-arm64-v8a-"
DIST_DIR = ROOT / "tools/release/dist"

# Pinned HDiffPatch generator (same release and digests as tools/release/updates/hdiff.py).
HDIFF_VERSION = "v5.1.3"
HDIFF_BINARIES = {
    "x86_64": ("linux64", "628963bf2ee9108a97260fa5eef44acd9ec94369b76090a957c9182b3abbb558"),
    "amd64": ("linux64", "628963bf2ee9108a97260fa5eef44acd9ec94369b76090a957c9182b3abbb558"),
    "aarch64": ("linux_arm64", "03e404e16d06479deaba645a09ed5c06636778b083b82bc7fc932ba34425430b"),
    "arm64": ("linux_arm64", "03e404e16d06479deaba645a09ed5c06636778b083b82bc7fc932ba34425430b"),
}


def _api_headers(token: str | None) -> dict:
    headers = {"User-Agent": "nova-incremental-ci", "Accept": "application/vnd.github+json"}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    return headers


def version_key(version: str) -> tuple:
    """SemVer precedence key matching Rust parseVersion/compareParsedVersions."""
    s = version.strip().lstrip("v").split("+", 1)[0]
    core, _, pre = s.partition("-")
    parts = core.split(".")
    major, minor, patch = (int(p) for p in parts[:3])
    if not pre:
        return (major, minor, patch, True, ())
    ids = tuple((0, int(part)) if part.isdecimal() else (1, part) for part in pre.split("."))
    return (major, minor, patch, False, ids)


def select_bases(releases: list[dict], tag_version: str, count: int = 2) -> list[dict]:
    """Select newest strictly older non-draft prerelease APKs with GitHub SHA-256 digests."""
    target_key = version_key(tag_version)
    target_is_prerelease = not target_key[3]
    candidates = []
    seen_sha = set()
    for rel in releases:
        tag = rel.get("tag_name") or ""
        if rel.get("draft") or not tag.startswith("v"):
            continue
        ver = tag[1:]
        try:
            key = version_key(ver)
        except (ValueError, IndexError):
            continue
        if key >= target_key or (not key[3]) != target_is_prerelease:
            continue
        expected_name = f"{APK_PREFIX}{ver}.apk"
        for asset in rel.get("assets") or []:
            digest = asset.get("digest") or ""
            m = re.fullmatch(r"sha256:([0-9a-f]{64})", digest)
            if asset.get("name") == expected_name and m and m.group(1) not in seen_sha:
                seen_sha.add(m.group(1))
                candidates.append({
                    "version": ver,
                    "name": expected_name,
                    "url": asset["browser_download_url"],
                    "size": int(asset["size"]),
                    "sha256": m.group(1),
                })
                break
    candidates.sort(key=lambda item: version_key(item["version"]), reverse=True)
    return candidates[:count]


def fetch_releases(repo: str, token: str | None, limit: int = 60) -> list[dict]:
    url = f"https://api.github.com/repos/{repo}/releases?per_page={min(limit, 100)}"
    req = urllib.request.Request(url, headers=_api_headers(token))
    with urllib.request.urlopen(req, timeout=30) as resp:
        return json.loads(resp.read().decode("utf-8"))


def download_file(url: str, dest: Path, expected_sha256: str, expected_size: int, token: str | None = None) -> None:
    headers = {"User-Agent": "nova-incremental-ci"}
    if token and url.startswith("https://api.github.com/"):
        headers["Authorization"] = f"Bearer {token}"
        headers["Accept"] = "application/octet-stream"
    req = urllib.request.Request(url, headers=headers)
    digest = hashlib.sha256()
    total = 0
    tmp = dest.with_suffix(dest.suffix + ".part")
    with urllib.request.urlopen(req, timeout=180) as resp, tmp.open("wb") as out:
        while True:
            block = resp.read(1024 * 1024)
            if not block:
                break
            digest.update(block)
            total += len(block)
            out.write(block)
    if total != expected_size or digest.hexdigest() != expected_sha256:
        tmp.unlink(missing_ok=True)
        raise ValueError(f"Base package digest/size mismatch for {url}")
    tmp.replace(dest)


def provision_hdiff() -> Path:
    machine = platform.machine().lower()
    variant, expected_digest = HDIFF_BINARIES[machine]
    cache_dir = ROOT / "tools/release/work/nova-hdiff" / variant
    cache_dir.mkdir(parents=True, exist_ok=True)
    archive = cache_dir / f"hdiffpatch_{HDIFF_VERSION}_bin_{variant}.zip"
    if archive.exists() and hashlib.sha256(archive.read_bytes()).hexdigest() == expected_digest:
        data = archive.read_bytes()
    else:
        url = (f"https://github.com/sisong/HDiffPatch/releases/download/"
               f"{HDIFF_VERSION}/hdiffpatch_{HDIFF_VERSION}_bin_{variant}.zip")
        req = urllib.request.Request(url, headers={"User-Agent": "nova-incremental-ci"})
        with urllib.request.urlopen(req, timeout=60) as resp:
            data = resp.read()
        if hashlib.sha256(data).hexdigest() != expected_digest:
            raise ValueError("HDiffPatch archive SHA-256 mismatch")
        archive.write_bytes(data)
    zf = zipfile.ZipFile(io.BytesIO(data))
    member = next(n for n in zf.namelist() if Path(n).name == "hdiffz")
    out_dir = ROOT / "tools/release/work/nova-hdiff"
    out_dir.mkdir(parents=True, exist_ok=True)
    binary = out_dir / "hdiffz"
    binary.write_bytes(zf.read(member))
    binary.chmod(0o755)
    return binary


def build_patches(dist: Path, tag_version: str, bases: list[dict], download,
                 build_fn=None, apply_fn=None) -> Path | None:
    """Build and self-verify patches; return manifest path or None if no usable base."""
    lazy = build_fn is None or apply_fn is None

    def ensure_codec():
        nonlocal build_fn, apply_fn
        if build_fn is not None and apply_fn is not None:
            return
        updates_dir = ROOT / "tools/release/updates"
        if str(updates_dir) not in sys.path:
            sys.path.insert(0, str(updates_dir))
        import patch as codec
        hdiff_bin = provision_hdiff()
        codec.executable = lambda: hdiff_bin  # type: ignore[attr-defined]
        build_fn = codec.build_binary
        apply_fn = codec.apply

    target_name = f"{APK_PREFIX}{tag_version}.apk"
    target_path = dist / target_name
    if not target_path.is_file():
        raise FileNotFoundError(f"Target APK not found: {target_path}")
    target_sha = hashlib.sha256(target_path.read_bytes()).hexdigest()
    target_size = target_path.stat().st_size
    manifest = {
        "schema": 2,
        "version": tag_version,
        "assetName": target_name,
        "sha256": target_sha,
        "size": target_size,
        "patches": [],
    }

    # Remove any pre-existing incremental artifacts in dist so stale unverified files never linger.
    for stale in list(dist.glob(f"{target_name}.from-*.patch.gz")) + list(dist.glob(f"{target_name}.update.json")):
        stale.unlink(missing_ok=True)

    verified_patch_names = set()
    with tempfile.TemporaryDirectory(prefix="nova-delta-") as work:
        work_dir = Path(work)
        for base in bases:
            base_path = work_dir / f"base-{base['sha256'][:12]}.apk"
            patch_path = dist / f"{target_name}.from-{base['sha256']}.patch.gz"
            try:
                download(base["url"], base_path, base["sha256"], base["size"])
                patch_path.unlink(missing_ok=True)
                ensure_codec()
                info = build_fn(base_path, target_path, patch_path)
                if info["size"] >= target_size or info["targetSha256"] != target_sha:
                    patch_path.unlink(missing_ok=True)
                    continue
                verify_path = work_dir / f"verify-{base['sha256'][:12]}.apk"
                apply_fn(base_path, patch_path, verify_path)
                rebuilt_sha = hashlib.sha256(verify_path.read_bytes()).hexdigest()
                verify_path.unlink(missing_ok=True)
                if rebuilt_sha != target_sha or info["sha256"] != hashlib.sha256(patch_path.read_bytes()).hexdigest():
                    raise ValueError(f"Reconstructed SHA mismatch for base {base['version']}")
                manifest["patches"].append({
                    "baseVersion": base["version"],
                    "baseSha256": base["sha256"],
                    "baseSize": info["baseSize"],
                    "assetName": patch_path.name,
                    "sha256": info["sha256"],
                    "size": info["size"],
                })
                verified_patch_names.add(patch_path.name)
                print(f"[incremental] verified {base['version']} -> {tag_version}: "
                      f"{info['size'] / 1048576:.2f} MiB", flush=True)
            except Exception as exc:  # best effort per base; full APK always remains
                patch_path.unlink(missing_ok=True)
                verified_patch_names.discard(patch_path.name)
                print(f"[incremental] skipping base {base['version']}: {exc}", flush=True)

    if not manifest["patches"]:
        return None
    manifest_path = dist / f"{target_name}.update.json"
    manifest_path.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    return manifest_path


def upload_manifest_and_referenced(dist: Path, repo: str, tag: str, token: str,
                                   upload=None) -> None:
    """Publish referenced patches first, then the manifest index LAST (commit point).

    Any patch failure raises before the manifest upload call, so a manifest never
    references missing or half-uploaded patch assets on the Release.
    """
    available_apks = {p.name for p in dist.glob(f"{APK_PREFIX}*.apk")}
    selected_manifests: list[Path] = []
    selected_all: list[Path] = []
    for mp in sorted(dist.glob("*.update.json")):
        data = json.loads(mp.read_text(encoding="utf-8"))
        asset_name = data.get("assetName")
        if (mp.name != f"{asset_name}.update.json") or asset_name not in available_apks:
            continue
        referenced: list[Path] = []
        valid = True
        for entry in data.get("patches", []):
            pf = dist / entry["assetName"]
            if not pf.is_file() or hashlib.sha256(pf.read_bytes()).hexdigest() != entry["sha256"]:
                print(f"[incremental] refusing manifest {mp.name}: patch missing or hash mismatch {entry['assetName']}", flush=True)
                valid = False
                break
            referenced.append(pf)
        if valid and referenced:
            selected_manifests.append(mp)
            selected_all.extend(referenced)
            selected_all.append(mp)  # manifest LAST

    keep = {p.name for p in selected_all}
    for pf in dist.glob(f"{APK_PREFIX}*.patch.gz"):
        if pf.name not in keep:
            pf.unlink(missing_ok=True)

    # Upload patches for all manifests first, then manifests; abort manifest upload on any failure.
    manifest_set = set(selected_manifests)
    patch_files = [p for p in selected_all if p not in manifest_set]
    manifest_files = [p for p in selected_all if p in manifest_set]
    if patch_files:
        upload_assets(repo, tag, token, patch_files, upload=upload)
    for mp in manifest_files:
        upload_assets(repo, tag, token, [mp], upload=upload)


def upload_assets(repo: str, tag: str, token: str, paths: list[Path], upload=None) -> None:
    """Upload assets to an existing release; deletes same-name assets first if present."""
    def default_upload(repo_name: str, tag_name: str, auth: str, file_path: Path):
        headers = _api_headers(auth)
        rel_req = urllib.request.Request(
            f"https://api.github.com/repos/{repo_name}/releases/tags/{tag_name}", headers=headers)
        with urllib.request.urlopen(rel_req, timeout=30) as resp:
            release_id = json.loads(resp.read().decode("utf-8"))["id"]
        assets_req = urllib.request.Request(
            f"https://api.github.com/repos/{repo_name}/releases/{release_id}/assets?per_page=100", headers=headers)
        with urllib.request.urlopen(assets_req, timeout=30) as resp:
            for existing in json.loads(resp.read().decode("utf-8")):
                if existing["name"] == file_path.name:
                    del_req = urllib.request.Request(
                        f"https://api.github.com/repos/{repo_name}/releases/assets/{existing['id']}",
                        headers=headers, method="DELETE")
                    urllib.request.urlopen(del_req, timeout=30).read()
        data = file_path.read_bytes()
        up_headers = dict(headers)
        up_headers["Content-Type"] = "application/octet-stream"
        up_url = f"https://uploads.github.com/repos/{repo_name}/releases/{release_id}/assets?name={file_path.name}"
        up_req = urllib.request.Request(up_url, data=data, headers=up_headers, method="POST")
        urllib.request.urlopen(up_req, timeout=600).read()

    for path in paths:
        (upload or default_upload)(repo, tag, token, path)
        print(f"[incremental] uploaded {path.name}", flush=True)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    b = sub.add_parser("build")
    b.add_argument("--tag-version", required=True)
    b.add_argument("--base-count", type=int, default=2)
    b.add_argument("--repo", default=os.environ.get("GITHUB_REPOSITORY", "AvaEthan/nainazi"))
    b.add_argument("--dist", type=Path, default=DIST_DIR)
    u = sub.add_parser("upload")
    u.add_argument("--tag", required=True)
    u.add_argument("--repo", default=os.environ.get("GITHUB_REPOSITORY", "AvaEthan/nainazi"))
    u.add_argument("--dist", type=Path, default=DIST_DIR)
    args = parser.parse_args()

    token = os.environ.get("GITHUB_TOKEN") or os.environ.get("GH_TOKEN")
    if args.command == "build":
        releases = fetch_releases(args.repo, token)
        bases = select_bases(releases, args.tag_version, count=args.base_count)
        print(f"[incremental] candidate bases: {[b['version'] for b in bases]}", flush=True)
        if not bases:
            return 0
        manifest_path = build_patches(
            dist=args.dist, tag_version=args.tag_version, bases=bases,
            download=lambda url, dest, sha, size: download_file(url, dest, sha, size, token),
        )
        if manifest_path is None:
            print("[incremental] no verified patch produced; full APK update remains available")
        return 0

    if list(args.dist.glob("*.update.json")):
        if not token:
            raise SystemExit("GITHUB_TOKEN is required to upload incremental assets")
        upload_manifest_and_referenced(args.dist, args.repo, args.tag, token)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
