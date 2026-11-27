//! Opt-in parallel scheduler — production core for Work ID `W-2026-11-26-P05` (RFC M4).
//!
//! This is the production promotion of the `P05s` spike (`scheduler_spike.rs`,
//! kept unchanged as a test). It implements RFC §3.1's single shared-queue
//! scheduler with `std` only: `std::thread`, `Arc<Mutex<VecDeque<_>>>` and
//! `Condvar`. No atomics, no external crates, no new `unrt_*` symbols.
//!
//! # Lazy construction
//!
//! Compiling this module into `libnrt.a` does **not** spawn a thread or build
//! a scheduler. Since W-2026-11-27-ANNA-P1 the plain no-VM build's `go`/`wait`
//! lowering calls `unrt_go`, which constructs the scheduler lazily on first
//! use; a program with no `go` still spawns zero threads. VM-facing lowering
//! (`un run`/`un native`/`un obj`/`--embed`) keeps the deferred cooperative
//! path and never calls into this module.
//!
//! # Contract (RFC §3.2)
//!
//! - `submit` ↔ `go` (push a [`Task`] onto the shared FIFO queue).
//! - `join` ↔ `wait` (wake on the `Condvar`, read the memoized output slot).
//! - A repeated `join` of the same future returns the same result; the task
//!   body is never executed twice.
//! - A task that calls `wait` while still queued is executed **inline** on the
//!   calling thread rather than blocking a worker (pool-saturation deadlock
//!   avoidance). A non-task thread (the `main` driver calling `unrt_wait`)
//!   always blocks for a real worker, so `go`/`wait` in a plain exe genuinely
//!   overlaps. A true self-cycle (`task` waits on its own future id) is
//!   rejected with [`JoinError::SelfWait`].
//! - A panic in a task body is caught and recorded in the output slot, so
//!   `join` reports [`JoinError::TaskPanicked`] instead of hanging forever.
//! - `close()` is a graceful drain: it stops new submissions, lets workers
//!   finish every queued task, then joins the worker threads.

use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::trace::TraceSnapshot;

/// Native task entry point emitted by `natcode` in P06.
///
/// `C-unwind` (rather than the RFC draft's `extern "C"`) is deliberate: it has
/// the identical machine ABI but permits a Rust panic to unwind back into the
/// runner's `catch_unwind`, which is how requirement 4 records a worker panic
/// in the output slot instead of aborting the process.
pub type EntryFn = extern "C-unwind" fn(*mut u8) -> u64;

/// Cap for [`Scheduler::with_default_threads`] (RFC §3.1: default 4).
const DEFAULT_WORKER_CAP: usize = 4;
/// Explicit worker stack size; RFC §3.1 asks `Builder::stack_size` to be set.
const WORKER_STACK_BYTES: usize = 8 * 1024 * 1024;

/// Opaque future handle returned by `submit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FutureId(u64);

/// How the `tag` field of [`TaskResult`] is derived from a task's `u64` return.
///
/// Legacy scheduler tasks return raw numbers (not object handles), so their
/// tag stays 0. The P06 `unrt_go` wrapper returns an NRT object handle and asks
/// for the handle's tag; dereferencing a raw number would be unsound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TagMode {
    Raw,
    Obj,
}

/// The native value produced by a task, plus the worker's trace/error state.
///
/// `tag` follows the RFC convention (0 = Int, 1 = Float bit pattern, …) for
/// legacy tasks; for `unrt_go` tasks it is the returned NRT object's tag.
/// `trace`/`error` are `pub(crate)` because `TraceSnapshot` is a crate-private
/// type: the wait thread reinstalls them via `trace::install` instead of
/// exposing them through the C ABI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskResult {
    pub value: u64,
    pub tag: u64,
    pub(crate) trace: TraceSnapshot,
    pub(crate) error: u64,
}

/// Contents of a task's shared output slot. Crate-private because it carries
/// the crate-private `TraceSnapshot`; `Task.out` is likewise `pub(crate)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TaskSlot {
    /// No worker has produced a result yet.
    Pending,
    /// The entry point returned normally; every `join` reuses this value.
    Ready(TaskResult),
    /// The entry point panicked; `join` turns this into an error while keeping
    /// the worker's trace so the waiter can rethrow at its own call site.
    Panicked { trace: TraceSnapshot, error: u64 },
}

