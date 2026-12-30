// ignore_for_file: file_names
import 'dart:async';
import 'dart:convert';
import 'dart:ffi';
import 'dart:isolate';
import 'dart:typed_data';

import 'package:flutter/foundation.dart' show visibleForTesting;
import 'package:flutter/services.dart';
import 'package:flutter/scheduler.dart';

import '../link/CoreLinkCodec.dart';
import '../logging/ClientLogger.dart';
import 'CoreByteTransport.dart';
import 'CoreFfiDiagnostics.dart';
import 'FfiCoreAddress.dart';

typedef _AttachNative = Bool Function(Pointer<Void>, Pointer<Void>, Int64);
typedef _Attach = bool Function(Pointer<Void>, Pointer<Void>, int);
typedef _SubmitNative =
    Void Function(
      Pointer<Void>,
      Uint32,
      Int64,
      Pointer<Uint8>,
      UintPtr,
      Pointer<Pointer<Void>>,
      UintPtr,
    );
typedef _Submit =
    void Function(
      Pointer<Void>,
      int,
      int,
      Pointer<Uint8>,
      int,
      Pointer<Pointer<Void>>,
      int,
    );
typedef _AllocateNative = Pointer<Uint8> Function(UintPtr);
typedef _Allocate = Pointer<Uint8> Function(int);
typedef _FreeNative = Void Function(Pointer<Uint8>, UintPtr);
typedef _Free = void Function(Pointer<Uint8>, int);

class FfiCoreTransport implements CoreByteTransport {
  /// Creates a lazily attached connection for this Dart isolate.
  FfiCoreTransport();

  /// Attaches the host descriptor on its background owner instead of opening a UI port.
  FfiCoreTransport.fromDescriptor(String descriptor) {
    final connection = _FfiConnection(
      jsonDecode(descriptor) as Map<String, dynamic>,
      onClosed: () {
        _opening = null;
        _attached = null;
        _closed = true;
      },
    );
    _attached = connection;
    _opening = Future.value(connection);
  }

  static final FfiCoreTransport instance = FfiCoreTransport();
  Future<_FfiConnection>? _opening;
  _FfiConnection? _attached;
  bool _closed = false;

  /// Shares one live connection and opens a new one after a failed session closes.
  Future<_FfiConnection> _connection() {
    if (_closed) throw StateError('Core FFI transport is closed');
    return _opening ??= _connect().catchError((Object error, StackTrace stack) {
      _opening = null;
      Error.throwWithStackTrace(error, stack);
    });
  }

  /// Feeds a decoded batch directly into the production receiver for diagnostics tests.
  @visibleForTesting
  void debugDeliverForTest(Object? batch) {
    _attached!._receive(batch);
  }

  /// Releases this isolate's connection without destroying the platform runtime.
  Future<void> close() async {
    _closed = true;
    final opening = _opening;
    if (opening != null) (await opening).close();
  }

  /// Reads the host function table without selecting a platform or library path.
  Future<_FfiConnection> _connect() async {
    final encoded = await const MethodChannel(
      'operit/runtime',
    ).invokeMethod<String>('connectCoreFfi');
    if (encoded == null) throw StateError('Host returned no FFI descriptor');
    final connection = _FfiConnection(
      jsonDecode(encoded) as Map<String, dynamic>,
      onClosed: () {
        _opening = null;
        _attached = null;
      },
    );
    _attached = connection;
    return connection;
  }

  /// Dispatches directly through the function table after host initialization.
  @override
  Future<Uint8List> request(
    CoreTransportOperation operation,
    CoreLinkMessage payload,
  ) {
    if (_closed) {
      return Future.error(StateError('Core FFI transport is closed'));
    }
    final connection = _attached;
    if (connection != null) return connection.request(operation, payload);
    return _connection().then(
      (connection) => connection.request(operation, payload),
    );
  }

  /// Places ordinary bytes in host-owned immutable storage for constant-cost reuse.
  Future<Uint8List> shareBytes(Uint8List bytes) async =>
      (await _connection())._retainBuffer(bytes).view();

  /// Forwards one watch while preserving cancellation of its native subscription.
  @override
  Stream<Uint8List> watch(
    String subscriptionId,
    CoreLinkMessage payload,
  ) async* {
    final connection = await _connection();
    yield* connection.watch(subscriptionId, payload);
  }
}

