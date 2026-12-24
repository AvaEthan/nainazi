//! Read-only owner stall and notification queue diagnostics (G1-G5).
//!
//! Hot-path instrumentation touches only lock-free atomics and thread-local
//! handles. All `/proc` reads and log emission run on the independent `operit-io`
//! observer thread, never on an affine JS owner thread. Nothing here mutates
//! scheduling, deadlines, budgets or admission decisions.

use operit_host_api::HostRuntimeTaskSchedulerHost;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

pub(crate) const PHASE_BEFORE_RECV: u64 = 0;
pub(crate) const PHASE_INSIDE_TASK: u64 = 1;
pub(crate) const PHASE_RECV_PENDING: u64 = 2;

pub(crate) const KIND_UNKNOWN: &str = "Unknown";

/// Monotonic milliseconds from the same clock used by the native scheduler.
pub(crate) fn monotonicNowMs() -> u64 {
    crate::NativeHostRuntimeTaskSchedulerHost
        .monotonicTimeMillis()
        .unwrap_or(0)
}

/// Writes one diagnostic record to both AppLogger (via host log sink) and logcat.
pub(crate) fn emitDiag(tag: &str, message: &str) {
    operit_host_api::logHostError(tag, message);
    let _ = operit_host_api::tryLogHostConsole(5, tag, message);
}

// ---------------------------------------------------------------------------
// G1: per-state owner counters
// ---------------------------------------------------------------------------

/// Per-state diagnostic block referenced from hot closures without global locks.
pub struct StateDiag {
    pub stateId: u64,
    pub sendSeq: AtomicU64,
    pub dequeueSeq: AtomicU64,
    pub doneSeq: AtomicU64,
    pub phase: AtomicU64,
    pub phaseStartMonoMs: AtomicU64,
    pub lastProgressMonoMs: AtomicU64,
    lastKind: AtomicU64,
    lastCallIdShort: AtomicU64,
    /// Packed workerIdx (low 32 bits) once owner loop first executes; u64::MAX unknown.
    workerIdx: AtomicU64,
}

/// Encodes a small kind tag into a numeric code for lock-free storage.
fn encodeKind(kind: &str) -> u64 {
    match kind {
        "BgWake" => 1,
        "Cancel" => 2,
        "Start" => 3,
        "Registration" => 4,
        "Binding" => 5,
        _ => 0,
    }
}

fn decodeKind(code: u64) -> &'static str {
    match code {
        1 => "BgWake",
        2 => "Cancel",
        3 => "Start",
        4 => "Registration",
        5 => "Binding",
        _ => KIND_UNKNOWN,
    }
}

fn packCallId(callId: &str) -> u64 {
    // Stores the first 8 ASCII bytes of the short hex callId for compact display.
    let mut value: u64 = 0;
    for byte in callId.bytes().take(8) {
        value = (value << 8) | u64::from(byte);
    }
    value
}

fn unpackCallId(value: u64) -> String {
    if value == 0 {
        return String::new();
    }
    let mut bytes = Vec::new();
    for index in (0..8u32).rev() {
        let byte = ((value >> (index * 8)) & 0xff) as u8;
        if byte != 0 {
            bytes.push(byte as char);
        }
    }
    bytes.into_iter().collect()
}

impl StateDiag {
    pub fn new(stateId: u64) -> Self {
        let now = monotonicNowMs();
        Self {
            stateId,
            sendSeq: AtomicU64::new(0),
            dequeueSeq: AtomicU64::new(0),
            doneSeq: AtomicU64::new(0),
            phase: AtomicU64::new(PHASE_BEFORE_RECV),
            phaseStartMonoMs: AtomicU64::new(now),
            lastProgressMonoMs: AtomicU64::new(now),
            lastKind: AtomicU64::new(0),
            lastCallIdShort: AtomicU64::new(0),
            workerIdx: AtomicU64::new(u64::MAX),
        }
    }

    /// Records a successful mpsc `send` on the producer side (no lock).
    pub fn recordSend(&self) {
        self.sendSeq.fetch_add(1, Ordering::Relaxed);
    }

    /// Records `recv().await` polling state before awaiting the next message.
    pub fn recordBeforeRecv(&self) {
        let now = monotonicNowMs();
        self.phase.store(PHASE_RECV_PENDING, Ordering::Relaxed);
        self.phaseStartMonoMs.store(now, Ordering::Relaxed);
    }