/// A failed `join` carrying the producing thread's trace/error state, so
/// `unrt_wait` can reinstall it on the waiter (RFC §3.2 error rethrow).
#[derive(Debug, Clone)]
pub(crate) struct JoinFailure {
    pub(crate) kind: JoinError,
    pub(crate) trace: TraceSnapshot,
    pub(crate) error: u64,
}

/// Failure modes delivered by `join`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinError {
    /// The task body panicked. Reported instead of deadlocking the joiner.
    TaskPanicked,
    /// A running task waited on its own future id — a true cycle (RFC §3.2).
    SelfWait,
    /// The future id is unknown (defensive; well-typed programs never hit it).
    UnknownFuture,
    /// `join_timeout` watchdog fired (proves there is no silent deadlock).
    TimedOut,
}

impl std::fmt::Display for JoinError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            JoinError::TaskPanicked => f.write_str("task panicked"),
            JoinError::SelfWait => f.write_str("self-referential wait"),
            JoinError::UnknownFuture => f.write_str("unknown future"),
            JoinError::TimedOut => f.write_str("join timed out (possible deadlock)"),
        }
    }
}

impl std::error::Error for JoinError {}

/// A unit of work: RFC §3.1's `(entry fn, ctx, out slot)` triple.
///
/// `entry(ctx_ptr)` computes a `u64`; `ctx` is a `Send` snapshot whose address
/// is passed to `entry` as a raw pointer; `out` is the slot every `join` reads.
pub struct Task {
    pub entry: EntryFn,
    pub ctx: Arc<dyn Send + Sync + 'static>,
    pub(crate) out: Arc<Mutex<TaskSlot>>,
    pub tag_mode: TagMode,
}

impl Task {
    /// Build a task from a native entry point and its context snapshot.
    pub fn new(entry: EntryFn, ctx: Arc<dyn Send + Sync + 'static>) -> Self {
        Self {
            entry,
            ctx,
            out: Arc::new(Mutex::new(TaskSlot::Pending)),
            tag_mode: TagMode::Raw,
        }
    }

    /// Convenience constructor for closure-backed tasks (used by tests and by
    /// P06 wrappers that want a plain Rust closure instead of a native fn).
    pub fn from_closure<F>(f: F) -> Self
    where
        F: FnOnce() -> u64 + Send + 'static,
    {
        let body: Arc<Mutex<Option<Box<dyn FnOnce() -> u64 + Send>>>> =
            Arc::new(Mutex::new(Some(Box::new(f))));
        Self::new(closure_trampoline, body)
    }
}

/// Trampoline that turns a boxed `FnOnce` into an `EntryFn`.
extern "C-unwind" fn closure_trampoline(ptr: *mut u8) -> u64 {
    // SAFETY: `ptr` is `Arc::as_ptr(&task.ctx)` where `ctx` is the body cell
    // created in `from_closure`. The owning `Task` keeps that `Arc` alive for
    // the entire `run_task` call, so the reference is valid here.
    let cell = unsafe { &*(ptr as *const Mutex<Option<Box<dyn FnOnce() -> u64 + Send>>>) };
    let body = cell
        .lock()
        .unwrap()
        .take()
        .expect("closure task body consumed twice");
    body()
}

/// A dequeued task. Identity is the `FutureId`; self-wait detection uses the
/// `CURRENT_TASK` thread-local, not the submitting thread.
struct QueuedTask {
    id: FutureId,
    task: Task,
}

/// All mutable scheduler state behind one `Mutex`, guarded by one `Condvar`.
/// Workers wait for tasks and joiners wait for results on the same condvar:
/// a worker calls `notify_all()` after writing each result.
struct Shared {
    queue: VecDeque<QueuedTask>,
    slots: HashMap<u64, Arc<Mutex<TaskSlot>>>,
    closed: bool,
    next_id: u64,
    /// TD-56: bumped under `Shared`'s mutex immediately before every
    /// completion `notify_all`. A joiner records it before waiting and
    /// re-checks on wake, so a notify racing ahead of `Condvar::wait`
    /// registration cannot be lost: the counter changed even if the wakeup
    /// itself was missed.
    completion_seq: u64,
}

