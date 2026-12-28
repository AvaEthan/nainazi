// ignore_for_file: file_names

import 'dart:async';
import 'dart:convert';

import 'package:flutter/widgets.dart';

import '../../../core/proxy/generated/CoreProxyClients.g.dart';
import 'ToolPkgCatalogChangeBus.dart';
import 'ToolPkgRuntimeIssueRegistry.dart';

/// Describes one installed ToolPkg container whose code changed on disk.
class ToolPkgPendingCodeUpdate {
  const ToolPkgPendingCodeUpdate({
    required this.packageName,
    required this.displayName,
  });

  final String packageName;
  final String displayName;
}

/// Tracks ToolPkg containers whose source code was replaced while the app was
/// running, and coordinates explicit user-triggered reloads (no app restart).
///
/// The list is rendered natively by Flutter so it remains usable even when a
/// plugin's JavaScript UI engine has already been destroyed by Core.
class ToolPkgCodeUpdateRegistry extends ChangeNotifier {
  ToolPkgCodeUpdateRegistry({
    Stream<String> Function()? updatesStream,
    String? Function(String packageName)? displayNameResolver,
    ToolPkgRuntimeIssueRegistry? runtimeIssues,
  }) : _updatesStreamFactory = updatesStream,
       _displayNameResolver = displayNameResolver,
       _runtimeIssues = runtimeIssues ?? ToolPkgRuntimeIssueRegistry.instance;

  /// Process-wide registry fed by Core's code-revision flow.
  static final ToolPkgCodeUpdateRegistry instance = ToolPkgCodeUpdateRegistry();

  final Stream<String> Function()? _updatesStreamFactory;
  String? Function(String packageName)? _displayNameResolver;

  /// Optional custom reload handler; tests override it to observe reloads.
  /// Production default invokes registered page [registerReloadHandler]
  /// callbacks and refreshes contribution catalogs.
  Future<void> Function(List<String> packageNames)? onReload;

  final Map<String, Set<Future<void> Function()>> _reloadHandlers =
      <String, Set<Future<void> Function()>>{};

  StreamSubscription<String>? _subscription;
  final Map<String, String> _pending = <String, String>{};
  final Map<String, int> _revisions = <String, int>{};
  final Map<String, int> _ignoredBannerRevisions = <String, int>{};
  final ToolPkgRuntimeIssueRegistry _runtimeIssues;

  /// Runtime issue sink used to surface reload failures on the Extensions page.
  ToolPkgRuntimeIssueRegistry get runtimeIssues => _runtimeIssues;

  /// Runtime issue sink used to surface reload failures on the Extensions page.
  bool _disposed = false;
  String? _lastStreamError;

  /// Last stream error or parse warning for diagnostics (never blocks UI).
  String? get lastStreamError => _lastStreamError;

  /// Pending code updates in stable sorted package order.
  List<ToolPkgPendingCodeUpdate> get pending {
    final names = _pending.keys.toList()..sort();
    return <ToolPkgPendingCodeUpdate>[
      for (final name in names)
        ToolPkgPendingCodeUpdate(
          packageName: name,
          displayName: _pending[name] ?? name,
        ),
    ];
  }

  bool isPending(String packageName) =>
      _pending.containsKey(packageName.trim());

  /// Whether the floating reload banner should prompt for [packageName].
  ///
  /// Differs from [isPending] after [ignoreBannerForCurrentRevision]: the
  /// banner stays hidden for this revision round while the Extensions page
  /// aggregate card still reports the package as pending.
  bool shouldShowBannerFor(String packageName) {
    final name = packageName.trim();
    if (!_pending.containsKey(name)) return false;
    final ignored = _ignoredBannerRevisions[name];
    if (ignored == null) return true;
    return (_revisions[name] ?? 0) != ignored;
  }

  /// Ignores the current pending round for banner prompts only.
  void ignoreBannerForCurrentRevision(Iterable<String> packageNames) {
    var changed = false;
    for (final raw in packageNames) {
      final name = raw.trim();
      if (!_pending.containsKey(name)) continue;
      final rev = _revisions[name] ?? 0;
      if (_ignoredBannerRevisions[name] != rev) {
        _ignoredBannerRevisions[name] = rev;
        changed = true;
      }
    }
    if (changed && !_disposed) notifyListeners();
  }

  @visibleForTesting
  void markPendingForTest(String packageName, {String? displayName}) {
    final name = packageName.trim();
    if (name.isEmpty) return;
    _revisions[name] = (_revisions[name] ?? 0) + 1;
    _pending[name] = displayName ?? name;
    if (!_disposed) notifyListeners();
  }

  /// Starts listening to Core's code-update stream (idempotent).
  void start() {
    if (_subscription != null || _updatesStreamFactory == null) return;
    _listen(_updatesStreamFactory());
  }

  /// Binds the registry to the application proxy manager's code-update flow.
  /// Safe to call repeatedly with the same proxy client.
  void bindPackageManager(GeneratedApplicationPackageManagerCoreProxy manager) {
    if (_subscription != null) return;
    _boundManager = manager;
    _listen(manager.toolPkgCodeUpdatesFlow());
  }

