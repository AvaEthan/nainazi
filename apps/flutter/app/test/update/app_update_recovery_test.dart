import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:operit2/core/logging/ClientLogger.dart';
import 'package:operit2/core/update/AppUpdateController.dart';
import 'package:operit2/core/update/AppUpdateModels.dart';
import 'package:operit2/l10n/generated/app_localizations.dart';
import 'package:operit2/ui/features/update/AppUpdateDialog.dart';
import 'package:operit2/ui/features/update/AppUpdateReminderHost.dart';

import 'app_update_test.dart' show Backend, release;

class _RecoveryBackend extends Backend {
  int checks = 0;
  int failDownloads = 0;

  @override
  Future<AppUpdateRelease?> check({bool force = false}) async {
    checks++;
    return super.check(force: force);
  }

  @override
  Future<String> download(
    AppUpdateRelease r,
    AppUpdateProgress progress, {
    void Function()? onSelectingSource,
    void Function()? onReconstructing,
    void Function(AppUpdatePreparationProgress)? onPreparationProgress,
  }) async {
    if (failDownloads > 0) {
      failDownloads--;
      downloads++;
      throw StateError('temporary source failure');
    }
    return super.download(
      r,
      progress,
      onSelectingSource: onSelectingSource,
      onReconstructing: onReconstructing,
      onPreparationProgress: onPreparationProgress,
    );
  }
}

