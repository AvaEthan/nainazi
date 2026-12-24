use operit_host_api::HostManager::HostManager;
use operit_tools::tools::packTool::RuntimePackageManager::RuntimePackageManager;
use operit_tools::tools::AIToolHandler::AIToolHandler;

/// Holds the ToolPkg execution dependencies owned by one runtime instance.
#[derive(Clone)]
pub struct ToolPkgBridgeRuntime {
    tool_handler: AIToolHandler,
    host_manager: HostManager,
}

impl ToolPkgBridgeRuntime {
    /// Creates bridge runtime state for one application runtime.
    pub fn new(tool_handler: AIToolHandler, host_manager: HostManager) -> Self {
        Self {
            tool_handler,
            host_manager,
        }
    }

    /// Returns a snapshot of this runtime's package manager.
    pub fn package_manager(&self) -> RuntimePackageManager {
        self.tool_handler
            .getOrCreatePackageManager()
            .lock()
            .expect("package manager mutex poisoned")
            .clone()
    }

    /// Returns this runtime's tool handler.
    pub fn tool_handler(&self) -> AIToolHandler {
        self.tool_handler.clone()
    }

    /// Returns the host capabilities attached to this ToolPkg runtime.
    pub fn host_manager(&self) -> HostManager {
        self.host_manager.clone()
    }
}

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

struct NotificationQueueDiag {
    sentSeq: AtomicU64,
    doneSeq: AtomicU64,
    currentRunning: AtomicU64,
    currentStartMonoMs: AtomicU64,
    lastDoneMonoMs: AtomicU64,
    currentLabel: Mutex<String>,
}

fn nowMonoMs() -> u64 {
    operit_host_api::HostManager::defaultHostRuntimeTaskSchedulerHost()
        .monotonicTimeMillis()
        .unwrap_or(0)
}

fn notificationDiag() -> &'static NotificationQueueDiag {
    static DIAG: std::sync::OnceLock<NotificationQueueDiag> = std::sync::OnceLock::new();
    DIAG.get_or_init(|| NotificationQueueDiag {
        sentSeq: AtomicU64::new(0),
        doneSeq: AtomicU64::new(0),
        currentRunning: AtomicU64::new(0),
        currentStartMonoMs: AtomicU64::new(0),
        lastDoneMonoMs: AtomicU64::new(nowMonoMs()),
        currentLabel: Mutex::new(String::new()),
    })
}

