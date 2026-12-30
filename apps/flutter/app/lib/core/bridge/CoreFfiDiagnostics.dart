// ignore_for_file: file_names
import 'dart:typed_data';

/// Safe type label that never queries `runtimeType` or `identityHashCode`.
///
/// Receiving a VM-internal instance such as `Sentinel` from a native message
/// graph must never trigger `Class::DeclarationType()` or identity-hash caching
/// on a read-only snapshot Class.
String safeDiagnosticTypeLabel(Object? value) {
  if (value == null) return 'Null';
  if (value is int) return 'int';
  if (value is bool) return 'bool';
  if (value is double) return 'double';
  if (value is String) return 'String';
  if (value is Uint8List) return 'Uint8List';
  if (value is TypedData) return 'TypedData';
  if (value is List) return 'List';
  return 'unknown';
}

/// Bounded, reflection-free shape summary for one received value.
String diagnosticShapeSafe(Object? value) {
  if (value == null) return 'type=Null';
  if (value is int) return 'type=int value=$value';
  if (value is bool) return 'type=bool value=$value';
  if (value is String) return 'type=String length=${value.length}';
  if (value is! List) return 'type=${safeDiagnosticTypeLabel(value)}';
  final result = StringBuffer('type=List length=${value.length}');
  if (value is Uint8List) {
    if (value.length >= 9) {
      result.write(
        ' kind=${value[0]} id=${ByteData.sublistView(value, 1, 9).getInt64(0, Endian.little)}',
      );
    }
    return result.toString();
  }
  final count = value.length < 16 ? value.length : 16;
  var byteValues = 0;
  var lists = 0;
  final types = <String>[];
  for (var i = 0; i < count; i++) {
    final Object? entry = value[i];
    if (entry is int && entry >= 0 && entry <= 255) byteValues++;
    if (entry is List) lists++;
    if (i < 8) {
      final label = safeDiagnosticTypeLabel(entry);
      types.add(entry is List ? '$label(length=${entry.length})' : label);
    }
  }
  result.write(
    ' sampled=$count byteValues=$byteValues lists=$lists types=[${types.join(",")}]',
  );
  if (count >= 9 && byteValues == count) {
    final header = Uint8List.fromList(
      List<int>.generate(9, (i) => value[i] as int),
    );
    result.write(
      ' possibleKind=${header[0]} possibleId=${ByteData.sublistView(header, 1, 9).getInt64(0, Endian.little)}',
    );
  }
  return result.toString();
}

/// Bounded alias scan using `identical` only (never identityHashCode or runtimeType).
String diagnosticAliasesSafe(List batch, List frame, Object? value) {
  if (value is! List) return 'aliases=not-list';
  final aliases = <String>[];
  if (identical(value, batch)) aliases.add('batch');
  if (identical(value, frame)) aliases.add('currentFrame');
  var scanned = 0;
  final count = batch.length < 128 ? batch.length : 128;
  for (var i = 0; i < count && scanned < 2048 && aliases.length < 16; i++) {
    final candidate = batch[i];
    scanned++;
    if (identical(value, candidate)) aliases.add('frame[$i]');
    if (candidate is! List) continue;
    final slots = candidate.length < 33 ? candidate.length : 33;
    for (var j = 0; j < slots && scanned < 2048 && aliases.length < 16; j++) {
      scanned++;
      if (identical(value, candidate[j])) aliases.add('frame[$i].slot[$j]');
    }
  }
  return 'aliases=[${aliases.join(",")}] aliasScan=$scanned aliasFrameLimit=$count';
}

/// Builds the receiver failure report without any virtual getter or hash lookups.
String diagnosticFailureContextSafe({
  required Object? message,
  required int index,
  required int receiveBatches,
  required int receivedFrames,
  required String receiveStage,
  required int receiveSlot,
  required int receiveAgeMillis,
  required int? receiveGapMillis,
  required int nativePort,
  required String nativeApiVersion,
  String lifecycle = 'unavailable',
}) {
  final context = StringBuffer(
    'diagnostics=ffi-v2 diagnostics=ffi-v1-safe nativePort=$nativePort '
    'batchType=${safeDiagnosticTypeLabel(message)} batchIndex=$index '
    'receiveBatch=$receiveBatches receivedFrames=$receivedFrames '
    'stage=$receiveStage failingSlot=$receiveSlot '
    'connectionAgeMs=$receiveAgeMillis '
    'receiveGapMs=$receiveGapMillis '
    'nativeApi=$nativeApiVersion lifecycle=$lifecycle',
  );
  try {
    if (message is! List) return context.toString();
    final length = message.length;
    context.write(' batchLength=$length');
    if (index < 0 || index >= length) return context.toString();
    final frame = message[index];
    context.write(
      ' frameType=${safeDiagnosticTypeLabel(frame)} frame=${diagnosticShapeSafe(frame)}',
    );
    if (frame is List) {
      final frameLength = frame.length;
      final slots = frameLength < 33 ? frameLength : 33;
      for (var slot = 0; slot < slots; slot++) {
        final value = frame[slot];
        context.write(
          '\nffi_rx_slot index=$index slot=$slot ${diagnosticShapeSafe(value)}',
        );
        if (slot == 0 || slot % 4 == 2) {
          context.write(' ${diagnosticAliasesSafe(message, frame, value)}');
        }
      }
      if (slots < frameLength) {
        context.write('\nffi_rx_slots_omitted=${frameLength - slots}');
        if (receiveSlot >= slots && receiveSlot < frameLength) {
          context.write(
            '\nffi_rx_failing_slot slot=$receiveSlot ${diagnosticShapeSafe(frame[receiveSlot])}',
          );
        }
      }
    }
    final count = length < 128 ? length : 128;
    for (var frameIndex = 0; frameIndex < count; frameIndex++) {
      final candidate = message[frameIndex];
      context.write(
        '\nffi_rx_frame index=$frameIndex ${diagnosticShapeSafe(candidate)}',
      );
      if (candidate is List && candidate.isNotEmpty) {
        context.write(' metadata=${diagnosticShapeSafe(candidate[0])}');
      }
    }
    if (count < length) {
      context.write('\nffi_rx_frames_omitted=${length - count}');
    }
  } catch (diagnosticError) {
    context.write(
      '\nffi_rx_diagnostic_error type=${safeDiagnosticTypeLabel(diagnosticError)}',
    );
  }
  return context.toString();
}
