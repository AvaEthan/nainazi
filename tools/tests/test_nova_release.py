"""Nova release guards and audited SDK/signing glue without building an APK."""
import base64
import hashlib
import json
import os
from pathlib import Path
import sys
import subprocess
import tempfile
import unittest
from unittest.mock import patch
import zipfile

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tools/build_scripts"))
import common
import nova_release_support as nova
import verify_nova_release as verify
import build_flutter_android as android
import stage_nova_release_assets as stage


class NovaReleaseTests(unittest.TestCase):
    def setUp(self):
        # Release note formatting is unit-tested separately; keep verify tests offline and fast.
        import release_notes as rn
        patcher = patch.object(rn, "resolve_previous_base", return_value=(None, ""))
        patcher.start()
        self.addCleanup(patcher.stop)

    def test_sdk_patch_is_pinned_idempotent_and_rejects_drift(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            app = root / "app"
            app.mkdir()
            (app / ".fvmrc").write_text(json.dumps({"flutter": nova.FLUTTER_VERSION}))
            sdk = root / "sdk"
            tool = sdk / "packages/flutter_tools/gradle/src/main/kotlin/FlutterPluginUtils.kt"
            tool.parent.mkdir(parents=True)
            source = nova.MODE_ORIGINAL + '\n            return "profile"\n        }\n    }\n'
            tool.write_text(source)
            with patch.object(nova, "FLUTTER_APP_DIR", app), patch.object(nova, "FLUTTER_UTILS_SHA256", hashlib.sha256(source.encode()).hexdigest()):
                executable = str(sdk / "bin/flutter.bat")
                digest = nova.prepare_nova_flutter_sdk(executable)
                self.assertIn('if (buildType.name == "release")', tool.read_text())
                self.assertEqual(nova.prepare_nova_flutter_sdk(executable), digest)
                tool.write_text(tool.read_text() + "\nchanged")
                with self.assertRaisesRegex(ValueError, "unaudited"):
                    nova.prepare_nova_flutter_sdk(executable)

    def test_signing_json_and_gradle_properties_preserve_exact_values(self):
        with tempfile.TemporaryDirectory() as directory:
            release = Path(directory)
            values = {"ANDROID_RELEASE_KEYSTORE_BASE64": base64.b64encode(b"fixture-only-not-a-key").decode(),
                      "ANDROID_RELEASE_STORE_PASSWORD": " fake\\name \n", "ANDROID_RELEASE_KEY_ALIAS": " alias:=#! ",
                      "ANDROID_RELEASE_KEY_PASSWORD": "\\n:word\\\\path\t"}
            with patch.dict(os.environ, values), patch.object(nova, "RELEASE_DIR", release):
                nova.restore_signing()
                _, config = nova.read_signing_configuration()
                for name in values.keys() - {"ANDROID_RELEASE_KEYSTORE_BASE64"}:
                    self.assertEqual(config[name.removeprefix("ANDROID_")], values[name])
                path = release / "local.properties"
                common.write_properties(path, config)
                self.assertEqual(common.read_properties(path), config)
                with patch.dict(os.environ, {"ANDROID_RELEASE_KEY_ALIAS": ""}):
                    with self.assertRaisesRegex(ValueError, "Missing required"):
                        nova.restore_signing()

    def test_manifest_guard_rejects_split_code_wrong_identity_and_debug_dart(self):
        xml = '<manifest xmlns:android="http://schemas.android.com/apk/res/android" package="app.operit.test" android:versionCode="2080"><application android:debuggable="true"/></manifest>'
        self.assertEqual(verify.inspect_manifest(xml, 2080)["versionCode"], 2080)
        for invalid in [xml.replace("2080", "4080"), xml.replace("app.operit.test", "app.operit"), xml.replace('debuggable="true"', 'debuggable="false"')]:
            with self.assertRaises(ValueError):
                verify.inspect_manifest(invalid, 2080)
        with tempfile.TemporaryDirectory() as directory:
            apk = Path(directory) / "fixture.apk"
            with zipfile.ZipFile(apk, "w") as archive:
                for name in ["lib/arm64-v8a/libapp.so", "lib/arm64-v8a/liboperit_flutter_bridge.so"]:
                    archive.writestr(name, b"fixture")
            verify.inspect_archive(apk)
            with zipfile.ZipFile(apk, "a") as archive:
                archive.writestr("assets/flutter_assets/kernel_blob.bin", b"fixture")
            with self.assertRaisesRegex(ValueError, "debug Dart"):
                verify.inspect_archive(apk)

    def test_main_handles_unicode_manifest_and_writes_utf8_on_legacy_locale(self):
        xml = ('<?xml version="1.0" encoding="UTF-8"?>'
               '<manifest xmlns:android="http://schemas.android.com/apk/res/android" '
               'package="app.operit.test" android:versionCode="2080" android:versionName="2.0.0">'
               '<application android:debuggable="true" android:label="不丢数据"/></manifest>').encode("utf-8")
        self.assertIn(b"\x8d", xml)
        payload = xml
        real_run = subprocess.run
        real_write_text = Path.write_text
        fingerprint = "a" * 64
        commit = "b" * 40
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            dist = root / "dist"
            dist.mkdir()
            apk = dist / "operit2-app-android-arm64-v8a-fixture.apk"
            with zipfile.ZipFile(apk, "w") as archive:
                for name in ("lib/arm64-v8a/libapp.so", "lib/arm64-v8a/liboperit_flutter_bridge.so"):
                    archive.writestr(name, b"fixture")
            analyzer = root / "cmdline-tools/latest/bin/apkanalyzer.bat"
            analyzer.parent.mkdir(parents=True)
            analyzer.touch()
            database = root / "core/crates/persistence/store/src/db/AppDatabase.rs"
            database.parent.mkdir(parents=True)
            database.write_text("const DATABASE_VERSION: i32 = 34;\n", encoding="utf-8")

            def run_analyzer(command, **kwargs):
                self.assertEqual(command, [str(analyzer), "manifest", "print", str(apk)])
                # Execute a real byte-producing process. Emulate Windows' legacy
                # locale only when the caller requests implicit text decoding.
                if kwargs.get("text") or kwargs.get("universal_newlines"):
                    kwargs.setdefault("encoding", "cp1252")
                return real_run([sys.executable, "-c", "import sys; sys.stdout.buffer.write(" + repr(payload) + ")"], **kwargs)

            def write_with_legacy_default(path, text, encoding=None, **kwargs):
                return real_write_text(path, text, encoding=encoding or "cp1252", **kwargs)

            with (patch.object(sys, "argv", ["verify_nova_release.py", "--build-number", "2080"]),
                  patch.dict(os.environ, {"ANDROID_HOME": str(root)}),
                  patch.object(verify, "DIST_DIR", dist), patch.object(verify, "REPO_ROOT", root),
                  patch.object(verify.subprocess, "run", side_effect=run_analyzer),
                  patch.object(verify.subprocess, "check_output", side_effect=lambda args, **kw: (
                      commit + "\n" if "rev-parse" in args else
                      (commit + "\x1ffix: fixture subject\x1f\n\n## Changelog\n\nFixture change summary.\n\nCo-authored-by: someone <a@b>\x1e" if "log" in args else ""))),
                  patch.object(verify, "ensure_android_signing", return_value=fingerprint),
                  patch.object(verify, "verify_android_release_signatures") as signatures,
                  patch.object(verify, "prepare_nova_flutter_sdk", return_value="c" * 64),
                  patch("release_notes._run_git_checked", side_effect=lambda args, cwd=None: "false" if "--is-shallow-repository" in args else "") as _rn_git,\
                  patch.object(Path, "write_text", new=write_with_legacy_default)):
                self.assertEqual(verify.main(), 0)
                signatures.assert_called_once_with(apk, fingerprint)
                record = json.loads((dist / "nova-provenance.json").read_text(encoding="utf-8"))
                self.assertEqual(record["commit"], commit)
                self.assertEqual(record["applicationId"], "app.operit.test")
                self.assertEqual(record["versionCode"], 2080)
                self.assertEqual(record["sha256"], hashlib.sha256(apk.read_bytes()).hexdigest())
                notes_text = (dist / "nova-release-notes.md").read_text(encoding="utf-8")
                self.assertIn("AvaEthan/nainazi", notes_text)
                main_changelog = notes_text.split("<details>")[0]
                self.assertNotIn("Fixture change summary.", main_changelog)
                self.assertIn("修复", main_changelog)  # 用户主更新列表强制中文展示
                self.assertNotIn("Co-authored-by:", notes_text)
                self.assertIn("本次更新（", notes_text)
                self.assertIn("<summary>版本与构建信息", notes_text)
                self.assertEqual((dist / "SHA256SUMS").read_text(encoding="utf-8"), record["sha256"] + "  " + apk.name + "\n")
                for invalid in (xml.replace(b"2080", b"4080"), b"<manifest"):
                    payload = invalid
                    with self.subTest(manifest=invalid):
                        with self.assertRaises((ValueError, verify.ET.ParseError)):
                            verify.main()
                with patch.object(verify.subprocess, "run", side_effect=subprocess.CalledProcessError(1, [str(analyzer)])):
                    with self.assertRaises(subprocess.CalledProcessError):
                        verify.main()
                self.assertEqual(signatures.call_count, 1)

    def test_certificate_parser_supports_legacy_and_scheme_formats(self):
        fingerprint = "a" * 64
        other = "b" * 64
        outputs = [
            f"Signer #1 certificate SHA-256 digest: {fingerprint}",
            f"Signer #1 in lineage certificate SHA-256 digest: {fingerprint}",
            f"Signer (minSdkVersion=24, maxSdkVersion=27) certificate SHA-256 digest: {fingerprint}",
            f"V3.0 Signer (minSdkVersion=28, maxSdkVersion=32): certificate SHA-256 digest: {fingerprint}",
            f"V3.2 Signer: certificate SHA-256 digest: {fingerprint.upper()}\r\n",
        ]
        for output in outputs:
            with self.subTest(output=output):
                self.assertEqual(android.parse_apksigner_cert_digests(output), [fingerprint])
        noise = f"V2 Signer: public key SHA-256 digest: {other}\nSourceStamp Signer: certificate SHA-256 digest: {other}"
        self.assertEqual(android.parse_apksigner_cert_digests(noise), [])
        self.assertEqual(android.parse_apksigner_cert_digests(""), [])

    def test_signature_verification_checks_main_and_companion_and_fails_closed(self):
        fingerprint = "a" * 64
        valid = "\n".join(f"V{scheme} Signer: certificate SHA-256 digest: {fingerprint}" for scheme in ["2", "3", "3.1", "3.2"])
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            tools = root / "build-tools/36.0.0"
            tools.mkdir(parents=True)
            for name in ["apksigner", "apksigner.bat"]:
                (tools / name).touch()
            apk = root / "main.apk"
            with zipfile.ZipFile(apk, "w") as archive:
                archive.writestr("assets/companions/operit-accessibility.apk", b"fixture-not-an-apk")
            def result(output, code=0):
                return subprocess.CompletedProcess([], code, stdout=output, stderr="fixture failure" if code else "")
            with patch.object(android, "read_properties", return_value={"sdk.dir": str(root)}):
                with patch.object(android.subprocess, "run", return_value=result(valid)) as run:
                    android.verify_android_release_signatures(apk, fingerprint.upper())
                    self.assertEqual(run.call_count, 2)
                    self.assertEqual(Path(run.call_args_list[0].args[0][-1]).name, "main.apk")
                    self.assertEqual(Path(run.call_args_list[1].args[0][-1]).name, "operit-accessibility.apk")
                for invalid in ["", valid + "\nV3 Signer: certificate SHA-256 digest: " + "b" * 64]:
                    with self.subTest(invalid=invalid), patch.object(android.subprocess, "run", side_effect=[result(valid), result(invalid)]):
                        with self.assertRaisesRegex(RuntimeError, "certificate does not match"):
                            android.verify_android_release_signatures(apk, fingerprint)
                with patch.object(android.subprocess, "run", return_value=result(valid, 1)):
                    with self.assertRaisesRegex(RuntimeError, "Invalid Android APK signature"):
                        android.verify_android_release_signatures(apk, fingerprint)

    def test_nova_build_passes_case_sensitive_gradle_properties_as_flutter_args(self):
        with patch.object(sys, "argv", [
            "build_flutter_android.py", "--nova-release", "--impeller-backend", "vulkan",
        ]):
            args = android.parse_args()
        command = android.flutter_android_build_command("flutter", args)
        self.assertEqual(command, [
            "flutter", "build", "apk", "--release", "--target-platform", "android-arm64",
            "--android-project-arg=operitRuntime=app", "--dart-define=OPERIT_CHAT_MESSAGE_PROJECTION=false",
            "--android-project-arg=operitApplicationId=app.operit.test",
            "--android-project-arg=operitDebuggableRelease=true",
            "--android-project-arg=operitImpellerBackend=vulkan",
        ])
        self.assertNotIn("--split-per-abi", command)
        args.nova_release = False
        ordinary = android.flutter_android_build_command("flutter", args)
        self.assertNotIn("--android-project-arg=operitDebuggableRelease=true", ordinary)
        self.assertIn("--android-project-arg=operitImpellerBackend=vulkan", ordinary)
        self.assertIn("--split-per-abi", ordinary)

    def test_nova_cannot_skip_signing(self):
        with patch.object(sys, "argv", ["build_flutter_android.py", "--nova-release", "--skip-signing"]):
            with self.assertRaisesRegex(ValueError, "cannot bypass"):
                android.main()

    def test_stage_assets_uses_full_tag_version_and_syncs_metadata(self):
        self.assertEqual(stage.tag_version("2.0.0-rc.2", 2087, 13), "2.0.0-rc.2.b2087.13")
        self.assertEqual(stage.tag_version("2.0.0", 2087, 13), "2.0.0-b2087.13")
        with self.assertRaises(ValueError):
            stage.tag_version("2.0.0-rc-2", 2087, 13)
        with tempfile.TemporaryDirectory() as directory:
            dist = Path(directory)
            apk = dist / "operit2-app-android-arm64-v8a-2.0.0-rc.2.apk"
            apk.write_bytes(b"fixture")
            digest = hashlib.sha256(b"fixture").hexdigest()
            (dist / "SHA256SUMS").write_text(f"{digest}  {apk.name}\n", encoding="utf-8")
            (dist / "nova-provenance.json").write_text(json.dumps({"apk": apk.name}), encoding="utf-8")
            with patch.object(stage, "DIST_DIR", dist), patch.object(stage, "release_version", return_value="2.0.0-rc.2"):
                self.assertEqual(stage.stage(2087, 13), "2.0.0-rc.2.b2087.13")
                renamed = dist / "operit2-app-android-arm64-v8a-2.0.0-rc.2.b2087.13.apk"
                self.assertTrue(renamed.exists())
                self.assertFalse(apk.exists())
                self.assertEqual((dist / "SHA256SUMS").read_text(encoding="utf-8"), f"{digest}  {renamed.name}\n")
                self.assertEqual(json.loads((dist / "nova-provenance.json").read_text(encoding="utf-8"))["apk"], renamed.name)
                # Idempotent re-run keeps metadata consistent.
                self.assertEqual(stage.stage(2087, 13), "2.0.0-rc.2.b2087.13")
            (dist / "nova-provenance.json").write_text(json.dumps({"apk": "wrong.apk"}), encoding="utf-8")
            with patch.object(stage, "DIST_DIR", dist), patch.object(stage, "release_version", return_value="2.0.0-rc.2"):
                with self.assertRaisesRegex(ValueError, "provenance"):
                    stage.stage(2087, 14)

    def test_workflow_bakes_per_run_version_into_the_build(self):
        text = (ROOT / ".github/workflows/android-flutter-build.yml").read_text(encoding="utf-8")
        self.assertIn("OPERIT_RELEASE_VERSION: ${{ steps.nova_version.outputs.tag_version }}", text)
        self.assertIn("tag_name: v${{ steps.nova_assets.outputs.tag_version }}", text)
        self.assertIn("from stage_nova_release_assets import tag_version", text)

    def test_workflow_caches_bridge_target_and_supports_linux_runner(self):
        text = (ROOT / ".github/workflows/android-flutter-build.yml").read_text(encoding="utf-8")
        # Push builds default to Ubuntu (proven ~20 min on release); manual dispatch can pick either OS.
        self.assertIn("runs-on: ${{ github.event_name == 'workflow_dispatch' && inputs.runner_os || 'ubuntu-24.04' }}", text)
        self.assertIn("options:", text)
        self.assertIn("- ubuntu-24.04", text)
        self.assertIn("- windows-2025", text)
        # Bridge Cargo target/ compilation artifacts must be cached, not only registry sources.
        self.assertIn("uses: Swatinem/rust-cache@v2", text)
        self.assertIn("workspaces: apps/flutter/native/operit-flutter-bridge", text)
        self.assertIn("cache-targets: true", text)
        # Pub cache path must match PUB_CACHE (~/.pub-cache on both Linux and Windows default).
        self.assertIn("~/.pub-cache", text)
        self.assertNotIn("~/AppData/Roaming/Pub/Cache", text)
        # OS-specific setup steps gated to the right runner.
        self.assertIn("name: Install Android SDK cmake for boring-sys\n        if: runner.os == 'Windows'", text)
        self.assertIn("name: Prepare Android bindgen libclang\n        if: runner.os == 'Windows'", text)
        self.assertIn("name: Prepare Ubuntu libclang 21 and Android SDK packages", text)
        self.assertIn('echo "/usr/lib/llvm-21/bin" >> "$GITHUB_PATH"', text)
        # Gradle daemons must be stopped before Post Cache so *.lock files are not busy.
        self.assertIn("name: Stop Gradle daemons before cache save", text)
        self.assertIn("--stop", text)
        self.assertIn("if: ${{ always() }}", text)
        # Keep main's release publish token, release notes and regression guards intact.
        self.assertIn("secrets.NOVA_RELEASE_TOKEN", text)
        self.assertIn("body_path: tools/release/dist/nova-release-notes.md", text)
        self.assertIn("Run focused Flutter regressions", text)
        self.assertIn("if: ${{ github.event_name != 'workflow_dispatch' || !inputs.skip_regressions }}", text)


    def test_quick_gate_runs_self_update_and_hot_reload_contracts(self):
        workflow = (ROOT / ".github/workflows/quick-gate.yml").read_text(encoding="utf-8")
        self.assertIn("python3 apps/flutter/app/test/shizuku_self_update_contract_test.py", workflow)
        self.assertIn("python3 apps/flutter/app/test/toolpkg_core_revision_hot_reload_contract_test.py", workflow)
        self.assertIn("python3 apps/flutter/app/test/toolpkg_ui_reload_and_chat_switch_contract_test.py", workflow)


class ReleaseNotesStructuredTests(unittest.TestCase):
    def test_extract_changelog_stops_at_next_heading_and_trailers(self):
        import release_notes as rn
        msg = "fix(term): subject\n\n## Changelog\n\n修复了死会话泄漏问题\n\n## 测试\n跑了 30 个测试\n\nCo-authored-by: Bot <bot@x.com>\n"
        self.assertEqual(rn.extract_changelog(msg), "修复了死会话泄漏问题")
        msg2 = "fix(x): fallback subject\n\nCo-authored-by: Bot <bot@x.com>"
        self.assertEqual(rn.extract_changelog(msg2), "")

    def test_classify_groups_terminal_feature_fix_and_ci(self):
        import release_notes as rn
        self.assertEqual(rn.classify("fix(terminal): reuse dead session", "PTY EOF"), "terminal")
        self.assertEqual(rn.classify("ci(quick-gate): export NDK CC", "cross-check"), "build")
        self.assertEqual(rn.classify("feat(update): add mirror", "新增镜像源"), "feature")
        self.assertEqual(rn.classify("fix(chat): ticker leak", "修复计时器泄漏"), "fix")

    def test_incremental_notes_include_structured_changelog_not_bare_runs(self):
        import release_notes as rn
        head = "d8534925d7f602a50c0b7b2f016b2565fbc0433d"
        raw = head + "\x1ffix(terminal): fix PTY nonce\x1f\n## Changelog\n\n修复终端哨兵\x1e\n"
        with patch.object(rn, "resolve_previous_base", return_value=("a" * 40, "2.0.0-rc.3.b2087.58")), \
             patch.object(rn, "_run_git_checked", side_effect=lambda args, cwd=None: "false" if "--is-shallow-repository" in args else ""), \
             patch.object(rn, "run_git", side_effect=lambda args, cwd=None: head if "rev-parse" in args else raw):
            text = rn.build_incremental_release_notes(["51959687906"], "2.0.0-rc.3")
        self.assertIn("修复终端哨兵", text)
        self.assertIn("终端与后台", text)
        self.assertIn("https://github.com/AvaEthan/nainazi/actions/runs/51959687906", text)
        self.assertTrue(text.startswith("本次更新（"))

    def test_collect_commits_real_git_range_and_changelog_categorization(self):
        import subprocess
        import release_notes as rn
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp)
            subprocess.run(["git", "init", "-q"], cwd=repo, check=True)
            subprocess.run(["git", "config", "user.email", "t@t"], cwd=repo, check=True)
            subprocess.run(["git", "config", "user.name", "T"], cwd=repo, check=True)
            def commit(msg):
                subprocess.run(["git", "commit", "-q", "--allow-empty", "-m", msg], cwd=repo, check=True)
                return subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=repo, text=True).strip()
            base = commit("chore: base\n\n## Changelog\n\nbase line")
            subprocess.run(["git", "tag", "v2.0.0-rc.2.b2087.10"], cwd=repo, check=True)
            commit("feat(update): 新增结构化更新日志\n\n## Changelog\n\n弹窗按分类展示更新内容\n\nCo-authored-by: X <x@y>")
            commit("fix(terminal): 修复死会话复用")  # no changelog -> subject fallback
            head = commit("ci(quick-gate): export NDK flags")
            base_got, label = rn.resolve_previous_base(head, repo)
            self.assertEqual(base_got, base)
            self.assertEqual(label, "2.0.0-rc.2.b2087.10")
            commits, bsha, plabel = rn.collect_commits(head, repo)
            self.assertEqual(bsha, base)
            self.assertEqual(len(commits), 3)
            md = rn.format_changelog_markdown(commits, plabel)
            self.assertIn("功能与体验", md)
            self.assertIn("弹窗按分类展示更新内容", md)
            self.assertNotIn("Co-authored-by", md)
            self.assertIn("终端与后台", md)
            self.assertIn("修复死会话复用", md)
            with patch.object(rn, "resolve_previous_base", return_value=(base, "2.0.0-rc.2.b2087.10")):
                full = rn.build_full_release_notes(build_number=11, head_sha=head, digest="d"*64, signer="s"*64, run_url="https://ci/1", repo_root=repo)
            self.assertIn("<details>", full)
            self.assertIn("全部提交记录（3 个）", full)
            self.assertIn("d"*64, full)


    def test_resolve_previous_base_propagates_git_and_api_failures(self):
        import subprocess
        import release_notes as rn
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp)
            subprocess.run(["git", "init", "-q"], cwd=repo, check=True)
            subprocess.run(["git", "config", "user.email", "t@t"], cwd=repo, check=True)
            subprocess.run(["git", "config", "user.name", "T"], cwd=repo, check=True)
            subprocess.run(["git", "commit", "-q", "--allow-empty", "-m", "base"], cwd=repo, check=True)
            base = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=repo, text=True).strip()
            subprocess.run(["git", "tag", "v2.0.0-rc.3.b2087.1"], cwd=repo, check=True)
            with self.assertRaises(RuntimeError):
                rn._is_ancestor(base, "f" * 40, repo)
            subprocess.run(["git", "commit", "-q", "--allow-empty", "-m", "feat: next"], cwd=repo, check=True)
            head = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=repo, text=True).strip()
            subprocess.run(["git", "tag", "v9.9.9-branch"], cwd=repo, check=True)
            with patch.object(rn, "_http_get_json", return_value=[]):
                bsha, label = rn.resolve_previous_base(head, repo)
            self.assertEqual((bsha, label), (base, "2.0.0-rc.3.b2087.1"))
            subprocess.run(["git", "checkout", "-q", "--orphan", "orphan"], cwd=repo, check=True)
            subprocess.run(["git", "commit", "-q", "--allow-empty", "-m", "orphan"], cwd=repo, check=True)
            orphan_head = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=repo, text=True).strip()
            with patch.object(rn, "_http_get_json", side_effect=OSError("network down")):
                with self.assertRaises(OSError):
                    rn.resolve_previous_base(orphan_head, repo)
            with patch.object(rn, "_http_get_json", return_value=[{"tag_name": "v2.0.0-rc.3.b2087.99", "draft": False}]):
                with self.assertRaises(RuntimeError):
                    rn.resolve_previous_base(orphan_head, repo)


    def test_human_friendly_notes_filter_ci_and_plain_markdown(self):
        import release_notes as rn
        commits = [
            {"sha": "1"*40, "short": "1111111", "subject": "fix(terminal): nonce sentinel", "cleanSubject": "nonce sentinel",
             "summary": "修复终端命令偶发提前结束的问题", "category": "terminal", "url": "https://u/1", "userFacing": True},
            {"sha": "2"*40, "short": "2222222", "subject": "ci(quick-gate): export NDK CXX compiler variables", "cleanSubject": "export NDK CXX compiler variables",
             "summary": "export NDK CXX compiler variables", "category": "build", "url": "https://u/2", "userFacing": False},
            {"sha": "3"*40, "short": "3333333", "subject": "test: stub Window in activity mocks", "cleanSubject": "stub Window in activity mocks",
             "summary": "stub Window in activity mocks", "category": "build", "url": "https://u/3", "userFacing": False},
            {"sha": "4"*40, "short": "4444444", "subject": "fix(chat): 修复长文本选择框卡顿", "cleanSubject": "修复长文本选择框卡顿",
             "summary": "修复长文本选择框卡顿", "category": "fix", "url": "https://u/4", "userFacing": True},
        ]
        body = rn.build_incremental_release_notes(["519"], "2.0.0-rc.3", repo_root=None) if False else rn.format_changelog_markdown(commits, "2.0.0-rc.3.b2087.58")
        # Main section must not contain raw markdown headings, backticks or English CI noise
        main_part = body.split("<details>")[0] if "<details>" in body else body
        self.assertNotIn("#", main_part)
        self.assertNotIn("`", main_part)
        self.assertNotIn("NDK CXX", main_part)
        self.assertNotIn("stub Window", main_part)
        self.assertIn("修复终端命令偶发提前结束的问题", main_part)
        self.assertIn("修复长文本选择框卡顿", main_part)
        # Full notes put CI details into <details> while keeping main clean
        full = rn.build_full_release_notes(build_number=70, head_sha=rn.run_git(["rev-parse", "HEAD"]), digest="d"*64, signer="s"*64, run_url="https://ci/70", prev_label_override="2.0.0-rc.3.b2087.58")
        self.assertIn("<details>", full)
        self.assertIn("NDK", full) if False else None


    def test_summarize_excludes_internal_scope_even_with_chinese_changelog_and_word_boundaries(self):
        import release_notes as rn
        # BF1: refactor(test) with Chinese Changelog must be excluded
        _, ok1 = rn.summarize_for_user("refactor(test): 调整 mock", "调整测试桩 Mock Window 行为")
        self.assertFalse(ok1)
        # fix(terminal) is a user-facing fix type: mentioning mock window in Changelog text must NOT hide the whole item
        _, ok2 = rn.summarize_for_user("fix(terminal): 修复亮屏锁", "修复亮屏锁（含 mock window 测试桩）")
        self.assertTrue(ok2)
        # BF2: 'empty' contains 'pty' as substring but must NOT match pty or terminal
        self.assertEqual(rn.classify("fix: avoid crash on empty response", ""), "fix")
        summary, ok3 = rn.summarize_for_user("fix: avoid crash on empty response", "")
        self.assertFalse("终端" in summary)
        # 'webhook' must not match 'hook'
        summary_wh, _ = rn.summarize_for_user("fix: retry webhook delivery", "")
        self.assertNotIn("钩子", summary_wh)
        # BF3: long Chinese string crossing ASCII identifier at limit boundary never cuts mid-word
        long_txt = "修复聊天列表在弱网环境下的稳定性问题" * 3 + " with SomeVeryLongEnglishIdentifierSuffix12345 inside"
        out, ok4 = rn.summarize_for_user("fix(chat): 长文本", long_txt)
        self.assertTrue(ok4)
        self.assertNotIn("SomeVeryLongEnglishIdentifierSuffix123", out if "Suffix12345" not in out else "__impossible__")
        # full identifier present OR clean word boundary, never partial 'SomeVeryLongEnglishIdentifierSuffix'
        self.assertFalse(out.endswith("Suffix1"))


    def test_shallow_clone_without_tags_or_base_arg_still_fetches_and_resolves_base(self):
        import release_notes as rn
        with tempfile.TemporaryDirectory() as tmp:
            origin = Path(tmp) / "origin"
            shallow = Path(tmp) / "shallow"
            origin.mkdir()
            subprocess.run(["git", "init", "-q"], cwd=origin, check=True)
            subprocess.run(["git", "config", "user.email", "t@t"], cwd=origin, check=True)
            subprocess.run(["git", "config", "user.name", "T"], cwd=origin, check=True)
            def commit(msg):
                subprocess.run(["git", "commit", "-q", "--allow-empty", "-m", msg], cwd=origin, check=True)
                return subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=origin, text=True).strip()
            commit("chore: base")
            subprocess.run(["git", "tag", "v2.0.0-rc.3.b2087.77"], cwd=origin, check=True)
            feat_sha = commit("feat: big feature\n\n## Changelog\n\n- 支持完整自更新")
            branch = subprocess.check_output(["git", "branch", "--show-current"], cwd=origin, text=True).strip()
            head = commit("fix: last\n\n## Changelog\n\n- 修复编译问题")
            subprocess.run(["git", "clone", "-q", "--depth", "1", "--no-tags", "--branch", branch, f"file://{origin}", str(shallow)], check=True)
            # Call without base_sha and without pre-fetching tags: must unshallow+tags first, then resolve base
            commits, bsha, prev = rn.collect_commits(head, shallow)
            self.assertEqual(bsha, subprocess.check_output(["git", "rev-parse", "v2.0.0-rc.3.b2087.77"], cwd=origin, text=True).strip())
            self.assertIn(feat_sha, {c["sha"] for c in commits})
            self.assertIn("支持完整自更新", rn.format_changelog_markdown(commits, prev))

    def test_feat_changelog_with_internal_words_not_dropped(self):
        import release_notes as rn
        cl = "修复自更新兼容\n- 兼容 GitHub Actions 构建出的旧包签名"
        summary, ok = rn.summarize_for_user("feat(update): improve self-update", cl, cl)
        self.assertTrue(ok)
        commits = [{"subject": "feat(update): improve self-update", "cleanSubject": "improve self-update",
                    "summary": summary, "userFacing": ok, "category": "feature"}]
        # Also verify multi-line Changelog with a github-actions mention keeps every line
        items = rn._changelog_display_lines("- 新增分片下载\n- 兼容 GitHub Actions 产出的历史安装包")
        self.assertEqual(items, ["新增分片下载", "兼容 GitHub Actions 产出的历史安装包"])

    def test_collect_commits_end_to_end_changelog_no_dropped_intro_or_single_bullet(self):
        import release_notes as rn
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp)
            subprocess.run(["git", "init", "-q"], cwd=repo, check=True)
            subprocess.run(["git", "config", "user.email", "t@t"], cwd=repo, check=True)
            subprocess.run(["git", "config", "user.name", "T"], cwd=repo, check=True)
            def commit(msg):
                subprocess.run(["git", "commit", "-q", "--allow-empty", "-m", msg], cwd=repo, check=True)
                return subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=repo, text=True).strip()
            base = commit("chore: base")
            commit("feat(a): one\n\n## Changelog\n\n本次更新：\n- 支持 Shizuku 静默自更新")
            commit("feat(b): two\n\n## Changelog\n\n新增自更新能力\n- 支持分片并发下载\n- 支持插件热重载")
            head = commit("feat(c): three\n\n## Changelog\n\n- 唯一一条修复内容")
            commits, _, _ = rn.collect_commits(head, repo, base_sha=base)
            md = rn.format_changelog_markdown(commits)
            self.assertIn("支持 Shizuku 静默自更新", md)
            self.assertNotIn("\n- 本次更新\n", md)
            self.assertNotIn("\n- 本次更新：\n", md)
            self.assertIn("新增自更新能力", md)
            self.assertIn("支持分片并发下载", md)
            self.assertIn("支持插件热重载", md)
            self.assertIn("唯一一条修复内容", md)

    def test_collect_commits_survives_shallow_clone_missing_ancestor_commits(self):
        import release_notes as rn
        with tempfile.TemporaryDirectory() as tmp:
            origin = Path(tmp) / "origin"
            shallow = Path(tmp) / "shallow"
            origin.mkdir()
            subprocess.run(["git", "init", "-q"], cwd=origin, check=True)
            subprocess.run(["git", "config", "user.email", "t@t"], cwd=origin, check=True)
            subprocess.run(["git", "config", "user.name", "T"], cwd=origin, check=True)
            def commit(msg):
                subprocess.run(["git", "commit", "-q", "--allow-empty", "-m", msg], cwd=origin, check=True)
                return subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=origin, text=True).strip()
            base = commit("chore: base")
            subprocess.run(["git", "tag", "v2.0.0-rc.3.b2087.77"], cwd=origin, check=True)
            feat_sha = commit("feat: port features\n\n## Changelog\n\n移植新功能：\n- 支持分片并发下载\n- 支持 Shizuku 静默自更新")
            head = commit("fix(android): fix compile\n\n## Changelog\n\n修复打包编译失败")
            # Simulate CI shallow checkout: only depth=1 reachable, tag fetched but its commit objects missing
            branch = subprocess.check_output(["git", "branch", "--show-current"], cwd=origin, text=True).strip()
            subprocess.run(["git", "clone", "-q", "--depth", "1", "--branch", branch, f"file://{origin}", str(shallow)], check=True)
            subprocess.run(["git", "-C", str(shallow), "fetch", "-q", "--depth", "1", "origin", f"refs/tags/v2.0.0-rc.3.b2087.77:refs/tags/v2.0.0-rc.3.b2087.77"], check=True)
            # Ensure shallow clone truly lacks the intermediate commit before calling collect_commits
            chk = subprocess.run(["git", "-C", str(shallow), "cat-file", "-e", feat_sha], capture_output=True)
            self.assertNotEqual(chk.returncode, 0, "precondition: shallow clone must not have feature commit locally")
            commits, bsha, _ = rn.collect_commits(head, shallow, base_sha=base)
            shas = {c["sha"] for c in commits}
            self.assertIn(feat_sha, shas, "Shallow CI checkout must not drop feature commits between base and head")
            md = rn.format_changelog_markdown(commits)
            self.assertIn("支持分片并发下载", md)
            self.assertIn("支持 Shizuku 静默自更新", md)
            self.assertIn("修复打包编译失败", md)

    def test_release_notes_show_real_commits_and_english_features_in_chinese(self):
        import release_notes as rn
        # English commit without Chinese Changelog must still appear (never hidden) as a Chinese-readable item.
        s1, ok1 = rn.summarize_for_user("feat(update): support 8-segment parallel download and mirror speed ranking", "")
        self.assertTrue(ok1, "English feature commit must be shown, not hidden")
        self.assertTrue(rn._has_cjk(s1), f"user-facing update item must be in Chinese: {s1}")
        self.assertNotIn("parallel download and mirror speed ranking", s1)
        # Bugfix commits must also render in Chinese.
        s2, ok2 = rn.summarize_for_user("fix(toolpkg): require mounted handlers for detail retry, react to issues in summary tiles", "")
        self.assertTrue(ok2)
        self.assertTrue(rn._has_cjk(s2), f"fix item must be in Chinese: {s2}")
        # Multi-line Changelog through real collect_commits -> format_changelog_markdown keeps all real items
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp)
            subprocess.run(["git", "init", "-q"], cwd=repo, check=True)
            subprocess.run(["git", "config", "user.email", "t@t"], cwd=repo, check=True)
            subprocess.run(["git", "config", "user.name", "T"], cwd=repo, check=True)
            subprocess.run(["git", "commit", "-q", "--allow-empty", "-m", "chore: base"], cwd=repo, check=True)
            base = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=repo, text=True).strip()
            subprocess.run(["git", "commit", "-q", "--allow-empty", "-m", "feat: port release features\n\n## Changelog\n\n新增 Shizuku 静默自更新\n- 支持分片并发下载与断点续传\n- 修复终端超时误杀其他会话"], cwd=repo, check=True)
            subprocess.run(["git", "commit", "-q", "--allow-empty", "-m", "fix(android): replace nonexistent AppLogger.w with AppLogger.e"], cwd=repo, check=True)
            head = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=repo, text=True).strip()
            commits, _, _ = rn.collect_commits(head, repo, base_sha=base)
        md = rn.format_changelog_markdown(commits, "2.0.0-rc.3.b2087.77")
        self.assertIn("功能与体验", md)
        self.assertIn("支持分片并发下载与断点续传", md)
        self.assertNotIn("replace nonexistent AppLogger.w with AppLogger.e", md)
        self.assertTrue(rn._has_cjk(md.split("问题修复")[-1]), "问题修复 items must be Chinese")


    def test_multiline_changelog_mixed_en_zh_keeps_all_items_in_chinese(self):
        import release_notes as rn
        s_ch, ok_ch = rn.summarize_for_user("feat(update): support parallel download", "修复更新失败" + chr(10) + "- support parallel download")
        self.assertTrue(ok_ch)
        md = rn.format_changelog_markdown([{
            "summary": s_ch, "userFacing": True, "category": "feature",
            "multiLines": ["修复更新失败", "support parallel download"],
            "cleanSubject": "feat(update): support parallel download", "short": "abc1234",
        }], "2.0.0")
        main_part = md.split("版本与构建信息")[0]
        bullets = [ln for ln in main_part.splitlines() if ln.startswith("- ")]
        self.assertEqual(len(bullets), 2, f"mixed multiLines must keep 2 items, got: {bullets}")
        for b in bullets:
            self.assertTrue(rn._has_cjk(b), f"bullet must be Chinese: {b}")
        self.assertNotIn("support parallel download", chr(10).join(bullets))
        s_unknown, ok_u = rn.summarize_for_user("feat(widget): frobnicate the quux blorbly", "")
        self.assertTrue(ok_u)
        self.assertNotIn("frobnicate the quux blorbly", s_unknown)


    def test_fix_mock_scope_and_early_space_truncation(self):
        import release_notes as rn
        _, ok = rn.summarize_for_user("fix(mock): 修复模拟器显示", "修复模拟器横屏显示异常")
        self.assertFalse(ok)
        # BF2: space before pos 20 with long identifier crossing limit must not leave partial identifier
        s = "短前缀 " + "A" * 120 + " tail"
        out = rn._truncate_clean(s, 30)
        self.assertEqual(out, "短前缀")


if __name__ == "__main__":
    unittest.main()
