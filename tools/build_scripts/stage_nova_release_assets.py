#!/usr/bin/env python3
"""Rename Nova dist assets to the full per-run tag version the updater expects.

The in-app updater derives the expected asset name from the release tag
(GithubReleaseUtil::assetNameForVersion), so the APK, SHA256SUMS and
nova-provenance.json must all carry the same full per-run version.
"""
from __future__ import annotations

import argparse
import json
import os

from common import DIST_DIR
from release_artifacts import release_version


def tag_version(release: str, build_number: int, run_number: int) -> str:
    """Per-run tag version that the updater's semver parser accepts.

    Preview versions already carry a prerelease segment, so the build marker
    extends it with '.' (2.0.0-rc.2 -> 2.0.0-rc.2.b2087.13). Stable versions
    gain a single '-' prerelease segment (2.0.0 -> 2.0.0-b2087.13). Both forms
    keep exactly one '-' and no '+', matching parseVersion in core.
    """
    separator = "." if "-" in release else "-"
    version = f"{release}{separator}b{build_number}.{run_number}"
    if version.count("-") > 1 or "+" in version:
        raise ValueError(f"Per-run tag version is not parseable by the updater: {version}")
    return version


def stage(build_number: int, run_number: int) -> str:
    version = tag_version(release_version(), build_number, run_number)
    apks = list(DIST_DIR.glob("operit2-app-android-arm64-v8a-*.apk"))
    if len(apks) != 1:
        raise ValueError("Nova staging requires exactly one versioned APK")
    apk = apks[0]
    target = DIST_DIR / f"operit2-app-android-arm64-v8a-{version}.apk"
    sums_path = DIST_DIR / "SHA256SUMS"
    sums = sums_path.read_text(encoding="utf-8")
    if apk.name not in sums:
        raise ValueError("SHA256SUMS does not reference the staged APK")
    provenance_path = DIST_DIR / "nova-provenance.json"
    provenance = json.loads(provenance_path.read_text(encoding="utf-8"))
    if provenance.get("apk") != apk.name:
        raise ValueError("nova-provenance.json does not reference the staged APK")
    if apk != target:
        apk.rename(target)
    sums_path.write_text(sums.replace(apk.name, target.name), encoding="utf-8")
    provenance["apk"] = target.name
    provenance_path.write_text(json.dumps(provenance, indent=2) + "\n", encoding="utf-8")
    return version


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--build-number", required=True, type=int)
    parser.add_argument("--run-number", required=True, type=int)
    args = parser.parse_args()
    version = stage(args.build_number, args.run_number)
    output = os.environ.get("GITHUB_OUTPUT")
    if output:
        with open(output, "a", encoding="utf-8") as handle:
            handle.write(f"tag_version={version}\n")
    print(f"tag_version={version}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