    /// Records one dequeued message and enters the InsideTask phase.
    pub fn recordDequeue(&self) {
        let now = monotonicNowMs();
        self.dequeueSeq.fetch_add(1, Ordering::Relaxed);
        self.phase.store(PHASE_INSIDE_TASK, Ordering::Relaxed);
        self.phaseStartMonoMs.store(now, Ordering::Relaxed);
        self.lastProgressMonoMs.store(now, Ordering::Relaxed);
    }

    /// Records completion of one dequeued message and restores RecvPending.
    pub fn recordDone(&self) {
        let now = monotonicNowMs();
        self.doneSeq.fetch_add(1, Ordering::Relaxed);
        self.phase.store(PHASE_RECV_PENDING, Ordering::Relaxed);
        self.phaseStartMonoMs.store(now, Ordering::Relaxed);
        self.lastProgressMonoMs.store(now, Ordering::Relaxed);
    }

    /// Updates task kind metadata from inside the executing closure.
    pub fn markKind(&self, kind: &str, callId: &str) {
        self.lastKind.store(encodeKind(kind), Ordering::Relaxed);
        if !callId.is_empty() {
            self.lastCallIdShort
                .store(packCallId(callId), Ordering::Relaxed);
        }
    }

    pub(crate) fn snapshot(&self, workerIdx: u64) -> OwnerStallSnapshot {
        OwnerStallSnapshot {
            stateId: self.stateId,
            sendSeq: self.sendSeq.load(Ordering::Relaxed),
            dequeueSeq: self.dequeueSeq.load(Ordering::Relaxed),
            doneSeq: self.doneSeq.load(Ordering::Relaxed),
            phase: self.phase.load(Ordering::Relaxed),
            phaseElapsedMs: monotonicNowMs()
                .saturating_sub(self.phaseStartMonoMs.load(Ordering::Relaxed)),
            sinceProgressMs: monotonicNowMs()
                .saturating_sub(self.lastProgressMonoMs.load(Ordering::Relaxed)),
            kind: decodeKind(self.lastKind.load(Ordering::Relaxed)),
            callIdShort: unpackCallId(self.lastCallIdShort.load(Ordering::Relaxed)),
            workerIdx,
        }
    }
}

fn registry() -> &'static Mutex<BTreeMap<u64, Arc<StateDiag>>> {
    static REGISTRY: OnceLock<Mutex<BTreeMap<u64, Arc<StateDiag>>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(BTreeMap::new()))
}

thread_local! {
    static CURRENT_STATE_DIAG: RefCell<Option<Arc<StateDiag>>> = const { RefCell::new(None) };
    static CURRENT_WORKER_INDEX: std::cell::Cell<u64> = const { std::cell::Cell::new(u64::MAX) };
}

/// Scope restoring the previous thread-local owner state after each poll.
pub struct OwnerDiagScope {
    prev: Option<Arc<StateDiag>>,
}

impl OwnerDiagScope {
    pub fn enter(diag: &Arc<StateDiag>) -> Self {
        let prev = CURRENT_STATE_DIAG
            .with(|slot| std::mem::replace(&mut *slot.borrow_mut(), Some(diag.clone())));
        Self { prev }
    }
}

impl Drop for OwnerDiagScope {
    fn drop(&mut self) {
        let prev = self.prev.take();
        CURRENT_STATE_DIAG.with(|slot| {
            *slot.borrow_mut() = prev;
        });
    }
}

pub(crate) fn setCurrentWorkerIndex(index: u64) {
    CURRENT_WORKER_INDEX.with(|slot| slot.set(index));
}

pub(crate) fn currentWorkerIndex() -> u64 {
    CURRENT_WORKER_INDEX.with(|slot| slot.get())
}

/// Registers a newly created state and starts its observer on first use.
pub(crate) fn registerState(stateId: u64) -> Arc<StateDiag> {
    ensureObserverStarted();
    let mut guard = registry().lock().expect("owner diag registry mutex");
    let entry = guard
        .entry(stateId)
        .or_insert_with(|| Arc::new(StateDiag::new(stateId)));
    entry.clone()
}

pub(crate) fn recordStateSend(stateId: u64) {
    if let Some(diag) = registry()
        .lock()
        .expect("owner diag registry mutex")
        .get(&stateId)
        .cloned()
    {
        diag.recordSend();
    }
}

