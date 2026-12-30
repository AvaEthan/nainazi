#![cfg(not(target_arch = "wasm32"))]

use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use operit_host_api::HostManager::{setDefaultHostRuntimeTaskSchedulerHost, HostManager};
use operit_host_api::{
    HostResult, HostRuntimeTaskSchedulerHost, RuntimeStorageEntry, RuntimeStorageHost,
};
use operit_host_native_common::{
    NativeHostRuntimeTaskSchedulerHost, NativeRuntimeStorageHost, PosixFileSystemHost,
};
use operit_link::{fromCoreValue, toCoreValue, CoreCallRequest, CoreLinkSharedClient, CoreValue};
use operit_proxy_local::LocalCoreProxy;
use operit_runtime::core::application::OperitApplication::OperitApplication;
use operit_util::RuntimeStorageLayout::{RUNTIME_ROOT_DIR_PATH, WORKSPACE_DIR_PATH};
use serde_json::{json, Value};

#[derive(Default)]
struct Gate {
    armed: bool,
    entered: bool,
    released: bool,
}

/// Wraps native storage to pause syncClock on its first storage call and record its OS thread.
struct RecordingStorageHost {
    inner: NativeRuntimeStorageHost,
    threads: Arc<Mutex<Vec<String>>>,
    gate: Arc<(Mutex<Gate>, Condvar)>,
}

impl RecordingStorageHost {
    fn observe(&self) {
        let thread = std::thread::current().name().unwrap_or("").to_string();
        let mut gate_guard = self.gate.0.lock().unwrap();
        if gate_guard.armed {
            self.threads.lock().unwrap().push(thread);
            if !gate_guard.entered {
                gate_guard.entered = true;
                self.gate.1.notify_all();
            }
            while gate_guard.armed && gate_guard.entered && !gate_guard.released {
                let (next, _) = self.gate.1.wait_timeout(gate_guard, Duration::from_millis(50)).unwrap();
                gate_guard = next;
            }
        }
    }
}

