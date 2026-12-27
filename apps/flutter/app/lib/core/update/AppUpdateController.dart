// ignore_for_file: file_names
import 'dart:async';
import 'dart:convert';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';

import '../../l10n/AppLocalization.dart';
import '../application/OperitBuildIdentity.dart';
import '../bridge/ProxyCoreRuntimeBridge.dart';
import '../logging/ClientLogger.dart';
import '../proxy/generated/CoreProxyClients.g.dart';
import 'AppUpdateModels.dart';
import 'AppUpdateBasePicker.dart';
import 'CoreAppUpdateBackend.dart';

/// Stores prompt acknowledgements and the mobile-data choice between sessions.
const String _settingsFileName = 'app_update.preferences.json';
const String _keyPromptedVersions = 'prompted_versions_v1';
const String _keyMeteredDownload = 'metered_download_v1';
const GeneratedCoreProxyClients _settingsClients = GeneratedCoreProxyClients(
  ProxyCoreRuntimeBridge(),
);

Future<Map<String, Object?>> _loadUpdateSettings() =>
    _settingsClients.preferencesPreferenceStorageManager.getPreferences(
      fileName: _settingsFileName,
      keys: const <String>[_keyPromptedVersions, _keyMeteredDownload],
    );

Future<void> _saveUpdateSettings(Map<String, Object?> values) =>
    _settingsClients.preferencesPreferenceStorageManager.setPreferences(
      fileName: _settingsFileName,
      values: values,
    );

/// Owns one check/download across expanded and collapsed sidebars and dialogs.
class AppUpdateController extends ChangeNotifier {
  /// Binds Core decisions and the platform-neutral installer picker.
  AppUpdateController({
    required AppUpdateBackend backend,
    this.enabled = true,
    Future<String?> Function() pickBase = pickAppUpdateBase,
    Future<void> Function(String) deleteSelection =
        deleteAppUpdateBaseSelection,
    Future<Map<String, Object?>> Function()? loadSettings,
    Future<void> Function(Map<String, Object?>)? saveSettings,
    DateTime Function()? clock,
  }) : _clock = clock ?? DateTime.now,
       _backend = backend,
       _pickBase = pickBase,
       _deleteSelection = deleteSelection,
       _loadSettings = loadSettings ?? _loadUpdateSettings,
       _saveSettings = saveSettings ?? _saveUpdateSettings {
    unawaited(_restoreSettings());
    unawaited(_loadSelfUpdateVerification());
  }

  /// Reads the native post-restart Shizuku self-update verification report and
  /// surfaces a failure to the user inside the update UI instead of hiding it in logcat.
  /// Uses non-destructive peek on the native side; persists until ackSelfUpdateVerification.
  Future<void> _loadSelfUpdateVerification() async {
    if (kIsWeb || defaultTargetPlatform != TargetPlatform.android) return;
    const channel = MethodChannel('operit/runtime');
    final stopwatch = Stopwatch()..start();
    for (var attempt = 0; attempt < 300; attempt++) {
      if (_disposed) return;
      try {
        final report = await channel.invokeMethod<String>(
          'peekSelfUpdateVerification',
        );
        if (report == null) {
          // No pending self-update (normal cold start): do not burn timer loops for 120s.
          // Long-running pm install after an actual update is tracked by the native singleton poller
          // and persisted in SharedPreferences until acked on a future launch.
          return;
        }
        if (report.contains('仍在后台进行中')) {
          await Future<void>.delayed(const Duration(seconds: 2));
          continue;
        }
        // Surface failure in UI FIRST, then acknowledge native persistence so a failure between
        // ack and _emit() can never cause the report to be lost without being shown.
        if (report.startsWith('静默安装未生效') && !_disposed) {
          error = report;
          phase = AppUpdatePhase.failed;
          _emit();
        }
        try {
          await channel.invokeMethod<void>('ackSelfUpdateVerification');
        } catch (ackError, ackStack) {
          ClientLogger.w(
            'Acknowledging self-update report failed',
            tag: 'AppUpdate',
            error: ackError,
            stackTrace: ackStack,
          );
        }
        return;
      } on MissingPluginException catch (exception, stack) {
        ClientLogger.w(
          'Self-update verification channel not ready (attempt $attempt)',
          tag: 'AppUpdate',
          error: exception,
          stackTrace: stack,
        );
      } catch (exception, stack) {
        ClientLogger.w(
          'Reading self-update verification failed (attempt $attempt)',
          tag: 'AppUpdate',
          error: exception,
          stackTrace: stack,
        );
      }
      await Future<void>.delayed(const Duration(seconds: 1));
    }
    ClientLogger.w(
      'Self-update verification gave up after ${stopwatch.elapsed.inSeconds}s of polling',
      tag: 'AppUpdate',
    );
  }