#[allow(dead_code)]
pub(crate) fn snapshotForTest(stateId: u64) -> Option<OwnerStallSnapshot> {
    registry().lock().ok().and_then(|g| {
        g.get(&stateId)
            .map(|d| d.snapshot(d.workerIdx.load(Ordering::Relaxed)))
    })
}

pub(crate) fn unregisterState(stateId: u64) {
    registry()
        .lock()
        .expect("owner diag registry mutex")
        .remove(&stateId);
}

/// Marks the kind of the currently polling owner task closure (called from JsEngine).
pub fn markCurrentOwnerTask(kind: &str, callId: &str) {
    CURRENT_STATE_DIAG.with(|slot| {
        if let Some(diag) = slot.borrow().as_ref() {
            diag.markKind(kind, callId);
        }
    });
}

/// Returns log-friendly ` stateId=… workerIdx=… osTid=…` suffix for `js_start`.
pub fn currentOwnerDiagFields() -> String {
    CURRENT_STATE_DIAG.with(|slot| {
        let borrowed = slot.borrow();
        let Some(diag) = borrowed.as_ref() else {
            return String::new();
        };
        let workerIdx = currentWorkerIndex();
        let osTid = workerDiagSnapshot(workerIdx).map(|w| w.osTid).unwrap_or(0);
        format!(
            " stateId={} workerIdx={} osTid={}",
            diag.stateId, workerIdx, osTid
        )
    })
}

// ---------------------------------------------------------------------------
// G3: per-worker atomics and lock-before/lock-after counters (no Executor lock)
// ---------------------------------------------------------------------------

pub struct WorkerDiagSlot {
    pub generation: AtomicU64,
    pub osTid: AtomicU64,
    pub loopIter: AtomicU64,
    pub loopLastMonoMs: AtomicU64,
    pub trackedBeforeLock: AtomicU64,
    pub trackedAfterLock: AtomicU64,
    pub trackedExit: AtomicU64,
    pub activeHint: AtomicU64,
    threadLabel: Mutex<String>,
}

impl WorkerDiagSlot {
    fn new() -> Self {
        Self {
            generation: AtomicU64::new(0),
            osTid: AtomicU64::new(0),
            loopIter: AtomicU64::new(0),
            loopLastMonoMs: AtomicU64::new(0),
            trackedBeforeLock: AtomicU64::new(0),
            trackedAfterLock: AtomicU64::new(0),
            trackedExit: AtomicU64::new(0),
            activeHint: AtomicU64::new(0),
            threadLabel: Mutex::new(String::new()),
        }
    }
}

fn workerSlots() -> &'static Vec<Arc<WorkerDiagSlot>> {
    static SLOTS: OnceLock<Vec<Arc<WorkerDiagSlot>>> = OnceLock::new();
    SLOTS.get_or_init(|| (0..128).map(|_| Arc::new(WorkerDiagSlot::new())).collect())
}

pub(crate) fn workerSlot(index: usize) -> Option<Arc<WorkerDiagSlot>> {
    workerSlots().get(index).cloned()
}

/// Records worker thread start (also handles reused worker indices).
pub(crate) fn recordWorkerStart(index: usize, generation: u64) {
    let Some(slot) = workerSlot(index) else {
        return;
    };
    #[cfg(unix)]
    let tid = unsafe { libc::gettid() } as u64;
    #[cfg(not(unix))]
    let tid = 0;
    *slot.threadLabel.lock().expect("worker label mutex") =
        format!("{:?}", std::thread::current().id());
    slot.osTid.store(tid, Ordering::Relaxed);
    slot.generation.store(generation, Ordering::Relaxed);
    setCurrentWorkerIndex(index as u64);
}

