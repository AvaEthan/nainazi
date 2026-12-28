package app.operit

import android.app.AppOpsManager
import android.app.Activity
import android.app.usage.UsageStatsManager
import android.content.Context
import android.content.Intent
import android.content.pm.ApplicationInfo
import android.net.Uri
import android.os.Build
import android.os.Process
import android.os.ParcelFileDescriptor
import android.provider.Settings
import app.operit.core.tools.system.AndroidPrivilegedCommandExecutor
import app.operit.core.tools.system.AndroidPrivilegedCommandTarget
import java.io.File
import java.util.UUID
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import moe.shizuku.server.IShizukuService
import org.json.JSONArray
import org.json.JSONObject
import rikka.shizuku.Shizuku

/** Android package operations invoked through the owner interaction channel. */
internal class AndroidPackageOperations(
    private val context: Activity,
    private val uiServer: AndroidUiServer,
    private val uiAutomation: AndroidUiAutomation,
) {
    private val pm = context.packageManager
    private val uninstaller = AndroidAppUninstaller(context)

    /** Executes one package operation and returns its verified outcome. */
    fun execute(operation: String, params: JSONObject): JSONObject = when (operation) {
        "application_update_base" -> updateBase()
        "install_app" -> install(params.getString("path"))
        "uninstall_app" -> uninstall(packageName(params))
        "list_installed_apps" -> list(params.getBoolean("includeSystemApps"))
        "start_app" -> start(packageName(params), params.optString("activity", "").takeIf { it.isNotBlank() && it != "null" })
        "stop_app" -> stop(packageName(params))
        "get_app_usage_time" -> usage(params)
        else -> throw IllegalArgumentException("Unsupported Android package operation: $operation")
    }

    /** Exposes only a monolithic APK; split installations require their complete package set. */
    private fun updateBase(): JSONObject {
        val info = context.applicationInfo
        val path = if (info.splitSourceDirs.isNullOrEmpty()) info.sourceDir else JSONObject.NULL
        return JSONObject().put("path", path)
    }

    private fun packageName(params: JSONObject): String {
        val name = params.getString("packageName")
        require(name.matches(Regex("[A-Za-z0-9_]+(\\.[A-Za-z0-9_]+)+"))) { "Invalid Android package name" }
        return name
    }

    private fun result(operation: String, name: String, details: String) = JSONObject()
        .put("operationType", operation).put("packageName", name)
        .put("success", true).put("details", details)

    private fun install(path: String): JSONObject {
        val file = File(path)
        require(file.isAbsolute && file.isFile && file.canRead()) { "APK is not a readable absolute file: $path" }
        val info = pm.getPackageArchiveInfo(file.absolutePath, 0)
            ?: throw IllegalArgumentException("File is not a valid APK: $path")
        if (info.packageName == context.packageName && AndroidPrivilegeAuthorization.isShizukuAuthorized()) {
            // Explicit path selection at entry: when Shizuku is authorized we take ONLY the silent shell
            // path. Failures are surfaced verbatim to the update UI (never silently falling back to the
            // system installer, which masks bugs in the new path).
            return installSelfWithPrivilegedPm(file, info.longVersionCode)
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O && !pm.canRequestPackageInstalls()) {
            context.startActivity(Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                Uri.parse("package:${context.packageName}")).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
            return result("install_app", info.packageName,
                context.getString(app.operit.R.string.operit_allow_package_installs))
                .put("installState", "permission_required")
        }
        AndroidFileOpener(context).open(file, null, null)
        return result("install_app", info.packageName, context.getString(app.operit.R.string.operit_confirm_system_installer))
            .put("installState", "installer_opened")
    }

    /**
     * Installs an update for this app silently through an authorized Shizuku shell.
     *
     * Never falls back to another installer on failure: any staging or launch failure throws with the
     * concrete reason. Returns `restart_required` (not `completed`) because `pm install` has not run
     * yet — the caller stops its gateway and exits cleanly before the detached script installs.
     *
     * The APK is staged into /data/local/tmp (readable by shell) via Shizuku stdin because the
     * shell user cannot read the app's private storage. Installation and relaunch then run in a
     * detached session so killing this app during replacement cannot abort the follow-up launch.
     */
    private fun installSelfWithPrivilegedPm(file: File, targetVersionCode: Long): JSONObject {
        val server = Shizuku.getBinder() ?: throw IllegalStateException("Shizuku 已授权但 binder 不可用，未执行静默安装")
        val pkgManager = context.packageManager
        val currentVersionCode = pkgManager.getPackageInfo(context.packageName, 0).longVersionCode
        // CI passes fixed --build-number 2087 from pubspec.yaml; the incrementing build identity lives
        // in CORE_VERSION (e.g. .40/.41). Reject only strictly older versionCode, and verify
        // post-restart identity by installed APK SHA-256 rather than versionCode.
        check(targetVersionCode >= currentVersionCode) {
            "拒绝安装更低版本 APK（目标 versionCode=$targetVersionCode，当前=$currentVersionCode）"
        }
        val targetApkSha256 = sha256Hex(file)
        val token = UUID.randomUUID().toString().replace("-", "").take(12)
        val stagedApk = "/data/local/tmp/.operit-update-$token.apk"
        val logFile = "/data/local/tmp/.operit-update-$token.log"
        val pkg = context.packageName

        // Stage the APK through a Shizuku-owned process stdin into /data/local/tmp.
        val copyService = Executors.newCachedThreadPool()
        try {
            val copyProcess = IShizukuService.Stub.asInterface(server).newProcess(
                arrayOf("/system/bin/sh", "-c", "cat > '$stagedApk' && chmod 644 '$stagedApk'"),
                null, "/",
            )
            try {
                val stderrFuture = copyService.submit<String> {
                    ParcelFileDescriptor.AutoCloseInputStream(copyProcess.errorStream).use { stream ->
                        stream.readBytes().toString(Charsets.UTF_8)
                    }
                }
                val copyFuture = copyService.submit {
                    file.inputStream().use { input ->
                        ParcelFileDescriptor.AutoCloseOutputStream(copyProcess.outputStream).use { output ->
                            input.copyTo(output, 256 * 1024)
                            output.flush()
                        }
                    }
                    true
                }
                copyFuture.get(120, TimeUnit.SECONDS)
                val exitFuture = copyService.submit<Int> { copyProcess.waitFor() }
                val exitCode = exitFuture.get(30, TimeUnit.SECONDS)
                val stderrText = stderrFuture.get(5, TimeUnit.SECONDS)
                check(exitCode == 0) { "Failed to stage APK for shell installation (exit=$exitCode): $stderrText" }
            } finally {
                runCatching { copyProcess.destroy() }
            }
        } finally {
            copyService.shutdownNow()
        }

        // Detached session (setsid): survives Shizuku client cleanup and app process death.
        val statusFile = "/data/local/tmp/.operit-update-status-$pkg-$token.log"
        // The detached script records PM_EXIT and target versionCode outside the app sandbox so a
        // restarted process can verify whether installation actually succeeded. Token suffix prevents
        // two consecutive updates from overwriting each other's status file.
        // Note: -d allows replacing same versionCode (CI pins build-number 2087 for every build);
        // strictly lower versionCode is already rejected above by targetVersionCode >= currentVersionCode.
        val installScript = "echo 'START:$targetVersionCode' > '$statusFile'; " +
            "sleep 3; " +
            "/system/bin/pm install -r -d '$stagedApk' > '$logFile' 2>&1; " +
            "__rc=$?; echo PM_EXIT:\$__rc >> '$logFile'; " +
            "if [ \$__rc -eq 0 ]; then echo 'OK:$targetVersionCode' >> '$statusFile'; else echo 'FAIL:\$__rc' >> '$statusFile'; fi; " +
            "/system/bin/am start -a android.intent.action.MAIN -c android.intent.category.LAUNCHER -p '$pkg' >/dev/null 2>&1; " +
            "rm -f '$stagedApk' '$logFile'; " +
            "( sleep 900; rm -f '$statusFile' ) >/dev/null 2>&1 &"
        val launchCommand = "setsid /system/bin/sh -c ${shellQuote(installScript)} </dev/null >/dev/null 2>&1 &"
        val launcherProcess = IShizukuService.Stub.asInterface(server).newProcess(
            arrayOf("/system/bin/sh", "-c", launchCommand),
            null, "/",
        )
        try {
            launcherProcess.outputStream.close()
            ParcelFileDescriptor.AutoCloseInputStream(launcherProcess.errorStream).use { it.readBytes() }
            val code = launcherProcess.waitFor()
            check(code == 0) { "Failed to launch detached pm install script (exit=$code)" }
        } finally {
            runCatching { launcherProcess.destroy() }
        }

        // Persist intent for post-restart verification (best-effort read on next launch).
        context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE).edit()
            .putLong(PREF_PENDING_VERSION_CODE, targetVersionCode)
            .putString(PREF_TARGET_SHA256, targetApkSha256)
            .putString(PREF_STATUS_PATH, statusFile)
            .remove(PREF_FINAL_REPORT)
            .putLong(PREF_STARTED_AT, System.currentTimeMillis())
            .commit()
        return result("install_app", pkg, "静默安装脚本已启动（后台执行，完成后自动重启回到新版）；正在准备退出当前进程…")
            .put("installState", "restart_required")
    }

    private fun shellQuote(value: String): String = "'" + value.replace("'", "'\\''") + "'"

    /** Reports success only after system confirmation and package removal verification. */
    private fun uninstall(name: String): JSONObject {
        uninstaller.uninstall(name)
        return result("uninstall_app", name, "Application uninstalled; removal verified")
    }

    /** Routes system uninstall confirmation to its pending host call. */
    fun onActivityResult(requestCode: Int, resultCode: Int): Boolean =
        uninstaller.onActivityResult(requestCode, resultCode)

    /** Cancels package operations whose Activity owner is being detached. */
    fun release() {
        uninstaller.release()
    }

    private fun list(includeSystem: Boolean): JSONObject {
        val packages = pm.getInstalledApplications(0).asSequence()
            .filter { includeSystem || !isSystem(it) }
            .map { it.packageName }.sorted().toList()
        return JSONObject().put("includesSystemApps", includeSystem).put("packages", JSONArray(packages))
    }

    /** Uses native standalone windows when this Host has privileged Android authorization. */
    private fun start(name: String, activity: String?): JSONObject {
        val intent = if (activity == null) {
            pm.getLaunchIntentForPackage(name)
                ?: throw IllegalStateException("No launchable activity found for $name")
        } else {
            Intent(Intent.ACTION_MAIN).setClassName(name, if (activity.startsWith('.')) name + activity else activity)
        }
        if (uiServer.isAuthorized()) {
            val component = intent.component ?: error("Application launch intent has no component")
            uiAutomation.launch(component.flattenToString())
            return result("start_app", name, "Application launched in its native window; select it with list_windows and focus_window")
        }
        context.startActivity(intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        return result("start_app", name, "Launch requested")
    }

    private fun stop(name: String): JSONObject {
        pm.getPackageInfo(name, 0)
        val target = when {
            AndroidPrivilegeAuthorization.isShizukuAuthorized() -> AndroidPrivilegedCommandTarget.Shizuku
            AndroidPrivilegeAuthorization.hasRootConsent(context) -> AndroidPrivilegedCommandTarget.RootAuto
            else -> throw SecurityException("Force stopping apps requires authorized Shizuku or Root")
        }
        val response = AndroidPrivilegedCommandExecutor.execute(
            context, target, "am force-stop '$name'", rootSettings = AndroidPrivilegeAuthorization.rootExecutionSettings(context),
        )
        check(response.exitCode == 0) { "Force stop failed: ${response.stderrText()}" }
        uiServer.closePackage(name)
        return result("stop_app", name, "Force stop completed")
    }

    private fun usage(params: JSONObject): JSONObject {
        val hours = params.getInt("sinceHours")
        val limit = params.getInt("limit")
        val includeSystem = params.getBoolean("includeSystemApps")
        val requested = params.getString("packageName").trim().takeIf { it.isNotEmpty() }
        require(hours > 0 && limit > 0) { "Usage hours and limit must be positive" }
        val appOps = context.getSystemService(Context.APP_OPS_SERVICE) as AppOpsManager
        @Suppress("DEPRECATION")
        val mode = appOps.checkOpNoThrow(AppOpsManager.OPSTR_GET_USAGE_STATS, Process.myUid(), context.packageName)
        check(mode == AppOpsManager.MODE_ALLOWED) { "Android usage access is not granted; enable it in system settings" }
        val end = System.currentTimeMillis()
        val start = end - hours.toLong() * 60L * 60L * 1000L
        val manager = context.getSystemService(Context.USAGE_STATS_SERVICE) as UsageStatsManager
        val entries = manager.queryAndAggregateUsageStats(start, end).values.mapNotNull { stats ->
            if (requested != null && stats.packageName != requested) return@mapNotNull null
            val info = try { pm.getApplicationInfo(stats.packageName, 0) } catch (_: android.content.pm.PackageManager.NameNotFoundException) { return@mapNotNull null }
            val system = isSystem(info)
            if (!includeSystem && system && requested == null) return@mapNotNull null
            JSONObject().put("packageName", stats.packageName)
                .put("appName", pm.getApplicationLabel(info).toString())
                .put("totalForegroundTimeMs", stats.totalTimeInForeground)
                .put("lastTimeUsed", stats.lastTimeUsed).put("isSystemApp", system)
        }.sortedByDescending { it.getLong("totalForegroundTimeMs") }
        return JSONObject().put("startTime", start).put("endTime", end).put("sinceHours", hours)
            .put("requestedPackageName", requested ?: JSONObject.NULL).put("includesSystemApps", includeSystem)
            .put("totalEntries", entries.size).put("entries", JSONArray(entries.take(limit)))
    }

    private fun isSystem(info: ApplicationInfo): Boolean =
        info.flags and (ApplicationInfo.FLAG_SYSTEM or ApplicationInfo.FLAG_UPDATED_SYSTEM_APP) != 0

    companion object {
        private const val PREFS_NAME = "operit_self_update_verify"
        private const val PREF_PENDING_VERSION_CODE = "pending_version_code"
        private const val PREF_TARGET_SHA256 = "target_sha256"
        private const val PREF_STATUS_PATH = "status_path"
        private const val PREF_STARTED_AT = "started_at"
        private const val PREF_FINAL_REPORT = "final_report"
        private const val PREF_NEXT_HASH_AT = "next_hash_at"

        /**
         * Non-destructive peek at self-update verification state.
         * Returns null when no update is pending or awaiting Dart acknowledgement.
         * A terminal report is persisted in PREF_FINAL_REPORT until ackSelfUpdateVerification is called.
         */
        @Volatile
        private var selfUpdateVerifyThread: java.lang.Thread? = null

        /**
         * Ensures at most one background verification poller runs per process.
         * Must be called only when there is a pending self-update record (so a plain cold start
         * never spawns a poller).
         */
        internal fun ensureSelfUpdateVerificationPoller(context: Context, onFailureNotice: (String) -> Unit) {
            synchronized(this) {
                val existing = selfUpdateVerifyThread
                if (existing != null && existing.isAlive) return
                val appContext = context.applicationContext
                val t = java.lang.Thread({
                    try {
                        for (round in 0 until 220) {
                            val report = peekSelfUpdateVerification(appContext) ?: return@Thread
                            if (!report.contains("仍在后台进行中")) {
                                if (report.startsWith("静默安装未生效")) {
                                    app.operit.util.AppLogger.e("SelfUpdate", report)
                                    onFailureNotice(report)
                                } else {
                                    app.operit.util.AppLogger.d("SelfUpdate", report)
                                }
                                return@Thread
                            }
                            java.lang.Thread.sleep(3_000L)
                        }
                    } catch (error: Throwable) {
                        app.operit.util.AppLogger.e("SelfUpdate", "Self-update verification failed: ${error.message}")
                    }
                }, "operit-self-update-verify")
                selfUpdateVerifyThread = t
                t.start()
            }
        }

        /**
         * Non-destructive peek at self-update verification state (accepts Context; runs IO).
         * Callers MUST invoke this on a background thread.
         * Returns null when no update is pending or awaiting Dart acknowledgement.
         * A terminal report is persisted in PREF_FINAL_REPORT until ackSelfUpdateVerification is called.
         */
        internal fun peekSelfUpdateVerification(context: Context): String? {
            val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            val cachedFinal = prefs.getString(PREF_FINAL_REPORT, null)
            if (!cachedFinal.isNullOrEmpty()) return cachedFinal
            val pending = prefs.getLong(PREF_PENDING_VERSION_CODE, 0L)
            if (pending <= 0L) return null
            val targetSha = prefs.getString(PREF_TARGET_SHA256, "") ?: ""
            val statusPath = prefs.getString(PREF_STATUS_PATH, "") ?: ""
            val statusText = readSelfUpdateStatusFile(statusPath)
            // State file lives in /data/local/tmp which Android SELinux often hides from the App
            // process (statusText == STATUS_FILE_UNREADABLE or ""). Grace period 90s avoids hashing
            // during active install; after that, hash at most every ~15s (throttled via nextHashAt).
            // CRITICAL: never persist a failure report merely because SHA has not changed yet while
            // install may still be running — only persist terminal report on shaMatched, explicit
            // FAIL: from pm, or the 10-minute hard timeout.
            val now = System.currentTimeMillis()
            val elapsed = now - prefs.getLong(PREF_STARTED_AT, 0L)
            val pmFailedEarly = statusText.contains("FAIL:")
            val nextHashAt = prefs.getLong(PREF_NEXT_HASH_AT, 0L)
            if (!pmFailedEarly && elapsed < 90_000L) {
                return "上次静默安装仍在后台进行中（目标 versionCode=$pending）"
            }
            if (!pmFailedEarly && now < nextHashAt) {
                return "上次静默安装仍在后台进行中（目标 versionCode=$pending）"
            }
            prefs.edit().putLong(PREF_NEXT_HASH_AT, now + 15_000L).apply()
            // Do NOT swallow sha256 IO errors into "" — propagate so Dart logs and retries next tick.
            val currentApkSha = sha256Hex(File(context.applicationInfo.sourceDir))
            val decision = evaluateSelfUpdatePeek(targetSha, currentApkSha, statusText, elapsed)
            if (!decision.terminal) return decision.report
            prefs.edit().putString(PREF_FINAL_REPORT, decision.report).apply()
            return decision.report
        }

        internal fun readSelfUpdateStatusFile(statusPath: String): String {
            return try {
                val statusFile = java.io.File(statusPath)
                when {
                    statusPath.isEmpty() || !statusFile.exists() -> ""
                    !statusFile.canRead() -> "STATUS_FILE_UNREADABLE"
                    else -> statusFile.readText(Charsets.UTF_8)
                }
            } catch (error: Throwable) {
                // Never silently swallow: log the concrete exception type and surface it in status snippet.
                app.operit.util.AppLogger.e("SelfUpdate", "Status file read failed ($statusPath): ${error.javaClass.simpleName}: ${error.message}")
                "STATUS_FILE_READ_ERROR:${error.javaClass.simpleName}"
            }
        }

        internal data class SelfUpdatePeekDecision(val terminal: Boolean, val report: String)

        /**
         * Pure decision for post-restart verification peek:
         * terminal ONLY when SHA matches, pm explicitly reported FAIL:, or elapsed >= 10-minute timeout.
         * Otherwise stays non-terminal (in-progress) so a slow pm install (>90s) is never misreported.
         */
        internal fun evaluateSelfUpdatePeek(
            targetSha: String,
            currentApkSha: String,
            statusText: String,
            elapsedMs: Long,
        ): SelfUpdatePeekDecision {
            val shaMatched = targetSha.isNotEmpty() && currentApkSha.equals(targetSha, ignoreCase = true)
            val pmFailed = statusText.contains("FAIL:")
            val timedOut = elapsedMs >= 10 * 60 * 1000L
            if (shaMatched || pmFailed || timedOut) {
                return SelfUpdatePeekDecision(true, buildSelfUpdateVerificationReport(targetSha, currentApkSha, statusText))
            }
            return SelfUpdatePeekDecision(false, "上次静默安装仍在后台进行中（当前 APK SHA 尚未切换，15s 后复检）")
        }

        /** Called only after Dart has received and displayed the terminal report. */
        internal fun ackSelfUpdateVerification(context: Context) {
            val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            val statusPath = prefs.getString(PREF_STATUS_PATH, "") ?: ""
            if (statusPath.isNotEmpty()) {
                runCatching { java.io.File(statusPath).delete() }
            }
            prefs.edit().clear().apply()
        }

        internal fun buildSelfUpdateVerificationReport(
            targetSha: String,
            currentApkSha: String,
            statusText: String,
        ): String {
            val shaMatched = targetSha.isNotEmpty() && currentApkSha.equals(targetSha, ignoreCase = true)
            return if (shaMatched) {
                "静默安装已验证成功：已安装 APK SHA-256 与目标一致"
            } else {
                val snippet = when {
                    statusText == "STATUS_FILE_UNREADABLE" -> "状态文件不可读（Android 沙箱限制）"
                    statusText.isBlank() -> "安装状态文件尚未写入"
                    else -> statusText.trim()
                }
                "静默安装未生效：目标 APK SHA-256=${targetSha.take(12)}…，当前=${currentApkSha.take(12)}…。状态日志：$snippet"
            }
        }

        internal fun sha256Hex(file: File): String {
            val digest = java.security.MessageDigest.getInstance("SHA-256")
            file.inputStream().use { input ->
                val buffer = ByteArray(256 * 1024)
                while (true) {
                    val n = input.read(buffer)
                    if (n <= 0) break
                    digest.update(buffer, 0, n)
                }
            }
            return digest.digest().joinToString("") { "%02x".format(it) }
        }

        internal fun hasPendingSelfUpdateVerification(context: Context): Boolean =
            context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
                .getLong(PREF_PENDING_VERSION_CODE, 0L) > 0L
    }

    fun consumeSelfUpdateVerification(): String? = peekSelfUpdateVerification(context)
}