  static final instance = AppUpdateController(
    backend: CoreAppUpdateBackend(),
    enabled: !operitDebugVariant,
  );
  final bool enabled;
  final AppUpdateBackend _backend;
  final Future<String?> Function() _pickBase;
  final Future<void> Function(String) _deleteSelection;
  final Future<Map<String, Object?>> Function() _loadSettings;
  final Future<void> Function(Map<String, Object?>) _saveSettings;
  final DateTime Function() _clock;
  static const Duration autoCheckInterval = Duration(minutes: 30);
  static const Duration _initialRetryDelay = Duration(seconds: 30);
  static const Duration _maxRetryDelay = Duration(minutes: 10);
  AppUpdatePlan? plan;
  AppUpdatePhase phase = AppUpdatePhase.idle;
  AppUpdateRelease? release;
  String? packageReceipt;
  String? error;
  int receivedBytes = 0;
  int? totalBytes;
  AppUpdatePreparationProgress? preparation;
  final Stopwatch _preparationClock = Stopwatch();
  Timer? _preparationTimer;
  bool restartRequired = false;
  String? installMessage;
  String? downloadSource;
  bool changingDownloadOptions = false;
  final Set<String> _promptedVersions = <String>{};
  bool _settingsLoaded = false;
  bool _meteredDownloadAllowed = true;
  bool _disposed = false;
  bool _startupCheckAttempted = false;
  bool _cancelRequested = false;
  StreamSubscription<AppUpdateNetwork>? _networkSubscription;
  AppUpdateNetwork _network = AppUpdateNetwork.offline;
  bool _background = false;
  String? _backgroundAttempt;
  String? _browserDownloadVersion;
  DateTime? _lastCheckStartedAt;
  Timer? _retryTimer;
  Duration _retryDelay = _initialRetryDelay;

  bool get visible => release != null;

  /// Loads manual choices from the same catalog used by Core's speed test.
  Future<List<String>> downloadSources() => _backend.downloadSources();

  /// Waits for cancellation to release Core ownership before changing download routes.
  Future<void> _stopTransfer() async {
    if (!busy) return;
    if (phase != AppUpdatePhase.selectingSource &&
        phase != AppUpdatePhase.downloading) {
      throw StateError('The update is processing files; wait for it to finish');
    }
    final stopped = Completer<void>();

    /// Resolves only when the entire attempt has handled cancellation.
    void changed() {
      if (!busy && !stopped.isCompleted) stopped.complete();
    }

    addListener(changed);
    try {
      _cancelRequested = true;
      _backgroundAttempt = release?.version;
      await _backend.cancelDownload();
      changed();
      await stopped.future;
    } finally {
      removeListener(changed);
    }
  }

  /// Restarts an active download on exactly the user's selected source.
  Future<void> changeDownloadSource(String? source) async {
    if (changingDownloadOptions || source == downloadSource) return;
    changingDownloadOptions = true;
    final resume = busy;
    _emit();
    try {
      await _stopTransfer();
      await _backend.selectSource(source);
      downloadSource = source;
    } finally {
      changingDownloadOptions = false;
      _emit();
    }
    if (resume) await start();
  }

