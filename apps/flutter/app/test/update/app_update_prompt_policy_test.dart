import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:operit2/core/logging/ClientLogger.dart';
import 'package:operit2/core/update/AppUpdateController.dart';
import 'package:operit2/core/update/AppUpdateModels.dart';
import 'package:operit2/l10n/generated/app_localizations.dart';
import 'package:operit2/ui/features/update/AppUpdateBadge.dart';
import 'package:operit2/ui/features/update/AppUpdateDialog.dart';

import 'app_update_test.dart' show Backend, release;

/// In-memory stand-in for the preference file backing the prompt policy.
class _PromptStore {
  Map<String, Object?> values = <String, Object?>{};
  int saves = 0;

  Future<Map<String, Object?>> load() async => Map.of(values);

  Future<void> save(Map<String, Object?> next) async {
    saves++;
    values = Map.of(next);
  }
}

AppUpdateController _controller(Backend backend, _PromptStore store) =>
    AppUpdateController(
      backend: backend,
      loadSettings: store.load,
      saveSettings: store.save,
    );

Widget _app(AppUpdateController controller) => MaterialApp(
  locale: const Locale('zh'),
  localizationsDelegates: AppLocalizations.localizationsDelegates,
  supportedLocales: AppLocalizations.supportedLocales,
  home: AppUpdateScope(
    controller: controller,
    child: const Scaffold(body: AppUpdateBadge(child: Text('Operit'))),
  ),
);