/// Publish a task completion: bump the sequence under the shared lock, then
/// wake everyone. Taking the lock *before* notifying is what closes the
/// lost-wakeup window — a joiner either sees the new sequence or is already
/// registered with the condvar when the notify is delivered.
fn notify_completion(shared: &(Mutex<Shared>, Condvar)) {
    let (lock, cv) = shared;
    {
        let mut state = lock.lock().unwrap();
        state.completion_seq = state.completion_seq.wrapping_add(1);
    }
    cv.notify_all();
}

thread_local! {
    /// Set while this thread is executing a task (worker or inline fallback).
    /// Used by `join` to detect the RFC §3.2 "wait from inside a task" case.
    static CURRENT_TASK: Cell<Option<u64>> = const { Cell::new(None) };
}

/// Restores the previous `CURRENT_TASK` value on drop (supports nesting).
struct CurrentTaskGuard {
    previous: Option<u64>,
}

impl CurrentTaskGuard {
    fn new(id: FutureId) -> Self {
        Self {
            previous: CURRENT_TASK.with(|cell| cell.replace(Some(id.0))),
        }
    }
}

impl Drop for CurrentTaskGuard {
    fn drop(&mut self) {
        CURRENT_TASK.with(|cell| cell.set(self.previous));
    }
}

/// Execute a task body, converting a panic into a `Panicked` slot.
///
/// The worker's task-local trace/error state is cleared before the body and
/// captured into the slot afterwards (both on normal return and on unwind), so
/// the wait thread can reinstall it. Panics are caught here and never cross
/// the join boundary.
fn run_task(task: &Task) {
    let ctx_ptr = Arc::as_ptr(&task.ctx) as *mut u8;
    let _ = crate::trace::take_error();
    let slot = match catch_unwind(AssertUnwindSafe(|| (task.entry)(ctx_ptr))) {
        Ok(value) => {
            let trace = crate::trace::snapshot();
            let mut error = crate::trace::pending_error_take();
            // `throw` inside a task returns an Error/Panic *object handle*;
            // codegen would normally call `unrt_write_error` after the call.
            // Carry that handle as the error so `unrt_wait` reports failure and
            // the waiter's `emit_error_gate` sees the original object.
            if matches!(task.tag_mode, TagMode::Obj) && value != 0 {
                // SAFETY: in Obj mode `value` is an NRT object handle.
                let nrt_tag = unsafe { crate::obj::obj(value).tag };
                if nrt_tag == 5 || nrt_tag == 10 {
                    error = value;
                }
            }
            // The parallel wait ABI hands codegen *raw bits*, not an NRT boxed
            // handle. Unbox here so `unrt_wait`'s `out_value` matches the
            // deferred path's `unrt_call_obj` result (natcode's `raw_value_for_ty`).
            let (value, tag) = match task.tag_mode {
                TagMode::Raw => (value, 0),
                // SAFETY: `Obj` mode is only used by `unrt_go`, whose wrapper
                // returns the boxed NObj handle from `unrt_call_obj`.
                TagMode::Obj if value != 0 => {
                    match unsafe { crate::obj::obj(value).tag } {
                        0 => (crate::obj::unrt_int_from_obj(value) as u64, 0),
                        1 => (crate::obj::unrt_float_from_obj(value).to_bits(), 1),
                        2 => (crate::obj::unrt_bool_from_obj(value) as u64, 2),
                        // Obj handles (list/str/class/closure/...) keep the
                        // handle and use the compiler's Obj tag (3).
                        _ => (value, 3),
                    }
                }
                TagMode::Obj => (0, 0),
            };
            TaskSlot::Ready(TaskResult { value, tag, trace, error })
        }
        Err(_) => {
            let trace = crate::trace::snapshot();
            let error = crate::trace::pending_error_take();
            TaskSlot::Panicked { trace, error }
        }
    };
    *task.out.lock().unwrap() = slot;
}

fn read_slot(slot: &Arc<Mutex<TaskSlot>>) -> TaskSlot {
    slot.lock().unwrap().clone()
}

/// Build a failure that also carries the *waiting* thread's trace snapshot.
/// For a self-wait that is the running task's own state; for defensive paths
/// it is simply the caller's (usually empty) state.
fn failure(kind: JoinError) -> JoinFailure {
    JoinFailure {
        kind,
        trace: crate::trace::snapshot(),
        error: crate::trace::pending_error_take(),
    }
}