class _FfiConnection implements Finalizable {
  /// Binds the versioned ABI and registers a VM-owned port for asynchronous replies.
  _FfiConnection(
    Map<String, dynamic> descriptor, {
    required void Function() onClosed,
  }) : _onClosed = onClosed {
    if (descriptor['version'] != 6 || NativeApi.majorVersion != 2) {
      throw StateError('Unsupported Core FFI or Dart native API version');
    }
    _session = Pointer<Void>.fromAddress(_address(descriptor, 'session'));
    _submit = Pointer<NativeFunction<_SubmitNative>>.fromAddress(
      _address(descriptor, 'submit'),
    ).asFunction<_Submit>();
    _allocate = Pointer<NativeFunction<_AllocateNative>>.fromAddress(
      _address(descriptor, 'allocate'),
    ).asFunction<_Allocate>();
    _free = Pointer<NativeFunction<_FreeNative>>.fromAddress(
      _address(descriptor, 'free'),
    ).asFunction<_Free>();
    _reportFailure =
        Pointer<
              NativeFunction<Void Function(Pointer<Uint8>, UintPtr)>
            >.fromAddress(_address(descriptor, 'reportFailure'))
            .asFunction<void Function(Pointer<Uint8>, int)>();
    _bufferAllocate =
        Pointer<NativeFunction<Pointer<Void> Function(UintPtr)>>.fromAddress(
          _address(descriptor, 'bufferAllocate'),
        ).asFunction<Pointer<Void> Function(int)>();
    _bufferData =
        Pointer<
              NativeFunction<Pointer<Uint8> Function(Pointer<Void>)>
            >.fromAddress(_address(descriptor, 'bufferData'))
            .asFunction<Pointer<Uint8> Function(Pointer<Void>)>();
    _bufferSeal =
        Pointer<NativeFunction<Void Function(Pointer<Void>)>>.fromAddress(
          _address(descriptor, 'bufferSeal'),
        ).asFunction<void Function(Pointer<Void>)>();
    _bufferRetain =
        Pointer<
              NativeFunction<Pointer<Void> Function(Pointer<Void>)>
            >.fromAddress(_address(descriptor, 'bufferRetain'))
            .asFunction<Pointer<Void> Function(Pointer<Void>)>();
    _bufferRelease =
        Pointer<NativeFunction<Void Function(Pointer<Void>)>>.fromAddress(
          _address(descriptor, 'bufferRelease'),
        );
    _finalizer = NativeFinalizer(
      Pointer<NativeFunction<Void Function(Pointer<Void>)>>.fromAddress(
        _address(descriptor, 'release'),
      ),
    );
    _release =
        Pointer<NativeFunction<Void Function(Pointer<Void>)>>.fromAddress(
          _address(descriptor, 'release'),
        ).asFunction<void Function(Pointer<Void>)>();
    _finalizer.attach(this, _session, detach: this);
    final attach = Pointer<NativeFunction<_AttachNative>>.fromAddress(
      _address(descriptor, 'attach'),
    ).asFunction<_Attach>();
    if (!attach(
      _session,
      NativeApi.postCObject.cast(),
      _port.sendPort.nativePort,
    )) {
      close();
      throw StateError('Unable to attach Core FFI connection');
    }
    _port.listen(_receive);
  }

  /// Decodes one exact native address from the string-based FFI descriptor.
  static int _address(Map<String, dynamic> descriptor, String name) {
    final value = descriptor[name];
    if (value is! String) {
      throw FormatException('FFI descriptor address $name must be a string');
    }
    return decodeCoreFfiAddress(value);
  }

  final ReceivePort _port = ReceivePort('operit-core-ffi');
  final void Function() _onClosed;
  late final Pointer<Void> _session;
  late final _Submit _submit;
  late final _Allocate _allocate;
  late final _Free _free;
  late final void Function(Pointer<Uint8>, int) _reportFailure;
  late final Pointer<Void> Function(int) _bufferAllocate;
  late final Pointer<Uint8> Function(Pointer<Void>) _bufferData;
  late final void Function(Pointer<Void>) _bufferSeal;
  late final Pointer<Void> Function(Pointer<Void>) _bufferRetain;
  late final Pointer<NativeFunction<Void Function(Pointer<Void>)>>
  _bufferRelease;
  late final NativeFinalizer _finalizer;
  late final void Function(Pointer<Void>) _release;
  bool _closed = false;
  final Map<int, Completer<Uint8List>> _pending = {};
  final Map<int, StreamController<Uint8List>> _watches = {};
  int _nextRequest = 1;
  int _receivedBatches = 0;
  int _receivedFrames = 0;
  String _receiveStage = 'idle';
  int _receiveSlot = -1;
  final Stopwatch _receiveClock = Stopwatch()..start();
  int? _lastReceiveMillis;
  int? _receiveGapMillis;
  final _views = <(int, int), WeakReference<CoreLinkSharedBuffer>>{};
  late final _viewFinalizer =
      Finalizer<((int, int), WeakReference<CoreLinkSharedBuffer>)>((entry) {
        if (identical(_views[entry.$1], entry.$2)) {
          _views.remove(entry.$1);
        }
      });