pub(crate) fn recordWorkerExit(index: usize, generation: u64) {
    let Some(slot) = workerSlot(index) else {
        return;
    };
    if slot.generation.load(Ordering::Relaxed) == generation {
        slot.osTid.store(0, Ordering::Relaxed);
    }
    if currentWorkerIndex() == index as u64 {
        setCurrentWorkerIndex(u64::MAX);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WorkerDiagSnapshot {
    pub workerIdx: u64,
    pub generation: u64,
    pub osTid: u64,
    pub loopIter: u64,
    pub trackedBeforeLock: u64,
    pub trackedAfterLock: u64,
    pub trackedExit: u64,
    pub activeHint: u64,
    pub loopLastMonoMs: u64,
    pub threadLabel: String,
}

pub(crate) fn workerDiagSnapshot(index: u64) -> Option<WorkerDiagSnapshot> {
    if index == u64::MAX {
        return None;
    }
    let slot = workerSlots().get(index as usize)?;
    Some(WorkerDiagSnapshot {
        workerIdx: index,
        generation: slot.generation.load(Ordering::Relaxed),
        osTid: slot.osTid.load(Ordering::Relaxed),
        loopIter: slot.loopIter.load(Ordering::Relaxed),
        trackedBeforeLock: slot.trackedBeforeLock.load(Ordering::Relaxed),
        trackedAfterLock: slot.trackedAfterLock.load(Ordering::Relaxed),
        trackedExit: slot.trackedExit.load(Ordering::Relaxed),
        activeHint: slot.activeHint.load(Ordering::Relaxed),
        loopLastMonoMs: slot.loopLastMonoMs.load(Ordering::Relaxed),
        threadLabel: slot.threadLabel.lock().expect("worker label mutex").clone(),
    })
}

// ---------------------------------------------------------------------------
// G2: /proc/self/task/<tid>/stat & wchan (read only by observer)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProcStatInfo {
    pub state: char,
    pub cpuTicks: u64,
}

/// Parses `pid (comm) state ... utime stime ...` tolerating spaces/parens in comm.
pub(crate) fn parseProcStat(text: &str) -> Option<ProcStatInfo> {
    let close = text.rfind(')')?;
    let rest = text.get(close + 1..)?.trim();
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // After `)`, index 0 is field 3 (state). utime is field 14 -> index 11, stime field 15 -> index 12.
    let state = fields.first()?.chars().next()?;
    let utime: u64 = fields.get(11)?.parse().ok()?;
    let stime: u64 = fields.get(12)?.parse().ok()?;
    Some(ProcStatInfo {
        state,
        cpuTicks: utime + stime,
    })
}

pub(crate) fn readProcStat(osTid: u64) -> Option<ProcStatInfo> {
    if osTid == 0 {
        return None;
    }
    let text = std::fs::read_to_string(format!("/proc/self/task/{osTid}/stat")).ok()?;
    parseProcStat(&text)
}

pub(crate) fn readProcWchan(osTid: u64) -> String {
    if osTid == 0 {
        return "unknown".to_string();
    }
    std::fs::read_to_string(format!("/proc/self/task/{osTid}/wchan"))
        .map(|s| {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                "0".to_string()
            } else {
                trimmed.to_string()
            }
        })
        .unwrap_or_else(|_| "unreadable".to_string())
}

// ---------------------------------------------------------------------------
// Pure classifiers (deterministic unit-test surface)
// ---------------------------------------------------------------------------

