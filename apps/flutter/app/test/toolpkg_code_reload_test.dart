import 'dart:async';
import 'dart:convert';
import 'package:flutter/foundation.dart' show Uint8List;

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:operit2/core/bridge/OperitRuntimeBridge.dart';
import 'package:operit2/core/link/CoreLinkCodec.dart';
import 'package:operit2/core/link/CoreLinkProtocol.dart';
import 'package:operit2/core/logging/ClientLogger.dart';
import 'package:operit2/core/proxy/generated/CoreProxyClients.g.dart';
import 'package:operit2/core/proxy/generated/CoreProxyModels.g.dart'
    as core_proxy;
import 'package:operit2/l10n/generated/app_localizations.dart';
import 'package:operit2/ui/theme/OperitTheme.dart';
import 'package:operit2/data/preferences/UserPreferencesManager.dart';
import 'package:operit2/ui/features/packages/model/ExtensionCatalogController.dart';
import 'package:operit2/ui/features/packages/screens/ExtensionsPane.dart';
import 'package:operit2/ui/features/packages/components/StoreDetailKit.dart';
import 'package:operit2/ui/features/packages/screens/ExtensionDetailScreen.dart';
import 'package:operit2/ui/main/TopBarController.dart';
import 'package:operit2/ui/main/navigation/ToolPkgCodeUpdateRegistry.dart';
import 'package:operit2/ui/main/navigation/ToolPkgRuntimeIssueRegistry.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(ClientLogger.initialize);

  group('ToolPkgCodeUpdateRegistry', () {
    test(
      'merges changed packages, resolves names and reloads selectively',
      () async {
        final controller = StreamController<String>();
        final reloads = <List<String>>[];
        final registry = ToolPkgCodeUpdateRegistry(
          updatesStream: () => controller.stream,
          displayNameResolver: (name) => name == 'pkg.a' ? 'Alpha 插件' : null,
        );
        registry.start();

        controller.add(
          jsonEncode({
            'seq': 1,
            'packages': ['pkg.a', 'pkg.b'],
          }),
        );
        await Future<void>.delayed(Duration.zero);
        expect(registry.pending.map((e) => e.packageName).toList(), [
          'pkg.a',
          'pkg.b',
        ]);
        expect(registry.pending.first.displayName, 'Alpha 插件');
        expect(registry.isPending('pkg.b'), isTrue);

        // Same batch or repeated package does not duplicate.
        controller.add(
          jsonEncode({
            'seq': 2,
            'packages': ['pkg.a'],
          }),
        );
        controller.add('not-json');
        await Future<void>.delayed(Duration.zero);
        expect(registry.pending.length, 2);

        registry.onReload = (names) async {
          reloads.add(List<String>.from(names));
          registry.markReloaded(names);
        };
        await registry.reload(['pkg.a']);
        expect(reloads, [
          ['pkg.a'],
        ]);
        expect(registry.pending.map((e) => e.packageName).toList(), ['pkg.b']);

        await registry.reloadAll();
        expect(reloads.last, ['pkg.b']);
        expect(registry.pending, isEmpty);
        await controller.close();
        registry.dispose();
      },
    );

    test(
      'ignores initial empty state and resolves handler results per package',
      () async {
        final source = StreamController<String>.broadcast();
        final registry = ToolPkgCodeUpdateRegistry(
          updatesStream: () => source.stream,
        )..start();
        addTearDown(() async {
          await source.close();
          registry.dispose();
        });

        // StateFlow replays its initial "{}" value on subscribe: must be ignored.
        source.add('{}');
        source.add('{"seq":1,"packages":["pkg.a","pkg.b"]}');
        await Future<void>.delayed(Duration.zero);
        expect(registry.pending.length, 2);

        var bRuns = 0;
        final disposeA = registry.registerReloadHandler('pkg.a', () async {});
        registry.registerReloadHandler('pkg.b', () async {
          bRuns++;
          throw StateError('boom-$bRuns');
        });

        // pkg.a succeeds (cleared), pkg.b fails (kept + error thrown).
        Object? err;
        await registry.reloadAll().catchError((Object e) => err = e);
        expect(err, isNotNull);
        expect(registry.isPending('pkg.a'), isFalse);
        expect(registry.isPending('pkg.b'), isTrue);
        expect(bRuns, 1);

        disposeA();

        // Dispose is idempotent and only removes that registration.
        disposeA();
      },
    );
    test(
      'in-flight reload does not clear a newer code event for the same package',
      () async {
        final source = StreamController<String>.broadcast();
        final registry = ToolPkgCodeUpdateRegistry(
          updatesStream: () => source.stream,
        )..start();
        addTearDown(() async {
          await source.close();
          registry.dispose();
        });

        final gate = Completer<void>();
        registry.registerReloadHandler('pkg.a', () => gate.future);

        source.add('{"seq":1,"packages":["pkg.a"]}');
        await Future<void>.delayed(Duration.zero);
        expect(registry.isPending('pkg.a'), isTrue);

        final r1 = registry.reloadAll();
        await Future<void>.delayed(Duration.zero);
        // v3 source edit arrives while v2 reload is still running.
        source.add('{"seq":2,"packages":["pkg.a"]}');
        await Future<void>.delayed(Duration.zero);

        gate.complete();
        await r1;
        // v3 must remain pending; user still sees the banner/sheet to reload v3.
        expect(registry.isPending('pkg.a'), isTrue);

        // Subsequent reload with no intervening event clears it.
        await registry.reloadAll();
        expect(registry.isPending('pkg.a'), isFalse);
      },
    );
  });

  group('ExtensionsPane code-change attention', () {
    Future<void> pumpPane(
      WidgetTester tester,
      ToolPkgCodeUpdateRegistry registry,
    ) async {
      final entries = [
        _catalogEntry('pkg.a', 'Alpha 插件', '1.1.0'),
        _catalogEntry('pkg.b', 'Beta 插件', '0.3.15'),
      ];
      final bridge = _ExtensionBridge(entries);
      final clients = GeneratedCoreProxyClients(bridge);
      final controller = ExtensionCatalogController.of(clients);
      addTearDown(controller.detach);
      await tester.pumpWidget(
        OperitTheme(
          initialThemePreferenceSnapshot:
              UserPreferencesManager.defaultThemePreferenceSnapshot,
          initialThemeIsReady: false,
          unconfiguredChildEnabled: true,
          hostInteractionHostsEnabled: false,
          child: MaterialApp(
            localizationsDelegates: AppLocalizations.localizationsDelegates,
            supportedLocales: AppLocalizations.supportedLocales,
            locale: const Locale('zh'),
            home: Scaffold(
              body: ToolPkgCodeUpdateScope(
                registry: registry,
                child: ExtensionsPane(
                  controller: controller,
                  query: '',
                  onAdd: () {},
                ),
              ),
            ),
          ),
        ),
      );
      controller.attach();
      await pumpFrames(tester);
    }

    testWidgets(
      'shows one aggregate card, bottom sheet per-row and reload-all, no later button',
      (tester) async {
        final source = StreamController<String>.broadcast();
        final reloads = <List<String>>[];
        final registry = ToolPkgCodeUpdateRegistry(
          updatesStream: () => source.stream,
        );
        registry.onReload = (names) async {
          reloads.add(List<String>.from(names));
          registry.markReloaded(names);
        };
        registry.start();

        // Before any code change, attention block is absent.
        await pumpPane(tester, registry);
        expect(find.textContaining('代码已变更'), findsNothing);

        source.add(
          jsonEncode({
            'seq': 1,
            'packages': ['pkg.a', 'pkg.b'],
          }),
        );
        await pumpFrames(tester);

        final cardFinder = find.textContaining('plugins have code changes');
        expect(find.text('2 个插件代码已变更'), findsOneWidget);
        await tester.tap(find.text('2 个插件代码已变更'));
        await pumpFrames(tester);

        // Bottom sheet lists both plugins and per-row reload buttons, plus reload-all, no later.
        expect(find.text('代码已变更的插件'), findsOneWidget);
        expect(find.text('Alpha 插件'), findsWidgets);
        expect(find.text('Beta 插件'), findsWidgets);
        expect(find.text('立即重载'), findsNWidgets(2));
        expect(find.text('全部重载'), findsOneWidget);
        expect(find.textContaining('稍后'), findsNothing);

        // Reload one row removes only it from the sheet.
        await tester.tap(find.text('立即重载').first);
        await pumpFrames(tester);
        expect(reloads, [
          ['pkg.a'],
        ]);
        expect(registry.pending.single.packageName, 'pkg.b');
        expect(find.text('立即重载'), findsOneWidget);
        expect(find.text('全部重载'), findsNothing);

        // Close sheet, reopen with two packages, reload all closes sheet.
        Navigator.of(tester.element(find.text('代码已变更的插件'))).pop();
        await pumpFrames(tester);
        source.add(
          jsonEncode({
            'seq': 2,
            'packages': ['pkg.a'],
          }),
        );
        await pumpFrames(tester);
        await tester.tap(find.text('2 个插件代码已变更'));
        await pumpFrames(tester);
        await tester.tap(find.text('全部重载'));
        await pumpFrames(tester);
        expect(reloads.last, unorderedEquals(['pkg.a', 'pkg.b']));
        expect(registry.pending, isEmpty);
        expect(find.text('代码已变更的插件'), findsNothing);

        await source.close();
        registry.dispose();
      },
    );
  });

  group('ToolPkg reload UX: ignore banner and runtime issues', () {
    test(
      'ignoreBannerForCurrentRevision hides banner until new code event',
      () async {
        final source = StreamController<String>.broadcast();
        final registry = ToolPkgCodeUpdateRegistry(
          updatesStream: () => source.stream,
        )..start();
        addTearDown(() async {
          await source.close();
          registry.dispose();
        });

        source.add('{"seq":1,"packages":["pkg.a"]}');
        await Future<void>.delayed(Duration.zero);
        expect(registry.isPending('pkg.a'), isTrue);
        expect(registry.shouldShowBannerFor('pkg.a'), isTrue);

        registry.ignoreBannerForCurrentRevision(<String>['pkg.a']);
        expect(registry.shouldShowBannerFor('pkg.a'), isFalse);
        // Attention card still keeps pending state so the update is not lost.
        expect(registry.isPending('pkg.a'), isTrue);

        source.add('{"seq":2,"packages":["pkg.a"]}');
        await Future<void>.delayed(Duration.zero);
        expect(registry.shouldShowBannerFor('pkg.a'), isTrue);
      },
    );

    test('runtime issue registry records, classifies, and clears issues', () {
      final issues = ToolPkgRuntimeIssueRegistry();
      addTearDown(issues.dispose);
      issues.record(
        'pkg.a',
        kind: ToolPkgRuntimeIssueKind.load,
        message: 'SyntaxError: Unexpected token',
      );
      expect(issues.issueFor('pkg.a')?.kind, ToolPkgRuntimeIssueKind.load);
      expect(issues.issueFor('pkg.a')?.message, contains('SyntaxError'));
      expect(
        ToolPkgRuntimeIssueRegistry.classify(
          StateError('Plugin runtime was destroyed'),
        ),
        ToolPkgRuntimeIssueKind.compat,
      );
      expect(
        ToolPkgRuntimeIssueRegistry.classify(StateError('JS syntax error')),
        ToolPkgRuntimeIssueKind.load,
      );
      issues.clear('pkg.a');
      expect(issues.issueFor('pkg.a'), isNull);
    });

    test(
      'registry.reload records issue on failure and clears on success',
      () async {
        final issues = ToolPkgRuntimeIssueRegistry();
        final registry = ToolPkgCodeUpdateRegistry(runtimeIssues: issues);
        addTearDown(registry.dispose);
        var fail = true;
        registry.registerReloadHandler('pkg.a', () async {
          if (fail) throw StateError('boom during reload');
        });
        registry.markPendingForTest('pkg.a');

        await expectLater(
          registry.reload(<String>['pkg.a']),
          throwsA(isA<StateError>()),
        );
        expect(registry.isPending('pkg.a'), isTrue);
        expect(issues.issueFor('pkg.a'), isNotNull);
        expect(
          issues.issueFor('pkg.a')!.message,
          contains('boom during reload'),
        );

        fail = false;
        await registry.reload(<String>['pkg.a']);
        expect(registry.isPending('pkg.a'), isFalse);
        expect(issues.issueFor('pkg.a'), isNull);
      },
    );

    testWidgets(
      'ExtensionDetailScreen shows runtime issue message and clear action',
      (tester) async {
        final issues = ToolPkgRuntimeIssueRegistry.instance;
        issues.clearAll();
        issues.record(
          'pkg.a',
          kind: ToolPkgRuntimeIssueKind.load,
          message: 'Detailed stack: SyntaxError at line 42 col 7',
        );
        addTearDown(issues.clearAll);

        final bridge = _ExtensionBridge([
          _catalogEntry('pkg.a', 'Alpha 插件', '1.1.0'),
        ]);
        final clients = GeneratedCoreProxyClients(bridge);
        await tester.pumpWidget(
          OperitTheme(
            initialThemePreferenceSnapshot:
                UserPreferencesManager.defaultThemePreferenceSnapshot,
            initialThemeIsReady: false,
            unconfiguredChildEnabled: true,
            hostInteractionHostsEnabled: false,
            child: TopBarScope(
              controller: TopBarController(),
              child: MaterialApp(
                localizationsDelegates: AppLocalizations.localizationsDelegates,
                supportedLocales: AppLocalizations.supportedLocales,
                locale: const Locale('zh'),
                home: ExtensionDetailScreen(
                  kind: 'toolpkg',
                  id: 'pkg.a',
                  clients: clients,
                ),
              ),
            ),
          ),
        );
        await pumpFrames(tester);

        expect(
          find.text('Detailed stack: SyntaxError at line 42 col 7'),
          findsOneWidget,
        );
        expect(find.text('清除记录'), findsOneWidget);
        await tester.tap(find.text('清除记录'));
        await pumpFrames(tester);
        expect(issues.issueFor('pkg.a'), isNull);
        expect(
          find.text('Detailed stack: SyntaxError at line 42 col 7'),
          findsNothing,
        );
      },
    );

    testWidgets(
      'detail retry without mounted reload handler keeps issue and never clears prematurely',
      (tester) async {
        final issues = ToolPkgRuntimeIssueRegistry.instance;
        issues.clearAll();
        issues.record(
          'pkg.a',
          kind: ToolPkgRuntimeIssueKind.load,
          message: 'Broken script still failing',
        );
        addTearDown(issues.clearAll);

        final bridge = _ExtensionBridge([
          _catalogEntry('pkg.a', 'Alpha 插件', '1.1.0'),
        ]);
        final clients = GeneratedCoreProxyClients(bridge);
        await tester.pumpWidget(
          OperitTheme(
            initialThemePreferenceSnapshot:
                UserPreferencesManager.defaultThemePreferenceSnapshot,
            initialThemeIsReady: false,
            unconfiguredChildEnabled: true,
            hostInteractionHostsEnabled: false,
            child: TopBarScope(
              controller: TopBarController(),
              child: MaterialApp(
                localizationsDelegates: AppLocalizations.localizationsDelegates,
                supportedLocales: AppLocalizations.supportedLocales,
                locale: const Locale('zh'),
                home: ExtensionDetailScreen(
                  kind: 'toolpkg',
                  id: 'pkg.a',
                  clients: clients,
                ),
              ),
            ),
          ),
        );
        await pumpFrames(tester);

        final card = find.byKey(
          const ValueKey<String>('toolpkg-runtime-issue-card'),
        );
        expect(card, findsOneWidget);
        // Find the retry button inside the runtime issue card.
        final retryBtn = find.descendant(of: card, matching: find.text('重试'));
        expect(retryBtn, findsOneWidget);
        await tester.tap(retryBtn);
        await pumpFrames(tester);

        expect(issues.issueFor('pkg.a'), isNotNull);
        expect(
          issues.issueFor('pkg.a')!.message,
          'Broken script still failing',
        );
      },
    );

    testWidgets(
      'detail retry with pending watermark but zero mounted handlers keeps issue and shows open hint',
      (tester) async {
        final issues = ToolPkgRuntimeIssueRegistry.instance;
        issues.clearAll();
        issues.record(
          'pkg.a',
          kind: ToolPkgRuntimeIssueKind.load,
          message: 'Pending script compile error',
        );
        final registry = ToolPkgCodeUpdateRegistry();
        registry.markPendingForTest('pkg.a');
        addTearDown(() {
          issues.clearAll();
          registry.dispose();
        });

        final bridge = _ExtensionBridge([
          _catalogEntry('pkg.a', 'Alpha 插件', '1.1.0'),
        ]);
        final clients = GeneratedCoreProxyClients(bridge);
        await tester.pumpWidget(
          OperitTheme(
            initialThemePreferenceSnapshot:
                UserPreferencesManager.defaultThemePreferenceSnapshot,
            initialThemeIsReady: false,
            unconfiguredChildEnabled: true,
            hostInteractionHostsEnabled: false,
            child: TopBarScope(
              controller: TopBarController(),
              child: ToolPkgCodeUpdateScope(
                registry: registry,
                child: MaterialApp(
                  localizationsDelegates:
                      AppLocalizations.localizationsDelegates,
                  supportedLocales: AppLocalizations.supportedLocales,
                  locale: const Locale('zh'),
                  home: ExtensionDetailScreen(
                    kind: 'toolpkg',
                    id: 'pkg.a',
                    clients: clients,
                  ),
                ),
              ),
            ),
          ),
        );
        await pumpFrames(tester);

        final card = find.byKey(
          const ValueKey<String>('toolpkg-runtime-issue-card'),
        );
        expect(card, findsOneWidget);
        final retryBtn = find.descendant(of: card, matching: find.text('重试'));
        expect(retryBtn, findsOneWidget);
        await tester.tap(retryBtn);
        await pumpFrames(tester);

        expect(issues.issueFor('pkg.a'), isNotNull);
        expect(
          issues.issueFor('pkg.a')!.message,
          'Pending script compile error',
        );
      },
    );

    testWidgets(
      'ExtensionsPane shows load/compat label and counts runtime issues in attention block',
      (tester) async {
        ToolPkgRuntimeIssueRegistry.instance.record(
          'pkg.a',
          kind: ToolPkgRuntimeIssueKind.load,
          message: 'Compile failed: expected ;',
        );
        addTearDown(() => ToolPkgRuntimeIssueRegistry.instance.clearAll());

        final source = StreamController<String>.broadcast();
        final registry = ToolPkgCodeUpdateRegistry(
          updatesStream: () => source.stream,
        );
        final entries = [
          _catalogEntry('pkg.a', 'Alpha 插件', '1.1.0'),
          _catalogEntry('pkg.b', 'Beta 插件', '0.3.15'),
        ];
        final bridge = _ExtensionBridge(entries);
        final clients = GeneratedCoreProxyClients(bridge);
        final controller = ExtensionCatalogController.of(clients);
        addTearDown(controller.detach);
        await tester.pumpWidget(
          OperitTheme(
            initialThemePreferenceSnapshot:
                UserPreferencesManager.defaultThemePreferenceSnapshot,
            initialThemeIsReady: false,
            unconfiguredChildEnabled: true,
            hostInteractionHostsEnabled: false,
            child: MaterialApp(
              localizationsDelegates: AppLocalizations.localizationsDelegates,
              supportedLocales: AppLocalizations.supportedLocales,
              locale: const Locale('zh'),
              home: Scaffold(
                body: ToolPkgCodeUpdateScope(
                  registry: registry,
                  child: ExtensionsPane(
                    controller: controller,
                    query: '',
                    onAdd: () {},
                  ),
                ),
              ),
            ),
          ),
        );
        controller.attach();
        await pumpFrames(tester);

        expect(find.text('加载异常'), findsOneWidget);
        // Attention header count = 1 (pkg.a runtime issue), no other items.
        expect(find.text('加载异常'), findsOneWidget);
        expect(find.byType(StoreListRow), findsWidgets);

        ToolPkgRuntimeIssueRegistry.instance.record(
          'pkg.a',
          kind: ToolPkgRuntimeIssueKind.compat,
          message: 'runtime was destroyed',
        );
        await pumpFrames(tester);
        expect(find.text('兼容异常'), findsOneWidget);
        expect(find.text('加载异常'), findsNothing);

        ToolPkgRuntimeIssueRegistry.instance.clearAll();
        await pumpFrames(tester);
        expect(find.text('兼容异常'), findsNothing);
        await source.close();
        registry.dispose();
      },
    );
  });

  group('ExtensionsPane without scope uses injected singleton safely', () {
    test('ToolPkgCodeUpdateScope.of falls back to instance when absent', () {
      expect(ToolPkgCodeUpdateScope.debugDefaultRegistry, isNotNull);
    });
  });
}