  /// Stops the in-app transfer before handing the exact full installer to a browser.
  Future<Uri> prepareBrowserDownload() async {
    if (changingDownloadOptions) {
      throw StateError('Download options are changing');
    }
    changingDownloadOptions = true;
    _emit();
    try {
      final url = await _backend.fullDownloadUrl(release!, downloadSource);
      _backgroundAttempt = release!.version;
      await _stopTransfer();
      _browserDownloadVersion = release!.version;
      return url;
    } finally {
      changingDownloadOptions = false;
      _emit();
    }
  }

  /// Shares reminder state across sidebar rebuilds for this application session.
  bool get hasUnpromptedUpdate =>
      release != null && !_promptedVersions.contains(release!.version);

  /// A verified installer earns exactly one automatic reminder per version.
  bool get hasUnpromptedReadyUpdate =>
      _settingsLoaded &&
      release != null &&
      packageReceipt != null &&
      !_promptedVersions.contains(release!.version);

  /// Whether background preparation may use metered (mobile-data) connections.
  bool get meteredDownloadAllowed => _meteredDownloadAllowed;

  void markUpdatePrompted() {
    final selected = release;
    if (selected == null || !_promptedVersions.add(selected.version)) return;
    _trimPromptedVersions();
    unawaited(_persistSettings());
  }

  /// Applies the mobile-data choice to waiting and active background transfers.
  void setMeteredDownloadAllowed(bool allowed) {
    if (_meteredDownloadAllowed == allowed) return;
    _meteredDownloadAllowed = allowed;
    _emit();
    unawaited(_persistSettings());
    if (_disposed) return;
    if (!allowed &&
        _background &&
        !_cancelRequested &&
        _network == AppUpdateNetwork.restricted &&
        phase != AppUpdatePhase.planning) {
      _backgroundAttempt = null;
      _cancelRequested = true;
      unawaited(_cancelBackground());
    }
    if (allowed && _network != AppUpdateNetwork.offline) {
      _retryTimer?.cancel();
      _retryTimer = null;
      if (!_cancelRequested) _backgroundAttempt = null;
      unawaited(_prefetch());
    }
  }

  /// Keeps the acknowledgement history bounded while preserving recent versions.
  void _trimPromptedVersions() {
    while (_promptedVersions.length > 50) {
      _promptedVersions.remove(_promptedVersions.first);
    }
  }

  /// Restores acknowledgements and the mobile-data choice before any reminder.
  Future<void> _restoreSettings() async {
    try {
      final values = await _loadSettings();
      final raw = values[_keyPromptedVersions];
      if (raw is String) {
        final decoded = jsonDecode(raw);
        if (decoded is List) {
          _promptedVersions.addAll(decoded.whereType<String>());
          _trimPromptedVersions();
        }
      }
      final metered = values[_keyMeteredDownload];
      if (metered is bool) _meteredDownloadAllowed = metered;
    } catch (exception, stack) {
      // A missing or unreadable preference file must not block update reminders.
      ClientLogger.w(
        'Update preferences load failed',
        tag: 'AppUpdate',
        error: exception,
        stackTrace: stack,
      );
    } finally {
      _settingsLoaded = true;
      _emit();
      if (!_disposed && phase == AppUpdatePhase.available && _backgroundAllowed) {
        unawaited(_prefetch());
      }
    }
  }

  Future<void> _persistSettings() async {
    try {
      await _saveSettings(<String, Object?>{
        _keyPromptedVersions: jsonEncode(_promptedVersions.toList()),
        _keyMeteredDownload: _meteredDownloadAllowed,
      });
    } catch (exception, stack) {
      ClientLogger.w(
        'Update preferences save failed',
        tag: 'AppUpdate',
        error: exception,
        stackTrace: stack,
      );
    }
  }