  void _listen(Stream<String> stream) {
    late final StreamSubscription<String> sub;
    sub = stream.listen(
      _onEvent,
      onError: (Object error) {
        if (_disposed || !identical(_subscription, sub)) return;
        // Watch stream failed (e.g. Core restart): log, cancel and release
        // subscription slot, then retry binding with backoff.
        _lastStreamError = error.toString();
        debugPrint('ToolPkgCodeUpdateRegistry stream error: $error');
        _subscription = null;
        unawaited(sub.cancel().catchError((Object _) {}));
        _scheduleResubscribe();
      },
      onDone: () {
        if (_disposed || !identical(_subscription, sub)) return;
        _subscription = null;
        _scheduleResubscribe();
      },
    );
    _subscription = sub;
  }

  Timer? _resubscribeTimer;
  int _resubscribeAttempts = 0;

  void _scheduleResubscribe() {
    if (_disposed || _subscription != null || _resubscribeTimer != null) {
      return;
    }
    _resubscribeAttempts++;
    final seconds = (_resubscribeAttempts * 2).clamp(2, 30);
    _resubscribeTimer = Timer(Duration(seconds: seconds), () {
      _resubscribeTimer = null;
      if (_disposed || _subscription != null) return;
      final factory = _updatesStreamFactory;
      final manager = _boundManager;
      try {
        if (factory != null) {
          _listen(factory());
        } else if (manager != null) {
          _listen(manager.toolPkgCodeUpdatesFlow());
        }
      } catch (error) {
        _lastStreamError = error.toString();
        debugPrint('ToolPkgCodeUpdateRegistry resubscribe error: $error');
        _subscription = null;
        _scheduleResubscribe();
      }
    });
  }

  GeneratedApplicationPackageManagerCoreProxy? _boundManager;

  void _onEvent(String payload) {
    List<String> names;
    try {
      final decoded = jsonDecode(payload);
      if (decoded is Map) {
        final raw = decoded['packages'];
        if (raw is! List) return;
        names = <String>[for (final item in raw) '$item'.trim()];
      } else if (decoded is List) {
        names = <String>[for (final item in decoded) '$item'.trim()];
      } else {
        return;
      }
    } catch (error) {
      _lastStreamError = 'Invalid code-update payload: $error';
      debugPrint('ToolPkgCodeUpdateRegistry ignored payload: $error');
      return;
    }
    _resubscribeAttempts = 0;
    _lastStreamError = null;
    var changed = false;
    for (final name in names) {
      if (name.isEmpty) continue;
      // Bump per-package local revision on every event even if already pending,
      // so an in-flight reload cannot swallow a newer source change.
      _revisions[name] = (_revisions[name] ?? 0) + 1;
      final label = (_displayNameResolver?.call(name) ?? '').trim();
      final next = label.isEmpty ? name : label;
      if (_pending[name] != next) {
        _pending[name] = next;
      }
      // Always notify on a code revision bump so ignored banner prompts for a
      // previous watermark reappear even when display label is unchanged.
      changed = true;
    }
    if (changed && !_disposed) notifyListeners();
  }

  /// Updates the display label of a pending package from catalog metadata.
  void updateDisplayName(String packageName, String displayName) {
    final name = packageName.trim();
    final label = displayName.trim();
    if (!_pending.containsKey(name) || label.isEmpty) return;
    if (_pending[name] == label) return;
    _pending[name] = label;
    if (!_disposed) notifyListeners();
  }

  /// Captures the current per-package revision watermark before a reload.
  Map<String, int> revisionWatermark(Iterable<String> packageNames) => {
    for (final raw in packageNames) raw.trim(): _revisions[raw.trim()] ?? 0,
  };

  /// Removes packages that have already been reloaded.
  ///
  /// When [watermark] is provided, a package is only removed if no new code
  /// change event arrived for it since the watermark was captured.
  void markReloaded(
    Iterable<String> packageNames, {
    Map<String, int>? watermark,
  }) {
    var changed = false;
    for (final raw in packageNames) {
      final name = raw.trim();
      if (watermark != null &&
          (_revisions[name] ?? 0) != (watermark[name] ?? -1)) {
        continue;
      }
      changed = _pending.remove(name) != null || changed;
      _ignoredBannerRevisions.remove(name);
      _runtimeIssues.clear(name);
    }
    if (changed && !_disposed) notifyListeners();
  }

  /// Registers a mounted page's code-reload callback for [packageName].
  ///
  /// Returns a disposer that removes only this registration (multiple pages
  /// for the same container may be mounted concurrently).
  VoidCallback registerReloadHandler(
    String packageName,
    Future<void> Function() handler,
  ) {
    final name = packageName.trim();
    final set = _reloadHandlers.putIfAbsent(
      name,
      () => <Future<void> Function()>{},
    );
    set.add(handler);
    var active = true;
    return () {
      if (!active) return;
      active = false;
      set.remove(handler);
      if (set.isEmpty) _reloadHandlers.remove(name);
    };
  }

