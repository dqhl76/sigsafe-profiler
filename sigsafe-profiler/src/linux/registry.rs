//! Registered threads.
//!
//! Everything here runs in normal context under the registry lock. What the
//! signal handler reads of a registration is its slot ([`super::signal::slot`]).

use std::cell::RefCell;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::sync::Mutex;
use std::sync::MutexGuard;

use super::alt_stack::ensure_alt_stack;
use super::alt_stack::OwnAltStack;
use super::signal::ring::Ring;
use super::signal::slot::MAX_THREADS;
use super::signal::slot::SLOTS;
use super::signal::SIGNAL;
use super::timer::arm;
use super::timer::disarm;

pub(crate) struct Thread {
    pub index: u32,
    pub tid: i32,
    pub name: String,
    pub clock: libc::clockid_t,
    pub timer: Option<libc::timer_t>,
    /// The thread has an alternate signal stack that can hold the handler.
    /// Without one a signal could not be delivered near the end of the
    /// thread's stack, so such a thread is never sampled.
    pub can_be_sampled: bool,
}

/// A sample buffer of a thread that exited while a profiler ran.
pub(crate) struct Retired {
    pub tid: i32,
    pub name: String,
    pub ring: Box<Ring>,
}

#[derive(Default)]
pub(crate) struct Registry {
    pub threads: Vec<Thread>,
    free: Vec<u32>,
    next: u32,
    /// The sampling interval while a profiler runs: `Some` from
    /// [`Registry::start`] to [`Registry::stop_timers`], `None` otherwise.
    /// Registration checks it to arm a thread that starts during a run.
    interval_ns: Option<u64>,
    pub retired: Vec<Retired>,
    pub timer_failures: u64,
}

// SAFETY: `timer_t` is an opaque handle; it is only used under the lock.
unsafe impl Send for Registry {}

static REGISTRY: Mutex<Registry> = Mutex::new(Registry {
    threads: Vec::new(),
    free: Vec::new(),
    next: 0,
    interval_ns: None,
    retired: Vec::new(),
    timer_failures: 0,
});

pub(crate) fn lock() -> MutexGuard<'static, Registry> {
    REGISTRY.lock().unwrap_or_else(|e| e.into_inner())
}

/// The calling thread's stack, `lo..hi`, recorded in its slot at
/// registration: the walk reads memory only between the interrupted stack
/// pointer and `hi`, and a stack pointer outside `lo..hi` (an alternate
/// signal stack, a coroutine's stack) means the walk does not start.
///
/// The range is fixed when the thread is created (its size chosen by whoever
/// creates it); what grows and shrinks is the part in use, from `hi` down to
/// the stack pointer. So it is read once, here.
///
/// `pthread_getattr_np` (GNU extension, also in musl) fills a
/// `pthread_attr_t` with the attributes of a running thread, its stack among
/// them; it may allocate, so the attributes must be destroyed afterwards.
/// `pthread_attr_getstack` then gives the stack's lowest address and its
/// size; the stack grows down from `lo + size`. For the main thread, glibc
/// derives the stack from `/proc/self/maps` and the stack size limit, so
/// `lo..` may include room the stack has not grown into yet. That is harmless:
/// everything between the stack pointer and `hi` is mapped.
fn current_stack() -> Option<(u64, u64)> {
    // SAFETY: plain libc calls on the calling thread with valid out-pointers.
    unsafe {
        let mut attr: libc::pthread_attr_t = std::mem::zeroed();
        if libc::pthread_getattr_np(libc::pthread_self(), &mut attr) != 0 {
            return None;
        }
        let mut addr: *mut libc::c_void = std::ptr::null_mut();
        let mut size: libc::size_t = 0;
        let ok = libc::pthread_attr_getstack(&attr, &mut addr, &mut size) == 0;
        libc::pthread_attr_destroy(&mut attr);
        let lo = addr as u64;
        (ok && size > 0).then(|| (lo, lo + size as u64))
    }
}

fn current_name() -> String {
    let mut name = [0u8; 16];
    // SAFETY: PR_GET_NAME writes at most 16 bytes.
    unsafe { libc::prctl(libc::PR_GET_NAME, name.as_mut_ptr()) };
    let len = name.iter().position(|b| *b == 0).unwrap_or(name.len());
    String::from_utf8_lossy(&name[..len]).into_owned()
}

/// Ends the registration when the thread's thread-locals are destroyed.
struct Registration {
    index: u32,
    own_alt_stack: Option<OwnAltStack>,
}

