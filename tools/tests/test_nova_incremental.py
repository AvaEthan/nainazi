#!/usr/bin/env python3
"""Tests for Nova best-effort schema-2 incremental patch generation."""
from __future__ import annotations

import hashlib
import io
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tools/build_scripts"))

import nova_incremental as ni  # noqa: E402


class NovaIncrementalTests(unittest.TestCase):
    def _make_apk(self, path: Path, payload: bytes) -> dict:
        # Minimal fake payload bytes (hash/size only; build_fn is injected in tests)
        path.write_bytes(payload)
        digest = hashlib.sha256(payload).hexdigest()
        return {
            "name": path.name,
            "url": f"https://example.test/{path.name}",
            "size": len(payload),
            "sha256": digest,
            "digest": f"sha256:{digest}",
        }

    def test_version_key_orders_per_run_semver(self):
        self.assertLess(
            ni.version_key("2.0.0-rc.3.b2087.79"),
            ni.version_key("2.0.0-rc.3.b2087.80"),
        )
        self.assertLess(
            ni.version_key("2.0.0-rc.3.b2087.80"),
            ni.version_key("2.0.0-rc.3.b2087.80.1"),
        )
        self.assertLess(
            ni.version_key("2.0.0-rc.3"),
            ni.version_key("2.0.0-rc.3.b2087.80"),
        )

    def test_select_bases_picks_newest_older_matching_apk_with_digest(self):
        target = "operit2-app-android-arm64-v8a-2.0.0-rc.3.b2087.85.apk"
        prefix = "operit2-app-android-arm64-v8a-"
        releases = [
            {"tag_name": "v2.0.0-rc.3.b2087.85", "draft": False, "assets": [
                {"name": target, "size": 10, "digest": "sha256:" + "a" * 64, "browser_download_url": "https://x/85"}
            ]},
            {"tag_name": "v2.0.0-rc.3.b2087.84", "draft": False, "assets": [
                {"name": prefix + "2.0.0-rc.3.b2087.84.apk", "size": 10, "digest": "sha256:" + "b" * 64, "browser_download_url": "https://x/84"}
            ]},
            {"tag_name": "v2.0.0-rc.3.b2087.83", "draft": True, "assets": []},  # draft skipped
            {"tag_name": "v2.0.0-rc.3.b2087.82", "draft": False, "assets": [
                {"name": prefix + "2.0.0-rc.3.b2087.82.apk", "size": 10, "digest": None, "browser_download_url": "https://x/82"}
            ]},  # missing digest skipped
            {"tag_name": "v2.0.0-rc.3.b2087.81", "draft": False, "assets": [
                {"name": prefix + "2.0.0-rc.3.b2087.81.apk", "size": 10, "digest": "sha256:" + "c" * 64, "browser_download_url": "https://x/81"}
            ]},
            {"tag_name": "v2.0.0-rc.3.b2087.80", "draft": False, "assets": [
                {"name": prefix + "2.0.0-rc.3.b2087.80.apk", "size": 10, "digest": "sha256:" + "d" * 64, "browser_download_url": "https://x/80"}
            ]},
        ]
        bases = ni.select_bases(releases, "2.0.0-rc.3.b2087.85", count=3)
        self.assertEqual([b["version"] for b in bases], [
            "2.0.0-rc.3.b2087.84", "2.0.0-rc.3.b2087.81", "2.0.0-rc.3.b2087.80"
        ])
        self.assertEqual(bases[0]["url"], "https://x/84")

    def test_build_manifest_schema2_verified_and_skips_bad_base(self):
        with tempfile.TemporaryDirectory() as tmp:
            dist = Path(tmp)
            target_name = "operit2-app-android-arm64-v8a-2.0.0-rc.3.b2087.85.apk"
            target_bytes = b"TARGET-APK-" * 2000
            target_path = dist / target_name
            self._make_apk(target_path, target_bytes)

            good_base_bytes = b"BASE-GOOD-APK-" * 1500
            good_base_sha = hashlib.sha256(good_base_bytes).hexdigest()
            bases = [
                {"version": "2.0.0-rc.3.b2087.84", "url": "https://x/bad", "size": 123, "sha256": "0" * 64},
                {"version": "2.0.0-rc.3.b2087.83", "url": "https://x/good", "size": len(good_base_bytes), "sha256": good_base_sha},
            ]

            def download(url, dest, expected_sha256, expected_size):
                if url.endswith("/bad"):
                    dest.write_bytes(b"corrupted-download")  # hash mismatch must be caught
                else:
                    dest.write_bytes(good_base_bytes)

            def fake_build(base_path: Path, target: Path, out_patch: Path):
                out_patch.write_bytes(b"FAKE-O2PATCH2-GZ-" + hashlib.sha256(base_path.read_bytes()).hexdigest().encode())
                return {
                    "baseSha256": hashlib.sha256(base_path.read_bytes()).hexdigest(),
                    "baseSize": base_path.stat().st_size,
                    "sha256": hashlib.sha256(out_patch.read_bytes()).hexdigest(),
                    "size": out_patch.stat().st_size,
                    "targetSha256": hashlib.sha256(target.read_bytes()).hexdigest(),
                    "targetSize": target.stat().st_size,
                }

            def fake_apply(base_path: Path, patch_path: Path, out_apk: Path):
                # Only mark apply as succeeded when patch came from the good base hash
                if good_base_sha.encode() not in patch_path.read_bytes():
                    raise ValueError("reconstruction mismatch")
                out_apk.write_bytes(target_bytes)

            manifest_path = ni.build_patches(
                dist=dist,
                tag_version="2.0.0-rc.3.b2087.85",
                bases=bases,
                download=download,
                build_fn=fake_build,
                apply_fn=fake_apply,
            )
            self.assertIsNotNone(manifest_path)
            manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
            self.assertEqual(manifest["schema"], 2)
            self.assertEqual(manifest["version"], "2.0.0-rc.3.b2087.85")
            self.assertEqual(manifest["assetName"], target_name)
            self.assertEqual(manifest["sha256"], hashlib.sha256(target_bytes).hexdigest())
            self.assertEqual(manifest["size"], len(target_bytes))
            self.assertEqual(len(manifest["patches"]), 1)
            entry = manifest["patches"][0]
            self.assertEqual(entry["baseVersion"], "2.0.0-rc.3.b2087.83")
            self.assertEqual(entry["baseSha256"], good_base_sha)
            expected_patch_name = f"{target_name}.from-{good_base_sha}.patch.gz"
            self.assertEqual(entry["assetName"], expected_patch_name)
            self.assertTrue((dist / expected_patch_name).exists())

    def test_build_manifest_returns_none_when_all_bases_fail(self):
        with tempfile.TemporaryDirectory() as tmp:
            dist = Path(tmp)
            target_name = "operit2-app-android-arm64-v8a-2.0.0-rc.3.b2087.85.apk"
            (dist / target_name).write_bytes(b"target" * 100)
            bases = [{"version": "2.0.0-rc.3.b2087.80", "url": "https://x/bad", "size": 10, "sha256": "a" * 64}]

            def bad_download(url, dest, expected_sha256, expected_size):
                raise RuntimeError("network down")

            result = ni.build_patches(
                dist=dist, tag_version="2.0.0-rc.3.b2087.85", bases=bases, download=bad_download,
                build_fn=lambda b, t, o: {}, apply_fn=lambda b, p, o: None,
            )
            self.assertIsNone(result)
            self.assertFalse(list(dist.glob("*.update.json")))
            self.assertFalse(list(dist.glob("*.patch.gz")))

    def test_upload_manifest_and_patches_only(self):
        with tempfile.TemporaryDirectory() as tmp:
            dist = Path(tmp)
            manifest = dist / "pkg.apk.update.json"
            patch = dist / "pkg.apk.from-abc.patch.gz"
            manifest.write_text("{}", encoding="utf-8")
            patch.write_bytes(b"patch-bytes")
            uploaded = []

            def fake_upload(repo, tag, token, path):
                uploaded.append((repo, tag, path.name))

            ni.upload_assets(repo="AvaEthan/nainazi", tag="v1.2.3", token="tok",
                             paths=[manifest, patch], upload=fake_upload)
            self.assertEqual(uploaded, [("AvaEthan/nainazi", "v1.2.3", manifest.name), ("AvaEthan/nainazi", "v1.2.3", patch.name)])



