// ignore_for_file: file_names

import 'package:flutter/foundation.dart';

/// Kind of runtime problem surfaced in Extensions > Needs attention instead
/// of an in-panel red error screen.
enum ToolPkgRuntimeIssueKind {
  /// Script / UI bundle failed to load, compile or render.
  load,

  /// Execution engine or session is incompatible / was invalidated.
  compat,
}

/// One recorded runtime problem for a ToolPkg container.
class ToolPkgRuntimeIssue {
  const ToolPkgRuntimeIssue({
    required this.packageName,
    required this.kind,
    required this.message,
    required this.updatedAt,
  });

  final String packageName;
  final ToolPkgRuntimeIssueKind kind;
  final String message;
  final DateTime updatedAt;
}

/// Process-local registry of ToolPkg load / compatibility problems.
///
/// Populated when a hot reload fails (or a panel hits an engine error) and
/// consumed natively by the Extensions page ("需要处理"), status labels and
/// detail screen. Cleared automatically when a reload succeeds.
class ToolPkgRuntimeIssueRegistry extends ChangeNotifier {
  ToolPkgRuntimeIssueRegistry();

  static final ToolPkgRuntimeIssueRegistry instance =
      ToolPkgRuntimeIssueRegistry();

  final Map<String, ToolPkgRuntimeIssue> _issues =
      <String, ToolPkgRuntimeIssue>{};

  /// All active issues in stable package order.
  List<ToolPkgRuntimeIssue> get issues {
    final names = _issues.keys.toList()..sort();
    return <ToolPkgRuntimeIssue>[for (final n in names) _issues[n]!];
  }

  ToolPkgRuntimeIssue? issueFor(String packageName) =>
      _issues[packageName.trim()];

  bool hasIssue(String packageName) => _issues.containsKey(packageName.trim());

  /// Records (or updates) an issue for [packageName].
  void record(
    String packageName, {
    required ToolPkgRuntimeIssueKind kind,
    required String message,
  }) {
    final name = packageName.trim();
    if (name.isEmpty) return;
    final clean = message.trim().isEmpty ? kind.name : message.trim();
    final existing = _issues[name];
    if (existing != null &&
        existing.kind == kind &&
        existing.message == clean) {
      return;
    }
    _issues[name] = ToolPkgRuntimeIssue(
      packageName: name,
      kind: kind,
      message: clean,
      updatedAt: DateTime.now(),
    );
    notifyListeners();
  }

  /// Clears one package's runtime issue (if present).
  void clear(String packageName) {
    if (_issues.remove(packageName.trim()) != null) {
      notifyListeners();
    }
  }

  void clearAll() {
    if (_issues.isEmpty) return;
    _issues.clear();
    notifyListeners();
  }

  /// Classifies reload/runtime errors: destroyed engine or session mismatch
  /// counts as a compatibility problem, everything else is a load problem.
  static ToolPkgRuntimeIssueKind classify(Object error) {
    final text = error.toString().toLowerCase();
    if (text.contains('runtime was destroyed') ||
        text.contains('compose session update stream closed') ||
        text.contains('session was closed') ||
        (text.contains('execution engine') && text.contains('released')) ||
        text.contains('engine closed') ||
        text.contains('superseded by a newer')) {
      return ToolPkgRuntimeIssueKind.compat;
    }
    return ToolPkgRuntimeIssueKind.load;
  }
}