impl Drop for Registration {
    /// In this order: delete the timer; block the signal, so that no handler
    /// runs on this thread any more, not even for a signal already pending;
    /// bump the generation; hand the buffer to the collector; free the slot.
    /// Then free the alternate stack, if this crate allocated it.
    fn drop(&mut self) {
        let mut registry = lock();
        let Some(pos) = registry.threads.iter().position(|t| t.index == self.index) else {
            return;
        };
        let mut thread = registry.threads.swap_remove(pos);
        disarm(&mut thread);
        // No profiling signal runs on this thread from now on, so its buffer
        // can be handed to the collector.
        // SAFETY: plain signal-mask call on the calling thread.
        unsafe {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::sigaddset(&mut set, SIGNAL);
            libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        }
        let slot = &SLOTS[self.index as usize];
        slot.generation.fetch_add(1, Ordering::AcqRel);
        slot.tag_cell.store(std::ptr::null_mut(), Ordering::Release);
        let ring = slot.ring.swap(std::ptr::null_mut(), Ordering::AcqRel);
        if !ring.is_null() {
            registry.retired.push(Retired {
                tid: thread.tid,
                name: thread.name,
                // SAFETY: created by `Box::into_raw` in `arm`.
                ring: unsafe { Box::from_raw(ring) },
            });
        }
        registry.free.push(self.index);
        drop(registry);
        // Dropping it uninstalls and frees it.
        drop(self.own_alt_stack.take());
    }
}

thread_local! {
    static REGISTRATION: RefCell<Option<Registration>> = const { RefCell::new(None) };
}

/// Registers the calling thread: everything here is about the calling thread
/// itself (its stack, CPU clock, tid, alternate stack), so no thread can be
/// registered by another. Any failure leaves the thread unregistered, and so
/// never sampled; it is not an error.
pub(crate) fn register_current_thread(tag_cell: *const AtomicU64) {
    // `try_with` fails once the thread's thread-locals are being destroyed:
    // a thread registering while it exits stays unregistered.
    let _ = REGISTRATION.try_with(|registration| {
        let mut registration = registration.borrow_mut();
        // Registered before: the call is repeated (registration is idempotent,
        // callers need not know whether it happened), or it gives the thread
        // another tag cell. Only the cell changes, and a null one replaces the
        // old cell too. Registering again instead would be wrong twice over:
        // a second slot (and timer) for the same thread, and replacing the
        // old `Registration` would drop it, which blocks the profiling signal
        // on this thread for good.
        if let Some(existing) = registration.as_ref() {
            SLOTS[existing.index as usize]
                .tag_cell
                .store(tag_cell as *mut AtomicU64, Ordering::Release);
            return;
        }
        let Some((stack_lo, stack_hi)) = current_stack() else {
            return;
        };
        let mut clock: libc::clockid_t = 0;
        // SAFETY: valid out-pointer.
        if unsafe { libc::pthread_getcpuclockid(libc::pthread_self(), &mut clock) } != 0 {
            return;
        }
        // SAFETY: gettid has no preconditions. Called as a system call:
        // the glibc wrapper exists only since 2.30.
        let tid = unsafe { libc::syscall(libc::SYS_gettid) } as i32;
        let name = current_name();
        let (can_be_sampled, own_alt_stack) = ensure_alt_stack();

        let mut registry = lock();
        // A slot freed by an exited thread first (its generation was bumped
        // then), else a never used one.
        let index = match registry.free.pop() {
            Some(index) => index,
            None if (registry.next as usize) < MAX_THREADS => {
                registry.next += 1;
                registry.next - 1
            }
            // All slots taken: the thread is not registered. Returning drops
            // `own_alt_stack`, which undoes the alternate stack installed
            // above for it.
            None => {
                drop(registry);
                return;
            }
        };
        let slot = &SLOTS[index as usize];
        slot.stack_lo.store(stack_lo, Ordering::Release);
        slot.stack_hi.store(stack_hi, Ordering::Release);
        slot.tag_cell
            .store(tag_cell as *mut AtomicU64, Ordering::Release);
        let mut thread = Thread {
            index,
            tid,
            name,
            clock,
            timer: None,
            can_be_sampled,
        };
        // A profiler runs (see `Registry::interval_ns`): this thread started
        // after it did, so `Registry::start` did not see it; arm it now. This
        // is the common case for the threads of the work being profiled, which
        // are often started for it, after the profiler. Both this and
        // `Registry::start` run under the registry lock, so a thread is either
        // armed here or already in `threads` when `start` walks them.
        if let Some(interval_ns) = registry.interval_ns {
            if !arm(&mut thread, interval_ns) {
                registry.timer_failures += 1;
            }
        }
        registry.threads.push(thread);
        *registration = Some(Registration {
            index,
            own_alt_stack,
        });
    });
}

impl Registry {
    /// Gives every registered thread a buffer and a timer.
    pub fn start(&mut self, interval_ns: u64) {
        self.interval_ns = Some(interval_ns);
        self.timer_failures = 0;
        let mut failures = 0;
        for thread in self.threads.iter_mut() {
            if !arm(thread, interval_ns) {
                failures += 1;
            }
        }
        self.timer_failures = failures;
    }

    /// Deletes every timer. Buffers stay until [`Registry::free_rings`].
    pub fn stop_timers(&mut self) {
        self.interval_ns = None;
        self.threads.iter_mut().for_each(disarm);
    }

    /// Frees every buffer. Call only when no signal handler can run.
    pub fn free_rings(&mut self) {
        for thread in &self.threads {
            let ring = SLOTS[thread.index as usize]
                .ring
                .swap(std::ptr::null_mut(), Ordering::AcqRel);
            if !ring.is_null() {
                // SAFETY: created by `Box::into_raw` in `arm`.
                drop(unsafe { Box::from_raw(ring) });
            }
        }
        self.retired.clear();
    }
}