  /// Retains only weak identities so collected buffers do not remain cached.
  CoreLinkSharedBuffer _rememberBuffer(
    Pointer<Uint8> pointer,
    int length,
    Pointer<Void> token,
  ) {
    final bytes = pointer
        .asTypedList(length, finalizer: _bufferRelease, token: token)
        .asUnmodifiableView();
    final buffer = CoreLinkSharedBuffer(
      bytes,
      token.address,
      _bufferRelease.address,
    );
    final key = (pointer.address, length);
    final reference = WeakReference(buffer);
    _views[key] = reference;
    _viewFinalizer.attach(buffer, (key, reference));
    return buffer;
  }

  /// Creates immutable shared ownership with one initial copy from ordinary Dart bytes.
  CoreLinkBufferSpan _retainBuffer(Uint8List source) {
    final shared = coreLinkSharedSpan(source);
    if (shared != null) {
      if (shared.buffer.domain != _bufferRelease.address) {
        throw StateError('Shared buffer belongs to a different host runtime');
      }
      return shared;
    }
    final token = _bufferAllocate(source.length);
    final pointer = _bufferData(token);
    pointer.asTypedList(source.length).setAll(0, source);
    _bufferSeal(token);
    final buffer = _rememberBuffer(pointer, source.length, token);
    return CoreLinkBufferSpan(buffer, 0, source.length);
  }

  /// Fills the final Rust-owned request buffer without a flattened Dart copy.
  Future<Uint8List> _send(
    int id,
    CoreTransportOperation operation,
    CoreLinkMessage payload,
  ) {
    if (_closed) {
      return Future.error(StateError('Core FFI connection is closed'));
    }
    final keepAlive = _FfiMessage(payload.share(_retainBuffer));
    final shared = keepAlive.shared;
    final metadataLength = shared.bytes.length;
    final tableOffset =
        (metadataLength + sizeOf<IntPtr>() - 1) & -sizeOf<IntPtr>();
    final totalLength = tableOffset + shared.buffers.length * sizeOf<IntPtr>();
    final pointer = _allocate(totalLength);
    final completer = Completer<Uint8List>();
    _pending[id] = completer;
    bool submitted = false;
    try {
      pointer.asTypedList(metadataLength).setAll(0, shared.bytes);
      pointer
          .asTypedList(totalLength)
          .fillRange(metadataLength, tableOffset, 0);
      final handles = (pointer + tableOffset).cast<Pointer<Void>>();
      for (var index = 0; index < shared.buffers.length; index++) {
        handles[index] = Pointer<Void>.fromAddress(
          shared.buffers[index].buffer.token as int,
        );
      }
      _submit(
        _session,
        operation.index,
        id,
        pointer,
        metadataLength,
        handles,
        shared.buffers.length,
      );
      submitted = true;
    } catch (error, stack) {
      _pending.remove(id);
      completer.completeError(error, stack);
    } finally {
      if (!submitted) _free(pointer, totalLength);
    }
    return completer.future;
  }

  /// Assigns a connection-local correlation id to one request.
  Future<Uint8List> request(
    CoreTransportOperation operation,
    CoreLinkMessage payload,
  ) => _send(_nextRequest++, operation, payload);

  /// Buffers early frames and cancels the exact generation even during source opening.
  Stream<Uint8List> watch(String subscriptionId, CoreLinkMessage payload) {
    final id = _nextRequest++;
    late final StreamController<Uint8List> controller;
    bool openingFailed = false;
    bool cancelled = false;
    controller = StreamController<Uint8List>(
      onListen: () {
        _watches[id] = controller;
        unawaited(() async {
          try {
            final response = await _send(
              id,
              CoreTransportOperation.watchStream,
              payload,
            );
            final actualId = decodeNativeCoreWatchStreamResult(response);
            if (actualId != subscriptionId) {
              throw StateError('Core FFI watch acknowledgement mismatch');
            }
          } catch (error, stack) {
            openingFailed = true;
            _watches.remove(id);
            if (!cancelled && !controller.isClosed) {
              controller.addError(error, stack);
              unawaited(controller.close());
            }
          }
        }());
      },
      onCancel: () async {
        cancelled = true;
        _watches.remove(id);
        if (!openingFailed && !_closed) {
          decodeNativeCoreVoidResult(
            await request(
              CoreTransportOperation.closeWatchStream,
              encodeCoreLinkMessage([subscriptionId, id]),
            ),
          );
        }
      },
    );
    return controller.stream;
  }

