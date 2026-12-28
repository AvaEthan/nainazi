import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:operit2/core/errors/FlutterErrorCard.dart';
import 'package:operit2/core/errors/UnhandledErrorReporter.dart';
import 'package:operit2/core/logging/RuntimeLogLevelController.dart';
import 'package:operit2/l10n/generated/app_localizations.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  group('RuntimeLogLevelController', () {
    test('read parses log level stdout JSON', () async {
      List<String>? seenArgs;
      final c = RuntimeLogLevelController(
        runCommand: (args) async {
          seenArgs = args;
          return <String, Object?>{
            'stdout': '{"level":2,"verbose":true}\n',
            'stderr': '',
          };
        },
      );
      final st = await c.read();
      expect(seenArgs, <String>['log', 'level']);
      expect(st.level, 2);
      expect(st.verbose, isTrue);
    });

    test(
      'setVerbose sends verbose/info and verifies returned state matches',
      () async {
        final calls = <List<String>>[];
        var failMismatch = false;
        final c = RuntimeLogLevelController(
          runCommand: (args) async {
            calls.add(args);
            final isVerbose = !failMismatch && args.last == 'verbose';
            return <String, Object?>{
              'stdout': '{"level":${isVerbose ? 2 : 4},"verbose":$isVerbose}',
              'stderr': '',
            };
          },
        );
        final on = await c.setVerbose(true);
        expect(on.verbose, isTrue);
        expect(calls.last, <String>['log', 'level', 'verbose']);
        final off = await c.setVerbose(false);
        expect(off.verbose, isFalse);
        expect(calls.last, <String>['log', 'level', 'info']);

        // 若后端返回成功但状态未切换，控制器必须抛错而非谎报成功
        failMismatch = true;
        expect(() => c.setVerbose(true), throwsA(isA<StateError>()));
      },
    );

    test('surfaces stderr and malformed responses as errors', () async {
      final cErr = RuntimeLogLevelController(
        runCommand: (_) async => <String, Object?>{
          'stdout': '',
          'stderr': 'command failed',
        },
      );
      expect(() => cErr.read(), throwsA(isA<StateError>()));

      final cBad = RuntimeLogLevelController(
        runCommand: (_) async => 'not-a-map',
      );
      expect(() => cBad.read(), throwsA(isA<StateError>()));
    });
  });

  group('FlutterErrorCard & hooks', () {
    final origOnError = FlutterError.onError;
    final origBuilder = ErrorWidget.builder;

    setUp(() {
      UnhandledErrorReporter.pendingError.value = null;
    });

    tearDown(() {
      FlutterError.onError = origOnError;
      ErrorWidget.builder = origBuilder;
      UnhandledErrorReporter.pendingError.value = null;
    });

    testWidgets(
      'release ErrorWidget.builder renders card with stack and copy',
      (tester) async {
        final origBuilder = ErrorWidget.builder;
        addTearDown(() => ErrorWidget.builder = origBuilder);
        installFlutterErrorPresentationHooks(isDebug: false);
        final details = FlutterErrorDetails(
          exception: StateError('builder-path-boom'),
          stack: StackTrace.fromString('builder-frame-A\nbuilder-frame-B'),
          library: 'test-lib',
        );
        await tester.pumpWidget(
          MaterialApp(
            localizationsDelegates: AppLocalizations.localizationsDelegates,
            supportedLocales: AppLocalizations.supportedLocales,
            home: Scaffold(
              body: Builder(builder: (_) => ErrorWidget.builder(details)),
            ),
          ),
        );
        await tester.pump();
        expect(find.textContaining('builder-path-boom'), findsWidgets);
        expect(find.textContaining('builder-frame-A'), findsWidgets);

        String? copied;
        tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
          SystemChannels.platform,
          (call) async {
            if (call.method == 'Clipboard.setData') {
              copied = (call.arguments as Map)['text'] as String?;
            }
            return null;
          },
        );
        await tester.tap(find.byType(TextButton));
        await tester.pump();
        expect(copied, contains('builder-path-boom'));
        expect(copied, contains('builder-frame-A'));
        ErrorWidget.builder = origBuilder;
      },
    );

    testWidgets(
      'release FlutterError.onError delivers report to UnhandledErrorHost dialog',
      (tester) async {
        final origOnError = FlutterError.onError;
        addTearDown(() {
          FlutterError.onError = origOnError!;
          UnhandledErrorReporter.pendingError.value = null;
        });
        UnhandledErrorReporter.pendingError.value = null;
        await tester.pumpWidget(
          MaterialApp(
            localizationsDelegates: AppLocalizations.localizationsDelegates,
            supportedLocales: AppLocalizations.supportedLocales,
            home: UnhandledErrorHost(child: Scaffold(body: const SizedBox())),
          ),
        );
        installFlutterErrorPresentationHooks(isDebug: false);
        final hooked = FlutterError.onError!;
        FlutterError.onError = (d) {
          if (d.library != 'test-lib') {
            // Pass unexpected framework/test errors through to the test binding.
            origOnError!(d);
            return;
          }
          hooked(d);
        };
        FlutterError.onError!(
          FlutterErrorDetails(
            exception: StateError('dialog-report-boom'),
            stack: StackTrace.fromString('dialog-frame-1\ndialog-frame-2'),
            library: 'test-lib',
          ),
        );
        await tester.pump();
        await tester.pumpAndSettle();

        expect(find.byType(AlertDialog), findsOneWidget);
        expect(UnhandledErrorReporter.pendingError.value, isNotNull);

        String? copied;
        tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
          SystemChannels.platform,
          (call) async {
            if (call.method == 'Clipboard.setData') {
              copied = (call.arguments as Map)['text'] as String?;
            }
            return null;
          },
        );
        await tester.tap(find.text('Copy details'));
        await tester.pump();
        expect(copied, contains('dialog-report-boom'));
        expect(copied, contains('dialog-frame-2'));

        // Dismiss and restore hooks before test body finishes.
        FlutterError.onError = origOnError!;
        ErrorWidget.builder = origBuilder;
        await tester.tap(find.text('Continue using app'));
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 500));
        UnhandledErrorReporter.pendingError.value = null;
      },
    );

    testWidgets(
      'error card survives unbounded-height parent without layout errors',
      (tester) async {
        final details = FlutterErrorDetails(
          exception: StateError('unbounded-parent-boom'),
          stack: StackTrace.fromString('ub-frame-1\nub-frame-2'),
        );
        await tester.pumpWidget(
          MaterialApp(
            localizationsDelegates: AppLocalizations.localizationsDelegates,
            supportedLocales: AppLocalizations.supportedLocales,
            home: SingleChildScrollView(
              child: Column(children: <Widget>[buildFlutterErrorCard(details)]),
            ),
          ),
        );
        await tester.pump();
        expect(tester.takeException(), isNull);
        expect(find.textContaining('unbounded-parent-boom'), findsWidgets);
        expect(find.textContaining('ub-frame-1'), findsWidgets);
        expect(find.byType(TextButton), findsOneWidget);
      },
    );

    testWidgets('debug mode keeps framework overlay and native ErrorWidget', (
      tester,
    ) async {
      final origOnError = FlutterError.onError;
      final origBuilder = ErrorWidget.builder;
      installFlutterErrorPresentationHooks(isDebug: true);
      final hookedOnError = FlutterError.onError!;
      final w = ErrorWidget.builder(
        FlutterErrorDetails(exception: StateError('debug-only')),
      );
      FlutterError.onError = origOnError!;
      ErrorWidget.builder = origBuilder;
      hookedOnError(
        FlutterErrorDetails(exception: StateError('debug-callback')),
      );
      expect(w, isA<ErrorWidget>());
      expect(UnhandledErrorReporter.pendingError.value, isNull);
    });
  });
}
