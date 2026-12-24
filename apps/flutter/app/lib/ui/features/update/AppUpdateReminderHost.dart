// ignore_for_file: file_names
import 'dart:async';

import 'package:flutter/widgets.dart';

import '../../../core/update/AppUpdateController.dart';
import 'AppUpdateDialog.dart';

/// Lives inside the root Navigator so a verified update prompts on every screen,
/// not only when a collapsed sidebar happens to be mounted. Also re-checks on
/// foreground resume and periodically while the app stays in use.
class AppUpdateReminderHost extends StatefulWidget {
  const AppUpdateReminderHost({
    super.key,
    this.controller,
    required this.child,
  });

  final AppUpdateController? controller;
  final Widget child;

  @override
  State<AppUpdateReminderHost> createState() => _AppUpdateReminderHostState();
}

class _AppUpdateReminderHostState extends State<AppUpdateReminderHost>
    with WidgetsBindingObserver {
  Timer? _periodicTimer;
  bool _promptScheduled = false;

  AppUpdateController get _controller =>
      widget.controller ?? AppUpdateController.instance;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    _controller.addListener(_scheduleUpdatePrompt);
    _periodicTimer = Timer.periodic(
      AppUpdateController.autoCheckInterval,
      (_) => _checkWhenResumed(),
    );
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state == AppLifecycleState.resumed) {
      _checkWhenResumed();
      _scheduleUpdatePrompt();
    }
  }

  void _checkWhenResumed() {
    if (!mounted) return;
    final state = WidgetsBinding.instance.lifecycleState;
    if (state != null && state != AppLifecycleState.resumed) return;
    unawaited(_controller.check());
  }

  void _scheduleUpdatePrompt() {
    if (_promptScheduled || !_controller.hasUnpromptedReadyUpdate) return;
    _promptScheduled = true;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      _promptScheduled = false;
      if (!mounted ||
          Navigator.maybeOf(context) == null ||
          !_controller.hasUnpromptedReadyUpdate) {
        return;
      }
      unawaited(
        showAppUpdateDialog(context, controller: _controller, automatic: true),
      );
    });
    WidgetsBinding.instance.scheduleFrame();
  }

  @override
  void dispose() {
    _periodicTimer?.cancel();
    WidgetsBinding.instance.removeObserver(this);
    _controller.removeListener(_scheduleUpdatePrompt);
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => widget.child;
}