  /// Routes one uniformly batched delivery while retaining each frame's own attachments.
  void _receive(dynamic message) {
    var index = -1;
    final now = _receiveClock.elapsedMilliseconds;
    _receiveGapMillis = _lastReceiveMillis == null
        ? null
        : now - _lastReceiveMillis!;
    _lastReceiveMillis = now;
    _receivedBatches++;
    _receiveStage = 'batch';
    _receiveSlot = -1;
    try {
      // Never use `as` casts on untrusted native deliveries: TypeError_throwNew
      // calls src_value.GetType(), which for VM-internal Sentinel instances writes
      // Class.declaration_type_ in a read-only snapshot page and aborts the process.
      if (message is! List<dynamic>) {
        throw const FormatException('Core FFI batch is not a List');
      }
      final frames = message;
      if (frames.isEmpty) throw const FormatException('Empty Core FFI batch');
      for (index = 0; index < frames.length; index++) {
        _receiveStage = 'frame';
        _receiveSlot = -1;
        final frame = frames[index];
        if (frame is! List<dynamic>) {
          throw FormatException('Core FFI frame $index is not a List');
        }
        _receiveFrame(frame);
        _receivedFrames++;
      }
    } catch (error, stack) {
      close(error, stack, _failureContext(message, index));
    }
  }

  /// Captures bounded object shapes without invoking runtimeType or identityHashCode.
  ///
  /// Malformed native deliveries can contain VM-internal objects (for example a
  /// snapshot Sentinel substituted by the message serializer's low-32-bit WeakTable).
  /// Calling runtimeType on such an object lazily writes Class.declaration_type_
  /// into a read-only VM snapshot page and aborts the process with SIGSEGV.
  String _failureContext(dynamic message, int index) {
    final lifecycle = _safeLifecycleLabel();
    return diagnosticFailureContextSafe(
      message: message,
      index: index,
      receiveBatches: _receivedBatches,
      receivedFrames: _receivedFrames,
      receiveStage: _receiveStage,
      receiveSlot: _receiveSlot,
      receiveAgeMillis: _receiveClock.elapsedMilliseconds,
      receiveGapMillis: _receiveGapMillis,
      nativePort: _port.sendPort.nativePort,
      nativeApiVersion: '${NativeApi.majorVersion}.${NativeApi.minorVersion}',
      lifecycle: lifecycle,
    );
  }

  String _safeLifecycleLabel() {
    try {
      final state = SchedulerBinding.instance.lifecycleState;
      // Enum.name is a simple field read; guard via known enum cases anyway.
      switch (state) {
        case null:
          return 'unavailable';
        case AppLifecycleState.resumed:
          return 'AppLifecycleState.resumed';
        case AppLifecycleState.inactive:
          return 'AppLifecycleState.inactive';
        case AppLifecycleState.paused:
          return 'AppLifecycleState.paused';
        case AppLifecycleState.detached:
          return 'AppLifecycleState.detached';
        case AppLifecycleState.hidden:
          return 'AppLifecycleState.hidden';
      }
    } catch (_) {
      return 'unavailable';
    }
  }

