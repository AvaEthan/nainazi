"""Contract test: Shizuku-authorized self-update uses the silent shell pm path and reports honest restart_required.

Run with no args against the worktree, or pass a git ref to test a baseline commit.
"""
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[4]
PKG_OPS = 'apps/flutter/app/android/app/src/main/kotlin/app/operit/AndroidPackageOperations.kt'
PLATFORM_CH = 'apps/flutter/app/android/app/src/main/kotlin/app/operit/AndroidPlatformChannel.kt'
EXT_CH = 'apps/flutter/app/android/app/src/main/kotlin/app/operit/ExternalRuntimeChannel.kt'
OWNER_CH = 'apps/flutter/app/android/app/src/main/kotlin/app/operit/OwnerSystemCapabilityChannel.kt'
CONTROLLER = 'apps/flutter/app/lib/core/update/AppUpdateController.dart'
BACKEND = 'apps/flutter/app/lib/core/update/CoreAppUpdateBackend.dart'


def read(rel: str, ref: str | None) -> str:
    if ref:
        return subprocess.check_output(['git', 'show', f'{ref}:{rel}'], cwd=ROOT, text=True)
    return (ROOT / rel).read_text()


def run(ref: str | None = None) -> None:
    pkg = read(PKG_OPS, ref)
    install_start = pkg.index('private fun install(path: String): JSONObject {')
    install_end = pkg.index('\n    }\n', install_start)
    install_block = pkg[install_start:install_end]

    # 1. Own-package updates take the explicit Shizuku silent path when authorized, without silent fallback.
    assert 'AndroidPrivilegeAuthorization.isShizukuAuthorized()' in install_block, (
        f'install() must branch on Shizuku authorization: {install_block.strip()}'
    )
    assert 'return installSelfWithPrivilegedPm(' in install_block, (
        'install() must call installSelfWithPrivilegedPm directly for self updates'
    )

    pm_start = pkg.index('private fun installSelfWithPrivilegedPm(')
    pm_end = pkg.index('\n    private fun shellQuote(', pm_start)
    pm_block = pkg[pm_start:pm_end]

    # 2. Silent staging through Shizuku stdin and detached pm install -r -d (allow equal versionCode).
    assert 'IShizukuService.Stub.asInterface(server).newProcess(' in pm_block
    assert '/data/local/tmp/.operit-update-$token.apk' in pm_block
    assert 'check(targetVersionCode >= currentVersionCode)' in pm_block
    assert 'pm install -r -d' in pm_block
    assert 'setsid' in pm_block
    # 2b. Relaunch after install must use deterministic am start, never monkey random event pool
    #     (monkey triggers MonkeyRotationEven#injectEvent which enables accelerometer_rotation).
    assert 'monkey' not in pm_block, 'relaunch must never invoke monkey (injects random rotation events)'
    assert '/system/bin/am start' in pm_block, 'relaunch must use deterministic /system/bin/am start'
    assert 'android.intent.category.LAUNCHER' in pm_block

    # 3. Honest restart_required state (never claims completed before pm install runs) and failure surfaces verbatim.
    assert '.put("installState", "restart_required")' in pm_block
    assert '"completed"' not in pm_block
    assert 'AndroidFileOpener' not in pm_block, 'silent path must never fall back to system installer'

    # 4. Post-reboot verification by installed APK SHA-256 (status file in /data/local/tmp may be unreadable).
    verify_idx = pkg.index('internal fun peekSelfUpdateVerification(')
    verify_block = pkg[verify_idx:verify_idx + 2200]
    assert 'sha256Hex(File(context.applicationInfo.sourceDir))' in verify_block
    assert 'getOrDefault("")' not in verify_block, 'sha256 IO error must not be swallowed into empty hash' 
    assert 'evaluateSelfUpdatePeek(targetSha, currentApkSha, statusText, elapsed)' in verify_block
    report_idx = pkg.index('internal fun buildSelfUpdateVerificationReport(')
    report_block = pkg[report_idx:report_idx + 900]
    assert 'if (shaMatched)' in report_block
    assert 'shaMatched && pmOk' not in report_block, 'unreadable status file must not veto matching SHA-256'

    controller = read(CONTROLLER, ref)
    # 4b. Channel consistency: Dart calls on operit/runtime -> AndroidPlatformChannel must handle peek/ack directly,
    #     and ExternalRuntimeChannel whitelist + OwnerSystemCapabilityChannel must agree.
    plat = read(PLATFORM_CH, ref)
    assert '"peekSelfUpdateVerification"' in plat and '"ackSelfUpdateVerification"' in plat, (
        'Dart invokes peekSelfUpdateVerification on operit/runtime (AndroidPlatformChannel); handler must exist there'
    )
    ext = read(EXT_CH, ref)
    assert '"peekSelfUpdateVerification"' in ext and '"ackSelfUpdateVerification"' in ext
    owner = read(OWNER_CH, ref)
    assert 'private val selfUpdateVerificationReport' not in owner
    assert 'private var selfUpdateVerificationReport' not in owner, 'use SharedPreferences-backed PREF_FINAL_REPORT instead of volatile one-shot field'
    assert 'ensureSelfUpdateVerificationPoller' in owner and 'hasPendingSelfUpdateVerification' in owner
    owner_peek = owner[owner.index('"peekSelfUpdateVerification", "consumeSelfUpdateVerification" ->'):owner.index('"ownerSystemVideoRead"')]
    assert 'runtimeHost.runBackground' in owner_peek, 'Owner channel peek must run on background executor, not main thread' 

    # 4c. Non-destructive peek + ack: peek must not clear prefs; ack clears prefs.
    peek_idx = pkg.index('internal fun peekSelfUpdateVerification(')
    peek_block = pkg[peek_idx:pkg.index('internal fun readSelfUpdateStatusFile(', peek_idx)]
    ack_idx = pkg.index('internal fun ackSelfUpdateVerification(')
    ack_block = pkg[ack_idx:ack_idx + 600]
    assert 'prefs.edit().clear()' not in peek_block, 'peek must never destructively clear pending verification prefs'
    assert 'PREF_FINAL_REPORT' in peek_block
    assert 'if (!decision.terminal) return decision.report' in peek_block, 'non-terminal peek must not persist PREF_FINAL_REPORT'
    assert 'evaluateSelfUpdatePeek(targetSha, currentApkSha, statusText, elapsed)' in peek_block
    ev_idx = pkg.index('internal fun evaluateSelfUpdatePeek(')
    ev_block = pkg[ev_idx:ev_idx + 1100]
    assert 'if (shaMatched || pmFailed || timedOut)' in ev_block, 'terminal report only when SHA matched, explicit FAIL:, or 10min timeout'
    assert 'STATUS_FILE_READ_ERROR' in pkg
    assert 'prefs.edit().clear()' in ack_block
    assert 'statusFile = "/data/local/tmp/.operit-update-status-$pkg-$token.log"' in pm_block

    # 4d. Dart polls peekSelfUpdateVerification on operit/runtime, acknowledges terminal reports,
    #     and never silently swallows exceptions.
    assert "MethodChannel('operit/runtime')" in controller
    assert "'peekSelfUpdateVerification'" in controller and "'ackSelfUpdateVerification'" in controller
    assert "report.contains('仍在后台进行中')" in controller
    assert 'if (report == null)' in controller, 'null report on cold start must return immediately, not poll for 120s' 
    assert "report.startsWith('静默安装未生效')" in controller
    assert 'catch (_)' not in controller

    # 5. Full restart chain closes cleanly: Dart maps restart_required -> restartRequired and calls restartToInstall,
    #    backend stops gateway, and both Android channels implement stopGateway.
    assert 'result.state == AppUpdateInstallState.restartRequired' in controller
    assert 'if (restartRequired) await restartToInstall();' in controller
    backend = read(BACKEND, ref)
    assert 'stopGateway()' in backend and "'restart_required' => AppUpdateInstallState.restartRequired" in backend
    assert '"stopGateway" -> result.success' in read(PLATFORM_CH, ref)
    assert '"stopGateway" -> "{\\"ok\\":true}"' in read(EXT_CH, ref)


if __name__ == '__main__':
    ref = sys.argv[1] if len(sys.argv) > 1 else None
    run(ref)
    print(f'PASS Shizuku self-update contracts for {ref or "WORKTREE"}')