pub(crate) const STALL_THRESHOLD_MS: u64 = 5_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OwnerClass {
    Healthy,
    InsideTaskPending,
    RecvNotResumed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OwnerStallSnapshot {
    pub stateId: u64,
    pub sendSeq: u64,
    pub dequeueSeq: u64,
    pub doneSeq: u64,
    pub phase: u64,
    pub phaseElapsedMs: u64,
    pub sinceProgressMs: u64,
    pub kind: &'static str,
    pub callIdShort: String,
    pub workerIdx: u64,
}

/// Classifies owner progress using sequence counters and quiet time since progress.
pub(crate) fn classifyOwner(s: &OwnerStallSnapshot, thresholdMs: u64) -> OwnerClass {
    if s.sinceProgressMs < thresholdMs {
        return OwnerClass::Healthy;
    }
    if s.dequeueSeq > s.doneSeq {
        return OwnerClass::InsideTaskPending;
    }
    if s.sendSeq > s.dequeueSeq {
        return OwnerClass::RecvNotResumed;
    }
    OwnerClass::Healthy
}

pub(crate) fn ownerClassName(class: OwnerClass) -> &'static str {
    match class {
        OwnerClass::Healthy => "Healthy",
        OwnerClass::InsideTaskPending => "InsideTaskPending",
        OwnerClass::RecvNotResumed => "RecvNotResumed",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MechanismHint {
    ExecutorStateMutexWait,
    ThreadSleepingPark,
    ThreadActiveOwnerNotScheduled,
    KernelUninterruptible,
    CpuStarved,
    Unclassified,
}

/// Maps G1 + G2 + G3 evidence to the pre-registered hypothesis buckets.
pub(crate) fn classifyMechanism(
    ownerClass: OwnerClass,
    w: &WorkerDiagSnapshot,
    loopDelta: u64,
    trackedExitDelta: u64,
    procStat: Option<&ProcStatInfo>,
    wchan: &str,
    cpuDeltaTicks: u64,
) -> MechanismHint {
    let _ = trackedExitDelta;
    if w.trackedBeforeLock > w.trackedAfterLock {
        return MechanismHint::ExecutorStateMutexWait;
    }
    if let Some(stat) = procStat {
        if stat.state == 'D' {
            return MechanismHint::KernelUninterruptible;
        }
        if stat.state == 'R' && cpuDeltaTicks == 0 && loopDelta == 0 && trackedExitDelta == 0 {
            return MechanismHint::CpuStarved;
        }
    }
    match ownerClass {
        OwnerClass::RecvNotResumed => {
            if loopDelta > 0 || trackedExitDelta > 0 {
                MechanismHint::ThreadActiveOwnerNotScheduled
            } else if procStat
                .map(|p| p.state == 'S' || p.state == 'I')
                .unwrap_or(false)
            {
                MechanismHint::ThreadSleepingPark
            } else {
                let _ = wchan;
                MechanismHint::Unclassified
            }
        }
        _ => MechanismHint::Unclassified,
    }
}

pub(crate) fn mechanismHintName(hint: MechanismHint) -> &'static str {
    match hint {
        MechanismHint::ExecutorStateMutexWait => "ExecutorStateMutexWait",
        MechanismHint::ThreadSleepingPark => "ThreadSleepingPark",
        MechanismHint::ThreadActiveOwnerNotScheduled => "ThreadActiveOwnerNotScheduled",
        MechanismHint::KernelUninterruptible => "KernelUninterruptible",
        MechanismHint::CpuStarved => "CpuStarved",
        MechanismHint::Unclassified => "Unclassified",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // unit-tested threshold reference for NotificationQueueStall in ToolPkgHookBridgeSupport
pub(crate) enum NotificationQueueState {
    Healthy,
    CurrentTaskSlow,
    ConsumerNotResumedWithBacklog,
}

/// Classifies the single global notification queue (G5) without touching it.
#[allow(dead_code)]
pub(crate) fn classifyNotificationQueue(
    sentSeq: u64,
    doneSeq: u64,
    currentRunning: bool,
    currentElapsedMs: u64,
    sinceDoneMs: u64,
    thresholdMs: u64,
) -> NotificationQueueState {
    if currentRunning {
        if currentElapsedMs >= thresholdMs {
            NotificationQueueState::CurrentTaskSlow
        } else {
            NotificationQueueState::Healthy
        }
    } else if sentSeq > doneSeq && sinceDoneMs >= thresholdMs {
        NotificationQueueState::ConsumerNotResumedWithBacklog
    } else {
        NotificationQueueState::Healthy
    }
}

// ---------------------------------------------------------------------------
// Independent observer on operit-io (same spawnObserver path as ANR monitor)
// ---------------------------------------------------------------------------

pub(crate) fn ensureObserverStarted() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        let result = crate::runtime_task_scheduler::scheduleObserver(async move {
            // Previous samples per worker: (loopIter, cpuTicks) keyed by generation.
            let mut prevSamples: BTreeMap<(u64, u64), (u64, u64)> = BTreeMap::new();
            let mut lastReportMono: BTreeMap<u64, u64> = BTreeMap::new();
            loop {
                sampleOnce(&mut prevSamples, &mut lastReportMono);
                let _ = crate::NativeHostRuntimeTaskSchedulerHost
                    .waitForHostRuntimeDelay(1_000)
                    .await;
            }
        });
        if let Err(error) = result {
            emitDiag("OwnerStallDiag", &format!("observer start failed: {error}"));
        }
    });
}