fn finish(slot: TaskSlot) -> Result<TaskResult, JoinFailure> {
    match slot {
        TaskSlot::Ready(result) => Ok(result),
        TaskSlot::Panicked { trace, error } => Err(JoinFailure {
            kind: JoinError::TaskPanicked,
            trace,
            error,
        }),
        TaskSlot::Pending => Err(JoinFailure {
            kind: JoinError::TimedOut,
            trace: TraceSnapshot::default(),
            error: 0,
        }), // defensive: never reached
    }
}

/// Clone-able entry into a scheduler. Safe to capture in a task body so that a
/// running task can `wait` on another future (the inline-fallback path).
#[derive(Clone)]
pub struct SchedulerHandle {
    shared: Arc<(Mutex<Shared>, Condvar)>,
}

impl SchedulerHandle {
    /// Enqueue a native task. After `close()` this returns the existing
    /// native-pool error string `"pool is closed"`.
    pub fn submit(&self, task: Task) -> Result<FutureId, &'static str> {
        self.submit_inner(task)
    }

    /// Enqueue a closure-backed task.
    pub fn submit_closure<F>(&self, body: F) -> Result<FutureId, &'static str>
    where
        F: FnOnce() -> u64 + Send + 'static,
    {
        self.submit_inner(Task::from_closure(body))
    }

    fn submit_inner(&self, task: Task) -> Result<FutureId, &'static str> {
        let (lock, cv) = &*self.shared;
        let mut state = lock.lock().unwrap();
        if state.closed {
            return Err("pool is closed");
        }
        let id = FutureId(state.next_id);
        state.next_id += 1;
        state.slots.insert(id.0, Arc::clone(&task.out));
        state.queue.push_back(QueuedTask { id, task });
        drop(state);
        cv.notify_one();
        Ok(id)
    }

    /// Wait for a result. Repeated waits return the memoized value.
    pub fn join(&self, id: FutureId) -> Result<TaskResult, JoinError> {
        self.join_full(id).map_err(|failure| failure.kind)
    }

    /// Wait with the worker trace attached to failures. P06's `unrt_wait` uses
    /// this to reinstall the originating task's trace on the waiter thread.
    pub(crate) fn join_full(&self, id: FutureId) -> Result<TaskResult, JoinFailure> {
        self.join_inner(id, None)
    }

    /// Wait with a watchdog; useful to prove a broken wake-up fails instead of
    /// hanging the caller (the spike's `join_timeout` equivalent).
    pub fn join_timeout(&self, id: FutureId, timeout: Duration) -> Result<TaskResult, JoinError> {
        self.join_timeout_full(id, timeout).map_err(|failure| failure.kind)
    }

    pub(crate) fn join_timeout_full(
        &self,
        id: FutureId,
        timeout: Duration,
    ) -> Result<TaskResult, JoinFailure> {
        self.join_inner(id, Some(timeout))
    }

    fn join_inner(
        &self,
        id: FutureId,
        timeout: Option<Duration>,
    ) -> Result<TaskResult, JoinFailure> {
        let (lock, cv) = &*self.shared;
        let current_task = CURRENT_TASK.with(|cell| cell.get());

        // A running task waiting on itself is a true cycle: reject it rather
        // than blocking forever (RFC §3.2).
        if current_task == Some(id.0) {
            return Err(failure(JoinError::SelfWait));
        }

        let slot = {
            let state = lock.lock().unwrap();
            match state.slots.get(&id.0) {
                Some(slot) => Arc::clone(slot),
                None => return Err(failure(JoinError::UnknownFuture)),
            }
        };

        // Fast path / duplicate-wait memoization: a finished slot is returned
        // as-is on every `join`; the task body is never run again.
        match read_slot(&slot) {
            TaskSlot::Ready(result) => return Ok(result),
            ref panicked @ TaskSlot::Panicked { .. } => return finish(panicked.clone()),
            TaskSlot::Pending => {}
        }

        // RFC §3.2 inline fallback. Only a *task* thread executes a still-queued
        // body inline: it avoids occupying a worker while the awaited task is
        // queued (pool saturation → deadlock). W-2026-11-27-ANNA-P1 removes the
        // submitter-thread branch: the plain exe's `main` thread must block for
        // a real worker so that default `go`/`wait` genuinely runs in parallel
        // instead of replaying the task inline at the `wait` site.
        let inline_eligible = current_task.is_some() && {
            let state = lock.lock().unwrap();
            state.queue.iter().any(|queued| queued.id == id)
        };
        if inline_eligible {
            let inline_task = {
                let mut state = lock.lock().unwrap();
                state
                    .queue
                    .iter()
                    .position(|queued| queued.id == id)
                    .map(|pos| state.queue.remove(pos).unwrap().task)
            };
            if let Some(task) = inline_task {
                let _guard = CurrentTaskGuard::new(id);
                // TD-55: `run_task` clears the executing thread's task-local
                // trace at entry. On the inline fallback that thread *is* the
                // waiter, so save and restore its frames afterwards; otherwise
                // `unrt_wait`'s `install_merged` would have no waiter frames
                // left to merge the worker's frames behind.
                let caller_trace = crate::trace::snapshot();
                run_task(&task);
                crate::trace::install(&caller_trace);
                // Another joiner may be blocked on the same future. TD-56:
                // publish the completion under the shared lock before waking
                // it, so the seq it recorded cannot miss this result.
                notify_completion(&*self.shared);
                return finish(read_slot(&slot));
            }
        }

        // Normal path: block until a worker (or an inline fallback) fills the
        // slot. Panics never cross this boundary: the slot records them.
        let deadline = timeout.map(|timeout| Instant::now() + timeout);
        let mut state = lock.lock().unwrap();
        // TD-56: baseline while-loop condition. A completion increments
        // `completion_seq` under this same lock before notifying, so if a
        // wakeup was delivered before `cv.wait` registered us, the changed
        // counter still forces another slot check. This is the `wait_while`
        // form: wait only while the slot is Pending *and* no completion has
        // been published since the last observation.
        let mut seen_seq = state.completion_seq;
        loop {
            match read_slot(&slot) {
                TaskSlot::Ready(result) => return Ok(result),
                ref panicked @ TaskSlot::Panicked { .. } => return finish(panicked.clone()),
                TaskSlot::Pending => {}
            }
            if state.completion_seq != seen_seq {
                // A completion of some task arrived since our last check;
                // re-examine our slot before deciding to sleep again.
                seen_seq = state.completion_seq;
                continue;
            }
            state = match deadline {
                Some(deadline) => {
                    let now = Instant::now();
                    if now >= deadline {
                        return Err(failure(JoinError::TimedOut));
                    }
                    let (next, wait) = cv.wait_timeout(state, deadline - now).unwrap();
                    if wait.timed_out() {
                        return Err(failure(JoinError::TimedOut));
                    }
                    next
                }
                None => cv.wait(state).unwrap(),
            };
            seen_seq = state.completion_seq;
        }
    }
}