  bool get busy => switch (phase) {
    AppUpdatePhase.planning ||
    AppUpdatePhase.validatingBase ||
    AppUpdatePhase.selectingSource ||
    AppUpdatePhase.reconstructing ||
    AppUpdatePhase.downloading ||
    AppUpdatePhase.preparing ||
    AppUpdatePhase.installing => true,
    _ => false,
  };
  double? get progress => totalBytes != null && totalBytes! > 0
      ? (receivedBytes / totalBytes!).clamp(0.0, 1.0)
      : null;

  /// Shows time spent in local processing, including native compression waits.
  Duration get preparationElapsed => _preparationClock.elapsed;

  /// Keeps visible activity independent of the frequency of native progress callbacks.
  void _startPreparation() {
    if (_disposed) return;
    phase = AppUpdatePhase.reconstructing;
    _preparationClock.start();
    _preparationTimer ??= Timer.periodic(
      const Duration(seconds: 1),
      (_) => _emit(),
    );
  }

  /// Stops repaint ticks whenever local processing finishes or yields to transfer.
  void _stopPreparation() {
    _preparationClock.stop();
    _preparationTimer?.cancel();
    _preparationTimer = null;
  }

  void _emit() {
    if (!_disposed) notifyListeners();
  }

  /// Requests native discovery; the core owns check caching and release selection.
  Future<void> check({bool force = false}) async {
    if (!enabled) return;
    _networkSubscription ??= _backend.backgroundNetwork.distinct().listen(
      _networkChanged,
      onError: (Object error, StackTrace stack) {
        _networkChanged(AppUpdateNetwork.offline);
        ClientLogger.w(
          'Update network status unavailable',
          tag: 'AppUpdate',
          error: error,
          stackTrace: stack,
        );
      },
    );
    if (busy || phase == AppUpdatePhase.checking || packageReceipt != null) {
      return;
    }
    if (!force &&
        (phase == AppUpdatePhase.awaitingBase ||
            phase == AppUpdatePhase.awaitingPermission ||
            phase == AppUpdatePhase.awaitingInstall)) {
      // Periodic/foreground refreshes must not interrupt a step waiting on the user.
      return;
    }
    final now = _clock();
    if (!force &&
        _lastCheckStartedAt != null &&
        now.difference(_lastCheckStartedAt!) < autoCheckInterval) {
      return;
    }
    _lastCheckStartedAt = now;
    final previousVersion = release?.version;
    phase = AppUpdatePhase.checking;
    _emit();
    try {
      final next = await _backend.check(force: force);
      if (_disposed) return;
      release = next;
      error = null;
      phase = release == null ? AppUpdatePhase.idle : AppUpdatePhase.available;
      if (force || next?.version != previousVersion || next == null) {
        _backgroundAttempt = null;
        _browserDownloadVersion = null;
        _retryTimer?.cancel();
        _retryTimer = null;
        _retryDelay = _initialRetryDelay;
      }
    } catch (exception, stack) {
      // Network failure must not interrupt startup or erase an already known update.
      error = exception.toString();
      phase = release == null ? AppUpdatePhase.idle : AppUpdatePhase.available;
      ClientLogger.w(
        'Application update check failed',
        tag: 'AppUpdate',
        error: exception,
        stackTrace: stack,
      );
    }
    _emit();
    unawaited(_prefetch());
  }

  /// Runs the automatic update check once for this application process.
  Future<void> checkAtStartup() async {
    if (_startupCheckAttempted) return;
    _startupCheckAttempted = true;
    await check();
  }

  /// Wi-Fi always prepares updates; metered connections follow the user's choice.
  bool get _backgroundAllowed =>
      _network != AppUpdateNetwork.offline &&
      (_network == AppUpdateNetwork.unmetered || _meteredDownloadAllowed);