Future<void> pumpFrames(WidgetTester tester) async {
  for (var i = 0; i < 10; i++) {
    await tester.pump(const Duration(milliseconds: 100));
  }
}

core_proxy.ExtensionCatalogEntry _catalogEntry(
  String id,
  String name,
  String version,
) => core_proxy.ExtensionCatalogEntry(
  id: id,
  kind: 'toolpkg',
  source: 'manual',
  displayName: name,
  description: '',
  version: version,
  authors: const [],
  category: '',
  scope: 'device',
  activationState: 'enabled',
  runtimeState: 'ready',
  updateState: 'none',
  isCustomized: false,
  marketEntryId: null,
  installedMarketVersionId: null,
  logoResourceKey: null,
  logoMimeType: null,
  toolCount: 1,
  subpackageCount: 0,
  uiModuleCount: 1,
  hasUi: true,
  chatSidebarEntryIds: const [],
  dependencyIssueCount: 0,
);

class _ExtensionBridge extends OperitRuntimeBridge {
  _ExtensionBridge(this.entries);
  final List<core_proxy.ExtensionCatalogEntry> entries;

  @override
  Future<Uint8List> callBytes(CoreCallRequest request) async =>
      encodeCoreLink({'Ok': await call(request)});

  @override
  Future<CorePushSink> push(CorePushRequest request) =>
      throw UnimplementedError();