class NovaIncrementalWorkflowTests(unittest.TestCase):
    def test_workflow_stages_and_uploads_incremental_assets_best_effort(self):
        text = (ROOT / ".github/workflows/android-flutter-build.yml").read_text(encoding="utf-8")
        self.assertIn("nova_incremental.py build", text)
        self.assertIn("nova_incremental.py upload", text)
        self.assertNotIn("tools/release/dist/*.update.json", text.split("Publish Nova prerelease")[1].split("Build and package")[0])
        # Patch generation/upload must never block publishing the full APK release.
        for line_block in text.split("      - name: "):
            if "incremental" in line_block.lower():
                self.assertIn("continue-on-error: true", line_block)

class NovaIncrementalWorkflowContractTests(unittest.TestCase):
    def test_workflow_uses_script_build_and_upload_after_full_release(self):
        text = (ROOT / ".github/workflows/android-flutter-build.yml").read_text(encoding="utf-8")
        self.assertIn("nova_incremental.py build", text)
        self.assertIn("nova_incremental.py upload", text)
        publish_idx = text.index("Publish Nova prerelease")
        self.assertGreater(text.index("nova_incremental.py build"), publish_idx)




class NovaIncrementalGateRegressionTests(unittest.TestCase):
    def test_bf1_cli_main_build_uses_repo_without_attribute_error(self):
        import unittest.mock as mock
        with mock.patch.object(ni, "fetch_releases", return_value=[]) as fr, \
             mock.patch.object(sys, "argv", ["nova_incremental.py", "build", "--tag-version", "2.0.0-rc.3.b2087.85"]):
            rc = ni.main()
        self.assertEqual(rc, 0)
        self.assertEqual(fr.call_args[0][0], os.environ.get("GITHUB_REPOSITORY", "AvaEthan/nainazi"))

    def test_bf2_failed_apply_removes_residual_patch_and_upload_uses_manifest_only(self):
        with tempfile.TemporaryDirectory() as tmp:
            dist = Path(tmp)
            target_name = "operit2-app-android-arm64-v8a-2.0.0-rc.3.b2087.85.apk"
            (dist / target_name).write_bytes(b"target" * 500)
            # leftover stray patch in dist from a previous failed run
            stray = dist / f"{target_name}.from-{'9' * 64}.patch.gz"
            stray.write_bytes(b"stale-unverified")
            bases = [{"version": "2.0.0-rc.3.b2087.84", "url": "https://x/good", "size": 100, "sha256": "a" * 64}]

            def ok_download(url, dest, sha, size):
                dest.write_bytes(b"base" * 25)

            def bad_build(b, t, out_patch):
                out_patch.write_bytes(b"PARTIAL-BAD-PATCH")
                return {"baseSize": 100, "size": 18, "sha256": "deadbeef" * 8, "targetSha256": hashlib.sha256(b"target" * 500).hexdigest()}

            def bad_apply(b, p, o):
                raise ValueError("SHA mismatch on reconstruction")

            result = ni.build_patches(dist=dist, tag_version="2.0.0-rc.3.b2087.85", bases=bases,
                                      download=ok_download, build_fn=bad_build, apply_fn=bad_apply)
            self.assertIsNone(result)
            self.assertFalse(stray.exists(), "stale unverified patch must be cleaned up or excluded")
            self.assertFalse(list(dist.glob("*.patch.gz")), "no partial/unverified patch files may remain in dist")

            # Build a good manifest in a fresh dir and verify upload only uploads referenced files
            dist2 = Path(tmp) / "dist2"; dist2.mkdir()
            (dist2 / target_name).write_bytes(b"target" * 500)
            good_base = b"base" * 25
            good_sha = hashlib.sha256(good_base).hexdigest()
            stray2 = dist2 / f"{target_name}.from-{'9' * 64}.patch.gz"
            stray2.write_bytes(b"unreferenced-patch")

            def good_build(b, t, out_patch):
                out_patch.write_bytes(b"GOOD-PATCH-BYTES")
                return {"baseSize": 100, "size": 16, "sha256": hashlib.sha256(b"GOOD-PATCH-BYTES").hexdigest(),
                        "targetSha256": hashlib.sha256(b"target" * 500).hexdigest()}

            mp = ni.build_patches(dist=dist2, tag_version="2.0.0-rc.3.b2087.85",
                                  bases=[{"version": "2.0.0-rc.3.b2087.84", "url": "u", "size": 100, "sha256": good_sha}],
                                  download=lambda u, d, s, sz: Path(d).write_bytes(good_base),
                                  build_fn=good_build, apply_fn=lambda b, p, o: o.write_bytes(b"target" * 500))
            self.assertIsNotNone(mp)
            uploaded_names = []
            ni.upload_manifest_and_referenced(dist2, "repo", "vtag", "tok",
                                              upload=lambda r, t, tok, p: uploaded_names.append(p.name))
            self.assertNotIn(stray2.name, uploaded_names, "unreferenced patch must never be uploaded")
            self.assertEqual(len(uploaded_names), 2)  # manifest + its 1 referenced patch

    def test_bf3_manifest_matches_rust_validate_manifest_contract(self):
        """Mirror every assertion of Rust IncrementalUpdate.rs validateManifest for APK targets."""
        with tempfile.TemporaryDirectory() as tmp:
            dist = Path(tmp)
            tag_version = "2.0.0-rc.3.b2087.85"
            target_name = f"{ni.APK_PREFIX}{tag_version}.apk"
            tbytes = b"TARGET-CONTAINER" * 1000
            (dist / target_name).write_bytes(tbytes)
            tsha = hashlib.sha256(tbytes).hexdigest()
            bbytes = b"BASE-CONTAINER" * 900
            bsha = hashlib.sha256(bbytes).hexdigest()
            mp = ni.build_patches(
                dist=dist, tag_version=tag_version,
                bases=[{"version": "2.0.0-rc.3.b2087.80", "url": "u", "size": len(bbytes), "sha256": bsha}],
                download=lambda u, d, s, sz: Path(d).write_bytes(bbytes),
                build_fn=lambda b, t, o: (Path(o).write_bytes(b"P" * 100), {"baseSize": len(bbytes), "size": 100, "sha256": hashlib.sha256(Path(o).read_bytes()).hexdigest(), "targetSha256": tsha})[1],
                apply_fn=lambda b, p, o: o.write_bytes(tbytes),
            )
            m = json.loads(mp.read_text(encoding="utf-8"))
            # Exact mirror of validateManifest (IncrementalUpdate.rs lines 115-161)
            self.assertIn(m["schema"], (1, 2, 3, 4))
            self.assertEqual(m["version"], tag_version)
            self.assertEqual(m["assetName"], target_name)
            self.assertGreater(m["size"], 0)
            self.assertLessEqual(m["size"], 16 * 1024**3)
            self.assertRegex(m["sha256"], r"^[0-9a-f]{64}$")
            self.assertLessEqual(len(m["patches"]), 64)
            # release.fullPackageAvailable is true -> packageSha256 (GitHub digest) must equal manifest.sha256
            gh_digest = "sha256:" + hashlib.sha256(tbytes).hexdigest()
            self.assertEqual("sha256:" + m["sha256"], gh_digest)
            # releaseInfo assetName comes from expected asset name and tag version:
            self.assertEqual(m["assetName"], f"{ni.APK_PREFIX}{m['version']}.apk")
            seen = set()
            for p in m["patches"]:
                expected_asset = f"{m['assetName']}.from-{p['baseSha256']}.patch.gz"
                self.assertEqual(p["assetName"], expected_asset)
                self.assertRegex(p["baseSha256"], r"^[0-9a-f]{64}$")
                self.assertRegex(p["sha256"], r"^[0-9a-f]{64}$")
                self.assertGreater(p["baseSize"], 0)
                self.assertLessEqual(p["baseSize"], 16 * 1024**3)
                self.assertGreater(p["size"], 0)
                self.assertLessEqual(p["size"], 16 * 1024**3)
                self.assertNotIn(p["baseSha256"], seen)
                seen.add(p["baseSha256"])
                self.assertLess(ni.version_key(p["baseVersion"]), ni.version_key(m["version"]))