void main() {
  setUpAll(ClientLogger.initialize);
  setUp(() {
    final dispatcher = TestWidgetsFlutterBinding.instance.platformDispatcher;
    dispatcher.localesTestValue = const [Locale('zh')];
    addTearDown(dispatcher.clearLocalesTestValue);
  });

  testWidgets('transient background download failure retries with backoff and becomes ready', (
    tester,
  ) async {
    final network = StreamController<AppUpdateNetwork>.broadcast();
    addTearDown(network.close);
    final backend = _RecoveryBackend()
      ..failDownloads = 1
      ..network = network.stream;
    final controller = AppUpdateController(
      backend: backend,
      loadSettings: () async => <String, Object?>{},
      saveSettings: (values) async {},
    );
    addTearDown(controller.dispose);
    await controller.check();
    await tester.pump();
    network.add(AppUpdateNetwork.unmetered);
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 50));
    // First attempt failed; controller stays available with a backoff timer.
    expect(controller.phase, AppUpdatePhase.available);
    expect(backend.downloads, 1);
    // Before the 30s backoff elapses no extra attempt fires.
    await tester.pump(const Duration(seconds: 10));
    expect(backend.downloads, 1);
    await tester.pump(const Duration(seconds: 25));
    await tester.pump();
    expect(backend.downloads, 2);
    expect(controller.phase, AppUpdatePhase.ready);
  });

  testWidgets('restricted network with metered switch off does not call plan', (
    tester,
  ) async {
    final network = StreamController<AppUpdateNetwork>.broadcast();
    addTearDown(network.close);
    final backend = _RecoveryBackend()..network = network.stream;
    final controller = AppUpdateController(
      backend: backend,
      loadSettings: () async => <String, Object?>{'metered_download_v1': false},
      saveSettings: (values) async {},
    );
    addTearDown(controller.dispose);
    await controller.check();
    await tester.pump();
    network.add(AppUpdateNetwork.restricted);
    await tester.pump();
    await tester.pump(const Duration(seconds: 1));
    expect(backend.plans, 0);
    expect(backend.downloads, 0);
    expect(controller.phase, AppUpdatePhase.available);
  });

  test('non-force check refreshes after interval and resets a parked version for the new one', () async {
    var now = DateTime(2026, 1, 1, 12);
    final network = StreamController<AppUpdateNetwork>.broadcast();
    addTearDown(network.close);
    final backend = _RecoveryBackend()
      ..mode = AppUpdateMode.needsBase
      ..fullAvailable = false
      ..network = network.stream;
    final controller = AppUpdateController(
      backend: backend,
      clock: () => now,
      loadSettings: () async => <String, Object?>{},
      saveSettings: (values) async {},
    );
    addTearDown(controller.dispose);
    await controller.check();
    network.add(AppUpdateNetwork.unmetered);
    await Future<void>.delayed(Duration.zero);
    // 1.1.0 needs a user-selected base, so automatic prefetch parks this version.
    expect(controller.phase, AppUpdatePhase.available);
    expect(backend.downloads, 0);
    expect(backend.plans, 1);

    // Immediate re-check within the throttle window is skipped.
    await controller.check();
    expect(backend.checks, 1);

    // After the interval a non-force check runs again and unlocks the new version.
    now = now.add(
      AppUpdateController.autoCheckInterval + const Duration(minutes: 1),
    );
    backend
      ..mode = AppUpdateMode.full
      ..fullAvailable = true
      ..availableRelease = AppUpdateRelease(
        currentVersion: release.currentVersion,
        version: '1.2.0',
        releasePageUrl: release.releasePageUrl,
      );
    await controller.check();
    await Future<void>.delayed(Duration.zero);
    expect(backend.checks, 2);
    expect(controller.release!.version, '1.2.0');
    expect(controller.phase, AppUpdatePhase.ready);
    expect(backend.downloads, 1);
  });

  test('cancelDownload during planning prevents background download from starting', () async {
    final network = StreamController<AppUpdateNetwork>.broadcast();
    addTearDown(network.close);
    final planning = Completer<void>();
    final backend = _RecoveryBackend()
      ..network = network.stream
      ..planning = planning;
    final controller = AppUpdateController(
      backend: backend,
      loadSettings: () async => <String, Object?>{},
      saveSettings: (values) async {},
    );
    addTearDown(controller.dispose);
    await controller.check();
    network.add(AppUpdateNetwork.unmetered);
    await Future<void>.delayed(Duration.zero);
    expect(controller.phase, AppUpdatePhase.planning);
    await controller.cancelDownload();
    planning.complete();
    await Future<void>.delayed(Duration.zero);
    expect(controller.phase, AppUpdatePhase.available);
    expect(backend.downloads, 0);
  });

  testWidgets('global reminder host prompts on screens without a sidebar badge and installs directly', (
    tester,
  ) async {
    final network = StreamController<AppUpdateNetwork>.broadcast();
    addTearDown(network.close);
    final backend = _RecoveryBackend()
      ..network = network.stream
      ..downloadPending = Completer<String>();
    final store = <String, Object?>{};
    final controller = AppUpdateController(
      backend: backend,
      loadSettings: () async => Map<String, Object?>.of(store),
      saveSettings: (values) async => store.addAll(values),
    );
    addTearDown(controller.dispose);
    await controller.check();
    await tester.pumpWidget(
      MaterialApp(
        locale: const Locale('zh'),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        home: AppUpdateReminderHost(
          controller: controller,
          child: const Scaffold(body: Text('Chat screen without sidebar')),
        ),
      ),
    );
    await tester.pump();
    expect(find.text('Chat screen without sidebar'), findsOneWidget);
    expect(find.byType(AppUpdateDialog), findsNothing);

    network.add(AppUpdateNetwork.unmetered);
    await tester.pump();
    expect(backend.downloads, 1);
    backend.downloadPending!.complete('fixture-update-receipt');
    await tester.pumpAndSettle();

    expect(find.byType(AppUpdateDialog), findsOneWidget);
    final restartButton = find.text('重启并更新');
    await tester.ensureVisible(restartButton);
    await tester.pumpAndSettle();
    await tester.tap(restartButton);
    await tester.pumpAndSettle();
    expect(backend.installs, 1);
    expect(backend.downloads, 1);
    await tester.pumpWidget(const SizedBox.shrink());
    await tester.pump();
  });

  testWidgets('foreground resume triggers throttled non-force re-check', (
    tester,
  ) async {
    var now = DateTime(2026, 1, 1, 12);
    final backend = _RecoveryBackend();
    final controller = AppUpdateController(
      backend: backend,
      clock: () => now,
      loadSettings: () async => <String, Object?>{},
      saveSettings: (values) async {},
    );
    addTearDown(controller.dispose);
    await controller.check();
    expect(backend.checks, 1);

    await tester.pumpWidget(
      MaterialApp(
        home: AppUpdateReminderHost(
          controller: controller,
          child: const SizedBox.shrink(),
        ),
      ),
    );
    // Within throttle: resume does not issue another backend check.
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.paused);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    await tester.pump();
    expect(backend.checks, 1);

    now = now.add(
      AppUpdateController.autoCheckInterval + const Duration(minutes: 1),
    );
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.paused);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    await tester.pump();
    expect(backend.checks, 2);

    await tester.pumpWidget(const SizedBox.shrink());
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    await tester.pump();
  });
}