fn sampleOnce(
    prevSamples: &mut BTreeMap<(u64, u64), (u64, u64)>,
    lastReportMono: &mut BTreeMap<u64, u64>,
) {
    let states: Vec<(u64, Arc<StateDiag>)> = {
        let guard = registry().lock().expect("owner diag registry mutex");
        guard.iter().map(|(k, v)| (*k, v.clone())).collect()
    };
    let mut allWorkers: Vec<WorkerDiagSnapshot> = Vec::new();
    for index in 0..128u64 {
        if let Some(w) = workerDiagSnapshot(index) {
            if w.osTid != 0 {
                allWorkers.push(w);
            }
        }
    }
    // Refresh cumulative deltas once per tick for every live worker.
    let mut workerStats: BTreeMap<u64, (Option<ProcStatInfo>, u64, String, u64, u64)> =
        BTreeMap::new();
    for w in &allWorkers {
        let stat = readProcStat(w.osTid);
        let curTicks = stat.as_ref().map(|s| s.cpuTicks).unwrap_or(0);
        let (prevLoop, prevTicks) = prevSamples
            .get(&(w.workerIdx, w.generation))
            .copied()
            .unwrap_or((w.loopIter, curTicks));
        prevSamples.insert((w.workerIdx, w.generation), (w.loopIter, curTicks));
        workerStats.insert(
            w.workerIdx,
            (
                stat,
                curTicks.saturating_sub(prevTicks),
                readProcWchan(w.osTid),
                w.loopIter.saturating_sub(prevLoop),
                w.loopLastMonoMs,
            ),
        );
    }

    for (stateId, diag) in states {
        let snap = diag.snapshot(diag.workerIdx.load(Ordering::Relaxed));
        let class = classifyOwner(&snap, STALL_THRESHOLD_MS);
        if class == OwnerClass::Healthy {
            continue;
        }
        let now = monotonicNowMs();
        let lastReport = lastReportMono.get(&stateId).copied().unwrap_or(0);
        if lastReport != 0 && now.saturating_sub(lastReport) < 30_000 {
            continue;
        }
        lastReportMono.insert(stateId, now);

        let w = workerDiagSnapshot(snap.workerIdx);
        let (procStat, cpuDelta, wchan, loopDelta, lastLoopMs) = w
            .as_ref()
            .and_then(|w| workerStats.get(&w.workerIdx).cloned())
            .unwrap_or((None, 0, "unavailable".to_string(), 0, 0));
        let hint = match &w {
            Some(w) => {
                classifyMechanism(class, w, loopDelta, 0, procStat.as_ref(), &wchan, cpuDelta)
            }
            None => MechanismHint::Unclassified,
        };
        let phaseName = match snap.phase {
            PHASE_INSIDE_TASK => "InsideTask",
            PHASE_RECV_PENDING => "RecvPending",
            _ => "BeforeRecv",
        };
        let msg = format!(
            "kind=OwnerStallDiag class={} hint={} stateId={} workerIdx={} osTid={} thread={} phase={} phaseMs={} sinceProgressMs={} sendSeq={} dequeueSeq={} doneSeq={} lastKind={} lastCallId={} loopIter={} loopDelta={} lastLoopAgoMs={} trackedBeforeLock={} trackedAfterLock={} trackedExit={} activeHint={} statState={} cpuTicksDelta={} wchan={}",
            ownerClassName(class),
            mechanismHintName(hint),
            snap.stateId,
            snap.workerIdx,
            w.as_ref().map(|w| w.osTid).unwrap_or(0),
            w.as_ref().map(|w| w.threadLabel.as_str()).unwrap_or("none"),
            phaseName,
            snap.phaseElapsedMs,
            snap.sinceProgressMs,
            snap.sendSeq,
            snap.dequeueSeq,
            snap.doneSeq,
            snap.kind,
            snap.callIdShort,
            w.as_ref().map(|w| w.loopIter).unwrap_or(0),
            loopDelta,
            if lastLoopMs == 0 { 0 } else { now.saturating_sub(lastLoopMs) },
            w.as_ref().map(|w| w.trackedBeforeLock).unwrap_or(0),
            w.as_ref().map(|w| w.trackedAfterLock).unwrap_or(0),
            w.as_ref().map(|w| w.trackedExit).unwrap_or(0),
            w.as_ref().map(|w| w.activeHint).unwrap_or(0),
            procStat.as_ref().map(|s| s.state).unwrap_or('?'),
            cpuDelta,
            wchan,
        );
        emitDiag("OwnerStallDiag", &msg);
    }
}

/// Wraps an affine owner-loop future so thread-local owner identity is active on every poll.
pub(crate) struct StateOwnerDiagFuture {
    pub diag: Arc<StateDiag>,
    pub inner: std::pin::Pin<Box<dyn std::future::Future<Output = ()>>>,
}

