// ignore_for_file: file_names

import 'dart:async';

/// Distinguishes registration-only toggles from possible plugin code replacements.
class ToolPkgCatalogChange {
  const ToolPkgCatalogChange({
    required this.reloadPluginCode,
    this.packageNames,
    this.handledByRegistry = false,
  });

  final bool reloadPluginCode;

  /// Package identifiers affected by the mutation. `null` means the producer
  /// could not narrow the scope (treat as a global mutation).
  final Set<String>? packageNames;

  /// True when mounted pages are already being reloaded via
  /// ToolPkgCodeUpdateRegistry handlers and must not reload a second time.
  final bool handledByRegistry;

  /// Returns whether this mutation can affect [packageName].
  bool affectsPackage(String packageName) {
    final names = packageNames;
    return names == null || names.contains(packageName);
  }
}

/// Broadcasts ToolPkg catalog mutations so navigation surfaces can reload
/// the sidebar entries and routes exposed by enabled packages.
class ToolPkgCatalogChangeBus {
  const ToolPkgCatalogChangeBus._();

  static final StreamController<ToolPkgCatalogChange> _changes =
      StreamController<ToolPkgCatalogChange>.broadcast();

  /// Core `extensionCatalogRevisionFlow` increments on catalog mutations (imports, updates,
  /// removals, and enable/disable toggles) without narrowing packageNames. OperitMainScreen
  /// conservatively broadcasts `reloadPluginCode: true` with `packageNames: null` so open
  /// ToolPkg surfaces never keep referencing a replaced/destroyed JS runtime. Local UI-only
  /// callers may pass `reloadPluginCode: false` or scoped `packageNames` explicitly.
  static void notifyCatalogChanged({
    bool reloadPluginCode = true,
    Set<String>? packageNames,
    bool handledByRegistry = false,
  }) {
    _changes.add(
      ToolPkgCatalogChange(
        reloadPluginCode: reloadPluginCode,
        packageNames: packageNames == null
            ? null
            : Set<String>.unmodifiable(packageNames),
        handledByRegistry: handledByRegistry,
      ),
    );
  }

  /// Subscribes a listener to catalog change events.
  static StreamSubscription<void> listen(void Function() listener) {
    return _changes.stream.listen((_) => listener());
  }

  /// Subscribes a session owner that must distinguish code reloads from toggles.
  static StreamSubscription<ToolPkgCatalogChange> listenChanges(
    void Function(ToolPkgCatalogChange change) listener,
  ) => _changes.stream.listen(listener);
}