  /// Cancels only transfers that the new connection cannot carry automatically.
  void _networkChanged(AppUpdateNetwork network) {
    final wasAllowed = _backgroundAllowed;
    _network = network;
    if (!_cancelRequested &&
        (network == AppUpdateNetwork.offline ||
            (!wasAllowed && _backgroundAllowed))) {
      _backgroundAttempt = null;
    }
    if (_background &&
        !_cancelRequested &&
        (network == AppUpdateNetwork.offline ||
            (phase != AppUpdatePhase.planning && !_backgroundAllowed))) {
      _backgroundAttempt = null;
      _cancelRequested = true;
      unawaited(_cancelBackground());
    }
    if (_backgroundAllowed) {
      _retryTimer?.cancel();
      _retryTimer = null;
    }
    if (network != AppUpdateNetwork.offline) unawaited(_prefetch());
  }

  /// Keeps an automatic cancellation failure in logs while suppressing installation locally.
  Future<void> _cancelBackground() async {
    try {
      await _backend.cancelDownload();
    } catch (exception, stack) {
      ClientLogger.w(
        'Background update cancellation failed',
        tag: 'AppUpdate',
        error: exception,
        stackTrace: stack,
      );
    }
  }

  /// Schedules a delayed retry after a transient background failure.
  void _scheduleRetry() {
    if (_disposed ||
        _retryTimer != null ||
        phase == AppUpdatePhase.ready ||
        release == null) {
      return;
    }
    final delay = _retryDelay;
    final nextMs = delay.inMilliseconds * 2;
    _retryDelay = Duration(
      milliseconds: nextMs > _maxRetryDelay.inMilliseconds
          ? _maxRetryDelay.inMilliseconds
          : nextMs,
    );
    _retryTimer = Timer(delay, () {
      _retryTimer = null;
      if (_disposed || phase == AppUpdatePhase.ready) return;
      if (!_backgroundAllowed) return;
      unawaited(_prefetch());
    });
  }

  /// Prepares one target quietly, without prompting for originals or invoking installation.
  Future<void> _prefetch() async {
    final selected = release;
    if (_disposed ||
        !_backgroundAllowed ||
        selected == null ||
        busy ||
        _retryTimer != null ||
        phase != AppUpdatePhase.available ||
        packageReceipt != null ||
        changingDownloadOptions ||
        _backgroundAttempt == selected.version ||
        _browserDownloadVersion == selected.version) {
      return;
    }
    _backgroundAttempt = selected.version;
    _background = true;
    _cancelRequested = false;
    plan = null;
    phase = AppUpdatePhase.planning;
    _emit();
    try {
      plan = await _backend.plan(selected);
      if (_disposed) return;
      if (plan!.mode == AppUpdateMode.needsBase && plan!.fullAvailable) {
        plan = await _backend.chooseFull(selected);
      }
      if (_disposed) return;
      if (plan!.mode == AppUpdateMode.needsBase ||
          plan!.mode == AppUpdateMode.unavailable) {
        // Missing a user-selected base or an unavailable route needs human action,
        // so keep the attempt marker instead of polling in a loop.
        phase = AppUpdatePhase.available;
        return;
      }
      if (!_backgroundAllowed || _cancelRequested) {
        if (!_backgroundAllowed && !_cancelRequested) {
          _backgroundAttempt = null;
        }
        phase = AppUpdatePhase.available;
        return;
      }
      await _download();
      if (phase == AppUpdatePhase.ready) {
        _retryDelay = _initialRetryDelay;
        _retryTimer?.cancel();
        _retryTimer = null;
      }
    } catch (exception, stack) {
      if (_disposed) return;
      phase = AppUpdatePhase.available;
      if (exception is AppUpdateCancelled) {
        // Network-loss or switch-off cancellations keep _backgroundAttempt cleared
        // by _networkChanged / setter and resume immediately; manual cancels keep it.
      } else {
        ClientLogger.w(
          'Background update preparation failed',
          tag: 'AppUpdate',
          error: exception,
          stackTrace: stack,
        );
        // Transient source/network failures must not pin this version forever.
        // Retry with bounded backoff once connectivity permits.
        _backgroundAttempt = null;
        _scheduleRetry();
      }
    } finally {
      _stopPreparation();
      _background = false;
      _emit();
      if (!_disposed &&
          _backgroundAllowed &&
          _backgroundAttempt == null &&
          _retryTimer == null &&
          phase != AppUpdatePhase.ready) {
        unawaited(_prefetch());
      }
    }
  }