fn ensureNotificationObserverStarted() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        // Initialize diag outside any OnceLock reentrant call.
        let _ = notificationDiag();
        if let Err(error) = operit_host_api::HostManager::defaultHostRuntimeTaskSchedulerHost()
            .scheduleHostRuntimeAsyncTask(
                "operit-toolpkg-notification-diag",
                Box::new(move || {
                    Box::pin(async move {
                        loop {
                            let scheduler = operit_host_api::HostManager::defaultHostRuntimeTaskSchedulerHost();
                            let _ = scheduler.waitForHostRuntimeDelay(1_000).await;
                            let diag = notificationDiag();
                            let now = nowMonoMs();
                            let sentSeq = diag.sentSeq.load(Ordering::Relaxed);
                            let doneSeq = diag.doneSeq.load(Ordering::Relaxed);
                            let running = diag.currentRunning.load(Ordering::Relaxed) != 0;
                            let currentStart = diag.currentStartMonoMs.load(Ordering::Relaxed);
                            let lastDone = diag.lastDoneMonoMs.load(Ordering::Relaxed);
                            let currentElapsed = if running { now.saturating_sub(currentStart) } else { 0 };
                            let sinceDone = now.saturating_sub(lastDone);
                            let label = diag.currentLabel.lock().map(|s| s.clone()).unwrap_or_default();
                            let state = if running {
                                if currentElapsed >= 10_000 { "CurrentTaskSlow" } else { "Healthy" }
                            } else if sentSeq > doneSeq && sinceDone >= 10_000 {
                                "ConsumerNotResumedWithBacklog"
                            } else {
                                "Healthy"
                            };
                            static LAST_REPORT_MS: AtomicU64 = AtomicU64::new(0);
                            let prevReport = LAST_REPORT_MS.load(Ordering::Relaxed);
                            if state != "Healthy" &&
                                (prevReport == 0 || now.saturating_sub(prevReport) >= 15_000) &&
                                LAST_REPORT_MS.compare_exchange(prevReport, now, Ordering::Relaxed, Ordering::Relaxed).is_ok()
                            {
                                let msg = format!(
                                    "kind=NotificationQueueStall state={} sentSeq={} doneSeq={} backlog={} currentRunning={} currentElapsedMs={} sinceDoneMs={} currentLabel={}",
                                    state,
                                    sentSeq,
                                    doneSeq,
                                    sentSeq.saturating_sub(doneSeq),
                                    if running { 1 } else { 0 },
                                    currentElapsed,
                                    sinceDone,
                                    label,
                                );
                                operit_util::AppLogger::AppLogger::e("NotificationQueueStall", &msg);
                                let _ = operit_host_api::tryLogHostConsole(5, "NotificationQueueStall", &msg);
                            }
                        }
                    })
                }),
            )
        {
            operit_util::AppLogger::AppLogger::e(
                "ToolPkgHookBridge",
                &format!("notification diag observer start failed: {error}"),
            );
        }
    });
}

/// Enqueues notifications in order on one Host-owned asynchronous consumer.
pub fn scheduleToolPkgNotification(
    task_name: &'static str,
    task: impl FnOnce() -> operit_plugin_sdk::javascript::JsExecutionFuture<()> + Send + 'static,
) {
    type Notification =
        Box<dyn FnOnce() -> operit_plugin_sdk::javascript::JsExecutionFuture<()> + Send>;
    static QUEUE: std::sync::OnceLock<
        Result<tokio::sync::mpsc::UnboundedSender<Notification>, String>,
    > = std::sync::OnceLock::new();
    ensureNotificationObserverStarted();
    let queue = QUEUE.get_or_init(|| {
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel::<Notification>();
        let _ = notificationDiag();
        operit_host_api::HostManager::defaultHostRuntimeTaskSchedulerHost()
            .scheduleHostRuntimeAsyncTask(
                "operit-toolpkg-notifications",
                Box::new(move || {
                    Box::pin(async move {
                        while let Some(notification) = receiver.recv().await {
                            let diag = notificationDiag();
                            let now = nowMonoMs();
                            diag.currentStartMonoMs.store(now, Ordering::Relaxed);
                            diag.currentRunning.store(1, Ordering::Relaxed);
                            notification().await;
                            let doneNow = nowMonoMs();
                            diag.doneSeq.fetch_add(1, Ordering::Relaxed);
                            diag.lastDoneMonoMs.store(doneNow, Ordering::Relaxed);
                            diag.currentRunning.store(0, Ordering::Relaxed);
                        }
                    })
                }),
            )
            .map_err(|error| error.to_string())?;
        Ok(sender)
    });
    let result = match queue {
        Ok(sender) => {
            let label_text = task_name.to_string();
            let wrapped: Notification = Box::new(move || {
                let diag = notificationDiag();
                if let Ok(mut label) = diag.currentLabel.lock() {
                    *label = label_text;
                }
                task()
            });
            sender.send(wrapped).map_err(|error| error.to_string())
        }
        Err(error) => Err(error.clone()),
    };
    if result.is_ok() {
        notificationDiag().sentSeq.fetch_add(1, Ordering::Relaxed);
    }
    if let Err(error) = result {
        operit_util::AppLogger::AppLogger::e(
            "ToolPkgHookBridge",
            &format!("enqueue {task_name} failed: {error}"),
        );
    }
}
