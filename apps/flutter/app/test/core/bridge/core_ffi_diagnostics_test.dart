import 'dart:typed_data';

import 'package:flutter_test/flutter_test.dart';
import 'package:operit2/core/bridge/CoreFfiDiagnostics.dart';

class _TrapObject {
  @override
  Type get runtimeType => throw StateError('TRAP: runtimeType queried');

  @override
  int get hashCode => throw StateError('TRAP: hashCode queried');

  @override
  String toString() => throw StateError('TRAP: toString queried');
}

void main() {
  test(
    'safeDiagnosticTypeLabel never queries runtimeType on unknown objects',
    () {
      final trap = _TrapObject();
      expect(safeDiagnosticTypeLabel(trap), 'unknown');
      expect(safeDiagnosticTypeLabel(null), 'Null');
      expect(safeDiagnosticTypeLabel(42), 'int');
      expect(safeDiagnosticTypeLabel(true), 'bool');
      expect(safeDiagnosticTypeLabel(1.5), 'double');
      expect(safeDiagnosticTypeLabel('s'), 'String');
      expect(safeDiagnosticTypeLabel(Uint8List(2)), 'Uint8List');
      expect(safeDiagnosticTypeLabel(Int32List(2)), 'TypedData');
      expect(safeDiagnosticTypeLabel(<dynamic>[1]), 'List');
    },
  );

  test(
    'diagnosticShapeSafe handles trap objects and mixed batches without throwing',
    () {
      final trap = _TrapObject();
      expect(diagnosticShapeSafe(trap), 'type=unknown');
      final mixed = <dynamic>[
        1,
        trap,
        'abc',
        <int>[1, 2, 3],
        Uint8List.fromList([1, 0, 0, 0, 0, 0, 0, 0, 0]),
        null,
      ];
      final shape = diagnosticShapeSafe(mixed);
      expect(shape, contains('type=List'));
      expect(shape, contains('length=${mixed.length}'));
      expect(
        shape,
        contains(
          'types=[int,unknown,String,List(length=3),Uint8List(length=9),Null]',
        ),
      );
      expect(shape.contains('TRAP'), isFalse);
    },
  );

  test(
    'diagnosticFailureContextSafe handles non-List root (e.g. Sentinel substitution)',
    () {
      final ctx = diagnosticFailureContextSafe(
        message: _TrapObject(),
        index: 0,
        receiveBatches: 3,
        receivedFrames: 2,
        receiveStage: 'batch',
        receiveSlot: -1,
        receiveAgeMillis: 1200,
        receiveGapMillis: 5,
        nativePort: 12345,
        nativeApiVersion: '2.0',
      );
      expect(ctx, contains('diagnostics=ffi-v2'));
      expect(ctx, contains('batchType=unknown'));
      expect(ctx.contains('batchLength'), isFalse);
    },
  );

  test(
    'diagnosticFailureContextSafe describes bad frames and slots without runtimeType',
    () {
      final batch = <dynamic>[
        <dynamic>[_TrapObject(), 1, 2, 3, 4, 5, 6, 7, 8, 9],
        _TrapObject(),
        'bad-frame',
      ];
      final ctx = diagnosticFailureContextSafe(
        message: batch,
        index: 0,
        receiveBatches: 4,
        receivedFrames: 0,
        receiveStage: 'frame',
        receiveSlot: 0,
        receiveAgeMillis: 10,
        receiveGapMillis: null,
        nativePort: 999,
        nativeApiVersion: '2.0',
      );
      expect(ctx, contains('batchType=List'));
      expect(ctx, contains('ffi_rx_slot'));
      expect(ctx, contains('type=unknown'));
      expect(ctx.contains('TRAP'), isFalse);
    },
  );
}