/// A fixed-size pool draining a single shared FIFO queue.
///
/// Constructed only on the opt-in parallel path; the default native build
/// never creates one and never spawns a worker thread.
pub struct Scheduler {
    handle: SchedulerHandle,
    workers: Vec<JoinHandle<()>>,
}

impl Scheduler {
    /// Spawn `threads` workers. `threads == 0` is rejected: with no worker a
    /// `join` could never make progress.
    pub fn new(threads: usize) -> Self {
        assert!(threads >= 1, "scheduler needs at least one worker thread");
        let shared = Arc::new((
            Mutex::new(Shared {
                queue: VecDeque::new(),
                slots: HashMap::new(),
                closed: false,
                next_id: 0,
                completion_seq: 0,
            }),
            Condvar::new(),
        ));
        let mut workers = Vec::with_capacity(threads);
        for index in 0..threads {
            let shared = Arc::clone(&shared);
            let handle = thread::Builder::new()
                .name(format!("nrt-worker-{index}"))
                .stack_size(WORKER_STACK_BYTES)
                .spawn(move || worker_loop(shared))
                .expect("scheduler: failed to spawn worker thread");
            workers.push(handle);
        }
        Self {
            handle: SchedulerHandle {
                shared: Arc::clone(&shared),
            },
            workers,
        }
    }

    /// RFC §3.1 default: 4 workers, capped by available parallelism.
    pub fn with_default_threads() -> Self {
        Self::new(Self::default_thread_count())
    }

