#!/usr/bin/env python3
"""Runs operit_keep_alive Robolectric unit tests in a minimal standalone Android library harness.

The Flutter plugin module expects `flutter.compileSdkVersion` from the Flutter tool and pulls in
`:app` (Rust JNI, NDK, long Windows build) under the full project settings. This harness compiles
only `src/main/java` and `src/test/java` against the real Flutter engine jar and Android SDK,
so display keep-screen-on and notification regressions surface in minutes on Linux.
"""
from __future__ import annotations

import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import urllib.request
import zipfile

REPO_ROOT = pathlib.Path(__file__).resolve().parents[2]
PLUGIN_DIR = REPO_ROOT / "apps/flutter/thirdparty/operit_keep_alive/android"
GRADLE_VERSION = "8.14"


def ensure_gradle() -> str:
    # Always use the pinned Gradle version; setup-gradle may place an incompatible Gradle 9.x on PATH.
    cache_dir = pathlib.Path.home() / ".cache" / "operit-quick-gate"
    cache_dir.mkdir(parents=True, exist_ok=True)
    archive = cache_dir / f"gradle-{GRADLE_VERSION}-bin.zip"
    gradle_home = cache_dir / f"gradle-{GRADLE_VERSION}"
    binary = gradle_home / "bin" / "gradle"
    if not binary.is_file():
        if not archive.is_file():
            url = f"https://services.gradle.org/distributions/gradle-{GRADLE_VERSION}-bin.zip"
            print(f"Downloading {url}", flush=True)
            urllib.request.urlretrieve(url, archive)
        with zipfile.ZipFile(archive) as zf:
            zf.extractall(cache_dir)
    binary.chmod(0o755)
    return str(binary)


def find_flutter_jar() -> pathlib.Path | None:
    candidates = []
    for env_key in ("FLUTTER_ROOT", "FLUTTER_SDK"):
        value = os.environ.get(env_key)
        if value:
            candidates.append(pathlib.Path(value))
    candidates.append(REPO_ROOT / "apps/flutter/app/.fvm/flutter_sdk")
    for sdk in candidates:
        jar = sdk / "bin/cache/artifacts/engine/android-arm64/flutter.jar"
        if jar.is_file():
            return jar
    return None


def main() -> int:
    flutter_jar = find_flutter_jar()
    if not flutter_jar:
        print(
            "ERROR: flutter.jar not found. Run `fvm install --skip-pub-get` in apps/flutter/app "
            "and set FLUTTER_ROOT to the SDK path.",
            file=sys.stderr,
        )
        return 2
    with tempfile.TemporaryDirectory(prefix="keepalive-unit-", dir=os.environ.get("RUNNER_TEMP", "/tmp")) as tmp:
        work = pathlib.Path(tmp)
        settings = work / "settings.gradle.kts"
        settings.write_text(
            """pluginManagement {
    repositories { google(); mavenCentral(); gradlePluginPortal() }
}
dependencyResolutionManagement {
    repositories { google(); mavenCentral() }
}
rootProject.name = "keepalive-unit-harness"
include(":keep_alive")
""",
            encoding="utf-8",
        )
        (work / "gradle.properties").write_text("android.useAndroidX=true\nandroid.nonTransitiveRClass=true\n", encoding="utf-8")
        (work / "build.gradle.kts").write_text(
            """plugins {
    id("com.android.library") version "8.11.1" apply false
}
""",
            encoding="utf-8",
        )
        module = work / "keep_alive"
        module.mkdir()
        (module / "src").symlink_to(PLUGIN_DIR / "src")
        jar_dep = f'compileOnly(files("{flutter_jar}"))'
        (module / "build.gradle.kts").write_text(
            f"""plugins {{ id("com.android.library") }}

android {{
    namespace = "app.operit.keep_alive"
    // Match app compileSdk (API 36): WorkNotificationPresenter uses API 36 Live Updates APIs.
    compileSdk = 36
    defaultConfig {{ minSdk = 24 }}
    testOptions {{ unitTests.isIncludeAndroidResources = true }}
    compileOptions {{
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }}
}}

dependencies {{
    {jar_dep}
    testImplementation(files("{flutter_jar}"))
    testImplementation("junit:junit:4.13.2")
    testImplementation("org.mockito:mockito-core:5.23.0")
    testImplementation("org.robolectric:robolectric:4.16")
}}
""",
            encoding="utf-8",
        )
        gradle = ensure_gradle()
        cmd = [gradle, "--no-daemon", ":keep_alive:testReleaseUnitTest", "--continue", "--stacktrace"]
        print("Running:", " ".join(cmd), flush=True)
        completed = subprocess.run(cmd, cwd=work)
        if completed.returncode != 0:
            import xml.etree.ElementTree as ET
            for xml_file in sorted((module / "build/test-results/testReleaseUnitTest").glob("TEST-*.xml")):
                tree = ET.parse(xml_file)
                for case in tree.getroot().iter("testcase"):
                    for failure in list(case.findall("failure")) + list(case.findall("error")):
                        print(f"\n=== FAILURE {case.get('classname')}#{case.get('name')} ===", flush=True)
                        print(failure.attrib.get("message", ""), flush=True)
                        print((failure.text or "")[:5000], flush=True)
            reports = sorted((module / "build/reports/tests/testReleaseUnitTest").glob("**/*.html"))
            print("HTML reports:", [str(p) for p in reports], flush=True)
        return completed.returncode


if __name__ == "__main__":
    sys.exit(main())
