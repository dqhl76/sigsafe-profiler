//! The profiling signal handler.
//!
//! When a thread's timer expires, the kernel stops that thread wherever it
//! is, saves its registers, and calls [`on_signal`] on it (with
//! `SA_SIGINFO`, three arguments): the signal number; a `siginfo_t` saying
//! why the signal came (`si_code` is `SI_TIMER` for a POSIX timer, and
//! `si_value` then holds the `sigev_value` the timer was created with); and
//! a `ucontext_t` holding the saved registers, the interrupted pc, sp and
//! frame pointer among them. When the handler returns, the kernel restores
//! the registers and the thread resumes where it was interrupted.
//!
//! The interrupted code may be anywhere, holding any lock and with any data
//! structure half updated, and it cannot run again until the handler returns.
//! So the handler must not wait for anything that code may hold, and must not
//! use anything that code may be in the middle of changing. In particular:
//!
//! It makes no system call and calls no function outside this crate except
//! the user's `Config::tag` (documented to be async-signal-safe), so it
//! leaves `errno` untouched: the interrupted code may be between a failing
//! call and its read of `errno`. It takes no lock and allocates nothing. The
//! only shared state it writes is atomics and the interrupted thread's own
//! sample buffer.

use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicPtr;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;

use crate::linux::signal::arch;
use crate::linux::signal::slot;
use crate::linux::signal::walk;
use crate::linux::signal::walk::Stack;
use crate::linux::signal::Table;
use crate::linux::signal::SIGNAL;

/// The type of `Config::tag`.
pub type TagFn = extern "C" fn(u64) -> u64;

/// Set while a profiler runs. Read after `IN_FLIGHT` is raised, so a stopping
/// profiler that clears it and then waits for `IN_FLIGHT == 0` knows no
/// handler still uses buffers or the table.
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// The number of handlers running now, on any thread. [`wait_idle`] explains
/// why it is raised before `ACTIVE` is read.
static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
/// The unwind table of the running profiler.
static TABLE: AtomicPtr<Table> = AtomicPtr::new(std::ptr::null_mut());
/// `Config::tag` as an address, or 0.
static TAG: AtomicUsize = AtomicUsize::new(0);

static SAMPLES: AtomicU64 = AtomicU64::new(0);
static SKIPPED: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static FOREIGN_STACK: AtomicU64 = AtomicU64::new(0);
static TRUNCATED: AtomicU64 = AtomicU64::new(0);

/// What the handlers counted since the last [`activate`].
#[derive(Clone, Copy, Debug, Default)]
pub struct Counters {
    pub samples: u64,
    pub skipped: u64,
    pub dropped: u64,
    pub foreign_stack: u64,
    pub truncated: u64,
}