  /// Adopts one frame's receipts and routes its connection-local correlation id.
  void _receiveFrame(List<dynamic> message) {
    final keepAlive = _FfiEnvelope(message);
    final envelope = keepAlive.values;
    if (envelope.isEmpty || (envelope.length - 1) % 4 != 0) {
      throw const FormatException('Invalid Core FFI shared envelope');
    }
    _receiveStage = 'metadata';
    _receiveSlot = 0;
    final rawBytes = envelope[0];
    if (rawBytes is! Uint8List) {
      throw const FormatException('Core FFI metadata slot is not Uint8List');
    }
    final bytes = rawBytes.asUnmodifiableView();
    final buffers = <CoreLinkSharedBuffer>[];
    for (var index = 1; index < envelope.length; index += 4) {
      _receiveStage = 'receipt';
      _receiveSlot = index;
      final rawToken = envelope[index];
      if (rawToken is! int) {
        throw FormatException('Core FFI receipt token at $index is not int');
      }
      final token = rawToken;
      _receiveSlot = index + 1;
      final rawReceipt = envelope[index + 1];
      if (rawReceipt is! Uint8List) {
        throw FormatException(
          'Core FFI receipt view at ${index + 1} is not Uint8List',
        );
      }
      final receipt = rawReceipt;
      _receiveSlot = index + 2;
      final rawAddress = envelope[index + 2];
      if (rawAddress is! int) {
        throw FormatException(
          'Core FFI receipt address at ${index + 2} is not int',
        );
      }
      final address = rawAddress;
      _receiveSlot = index + 3;
      final rawLength = envelope[index + 3];
      if (rawLength is! int) {
        throw FormatException(
          'Core FFI receipt length at ${index + 3} is not int',
        );
      }
      final length = rawLength;
      if (receipt.length != 1 || token == 0 || address == 0 || length < 0) {
        throw const FormatException('Invalid Core FFI buffer receipt');
      }
      final existing = _views[(address, length)]?.target;
      final buffer =
          existing ??
          _rememberBuffer(
            Pointer<Uint8>.fromAddress(address),
            length,
            _bufferRetain(Pointer<Void>.fromAddress(token)),
          );
      buffers.add(buffer);
    }
    _receiveStage = 'decode';
    _receiveSlot = -1;
    attachCoreLinkBuffers(bytes, buffers);
    if (bytes.length < 9) {
      throw const FormatException('Truncated Core FFI frame');
    }
    final kind = bytes[0];
    final id = ByteData.sublistView(bytes, 1, 9).getInt64(0, Endian.little);
    final payload = sliceCoreLinkBytes(bytes, 9);
    _receiveStage = 'dispatch';
    switch (kind) {
      case 0:
        final pending = _pending.remove(id);
        if (pending == null) throw StateError('Unknown Core FFI reply: $id');
        pending.complete(payload);
      case 1:
        _watches[id]?.add(payload);
      case 2:
        final controller = _watches[id];
        if (controller != null) {
          try {
            decodeNativeCoreVoidResult(payload);
            throw const FormatException('Expected Core FFI watch error');
          } catch (error, stack) {
            controller.addError(error, stack);
          }
        }
      case 3:
        final controller = _watches.remove(id);
        if (controller != null) unawaited(controller.close());
      case 4:
        decodeNativeCoreVoidResult(payload);
        throw const FormatException('Expected terminal Core connection error');
      default:
        throw FormatException('Unknown Core FFI frame type: $kind');
    }
  }

  /// Fails pending work and detaches native resources exactly once.
  void close([Object? error, StackTrace? stack, String? context]) {
    if (_closed) return;
    _closed = true;
    if (error != null) {
      final bytes = utf8.encode(
        'Core FFI connection failed pendingRequests=${_pending.length} '
        'activeWatches=${_watches.length} '
        'at=${DateTime.now().toIso8601String()} session=${_session.address} '
        'nextRequest=$_nextRequest pendingIds=${_pending.keys.take(8).toList()} '
        '$context\n$error\nstackTrace=$stack',
      );
      final pointer = _allocate(bytes.length);
      try {
        pointer.asTypedList(bytes.length).setAll(0, bytes);
        _reportFailure(pointer, bytes.length);
      } finally {
        _free(pointer, bytes.length);
      }
    }
    final failure = error ?? StateError('Core FFI connection is closed');
    _port.close();
    _finalizer.detach(this);
    _release(_session);
    for (final pending in _pending.values) {
      pending.completeError(failure, stack);
    }
    _pending.clear();
    _views.clear();
    final controllers = _watches.values.toList();
    _watches.clear();
    for (final controller in controllers) {
      controller.addError(failure, stack);
      unawaited(controller.close());
    }
    _onClosed();
    if (error != null && ClientLogger.isInitialized) {
      ClientLogger.e(
        'Core FFI connection failed $context',
        tag: 'CoreFfiTransport',
        error: error,
        stackTrace: stack,
      );
    }
  }
}

/// Keeps every external byte view alive until synchronous native retention completes.
class _FfiMessage implements Finalizable {
  /// Retains the frame's external allocations throughout the enclosing FFI call.
  _FfiMessage(this.shared);
  final CoreLinkSharedMessage shared;
}

/// Keeps VM-owned receipts alive until synchronous native adoption is complete.
class _FfiEnvelope implements Finalizable {
  /// Retains every receipt throughout this delivery callback.
  _FfiEnvelope(this.values);
  final List<dynamic> values;
}
