// ignore_for_file: file_names

import 'dart:convert';

/// Controls the host Core file log verbosity through the `log level` Core command.
///
/// Defaults to [RuntimeLogLevelController.runCommand] supplied by the caller so
/// tests can exercise parsing and verification without a live runtime.
class RuntimeLogLevelController {
  RuntimeLogLevelController({required this.runCommand});

  final Future<Object?> Function(List<String> args) runCommand;

  Future<RuntimeLogLevelState> read() async {
    final res = await runCommand(const <String>['log', 'level']);
    return _parseState(res);
  }

  Future<RuntimeLogLevelState> setVerbose(bool enabled) async {
    final res = await runCommand(<String>[
      'log',
      'level',
      enabled ? 'verbose' : 'info',
    ]);
    final state = _parseState(res);
    if (state.verbose != enabled) {
      throw StateError(
        'Core returned level=${state.level} (verbose=${state.verbose}) '
        'after requesting verbose=$enabled',
      );
    }
    return state;
  }

  RuntimeLogLevelState _parseState(Object? raw) {
    if (raw is! Map<Object?, Object?>) {
      throw StateError('Invalid log level command output: expected map');
    }
    final stderr = raw['stderr']?.toString().trim() ?? '';
    if (stderr.isNotEmpty) {
      throw StateError(stderr);
    }
    final stdout = raw['stdout'];
    if (stdout is! String || stdout.trim().isEmpty) {
      throw StateError('Missing log level command stdout');
    }
    Object? decoded;
    try {
      decoded = jsonDecode(stdout);
    } catch (e) {
      throw StateError('Invalid log level JSON: $e');
    }
    if (decoded is! Map || decoded['level'] is! num) {
      throw StateError('Invalid log level JSON fields');
    }
    final level = (decoded['level'] as num).toInt();
    final verbose = decoded['verbose'];
    return RuntimeLogLevelState(
      level: level,
      verbose: verbose is bool ? verbose : level == 2,
    );
  }
}

/// Snapshot of the Core runtime file log threshold.
class RuntimeLogLevelState {
  const RuntimeLogLevelState({required this.level, required this.verbose});

  final int level;
  final bool verbose;
}