class NovaIncrementalOrderAndSourceLockTests(unittest.TestCase):
    def test_bf1_patches_uploaded_before_manifest_index(self):
        with tempfile.TemporaryDirectory() as tmp:
            dist = Path(tmp)
            tname = f"{ni.APK_PREFIX}2.0.0-rc.3.b2087.85.apk"
            (dist / tname).write_bytes(b"target-bytes" * 50)
            tsha = hashlib.sha256((b"target-bytes" * 50)).hexdigest()
            pdata = b"patch-content-123"
            psha = hashlib.sha256(pdata).hexdigest()
            pf = dist / f"{tname}.from-{p['baseSha256'] if (p := {'baseSha256': 'a'*64}) else ''}.patch.gz"
            pf = dist / f"{tname}.from-{'a'*64}.patch.gz"
            pf.write_bytes(pdata)
            manifest = {
                "schema": 2, "version": "2.0.0-rc.3.b2087.85", "assetName": tname,
                "sha256": tsha, "size": 600,
                "patches": [{"baseVersion": "2.0.0-rc.3.b2087.80", "baseSha256": "a"*64,
                            "baseSize": 500, "assetName": pf.name, "sha256": psha, "size": len(pdata)}],
            }
            mp = dist / f"{tname}.update.json"
            mp.write_text(json.dumps(manifest), encoding="utf-8")
            order = []
            ni.upload_manifest_and_referenced(dist, "repo", "vtag", "tok", upload=lambda r, t, tok, p: order.append(p.name))
            self.assertEqual(order[-1], mp.name, "manifest index must be uploaded LAST after all referenced patches")
            self.assertEqual(order[0], pf.name)

    def test_bf1_partial_patch_upload_failure_never_uploads_manifest(self):
        with tempfile.TemporaryDirectory() as tmp:
            dist = Path(tmp)
            tname = f"{ni.APK_PREFIX}2.0.0-rc.3.b2087.85.apk"
            (dist / tname).write_bytes(b"target-bytes" * 50)
            pdata = b"patch-content-123"
            pf = dist / f"{tname}.from-{'a'*64}.patch.gz"
            pf.write_bytes(pdata)
            manifest = {
                "schema": 2, "version": "2.0.0-rc.3.b2087.85", "assetName": tname,
                "sha256": hashlib.sha256((b"target-bytes" * 50)).hexdigest(), "size": 600,
                "patches": [{"baseVersion": "2.0.0-rc.3.b2087.80", "baseSha256": "a"*64,
                            "baseSize": 500, "assetName": pf.name, "sha256": hashlib.sha256(pdata).hexdigest(), "size": len(pdata)}],
            }
            mp = dist / f"{tname}.update.json"
            mp.write_text(json.dumps(manifest), encoding="utf-8")
            uploaded = []
            def flaky_upload(repo, tag, tok, path):
                uploaded.append(path.name)
                if path.name.endswith(".patch.gz"):
                    raise RuntimeError("HTTP 503 on patch upload")
            with self.assertRaises(RuntimeError):
                ni.upload_manifest_and_referenced(dist, "repo", "vtag", "tok", upload=flaky_upload)
            self.assertEqual(uploaded, [pf.name], f"patch attempted, manifest NEVER attempted on patch failure; got {uploaded}")

    def test_bf2_contract_mirror_matches_rust_source_lines(self):
        """Cross-check Python mirror assertions against verbatim Rust validateManifest source text."""
        src = (ROOT / "core/crates/foundation/util/src/IncrementalUpdate.rs").read_text(encoding="utf-8")
        start = src.index("pub fn validateManifest(")
        end = src.index("/// Fetches a small manifest", start)
        rust_src = src[start:end]
        # Must exist and enforce exact literal expressions mirrored by our Python test
        required_snippets = [
            'matches!(manifest.schema, 1 | 2 | 3 | 4)',
            'manifest.version != release.version',
            'manifest.assetName != release.assetName',
            'manifest.patches.len() > 64',
            'let expected = format!("{}.from-{}.patch.gz", release.assetName, patch.baseSha256);',
            'patch.baseSize == 0',
            'patch.size == 0',
            '!bases.insert(&patch.baseSha256)',
            '&patch.baseVersion,',
            '&manifest.version,',
        ]
        for snip in required_snippets:
            self.assertIn(snip, rust_src)