  /// Calculates availability after the update dialog becomes visible.
  Future<void> start() async {
    final selected = release;
    if (selected == null ||
        busy ||
        changingDownloadOptions ||
        phase == AppUpdatePhase.checking) {
      return;
    }
    _browserDownloadVersion = null;
    error = null;
    _cancelRequested = false;
    restartRequired = false;
    try {
      if (packageReceipt == null) {
        phase = AppUpdatePhase.planning;
        _emit();
        plan = await _backend.plan(selected);
        if (!_acceptPlan()) return;
      }
      await _download();
    } catch (exception, stack) {
      _fail(exception, stack);
    }
  }

  /// Pauses for an original or acknowledges a plan with no usable transfer route.
  bool _acceptPlan() {
    switch (plan!.mode) {
      case AppUpdateMode.needsBase:
        phase = AppUpdatePhase.awaitingBase;
        _emit();
        return false;
      case AppUpdateMode.unavailable:
        phase = AppUpdatePhase.unavailable;
        _emit();
        return false;
      case AppUpdateMode.full:
      case AppUpdateMode.incremental:
        return true;
    }
  }

  /// Verifies a picker copy before any incremental transfer and lets users retry rejected files.
  Future<void> selectBase() async {
    if (phase != AppUpdatePhase.awaitingBase) return;
    phase = AppUpdatePhase.validatingBase;
    error = null;
    _emit();
    String? path;
    bool accepted = false;
    try {
      path = await _pickBase();
      if (path != null) {
        plan = await _backend.supplyBase(release!, path);
        accepted = true;
      }
    } on AppUpdateBaseMismatch {
      error = AppLocalizationContext.current.appUpdateBaseMismatch(
        '${plan!.baseVersion}',
      );
    } catch (exception, stack) {
      error = AppLocalizationContext.current.appUpdateBaseValidationFailed;
      ClientLogger.w(
        'Update base verification failed',
        tag: 'AppUpdate',
        error: exception,
        stackTrace: stack,
      );
    } finally {
      if (path != null) {
        try {
          await _deleteSelection(path);
        } catch (exception, stack) {
          ClientLogger.w(
            'Update picker cleanup failed',
            tag: 'AppUpdate',
            error: exception,
            stackTrace: stack,
          );
        }
      }
    }
    if (!accepted) {
      phase = AppUpdatePhase.awaitingBase;
      _emit();
      return;
    }
    if (!_acceptPlan()) return;
    try {
      await _download();
    } catch (exception, stack) {
      _fail(exception, stack);
    }
  }

  /// Applies the no-original choice to the same Core plan.
  Future<void> withoutBase() async {
    if (phase != AppUpdatePhase.awaitingBase) return;
    phase = AppUpdatePhase.planning;
    error = null;
    _emit();
    try {
      plan = await _backend.chooseFull(release!);
      if (!_acceptPlan()) return;
      await _download();
    } catch (exception, stack) {
      _fail(exception, stack);
    }
  }

  /// Lets a later update attempt recalculate routes after the acknowledgement is closed.
  void acknowledgeUnavailable() {
    if (phase != AppUpdatePhase.unavailable) return;
    plan = null;
    phase = AppUpdatePhase.available;
    _emit();
  }

