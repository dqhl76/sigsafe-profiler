//! Slots: the part of each thread's registration that the signal handler
//! reads, and the value a timer's signal carries to find it.
//!
//! A timer's signal carries its thread's slot index and the slot's
//! generation; a slot gets a new generation whenever its thread exits, so a
//! signal still pending for an exited thread is recognized and ignored.
//!
//! Why the slot travels in the signal: the handler cannot use thread-local
//! storage (it may allocate, see the README), so it cannot ask "which thread
//! am I". The timer is created with `sigev_value` set to [`encode`]'s value,
//! the kernel hands it back in the handler's `siginfo_t`, and [`decode`]
//! turns it into the slot. Why the generation: a slot freed by an exiting
//! thread goes to the next thread that registers. A signal from the old
//! registration that reached a handler late would otherwise use the new
//! thread's buffer, giving it a second producer.

use std::sync::atomic::AtomicPtr;
use std::sync::atomic::AtomicU32;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

use crate::linux::signal::Ring;

/// Threads that can be registered at the same time; more are not sampled.
pub const MAX_THREADS: usize = 16384;

/// The part of a registration the signal handler reads.
pub struct Slot {
    pub generation: AtomicU32,
    /// The thread's sample buffer while a profiler runs, otherwise null.
    pub ring: AtomicPtr<Ring>,
    /// The thread's stack, `stack_lo..stack_hi`; the walk reads only inside
    /// it.
    pub stack_lo: AtomicU64,
    pub stack_hi: AtomicU64,
    /// What `Config::tag` is given, kept up to date by the thread.
    pub tag_cell: AtomicPtr<AtomicU64>,
}

#[expect(
    clippy::declare_interior_mutable_const,
    reason = "only the initializer of `SLOTS`, copied once per slot"
)]
const EMPTY_SLOT: Slot = Slot {
    generation: AtomicU32::new(0),
    ring: AtomicPtr::new(std::ptr::null_mut()),
    stack_lo: AtomicU64::new(0),
    stack_hi: AtomicU64::new(0),
    tag_cell: AtomicPtr::new(std::ptr::null_mut()),
};

pub static SLOTS: [Slot; MAX_THREADS] = [EMPTY_SLOT; MAX_THREADS];

/// Marks values this crate puts into a timer's `sigev_value`.
const MAGIC: u64 = 0x5afe;

/// The `sigev_value` of a slot's timer:
///
/// ```text
/// bits 63..48  MAGIC
/// bits 47..32  the slot's generation, low 16 bits
/// bits 31..0   the slot's index
/// ```
///
/// Only 16 bits of the generation fit, so a stale signal is missed only if its
/// slot was reused a multiple of 65536 times meanwhile.
pub fn encode(index: u32, generation: u32) -> u64 {
    (MAGIC << 48) | (u64::from(generation & 0xffff) << 32) | u64::from(index)
}

/// The slot of a `sigev_value`, if it is one of ours. Signal-safe.
pub fn decode(value: u64) -> Option<(&'static Slot, u32)> {
    if value >> 48 != MAGIC {
        return None;
    }
    let generation = ((value >> 32) & 0xffff) as u32;
    let slot = SLOTS.get((value & 0xffff_ffff) as usize)?;
    (slot.generation.load(Ordering::Acquire) & 0xffff == generation).then_some((slot, generation))
}