class NovaIncrementalDedupTests(unittest.TestCase):
    def test_select_bases_dedups_same_sha_and_rejects_non_hex_digest(self):
        prefix = "operit2-app-android-arm64-v8a-"
        same_sha = "b" * 64
        releases = [
            {"tag_name": "v2.0.0-rc.3.b2087.84", "draft": False, "assets": [
                {"name": prefix + "2.0.0-rc.3.b2087.84.apk", "size": 10, "digest": "sha256:" + "z" * 64, "browser_download_url": "https://x/badhex"}
            ]},  # non-hex skipped
            {"tag_name": "v2.0.0-rc.3.b2087.83", "draft": False, "assets": [
                {"name": prefix + "2.0.0-rc.3.b2087.83.apk", "size": 10, "digest": "sha256:" + same_sha, "browser_download_url": "https://x/83"}
            ]},
            {"tag_name": "v2.0.0-rc.3.b2087.82", "draft": False, "assets": [
                {"name": prefix + "2.0.0-rc.3.b2087.82.apk", "size": 10, "digest": "sha256:" + same_sha, "browser_download_url": "https://x/82"}
            ]},  # duplicate sha skipped
            {"tag_name": "v2.0.0-rc.3.b2087.81", "draft": False, "assets": [
                {"name": prefix + "2.0.0-rc.3.b2087.81.apk", "size": 10, "digest": "sha256:" + "C" * 64, "browser_download_url": "https://x/81"}
            ]},  # uppercase hex skipped (Rust validHash requires lowercase)
        ]
        bases = ni.select_bases(releases, "2.0.0-rc.3.b2087.85", count=3)
        self.assertEqual(len(bases), 1)
        self.assertEqual(bases[0]["version"], "2.0.0-rc.3.b2087.83")


if __name__ == "__main__":
    unittest.main()
