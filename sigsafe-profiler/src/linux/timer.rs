//! Arming a registered thread for a run: its sample buffer and its timer.
//!
//! The timer itself is on the thread's CPU-time clock
//! (`pthread_getcpuclockid`), which advances only while that thread runs: it
//! fires after every interval of the thread's own CPU time, and a thread that
//! sleeps gets no signals. `SIGEV_THREAD_ID` (Linux only) sends the signal to
//! that thread instead of to any thread of the process, so the handler runs
//! on the thread to be sampled.

use std::sync::atomic::Ordering;

use crate::linux::registry::Thread;
use crate::linux::signal::encode;
use crate::linux::signal::Ring;
use crate::linux::signal::SIGNAL;
use crate::linux::signal::SLOTS;

/// Spreads the first expiries of the threads' timers over one interval, by a
/// hash of the thread id. Threads that use less than one interval of CPU time
/// each are then sampled in proportion to the time they used, instead of
/// never.
fn first_expiry_ns(tid: i32, interval_ns: u64) -> u64 {
    let mut x = (tid as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    x ^= x >> 29;
    1 + x % interval_ns
}

fn timespec(ns: u64) -> libc::timespec {
    libc::timespec {
        tv_sec: (ns / 1_000_000_000) as libc::time_t,
        tv_nsec: (ns % 1_000_000_000) as libc::c_long,
    }
}

/// Gives `thread` a buffer and a running timer. Returns false if that is not
/// possible (the thread is then not sampled).
pub fn arm(thread: &mut Thread, interval_ns: u64) -> bool {
    if !thread.can_be_sampled {
        return false;
    }
    let slot = &SLOTS[thread.index as usize];
    // A thread is armed once per run (by `Registry::start` or at
    // registration, under the lock) and disarmed with its buffer freed at
    // the end, so both checks below find nothing today. They keep `arm`
    // idempotent: a second call neither leaks a buffer nor adds a timer.
    if slot.ring.load(Ordering::Acquire).is_null() {
        slot.ring
            .store(Box::into_raw(Box::new(Ring::new())), Ordering::Release);
    }
    if thread.timer.is_some() {
        return true;
    }
    let generation = slot.generation.load(Ordering::Acquire);
    // SAFETY: an all-zero sigevent is valid; the fields used are set below.
    let mut sev: libc::sigevent = unsafe { std::mem::zeroed() };
    sev.sigev_notify = libc::SIGEV_THREAD_ID;
    sev.sigev_signo = SIGNAL;
    sev.sigev_value.sival_ptr = encode(thread.index, generation) as usize as *mut libc::c_void;
    sev.sigev_notify_thread_id = thread.tid;
    let mut timer: libc::timer_t = std::ptr::null_mut();
    // SAFETY: valid pointers; the clock belongs to a live registered thread.
    if unsafe { libc::timer_create(thread.clock, &mut sev, &mut timer) } != 0 {
        return false;
    }
    let spec = libc::itimerspec {
        it_interval: timespec(interval_ns),
        it_value: timespec(first_expiry_ns(thread.tid, interval_ns)),
    };
    // SAFETY: `timer` was just created.
    if unsafe { libc::timer_settime(timer, 0, &spec, std::ptr::null_mut()) } != 0 {
        // SAFETY: as above.
        unsafe { libc::timer_delete(timer) };
        return false;
    }
    thread.timer = Some(timer);
    true
}

pub fn disarm(thread: &mut Thread) {
    if let Some(timer) = thread.timer.take() {
        // SAFETY: created by `arm` and not deleted yet.
        unsafe { libc::timer_delete(timer) };
    }
}
