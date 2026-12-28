// ignore_for_file: file_names

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../../l10n/AppLocalization.dart';
import '../logging/ClientLogger.dart';
import 'UnhandledErrorReporter.dart';

/// Installs framework error reporting and a release-safe widget error card.
///
/// Debug keeps Flutter's default red-screen overlay. Release/profile replaces
/// grey/blank boxes with a compact card showing and copying the stack trace,
/// and reports through the existing [UnhandledErrorReporter] dialog host.
void installFlutterErrorPresentationHooks({bool? isDebug}) {
  final debugMode = isDebug ?? kDebugMode;
  FlutterError.onError = (FlutterErrorDetails details) {
    if (ClientLogger.isInitialized) {
      ClientLogger.e(
        details.toString(),
        tag: 'FlutterFramework',
        error: details.exception,
        stackTrace: details.stack,
      );
    }
    if (debugMode) {
      FlutterError.presentError(details);
      return;
    }
    // Release/profile: UnhandledErrorHost presents one dismissible dialog with
    // copyable details after the current frame, and ErrorWidget.builder below
    // renders a copyable card at the failing widget site.
    UnhandledErrorReporter.report(
      source: details.library ?? 'Flutter framework',
      error: details.exception,
      stackTrace: details.stack,
    );
  };
  ErrorWidget.builder = (FlutterErrorDetails details) {
    if (debugMode) {
      return ErrorWidget(details.exception);
    }
    return buildFlutterErrorCard(details);
  };
}

/// Builds the compact, copyable error card used instead of the release grey box.
Widget buildFlutterErrorCard(FlutterErrorDetails details) {
  return _FlutterErrorCard(details: details);
}

class _FlutterErrorCard extends StatelessWidget {
  const _FlutterErrorCard({required this.details});

  final FlutterErrorDetails details;

  String get _fullText {
    final b = StringBuffer()
      ..writeln('Flutter build error: ${details.exception}');
    if (details.library != null) b.writeln('Library: ${details.library}');
    if (details.stack != null) b.writeln('\n${details.stack}');
    return b.toString();
  }

  Future<void> _copy() async {
    await Clipboard.setData(ClipboardData(text: _fullText));
  }

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final l10n = context.l10n;
    final stackText = details.stack?.toString();
    return Material(
      color: scheme.errorContainer.withValues(alpha: 0.95),
      child: Padding(
        padding: const EdgeInsets.all(8),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: <Widget>[
            Row(
              children: <Widget>[
                Icon(Icons.bug_report_outlined, size: 16, color: scheme.error),
                const SizedBox(width: 6),
                Expanded(
                  child: Text(
                    l10n.widgetErrorCardTitle,
                    style: TextStyle(
                      fontSize: 12,
                      fontWeight: FontWeight.w600,
                      color: scheme.onErrorContainer,
                    ),
                  ),
                ),
                TextButton(
                  onPressed: _copy,
                  style: TextButton.styleFrom(
                    padding: const EdgeInsets.symmetric(horizontal: 8),
                    minimumSize: const Size(0, 28),
                    tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                  ),
                  child: Text(
                    l10n.widgetErrorCardCopy,
                    style: const TextStyle(fontSize: 11),
                  ),
                ),
              ],
            ),
            const SizedBox(height: 4),
            ConstrainedBox(
              constraints: const BoxConstraints(maxHeight: 240),
              child: SingleChildScrollView(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  mainAxisSize: MainAxisSize.min,
                  children: <Widget>[
                    SelectableText(
                      details.exceptionAsString(),
                      style: TextStyle(
                        fontSize: 11,
                        color: scheme.onErrorContainer,
                      ),
                    ),
                    if (stackText != null && stackText.isNotEmpty) ...<Widget>[
                      const SizedBox(height: 4),
                      SelectableText(
                        stackText,
                        style: TextStyle(
                          fontSize: 10,
                          color: scheme.onErrorContainer,
                        ),
                      ),
                    ],
                  ],
                ),
              ),
            ),
          ],
        ),
      ),
    );
  }
}
