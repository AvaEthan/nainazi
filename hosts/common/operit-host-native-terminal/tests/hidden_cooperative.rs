#![cfg(unix)]
//! End-to-end verification that hidden commands observe PTY events without parking synchronous
//! blocking workers, and retire their session state when the observing future is cancelled.

use operit_host_api::{HostRuntimeTaskSchedulerHost, TerminalHost};
use operit_host_native_scheduler::NativeHostRuntimeTaskSchedulerHost;
use operit_host_native_terminal::NativePtyTerminalHost;
use std::future::Future;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

async fn withDeadline<F: Future>(future: F, timeout: Duration) -> F::Output {
    tokio::time::timeout(timeout, future)
        .await
        .expect("future timed out")
}

/// Mirrors StandardTerminalTools' cooperative path: start on bounded blocking capacity, then
/// observe PTY output events and close the session on blocking capacity if dropped early.
fn hiddenCommandFuture(
    host: Arc<NativePtyTerminalHost>,
    scheduler: Arc<NativeHostRuntimeTaskSchedulerHost>,
    command: &str,
    executorKey: &str,
    timeoutMs: u64,
) -> impl Future<Output = operit_host_api::HostResult<operit_host_api::HiddenTerminalCommandOutput>> + Send {
    let command = command.to_string();
    let executorKey = executorKey.to_string();
    async move {
        let startHost = host.clone();
        let key = executorKey.clone();
        let handle = operit_host_api::TerminalCommand::runTerminalBlocking(
            scheduler.clone(),
            "test-hidden-start",
            move || startHost.beginHiddenCommand(command, key, timeoutMs),
        )
        .await?
        .expect("native PTY host supports cooperative hidden commands");
        let closeHost = host.clone();
        let closeId = handle.sessionId.clone();
        let keyOut = handle.executorKey.clone();
        let guard = operit_host_api::TerminalCommand::TerminalExecutionGuard::new(
            handle.execution,
            scheduler.clone(),
        )
        .withCleanup(move || {
            let _ = closeHost.closeSession(&closeId);
        });
        let receipt = guard
            .observe(scheduler, Box::new(|_, _| Ok(())))
            .await?;
        Ok(operit_host_api::HiddenTerminalCommandOutput {
            command: receipt.command,
            output: receipt.output,
            exitCode: receipt.exitCode,
            executorKey: keyOut,
            platform: receipt.platform,
            terminal: receipt.terminal,
            terminalType: receipt.terminalType,
            timedOut: receipt.timedOut,
        })
    }
}

/// Synchronous park_timeout closures of ~1s never delay event-driven hidden commands.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hidden_command_completes_without_parking_sync_workers() {
    let host = Arc::new(NativePtyTerminalHost::new().withControllingTty(false));
    let scheduler = Arc::new(NativeHostRuntimeTaskSchedulerHost::new());

    let (doneTx, doneRx) = mpsc::channel();
    let (parkStartedTx, parkStartedRx) = mpsc::channel();
    for i in 0..4 {
        let tx = doneTx.clone();
        let started = parkStartedTx.clone();
        scheduler
            .scheduleHostRuntimeTask(
                "saturating-park",
                Box::new(move || {
                    if i == 0 {
                        let _ = started.send(());
                    }
                    std::thread::park_timeout(Duration::from_millis(900));
                    let _ = tx.send(i);
                }),
            )
            .unwrap();
    }
    parkStartedRx.recv_timeout(Duration::from_secs(2)).unwrap();

    let started = Instant::now();
    let result = withDeadline(
        hiddenCommandFuture(
            host.clone(),
            scheduler.clone(),
            "printf 'hidden-event-ok'",
            "shared-hidden",
            10_000,
        ),
        Duration::from_secs(5),
    )
    .await
    .unwrap();
    let elapsed = started.elapsed();
    assert_eq!(result.exitCode, 0, "output={}", result.output);
    assert!(result.output.contains("hidden-event-ok"));
    assert_eq!(result.executorKey, "shared-hidden");
    assert!(!result.timedOut);
    assert!(
        elapsed < Duration::from_millis(800),
        "hidden command was delayed by parked sync closures: {elapsed:?}"
    );

    for _ in 0..4 {
        doneRx.recv_timeout(Duration::from_secs(3)).unwrap();
    }
}

/// Dropping (cancelling) a running hidden command interrupts and closes its hidden session on
/// blocking capacity so the same executorKey can run immediately afterwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_hidden_command_frees_executor_key_for_reuse() {
    let host = Arc::new(NativePtyTerminalHost::new().withControllingTty(false));
    let scheduler = Arc::new(NativeHostRuntimeTaskSchedulerHost::new());

    let hostClone = host.clone();
    let schedClone = scheduler.clone();
    let join = tokio::spawn(async move {
        let _ = hiddenCommandFuture(hostClone, schedClone, "sleep 30", "reusable-key", 60_000).await;
    });
    let waitStart = Instant::now();
    while !host.listSessions().unwrap().iter().any(|s| s.commandRunning) {
        assert!(
            waitStart.elapsed() < Duration::from_secs(10),
            "hidden command did not start"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    join.abort();
    let cleanDeadline = Instant::now() + Duration::from_secs(10);
    while host.listSessions().unwrap().iter().any(|s| s.commandRunning) {
        assert!(Instant::now() < cleanDeadline, "session still busy after cancellation");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let result = withDeadline(
        hiddenCommandFuture(
            host.clone(),
            scheduler.clone(),
            "printf 'reused-after-cancel'",
            "reusable-key",
            5_000,
        ),
        Duration::from_secs(8),
    )
    .await
    .expect("executorKey must be reusable after cancellation");
    assert_eq!(result.exitCode, 0);
    assert!(result.output.contains("reused-after-cancel"));
}