void main() {
  setUpAll(ClientLogger.initialize);
  setUp(() {
    final dispatcher = TestWidgetsFlutterBinding.instance.platformDispatcher;
    dispatcher.localesTestValue = const [Locale('zh')];
    addTearDown(dispatcher.clearLocalesTestValue);
  });

  test('acknowledged versions survive a restart through the preference store', () async {
    final store = _PromptStore();
    final first = _controller(
      Backend()..network = Stream.value(AppUpdateNetwork.unmetered),
      store,
    );
    await first.check();
    await Future<void>.delayed(Duration.zero);
    expect(first.phase, AppUpdatePhase.ready);
    expect(first.hasUnpromptedReadyUpdate, isTrue);
    first.markUpdatePrompted();
    await Future<void>.delayed(Duration.zero);
    expect(store.saves, greaterThanOrEqualTo(1));
    expect(first.hasUnpromptedReadyUpdate, isFalse);
    first.dispose();

    // A fresh process restores the acknowledgement and stays silent.
    final second = _controller(
      Backend()..network = Stream.value(AppUpdateNetwork.unmetered),
      store,
    );
    await second.check();
    await Future<void>.delayed(Duration.zero);
    expect(second.phase, AppUpdatePhase.ready);
    expect(second.hasUnpromptedReadyUpdate, isFalse);
    expect(second.hasUnpromptedUpdate, isFalse);
    second.dispose();
  });

  test('a new version still prompts after an older one was acknowledged', () async {
    final store = _PromptStore();
    final first = _controller(
      Backend()..network = Stream.value(AppUpdateNetwork.unmetered),
      store,
    );
    await first.check();
    await Future<void>.delayed(Duration.zero);
    first.markUpdatePrompted();
    await Future<void>.delayed(Duration.zero);
    first.dispose();

    final second = _controller(
      Backend()
        ..availableRelease = AppUpdateRelease(
          currentVersion: release.currentVersion,
          version: '1.2.0',
          releasePageUrl: release.releasePageUrl,
        )
        ..network = Stream.value(AppUpdateNetwork.unmetered),
      store,
    );
    await second.check();
    await Future<void>.delayed(Duration.zero);
    expect(second.hasUnpromptedReadyUpdate, isTrue);
    second.dispose();
  });

  test('the mobile-data switch gates, persists and retries background downloads', () async {
    final store = _PromptStore();
    final network = StreamController<AppUpdateNetwork>.broadcast();
    final backend = Backend()..network = network.stream;
    final controller = _controller(backend, store);
    await controller.check();
    expect(controller.meteredDownloadAllowed, isTrue);
    controller.setMeteredDownloadAllowed(false);
    await Future<void>.delayed(Duration.zero);
    expect(store.values['metered_download_v1'], false);
    network.add(AppUpdateNetwork.restricted);
    await Future<void>.delayed(Duration.zero);
    expect(controller.phase, AppUpdatePhase.available);
    expect(backend.downloads, 0);
    // Wi-Fi ignores the switch.
    network.add(AppUpdateNetwork.unmetered);
    await Future<void>.delayed(Duration.zero);
    expect(controller.phase, AppUpdatePhase.ready);
    expect(backend.downloads, 1);
    controller.dispose();
    await network.close();

    // The persisted choice restores into a fresh process and blocks metered transfer.
    final secondNetwork = StreamController<AppUpdateNetwork>.broadcast();
    final secondBackend = Backend()..network = secondNetwork.stream;
    final second = _controller(secondBackend, store);
    await second.check();
    await Future<void>.delayed(Duration.zero);
    expect(second.meteredDownloadAllowed, isFalse);
    secondNetwork.add(AppUpdateNetwork.restricted);
    await Future<void>.delayed(Duration.zero);
    expect(secondBackend.downloads, 0);
    // Turning the switch on retries the waiting update immediately.
    second.setMeteredDownloadAllowed(true);
    await Future<void>.delayed(Duration.zero);
    expect(second.phase, AppUpdatePhase.ready);
    expect(secondBackend.downloads, 1);
    second.dispose();
    await secondNetwork.close();
  });

  test('turning the switch off cancels an active metered background download', () async {
    final store = _PromptStore();
    final network = StreamController<AppUpdateNetwork>.broadcast();
    final backend = Backend()
      ..network = network.stream
      ..downloadPending = Completer<String>();
    final controller = _controller(backend, store);
    await controller.check();
    network.add(AppUpdateNetwork.restricted);
    await Future<void>.delayed(Duration.zero);
    expect(controller.phase, AppUpdatePhase.downloading);
    controller.setMeteredDownloadAllowed(false);
    await Future<void>.delayed(Duration.zero);
    expect(controller.phase, AppUpdatePhase.available);
    expect(controller.packageReceipt, isNull);
    controller.dispose();
    await network.close();
  });

  test('offline never downloads regardless of the switch', () async {
    final store = _PromptStore();
    final backend = Backend()
      ..network = Stream.value(AppUpdateNetwork.offline);
    final controller = _controller(backend, store);
    await controller.check();
    await Future<void>.delayed(Duration.zero);
    expect(controller.phase, AppUpdatePhase.available);
    expect(backend.plans, 0);
    expect(backend.downloads, 0);
    controller.dispose();
  });

  testWidgets('badge stays silent on discovery and prompts once when ready', (tester) async {
    final store = _PromptStore();
    final network = StreamController<AppUpdateNetwork>.broadcast();
    final backend = Backend()
      ..network = network.stream
      ..downloadPending = Completer<String>();
    final controller = _controller(backend, store);
    await controller.check();
    await tester.pumpWidget(_app(controller));
    await tester.pumpAndSettle();
    expect(find.byType(AppUpdateDialog), findsNothing);
    expect(find.byKey(const ValueKey('app-update-badge')), findsOneWidget);
    network.add(AppUpdateNetwork.unmetered);
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 300));
    expect(backend.downloads, 1);
    expect(find.byType(AppUpdateDialog), findsNothing);
    backend.downloadPending!.complete('fixture-update-receipt');
    await tester.pumpAndSettle();
    expect(find.byType(AppUpdateDialog), findsOneWidget);
    expect(find.text('重启并更新'), findsOneWidget);
    expect(store.values['prompted_versions_v1'], jsonEncode([release.version]));
    // Dismissing by tapping the barrier keeps the acknowledgement.
    await tester.tapAt(const Offset(10, 10));
    await tester.pumpAndSettle();
    expect(find.byType(AppUpdateDialog), findsNothing);
    await tester.pumpWidget(const SizedBox());
    await tester.pumpWidget(_app(controller));
    await tester.pumpAndSettle();
    expect(find.byType(AppUpdateDialog), findsNothing);
    controller.dispose();
    await network.close();
    expect(tester.takeException(), isNull);
  });

  testWidgets('a failed preference load still allows the one-time ready reminder', (tester) async {
    final network = StreamController<AppUpdateNetwork>.broadcast();
    final backend = Backend()..network = network.stream;
    final controller = AppUpdateController(
      backend: backend,
      loadSettings: () async => throw StateError('preferences unavailable'),
      saveSettings: (values) async {},
    );
    await controller.check();
    network.add(AppUpdateNetwork.unmetered);
    // FakeAsync never fires real timers; pump drains the download microtasks.
    await tester.pump();
    expect(controller.phase, AppUpdatePhase.ready);
    await tester.pumpWidget(_app(controller));
    await tester.pumpAndSettle();
    expect(find.byType(AppUpdateDialog), findsOneWidget);
    expect(find.text('重启并更新'), findsOneWidget);
    await tester.tap(find.text('取消'));
    await tester.pumpAndSettle();
    await tester.pumpWidget(const SizedBox());
    controller.dispose();
    await network.close();
    expect(tester.takeException(), isNull);
  });
}