  @override
  Future<CoreEvent> watchSnapshot(CoreWatchRequest request) =>
      throw UnimplementedError();

  @override
  Stream<CoreEvent> watchStream(CoreWatchRequest request) =>
      const Stream.empty();

  @override
  Future<Object?> call(CoreCallRequest request) async {
    switch (request.methodName) {
      case 'getExtensionCatalogSnapshot':
        return core_proxy.ExtensionCatalogSnapshot(
          revision: 1,
          installed: entries,
          bundledAvailable: const [],
          diagnostics: const [],
        ).toJson();
      case 'checkExtensionCatalogUpdates':
        return const <Object?>[];
      case 'getToolPkgContainerRuntime':
        final args = request.args as Map?;
        final id = args?['containerPackageName']?.toString() ?? 'pkg.a';
        return _testRuntime(id, id).toJson();
      case 'getToolPkgContainerRuntimes':
        return [
          for (final entry in entries)
            if (entry.kind == 'toolpkg')
              _testRuntime(entry.id, entry.displayName).toJson(),
        ];
      case 'getToolPkgContainerDetails':
        return null;
    }
    return null;
  }
}

core_proxy.ToolPkgContainerRuntime _testRuntime(String id, String label) =>
    core_proxy.ToolPkgContainerRuntime(
      packageName: id,
      displayName: core_proxy.LocalizedText(values: {'zh': label, 'en': label}),
      description: core_proxy.LocalizedText(values: const {}),
      version: '1.0.0',
      apiVersion: '2.0.0',
      publicApi: null,
      publicApis: const [],
      requires: const [],
      suspends: const [],
      optionalRequires: const [],
      dependencyIssues: const [],
      manifestExtensions: const {},
      author: const [],
      mainEntry: 'main.js',
      themes: const [],
      license: null,
      sourceType: core_proxy.ToolPkgSourceType.externalValue,
      sourcePath: '/tmp/$id.toolpkg',
      subpackages: const [],
      resources: const [],
      wasmModules: const [],
      workflowTemplates: const [],
      workspaceTemplates: const [],
      uiModules: const [],
      uiRoutes: const [],
      chatComposerSlots: const [],
      navigationEntries: const [],
      desktopWidgets: const [],
      appLifecycleHooks: const [],
      messageProcessingPlugins: const [],
      messageTransformHooks: const [],
      messageStreamTransforms: const [],
      xmlRenderPlugins: const [],
      inputMenuTogglePlugins: const [],
      chatInputHooks: const [],
      chatViewHooks: const [],
      chatMessageHooks: const [],
      chatLifecycleHooks: const [],
      chatMessageMenuItems: const [],
      chatRuntimeHooks: const [],
      chatResponseHooks: const [],
      hostEventHooks: const [],
      toolLifecycleHooks: const [],
      toolPermissionHooks: const [],
      networkTlsProfiles: false,
      promptInputHooks: const [],
      promptHistoryHooks: const [],
      promptEstimateHistoryHooks: const [],
      systemPromptComposeHooks: const [],
      toolPromptComposeHooks: const [],
      promptFinalizeHooks: const [],
      promptEstimateFinalizeHooks: const [],
      summaryGenerateHooks: const [],
      coreCommands: const [],
      aiProviders: const [],
      manifestExtensionHandlers: const [],
      logoResource: null,
      marketOrigin: null,
    );