impl std::future::Future for StateOwnerDiagFuture {
    type Output = ();

    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<()> {
        let diag = self.diag.clone();
        diag.workerIdx
            .store(currentWorkerIndex(), Ordering::Relaxed);
        let _scope = OwnerDiagScope::enter(&diag);
        self.inner.as_mut().poll(cx)
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(
        sendSeq: u64,
        dequeueSeq: u64,
        doneSeq: u64,
        phase: u64,
        sinceProgressMs: u64,
    ) -> OwnerStallSnapshot {
        OwnerStallSnapshot {
            stateId: 7,
            sendSeq,
            dequeueSeq,
            doneSeq,
            phase,
            phaseElapsedMs: sinceProgressMs,
            sinceProgressMs,
            kind: "Start",
            callIdShort: "c83aa204".to_string(),
            workerIdx: 3,
        }
    }

    #[test]
    fn g1_classifies_closure_await_hang_as_inside_task_pending() {
        let s = snapshot(1, 1, 0, PHASE_INSIDE_TASK, 5_001);
        assert_eq!(classifyOwner(&s, 5_000), OwnerClass::InsideTaskPending);
        // Also inside task even if newer messages arrived behind it.
        let s2 = snapshot(6, 1, 0, PHASE_INSIDE_TASK, 20_000);
        assert_eq!(classifyOwner(&s2, 5_000), OwnerClass::InsideTaskPending);
    }

    #[test]
    fn g1_classifies_backlog_with_finished_previous_task_as_recv_not_resumed() {
        let s = snapshot(4, 2, 2, PHASE_RECV_PENDING, 5_000);
        assert_eq!(classifyOwner(&s, 5_000), OwnerClass::RecvNotResumed);
    }

    #[test]
    fn g1_idle_or_progressing_states_never_report_false_positives() {
        // Idle for hours with empty mpsc queue: sendSeq == dequeueSeq == doneSeq.
        assert_eq!(
            classifyOwner(&snapshot(10, 10, 10, PHASE_RECV_PENDING, 3_600_000), 5_000),
            OwnerClass::Healthy
        );
        // Backlog exists but progress happened within threshold (normal draining).
        assert_eq!(
            classifyOwner(&snapshot(100, 40, 40, PHASE_RECV_PENDING, 4999), 5_000),
            OwnerClass::Healthy
        );
        // Newly dequeued task that started 10ms ago despite backlog.
        assert_eq!(
            classifyOwner(&snapshot(100, 41, 40, PHASE_INSIDE_TASK, 10), 5_000),
            OwnerClass::Healthy
        );
    }

    #[test]
    fn g1_counter_transitions_track_phase_and_completion() {
        let diag = StateDiag::new(77);
        diag.recordBeforeRecv();
        assert_eq!(diag.phase.load(Ordering::Relaxed), PHASE_RECV_PENDING);
        for _ in 0..3 {
            diag.recordSend();
        }
        assert_eq!(diag.sendSeq.load(Ordering::Relaxed), 3);
        assert_eq!(diag.dequeueSeq.load(Ordering::Relaxed), 0);
        assert_eq!(diag.doneSeq.load(Ordering::Relaxed), 0);
        assert_eq!(diag.phase.load(Ordering::Relaxed), PHASE_RECV_PENDING);
        for _ in 0..3 {
            diag.recordDequeue();
            assert_eq!(diag.phase.load(Ordering::Relaxed), PHASE_INSIDE_TASK);
            diag.markKind("Start", "c83aa204abcd");
            diag.recordDone();
            assert_eq!(diag.phase.load(Ordering::Relaxed), PHASE_RECV_PENDING);
            diag.recordBeforeRecv();
        }
        assert_eq!(diag.dequeueSeq.load(Ordering::Relaxed), 3);
        assert_eq!(diag.doneSeq.load(Ordering::Relaxed), 3);
    }

    fn buildStatLine(comm: &str, state: char, utime: u64, stime: u64) -> String {
        let mut fields = vec![
            state.to_string(),
            "1".into(),
            "2".into(),
            "3".into(),
            "0".into(),
            "-1".into(),
            "4194304".into(),
            "10".into(),
            "0".into(),
            "0".into(),
            "0".into(),
            utime.to_string(),
            stime.to_string(),
        ];
        for i in 16..=52 {
            fields.push(i.to_string());
        }
        format!("123 ({comm}) {}", fields.join(" "))
    }

    #[test]
    fn g2_parses_proc_stat_with_spaces_and_parens_in_comm() {
        let parsed = parseProcStat(&buildStatLine("operit-w", 'S', 345, 67)).expect("valid stat");
        assert_eq!(parsed.state, 'S');
        assert_eq!(parsed.cpuTicks, 345 + 67);

        let parsed2 =
            parseProcStat(&buildStatLine("foo (bar) baz", 'D', 1000, 2000)).expect("weird comm");
        assert_eq!(parsed2.state, 'D');
        assert_eq!(parsed2.cpuTicks, 3000);
        assert!(parseProcStat("malformed").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn g2_reads_live_self_proc_stat() {
        let raw = std::fs::read_to_string("/proc/self/stat").expect("read self stat");
        let parsed = parseProcStat(&raw).expect("parse live self stat");
        assert!(matches!(parsed.state, 'R' | 'S'));
        let tid = unsafe { libc::gettid() } as u64;
        let task_stat = readProcStat(tid).expect("read self task stat");
        assert!(matches!(task_stat.state, 'R' | 'S'));
        assert!(!readProcWchan(tid).is_empty());
    }

    #[test]
    fn g3_mechanism_distinguishes_lock_wait_park_and_unscheduled_owner() {
        let base_worker = WorkerDiagSnapshot {
            workerIdx: 2,
            generation: 1,
            osTid: 3333,
            loopIter: 100,
            trackedBeforeLock: 50,
            trackedAfterLock: 50,
            trackedExit: 50,
            activeHint: 4,
            loopLastMonoMs: 0,
            threadLabel: "ThreadId(9)".to_string(),
        };
        let sleeping = ProcStatInfo {
            state: 'S',
            cpuTicks: 100,
        };
        // Park sleep: no loop progress, S state, futex wchan.
        assert_eq!(
            classifyMechanism(
                OwnerClass::RecvNotResumed,
                &base_worker,
                0,
                0,
                Some(&sleeping),
                "futex_wait_queue_me",
                0
            ),
            MechanismHint::ThreadSleepingPark
        );
        // Worker still running other tasks while owner stuck at recv.
        assert_eq!(
            classifyMechanism(
                OwnerClass::RecvNotResumed,
                &base_worker,
                15,
                20,
                Some(&sleeping),
                "0",
                5
            ),
            MechanismHint::ThreadActiveOwnerNotScheduled
        );
        // Stuck before acquiring ExecutorState mutex.
        let mut locked_worker = base_worker.clone();
        locked_worker.trackedBeforeLock = 51;
        assert_eq!(
            classifyMechanism(
                OwnerClass::RecvNotResumed,
                &locked_worker,
                0,
                0,
                Some(&sleeping),
                "futex_wait_queue_me",
                0
            ),
            MechanismHint::ExecutorStateMutexWait
        );
        // Uninterruptible kernel sleep.
        let disk = ProcStatInfo {
            state: 'D',
            cpuTicks: 100,
        };
        assert_eq!(
            classifyMechanism(
                OwnerClass::RecvNotResumed,
                &base_worker,
                0,
                0,
                Some(&disk),
                "wait_on_page",
                0
            ),
            MechanismHint::KernelUninterruptible
        );
    }

    #[test]
    fn g4_call_id_short_codec_roundtrips() {
        assert_eq!(packCallId(""), 0);
        assert_eq!(unpackCallId(packCallId("c83aa204")).as_str(), "c83aa204");
        assert_eq!(
            unpackCallId(packCallId("845261c0abcdef")).as_str(),
            "845261c0"
        );
    }

    #[test]
    fn g5_notification_queue_classification() {
        assert_eq!(
            classifyNotificationQueue(10, 10, false, 0, 600_000, 10_000),
            NotificationQueueState::Healthy
        );
        assert_eq!(
            classifyNotificationQueue(12, 10, true, 383_000, 383_000, 10_000),
            NotificationQueueState::CurrentTaskSlow
        );
        assert_eq!(
            classifyNotificationQueue(12, 10, true, 9_999, 9_999, 10_000),
            NotificationQueueState::Healthy
        );
        assert_eq!(
            classifyNotificationQueue(12, 10, false, 0, 10_001, 10_000),
            NotificationQueueState::ConsumerNotResumedWithBacklog
        );
    }
}