    pub fn default_thread_count() -> usize {
        let available = thread::available_parallelism()
            .map(|count| count.get())
            .unwrap_or(DEFAULT_WORKER_CAP);
        available.min(DEFAULT_WORKER_CAP).max(1)
    }

    /// A clone-able handle for capturing in task bodies.
    pub fn handle(&self) -> SchedulerHandle {
        self.handle.clone()
    }

    pub fn submit(&self, body: impl FnOnce() -> u64 + Send + 'static) -> Result<FutureId, &'static str> {
        self.handle.submit_closure(body)
    }

    pub fn submit_task(&self, task: Task) -> Result<FutureId, &'static str> {
        self.handle.submit(task)
    }

    pub fn join(&self, id: FutureId) -> Result<TaskResult, JoinError> {
        self.handle.join(id)
    }

    pub fn join_timeout(&self, id: FutureId, timeout: Duration) -> Result<TaskResult, JoinError> {
        self.handle.join_timeout(id, timeout)
    }

    /// Signal shutdown, drain everything still queued, then join workers.
    /// Idempotent: a second call is a no-op.
    pub fn close(&mut self) {
        {
            let (lock, cv) = &*self.handle.shared;
            let mut state = lock.lock().unwrap();
            state.closed = true;
            drop(state);
            cv.notify_all(); // wake idle workers so they observe `closed`
        }
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }

    pub fn is_closed(&self) -> bool {
        let (lock, _) = &*self.handle.shared;
        lock.lock().unwrap().closed
    }

    /// Number of tasks that have produced a result — proves exactly-once.
    /// Derived from the output slots so it is always consistent with a
    /// `join` that just observed a finished slot (no counter race).
    pub fn executed_count(&self) -> usize {
        let (lock, _) = &*self.handle.shared;
        let state = lock.lock().unwrap();
        state
            .slots
            .values()
            .filter(|slot| {
                matches!(
                    *slot.lock().unwrap(),
                    TaskSlot::Ready(_) | TaskSlot::Panicked { .. }
                )
            })
            .count()
    }
}

impl Drop for Scheduler {
    fn drop(&mut self) {
        self.close();
    }
}