  /// Downloads, reconstructs and verifies without invoking the installer.
  Future<void> _download() async {
    if (packageReceipt == null) {
      _stopPreparation();
      _preparationClock.reset();
      preparation = null;
      receivedBytes = 0;
      totalBytes = null;
      phase = AppUpdatePhase.selectingSource;
      _emit();
      packageReceipt = await _backend.download(
        release!,
        (received, total) {
          _stopPreparation();
          preparation = null;
          phase = AppUpdatePhase.downloading;
          receivedBytes = received;
          totalBytes = total;
          _emit();
        },
        onSelectingSource: () {
          _stopPreparation();
          preparation = null;
          phase = AppUpdatePhase.selectingSource;
          receivedBytes = 0;
          totalBytes = null;
          _emit();
        },
        onReconstructing: () {
          preparation = null;
          _startPreparation();
          _emit();
        },
        onPreparationProgress: (value) {
          preparation = value;
          _startPreparation();
          _emit();
        },
      );
    }
    if (_cancelRequested) throw const AppUpdateCancelled();
    _stopPreparation();
    phase = AppUpdatePhase.ready;
    _emit();
  }

  /// Installs only after an explicit confirmation, including the native restart handoff.
  Future<void> confirmInstall() async {
    if (packageReceipt == null || busy) return;
    phase = AppUpdatePhase.preparing;
    error = null;
    _emit();
    try {
      final result = await _backend.install(packageReceipt!);
      restartRequired = result.state == AppUpdateInstallState.restartRequired;
      installMessage = result.details;
      phase = result.state == AppUpdateInstallState.permissionRequired
          ? AppUpdatePhase.awaitingPermission
          : AppUpdatePhase.awaitingInstall;
      _emit();
      if (restartRequired) await restartToInstall();
    } catch (exception, stack) {
      _fail(exception, stack);
    }
  }

  /// Preserves prepared installers and applies typed cancellation and availability outcomes.
  void _fail(Object exception, StackTrace stack) {
    _stopPreparation();
    if (exception is AppUpdatePackageMissing) {
      packageReceipt = null;
      error = exception.toString();
      phase = AppUpdatePhase.failed;
    } else if (exception is AppUpdateCancelled) {
      error = null;
      phase = AppUpdatePhase.available;
      receivedBytes = 0;
      totalBytes = null;
    } else if (exception is AppUpdateUnavailable) {
      phase = AppUpdatePhase.unavailable;
      error = null;
    } else {
      error = exception.toString();
      phase = AppUpdatePhase.failed;
      ClientLogger.w(
        'Application update failed',
        tag: 'AppUpdate',
        error: exception,
        stackTrace: stack,
      );
    }
    _emit();
  }

  /// Cancels active download or reconstruction through the same Core token.
  Future<void> cancelDownload() async {
    if (phase != AppUpdatePhase.planning &&
        phase != AppUpdatePhase.selectingSource &&
        phase != AppUpdatePhase.downloading &&
        phase != AppUpdatePhase.reconstructing) {
      return;
    }
    _retryTimer?.cancel();
    _retryTimer = null;
    _cancelRequested = true;
    if (_background) _backgroundAttempt = release?.version;
    try {
      await _backend.cancelDownload();
    } catch (exception, stack) {
      error = AppLocalizationContext.current.appUpdateCancelDownloadFailed(
        '$exception',
      );
      ClientLogger.w(
        'Application update cancellation failed',
        tag: 'AppUpdate',
        error: exception,
        stackTrace: stack,
      );
      _emit();
    }
  }

  Future<void> restartToInstall() async {
    if (!restartRequired || packageReceipt == null || busy) return;
    phase = AppUpdatePhase.installing;
    error = null;
    _emit();
    try {
      await _backend.restartToInstall();
    } catch (exception) {
      error = exception.toString();
      phase = AppUpdatePhase.failed;
      _emit();
    }
  }

  @override
  void dispose() {
    _stopPreparation();
    _retryTimer?.cancel();
    _retryTimer = null;
    _disposed = true;
    unawaited(_networkSubscription?.cancel());
    unawaited(cancelDownload());
    super.dispose();
  }
}