  /// Whether any mounted page registered a reload handler for [packageName].
  bool hasReloadHandlers(String packageName) =>
      (_reloadHandlers[packageName.trim()]?.isNotEmpty ?? false);

  /// Reloads one or more pending containers and awaits actual page reloads.
  ///
  /// Packages without a mounted page handler are cleared immediately because
  /// Core already revoked their old engines and the next open loads new code.
  /// For packages with mounted pages, only packages whose handlers all succeed
  /// are removed from [pending]; any failure keeps that package pending and is
  /// recorded in [ToolPkgRuntimeIssueRegistry] without being in the returned list.
  Future<void> reload(List<String> packageNames) async {
    final names = <String>{
      for (final raw in packageNames)
        if (raw.trim().isNotEmpty &&
            (_pending.containsKey(raw.trim()) || hasReloadHandlers(raw.trim())))
          raw.trim(),
    }.toList(growable: false);
    if (names.isEmpty || _disposed) return;
    final custom = onReload;
    if (custom != null) {
      try {
        await custom(names);
        for (final name in names) {
          _runtimeIssues.clear(name);
        }
      } catch (error) {
        for (final name in names) {
          _runtimeIssues.record(
            name,
            kind: ToolPkgRuntimeIssueRegistry.classify(error),
            message: error.toString(),
          );
        }
        rethrow;
      }
      return;
    }

    final watermark = revisionWatermark(names);
    final succeeded = <String>[];
    final errors = <Object>[];
    await Future.wait(<Future<void>>[
      for (final name in names)
        () async {
          Object? lastError;
          void recordFailure(Object error) {
            _runtimeIssues.record(
              name,
              kind: ToolPkgRuntimeIssueRegistry.classify(error),
              message: error.toString(),
            );
          }

          for (var attempt = 0; attempt < 3; attempt++) {
            try {
              await _runHandlersFor(name);
              succeeded.add(name);
              return;
            } catch (error) {
              lastError = error;
              if (_isSuperseded(error)) {
                // Page closed/unmounted: no stale session running old code.
                if (_reloadHandlers[name]?.isEmpty ?? true) {
                  succeeded.add(name);
                  return;
                }
                continue; // superseded by newer reload: retry current handlers
              }
              errors.add(error);
              recordFailure(error);
              return;
            }
          }
          // Exhausted retries while still superseded: report failure, keep pending.
          final exhausted =
              lastError ?? StateError('Plugin reload superseded repeatedly');
          errors.add(exhausted);
          recordFailure(exhausted);
        }(),
    ]);

    if (succeeded.isNotEmpty) {
      markReloaded(succeeded, watermark: watermark);
    }
    // Also refresh contribution catalogs (sidebar / embedded screens) once.
    ToolPkgCatalogChangeBus.notifyCatalogChanged(
      reloadPluginCode: true,
      handledByRegistry: true,
    );
    if (errors.isNotEmpty) {
      throw StateError('Plugin reload failed: ${errors.first}');
    }
  }

  Future<void> _runHandlersFor(String name) async {
    final handlers =
        _reloadHandlers[name]?.toList(growable: false) ??
        const <Future<void> Function()>[];
    if (handlers.isEmpty) return;
    await Future.wait(<Future<void>>[for (final h in handlers) h()]);
  }

  bool _isSuperseded(Object error) =>
      error.toString().contains('Plugin reload superseded by a newer request');

  /// Reloads every container currently awaiting reload.
  Future<void> reloadAll() =>
      reload(pending.map((e) => e.packageName).toList());

  @override
  void dispose() {
    _disposed = true;
    _resubscribeTimer?.cancel();
    _resubscribeTimer = null;
    final sub = _subscription;
    _subscription = null;
    if (sub != null) {
      unawaited(sub.cancel().catchError((Object _) {}));
    }
    super.dispose();
  }
}

/// Supplies a [ToolPkgCodeUpdateRegistry] down the widget tree, falling back to
/// [ToolPkgCodeUpdateRegistry.instance] when no scope is mounted.
class ToolPkgCodeUpdateScope extends InheritedWidget {
  const ToolPkgCodeUpdateScope({
    super.key,
    required this.registry,
    required super.child,
  });

  final ToolPkgCodeUpdateRegistry registry;

  static ToolPkgCodeUpdateRegistry debugDefaultRegistry =
      ToolPkgCodeUpdateRegistry.instance;

  static ToolPkgCodeUpdateRegistry of(BuildContext context) {
    final scope = context
        .dependOnInheritedWidgetOfExactType<ToolPkgCodeUpdateScope>();
    return scope?.registry ?? debugDefaultRegistry;
  }

  @override
  bool updateShouldNotify(covariant ToolPkgCodeUpdateScope oldWidget) =>
      !identical(registry, oldWidget.registry);
}