impl RuntimeStorageHost for RecordingStorageHost {
    fn runFileBatch(&self, files: &mut [Box<dyn FnMut() + Send + '_>]) -> HostResult<()> {
        self.observe();
        self.inner.runFileBatch(files)
    }
    fn openTransactionDatabase(&self, path: &str) -> HostResult<Box<dyn operit_host_api::RuntimeSqliteConnection>> {
        self.observe();
        self.inner.openTransactionDatabase(path)
    }
    fn runtimeRootDir(&self) -> Option<std::path::PathBuf> { self.inner.runtimeRootDir() }
    fn workspaceRootDir(&self) -> Option<std::path::PathBuf> { self.inner.workspaceRootDir() }
    fn readBytes(&self, path: &str) -> HostResult<Vec<u8>> {
        self.observe();
        self.inner.readBytes(path)
    }
    fn writeBytes(&self, path: &str, content: &[u8]) -> HostResult<()> {
        self.observe();
        self.inner.writeBytes(path, content)
    }
    fn appendBytes(&self, path: &str, content: &[u8]) -> HostResult<()> {
        self.observe();
        self.inner.appendBytes(path, content)
    }
    fn flushFile(&self, path: &str) -> HostResult<()> {
        self.observe();
        self.inner.flushFile(path)
    }
    fn delete(&self, path: &str, recursive: bool) -> HostResult<()> {
        self.observe();
        self.inner.delete(path, recursive)
    }
    fn exists(&self, path: &str) -> HostResult<bool> {
        self.observe();
        self.inner.exists(path)
    }
    fn list(&self, prefix: &str) -> HostResult<Vec<RuntimeStorageEntry>> {
        self.observe();
        self.inner.list(prefix)
    }
}

impl operit_host_api::RuntimeSqliteHost for RecordingStorageHost {
    fn openSqliteDatabase(&self, path: &str) -> HostResult<Box<dyn operit_host_api::RuntimeSqliteConnection>> {
        self.observe();
        self.inner.openSqliteDatabase(path)
    }
}

#[derive(Default)]
struct TestSecretStore(Mutex<std::collections::BTreeMap<String, Vec<u8>>>);
impl operit_host_api::HostSecretStore for TestSecretStore {
    fn readSecret(&self, key: &str) -> HostResult<Option<Vec<u8>>> {
        Ok(self.0.lock().unwrap().get(key).cloned())
    }
    fn writeSecret(&self, key: &str, content: &[u8]) -> HostResult<()> {
        self.0.lock().unwrap().insert(key.into(), content.to_vec());
        Ok(())
    }
    fn deleteSecret(&self, key: &str) -> HostResult<()> {
        self.0.lock().unwrap().remove(key);
        Ok(())
    }
}

/// syncClock must run on the synchronous pool (operit-b-sync) without holding the global
/// application lock or occupying a Cooperative LocalSet worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sync_clock_offloads_to_sync_pool_and_bypasses_application_lock() {
    let scheduler = Arc::new(NativeHostRuntimeTaskSchedulerHost::new());
    setDefaultHostRuntimeTaskSchedulerHost(scheduler.clone());
    tokio::task::LocalSet::new().run_until(async {
        let root = std::env::temp_dir().join(format!("operit-sync-offload-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let threads = Arc::new(Mutex::new(Vec::new()));
        let gate = Arc::new((Mutex::new(Gate::default()), Condvar::new()));
        let inner = NativeRuntimeStorageHost::new(
            root.join(RUNTIME_ROOT_DIR_PATH),
            root.join(WORKSPACE_DIR_PATH),
        );
        let storage = Arc::new(RecordingStorageHost { inner, threads: threads.clone(), gate: gate.clone() });
        let mut hosts = HostManager::withFileSystemHost(Arc::new(PosixFileSystemHost::new()));
        hosts.runtimeStorageHost = Some(storage.clone());
        hosts.runtimeSqliteHost = Some(storage.clone());
        hosts.hostSecretStore = Some(Arc::new(TestSecretStore::default()));
        hosts.hostRuntimeTaskSchedulerHost = Some(scheduler.clone());
        let proxy = Arc::new(LocalCoreProxy::new(OperitApplication::newWithContext(hosts)));
        let app_target = LocalCoreProxy::generatedTargetForSchema("application").unwrap().to_string();

        // First syncClock runs to completion to settle one-time layout migrations.
        let warm = CoreLinkSharedClient::call(&*proxy, CoreCallRequest::new(
            "warm-clock", app_target.clone(), "syncClock", toCoreValue(json!(null)).unwrap(),
        )).await;
        assert!(warm.result.is_ok(), "warm syncClock failed: {:?}", warm.result);

        // Arm the gate and pause the second syncClock on its first storage call.
        {
            let (lock, _) = &*gate;
            let mut g = lock.lock().unwrap();
            g.armed = true;
            g.entered = false;
            g.released = false;
        }
        threads.lock().unwrap().clear();
        let p2 = proxy.clone();
        let clock_task = tokio::task::spawn_local(async move {
            CoreLinkSharedClient::call(&*p2, CoreCallRequest::new(
                "paused-clock", app_target, "syncClock", toCoreValue(json!(null)).unwrap(),
            )).await
        });

        // Wait until syncClock is parked inside storage preparation.
        {
            let (lock, cv) = &*gate;
            let mut g = lock.lock().unwrap();
            while !g.entered {
                let (next, res) = cv.wait_timeout(g, Duration::from_secs(15)).unwrap();
                assert!(!res.timed_out() || g.entered, "syncClock did not enter storage preparation");
                g = next;
            }
        }

        // While syncClock is paused: an application-locked call must finish promptly.
        let version_call = CoreLinkSharedClient::call(&*proxy, CoreCallRequest::new(
            "core-version-while-paused",
            LocalCoreProxy::generatedTargetForSchema("application").unwrap().to_string(),
            "coreVersion",
            CoreValue::emptyMap(),
        ));
        let version_result = tokio::time::timeout(Duration::from_secs(3), version_call).await;

        // And a Cooperative async task on the same scheduler must also be scheduled promptly.
        let coop_ok = Arc::new(tokio::sync::Notify::new());
        let coop_signal = coop_ok.clone();
        scheduler
            .scheduleHostRuntimeCooperativeAsyncTask("probe-coop", Box::new(move || Box::pin(async move {
                coop_signal.notify_one();
            })))
            .unwrap();
        let coop_res = tokio::time::timeout(Duration::from_secs(3), coop_ok.notified()).await;

        // Release syncClock and verify it completes on operit-b-sync.
        {
            let (lock, cv) = &*gate;
            let mut g = lock.lock().unwrap();
            g.released = true;
            cv.notify_all();
        }
        let clock_result = tokio::time::timeout(Duration::from_secs(30), clock_task)
            .await
            .expect("syncClock must complete after release")
            .expect("clock task join");
        let value: Value = fromCoreValue(clock_result.result.expect("syncClock must succeed")).unwrap();
        assert!(value.get("stateSummary").is_some(), "unexpected syncClock result: {value}");

        assert!(version_result.is_ok() && version_result.as_ref().unwrap().result.is_ok(),
            "application-locked call was blocked by syncClock");
        assert!(coop_res.is_ok(), "Cooperative worker was blocked by syncClock");
        let seen = threads.lock().unwrap().clone();
        assert!(!seen.is_empty(), "expected storage calls to be recorded");
        assert!(seen.iter().all(|t| t.starts_with("operit-b-sync")),
            "syncClock storage work must run on operit-b-sync threads, saw: {seen:?}");
        let _ = std::fs::remove_dir_all(&root);
    }).await;
}