fn worker_loop(shared: Arc<(Mutex<Shared>, Condvar)>) {
    let (lock, cv) = &*shared;
    loop {
        let queued = {
            let mut state = lock.lock().unwrap();
            // Break only when closed *and* empty so shutdown drains everything.
            loop {
                if let Some(task) = state.queue.pop_front() {
                    break task;
                }
                if state.closed {
                    return;
                }
                state = cv.wait(state).unwrap();
            }
        };
        let _guard = CurrentTaskGuard::new(queued.id);
        run_task(&queued.task);
        // TD-56: wake joiners (and idle workers, harmlessly) only after
        // publishing the completion under the shared lock.
        notify_completion(&*shared);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIGHT_ITERS: u64 = 2_000;

    /// Deterministic per-task computation (mirrors the spike's `work`).
    fn work(i: u64, iterations: u64) -> u64 {
        let mut acc = i;
        for step in 0..iterations {
            acc = acc
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(step + 1);
        }
        acc % 128
    }

    /// Order-insensitive view of results as sorted `(value, count)` pairs.
    fn multiset(values: &[u64]) -> Vec<(u64, usize)> {
        let mut sorted = values.to_vec();
        sorted.sort_unstable();
        let mut out: Vec<(u64, usize)> = Vec::new();
        for value in sorted {
            match out.last_mut() {
                Some((key, count)) if *key == value => *count += 1,
                _ => out.push((value, 1)),
            }
        }
        out
    }

    fn sequential(n: u64, iterations: u64) -> Vec<u64> {
        (0..n).map(|i| work(i, iterations)).collect()
    }

    #[test]
    fn parallel_multiset_matches_sequential_for_100_and_1000_tasks() {
        for &n in &[100u64, 1_000u64] {
            let mut scheduler = Scheduler::new(4);
            let futures: Vec<FutureId> = (0..n)
                .map(|i| {
                    scheduler
                        .submit(move || work(i, LIGHT_ITERS))
                        .expect("submit before close")
                })
                .collect();
            let got: Vec<u64> = futures
                .iter()
                .map(|id| scheduler.join(*id).expect("join must not deadlock").value)
                .collect();
            scheduler.close();
            assert_eq!(scheduler.executed_count(), n as usize, "n={n} exactly-once");
            assert_eq!(
                multiset(&got),
                multiset(&sequential(n, LIGHT_ITERS)),
                "n={n} multiset identity"
            );
        }
    }

    #[test]
    fn duplicate_wait_is_memoized_and_task_runs_once() {
        let mut scheduler = Scheduler::new(2);
        let future = scheduler.submit(|| work(7, LIGHT_ITERS)).unwrap();
        let first = scheduler.join(future).expect("first join");
        assert_eq!(scheduler.executed_count(), 1);
        let second = scheduler.join(future).expect("second join");
        assert_eq!(first, second, "duplicate wait must return the memoized value");
        assert_eq!(scheduler.executed_count(), 1, "re-wait must not re-execute");
        scheduler.close();
    }

    #[test]
    fn close_drains_pending_tasks_and_rejects_new_submits() {
        const N: u64 = 50;
        let mut scheduler = Scheduler::new(3);
        let futures: Vec<FutureId> = (0..N)
            .map(|i| {
                scheduler
                    .submit(move || work(i, LIGHT_ITERS))
                    .expect("submit before close")
            })
            .collect();
        scheduler.close();
        assert!(scheduler.is_closed());
        assert_eq!(
            scheduler.submit(|| 1).unwrap_err(),
            "pool is closed",
            "existing native-pool error string must be preserved"
        );
        let got: Vec<u64> = futures
            .iter()
            .map(|id| scheduler.join(*id).expect("drained result ready").value)
            .collect();
        assert_eq!(scheduler.executed_count(), N as usize);
        assert_eq!(multiset(&got), multiset(&sequential(N, LIGHT_ITERS)));
        scheduler.close(); // idempotent
    }

    #[test]
    fn worker_panic_is_recorded_and_join_reports_error() {
        let mut scheduler = Scheduler::new(1);
        let panicking = scheduler.submit(|| panic!("task body exploded")).unwrap();
        let healthy = scheduler.submit(|| 42).unwrap();
        assert_eq!(
            scheduler.join(panicking).unwrap_err(),
            JoinError::TaskPanicked,
            "panic must be delivered as an error, not a hang"
        );
        assert_eq!(
            scheduler.join(panicking).unwrap_err(),
            JoinError::TaskPanicked,
            "panic result must itself be memoized"
        );
        assert_eq!(scheduler.join(healthy).expect("worker survived").value, 42);
        scheduler.close();
        assert_eq!(scheduler.executed_count(), 2);
    }

    #[test]
    fn panic_slot_carries_worker_trace_and_error() {
        extern "C-unwind" fn panicking_with_trace(_: *mut u8) -> u64 {
            let name = "panic_frame";
            crate::trace::nrt_push_frame(name.as_ptr(), name.len(), 77, 1);
            crate::trace::nrt_set_error_site(77, 2);
            crate::trace::pending_error_set(555);
            panic!("boom")
        }
        let mut scheduler = Scheduler::new(1);
        let task = Task::new(panicking_with_trace, Arc::new(()));
        let id = scheduler.submit_task(task).unwrap();
        let failure = scheduler.handle().join_full(id).unwrap_err();
        assert_eq!(failure.kind, JoinError::TaskPanicked);
        assert_eq!(failure.error, 555, "pending error must survive the unwind");
        assert_eq!(failure.trace.error_site, Some((77, 2)));
        assert_eq!(failure.trace.frames.len(), 1);
        assert_eq!(failure.trace.frames[0].start, 77);
        scheduler.close();
    }

    /// Publish/read a future id so a task body can wait on a future that is
    /// only known after submission.
    type IdCell = Arc<(Mutex<Option<FutureId>>, Condvar)>;

    fn publish(cell: &IdCell, id: FutureId) {
        let (lock, cv) = &**cell;
        *lock.lock().unwrap() = Some(id);
        cv.notify_all();
    }

    fn await_id(cell: &IdCell) -> FutureId {
        let (lock, cv) = &**cell;
        let mut guard = lock.lock().unwrap();
        while guard.is_none() {
            guard = cv.wait(guard).unwrap();
        }
        guard.unwrap()
    }

    #[test]
    fn wait_from_inside_task_uses_inline_fallback() {
        // One worker: the waiter task occupies it while the awaited task is
        // still queued. Without inline fallback this deadlocks; join_timeout
        // turns a regression into a TimedOut assertion instead of a hang.
        let mut scheduler = Scheduler::new(1);
        let handle = scheduler.handle();
        let awaited_id: IdCell = Arc::new((Mutex::new(None), Condvar::new()));

        let waiter_id_cell = Arc::clone(&awaited_id);
        let waiter = scheduler
            .submit(move || {
                let target = await_id(&waiter_id_cell);
                handle
                    .join_timeout(target, Duration::from_secs(5))
                    .expect("inline fallback must complete, not time out")
                    .value
            })
            .unwrap();
        let awaited = scheduler.submit(|| 99).unwrap();
        publish(&awaited_id, awaited);

        assert_eq!(scheduler.join(waiter).expect("waiter done").value, 99);
        assert_eq!(scheduler.join(awaited).expect("awaited done").value, 99);
        scheduler.close();
        assert_eq!(scheduler.executed_count(), 2, "each task still runs once");
    }

    #[test]
    fn true_self_cycle_is_rejected_without_deadlock() {
        let mut scheduler = Scheduler::new(1);
        let handle = scheduler.handle();
        let own_id: IdCell = Arc::new((Mutex::new(None), Condvar::new()));
        let cycle_cell = Arc::clone(&own_id);
        let task = scheduler
            .submit(move || {
                let id = await_id(&cycle_cell);
                match handle.join_timeout(id, Duration::from_secs(5)) {
                    Err(JoinError::SelfWait) => 1,
                    other => panic!("expected SelfWait, got {other:?}"),
                }
            })
            .unwrap();
        publish(&own_id, task);
        assert_eq!(scheduler.join(task).expect("cycle rejected").value, 1);
        scheduler.close();
    }

    #[test]
    fn join_timeout_guard_proves_no_silent_deadlock() {
        let scheduler = Scheduler::new(1);
        let err = scheduler
            .join_timeout(FutureId(999), Duration::from_millis(50))
            .unwrap_err();
        assert_eq!(err, JoinError::UnknownFuture);
        drop(scheduler);
    }

    #[test]
    fn native_entry_and_context_are_passed_through() {
        // Exercises the RFC §3.1 native shape directly (not the closure
        // trampoline): entry receives the ctx pointer and reads it.
        extern "C-unwind" fn native_entry(ptr: *mut u8) -> u64 {
            // SAFETY: ptr points at the `u64` kept alive in Task.ctx.
            unsafe { *(ptr as *const u64) }
        }
        let ctx: Arc<u64> = Arc::new(123);
        let task = Task::new(native_entry, ctx);
        let mut scheduler = Scheduler::new(1);
        let id = scheduler.submit_task(task).unwrap();
        assert_eq!(scheduler.join(id).expect("native task").value, 123);
        scheduler.close();
    }

    /// TD-56: every completion publishes a sequence bump under the shared
    /// lock. A 2000-task round trip must not hang (the original symptom was
    /// an occasional lost wakeup) and must keep duplicate joins memoized.
    #[test]
    fn completion_seq_round_trip_2000_tasks_and_duplicate_wait() {
        const N: u64 = 2_000;
        let mut scheduler = Scheduler::new(4);
        let futures: Vec<FutureId> = (0..N)
            .map(|i| scheduler.submit(move || work(i, 4)).expect("submit"))
            .collect();

        let got: Vec<u64> = futures
            .iter()
            .map(|id| scheduler.join(*id).expect("join must not lose a wakeup").value)
            .collect();
        assert_eq!(multiset(&got), multiset(&sequential(N, 4)));

        // Duplicate wait reuses the memoized slot and cannot re-run a task.
        let first = scheduler.join(futures[0]).expect("first join");
        let again = scheduler.join(futures[0]).expect("duplicate join");
        assert_eq!(first, again);
        assert_eq!(scheduler.executed_count(), N as usize);

        let seq = {
            let (lock, _) = &*scheduler.handle.shared;
            lock.lock().unwrap().completion_seq
        };
        assert!(seq >= N, "each of the {N} completions must bump completion_seq");
        scheduler.close();
    }
}