/// Installs the handler for [`SIGNAL`]. Normal context.
///
/// The handler stays installed for good: a signal still pending from a
/// deleted timer then returns at once instead of terminating the process.
pub fn install() -> std::io::Result<()> {
    // SAFETY: installs `on_signal` with a valid sigaction.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = on_signal as *const () as usize;
        // SA_ONSTACK: a signal must be deliverable even when the thread is
        // about to run out of stack, so the handler runs on the alternate
        // stack that registration guarantees.
        action.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART | libc::SA_ONSTACK;
        libc::sigemptyset(&mut action.sa_mask);
        libc::sigaddset(&mut action.sa_mask, SIGNAL);
        if libc::sigaction(SIGNAL, &action, std::ptr::null_mut()) != 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Zeroes the counters, publishes `table` and `tag`, and lets handlers sample.
/// Normal context.
///
/// # Safety
/// `table` stays valid until [`wait_idle`] returns.
pub unsafe fn activate(table: *const Table, tag: Option<TagFn>) {
    for counter in [&SAMPLES, &SKIPPED, &DROPPED, &FOREIGN_STACK, &TRUNCATED] {
        counter.store(0, Ordering::Relaxed);
    }
    // Published before `ACTIVE` is set: a handler that sees `ACTIVE` set
    // (its SeqCst load acquires the SeqCst store) also sees these.
    TABLE.store(table.cast_mut(), Ordering::Release);
    TAG.store(
        tag.map_or(0, |f| f as *const () as usize),
        Ordering::Release,
    );
    ACTIVE.store(true, Ordering::SeqCst);
}

/// Makes every handler that starts from now on return at once. Normal
/// context. Stop the signals next (delete the timers), then call
/// [`wait_idle`].
pub fn deactivate() {
    ACTIVE.store(false, Ordering::SeqCst);
}

/// Waits until no handler runs, then unpublishes the table and the tag; after
/// it returns no handler touches the table or any buffer. Normal context,
/// after [`deactivate`].
///
/// A handler raises `IN_FLIGHT`, then reads `ACTIVE`; [`deactivate`] clears
/// `ACTIVE`, then this reads `IN_FLIGHT`. All four accesses are `SeqCst`, so
/// they fall into one order that both threads agree on. In it, either the
/// handler's read comes after the clear (the handler does nothing), or its
/// raise comes before the read below (the loop waits until it lowers
/// `IN_FLIGHT` again). With weaker orderings each side could miss the
/// other's store. A signal still pending finds `ACTIVE` cleared.
pub fn wait_idle() {
    while IN_FLIGHT.load(Ordering::SeqCst) != 0 {
        std::thread::yield_now();
    }
    TAG.store(0, Ordering::Release);
    TABLE.store(std::ptr::null_mut(), Ordering::Release);
}

/// Returns the counters of the current or last run.
pub fn counters() -> Counters {
    Counters {
        samples: SAMPLES.load(Ordering::Relaxed),
        skipped: SKIPPED.load(Ordering::Relaxed),
        dropped: DROPPED.load(Ordering::Relaxed),
        foreign_stack: FOREIGN_STACK.load(Ordering::Relaxed),
        truncated: TRUNCATED.load(Ordering::Relaxed),
    }
}

extern "C" fn on_signal(
    _signal: libc::c_int,
    info: *mut libc::siginfo_t,
    ucontext: *mut libc::c_void,
) {
    IN_FLIGHT.fetch_add(1, Ordering::SeqCst);
    if ACTIVE.load(Ordering::SeqCst) {
        // SAFETY: the kernel passes valid `info` and `ucontext` pointers.
        unsafe { sample(info, ucontext) };
    }
    IN_FLIGHT.fetch_sub(1, Ordering::SeqCst);
}

/// # Safety
/// Called from the signal handler with its arguments.
unsafe fn sample(info: *const libc::siginfo_t, ucontext: *const libc::c_void) {
    if info.is_null() {
        return;
    }
    // SAFETY: non-null and provided by the kernel.
    let info = unsafe { &*info };
    // Only our timers: a signal from `kill`, `setitimer` or another library
    // carries no slot.
    if info.si_code != libc::SI_TIMER {
        return;
    }
    // SAFETY: `si_value` is valid for SI_TIMER signals.
    let value = unsafe { info.si_value() }.sival_ptr as usize as u64;
    // The value names the interrupted thread's slot; no thread-local access.
    let Some((slot, _)) = slot::decode(value) else {
        return;
    };
    let ring = slot.ring.load(Ordering::Acquire);
    if ring.is_null() {
        return;
    }
    // Asked before the walk, so a sample the tag rejects costs no walk.
    let tag = match TAG.load(Ordering::Acquire) {
        0 => 0,
        address => {
            // SAFETY: stored from a `TagFn` by `activate`.
            let tag = unsafe { std::mem::transmute::<usize, TagFn>(address) };
            // SAFETY: registered by this thread, valid until it exits.
            let cell = unsafe { slot.tag_cell.load(Ordering::Acquire).as_ref() };
            let value = cell.map_or(0, |cell| cell.load(Ordering::Relaxed));
            match tag(value) {
                0 => {
                    SKIPPED.fetch_add(1, Ordering::Relaxed);
                    return;
                }
                tag => tag,
            }
        }
    };
    // SAFETY: `ucontext` is the handler's third argument.
    let Some(regs) = (unsafe { arch::regs(ucontext) }) else {
        return;
    };
    let stack = Stack {
        lo: slot.stack_lo.load(Ordering::Acquire),
        hi: slot.stack_hi.load(Ordering::Acquire),
    };
    // SAFETY: `activate`'s caller keeps the table alive until `wait_idle`
    // returns, which waits for this handler.
    let table = unsafe { TABLE.load(Ordering::Acquire).as_ref() };
    let mut result = walk::Walk::default();
    // SAFETY: `ring` is this thread's buffer (the timer signals only its own
    // thread), alive while `ACTIVE` is set, and this handler is its only
    // producer.
    let produced = unsafe {
        (*ring).produce(|entry| {
            result = walk::walk(table, regs, stack, &mut entry.frames);
            entry.tag = tag;
            entry.len = result.frames as u32;
        })
    };
    if !produced {
        DROPPED.fetch_add(1, Ordering::Relaxed);
        return;
    }
    SAMPLES.fetch_add(1, Ordering::Relaxed);
    if result.foreign_stack {
        FOREIGN_STACK.fetch_add(1, Ordering::Relaxed);
    }
    if result.truncated {
        TRUNCATED.fetch_add(1, Ordering::Relaxed);
    }
}
