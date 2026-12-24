import assert from 'node:assert/strict';
import test from 'node:test';
import vm from 'node:vm';
import { readSdkScript } from '../../plugins/tools/compose_scripts.mjs';

/** Builds an isolated VM context with the real ToolPkg registration bridge loaded. */
function registrationContext(apiVersion = '2.0.0') {
  const exports = {};
  const context = vm.createContext({
    console,
    exports,
    __operitCurrentCallId: 'd17-test-call',
    __operitGetCallState() {
      return { params: { __operit_toolpkg_api_version: apiVersion } };
    },
    __operitGetActiveModuleExports() { return exports; },
    __operitExpose(name, value) { context[name] = value; },
  });
  context.window = context;
  vm.runInContext(readSdkScript('ToolPkgApiRuntimeScript.rs'), context);
  vm.runInContext(
    readSdkScript('ToolPkgRegistrationBridge.rs')
      .replace('__OPERIT_TOOLPKG_REGISTRATION_ONLY__', 'true'),
    context,
  );
  return context;
}

test('ToolPkg.registerToolLifecycleObserver captures separately from registerToolLifecycleHook', () => {
  const context = registrationContext();
  vm.runInContext(`
    exports.onPolicy = function onPolicy(ev) { return { action: 'allow' }; };
    exports.onObserve = function onObserve(ev) { return null; };
    ToolPkg.registerToolLifecycleHook({ id: 'sbx_gate', function: exports.onPolicy });
    ToolPkg.registerToolLifecycleObserver({ id: 'coding_coach_activity', function: exports.onObserve });
  `, context);
  const capture = context.__operitToolPkgRegistrationCapture;
  assert.equal(capture.toolLifecycleHooks.length, 1);
  assert.equal(JSON.parse(capture.toolLifecycleHooks[0]).id, 'sbx_gate');
  assert.equal(capture.toolLifecycleObservers.length, 1);
  const observer = JSON.parse(capture.toolLifecycleObservers[0]);
  assert.equal(observer.id, 'coding_coach_activity');
  assert.equal(observer.function, 'onObserve');
  // Explicit observer channel must not expose standalone global aliases.
  assert.equal(context.registerToolLifecycleObserver, undefined);
  assert.equal(context.registerToolPkgToolLifecycleObserver, undefined);
});

test('registerToolLifecycleObserver rejects non-function references like lifecycle hooks', () => {
  const context = registrationContext();
  assert.throws(
    () => vm.runInContext("ToolPkg.registerToolLifecycleObserver({ id: 'bad', function: 42 })", context),
    /requires a function reference/,
  );
  assert.throws(
    () => vm.runInContext("ToolPkg.registerToolLifecycleObserver(null)", context),
    /expects an object/,
  );
  assert.equal(context.__operitToolPkgRegistrationCapture.toolLifecycleObservers.length, 0);
});

test('observer registration is available without requiring standalone globals', () => {
  const context = registrationContext();
  assert.equal(vm.runInContext('typeof ToolPkg.registerToolLifecycleObserver', context), 'function');
  assert.equal(vm.runInContext('typeof ToolPkg.registerToolLifecycleHook', context), 'function');
});
