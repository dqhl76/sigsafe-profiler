//! A per-thread single-producer single-consumer buffer of samples.
//!
//! The producer is the signal handler on the owning thread; it cannot run
//! twice at once, because the profiling signal is blocked while its handler
//! runs. The consumer is the collector thread. The buffer is allocated and
//! freed in normal context only. The producer never waits: a full buffer
//! drops the sample.
//!
//! `head` and `tail` count the entries ever produced and consumed, wrapping
//! at 2^32. `head - tail` (wrapping) is the number of entries produced and
//! not yet consumed, and entry `n` is stored at index `n % CAPACITY`, which
//! survives the wrap because `CAPACITY` divides 2^32.
//!
//! Each side writes only its own counter, and the two Release/Acquire pairs
//! hand the entries over:
//! - The producer fills an entry, then stores `head` with Release; the
//!   consumer loads `head` with Acquire, so it sees every entry before `head`
//!   completely written.
//! - The consumer reads entries, then stores `tail` with Release; the
//!   producer loads `tail` with Acquire, so it reuses a cell only after the
//!   consumer is done with the entry in it.

use std::cell::UnsafeCell;
use std::sync::atomic::AtomicU32;
use std::sync::atomic::Ordering;

use crate::MAX_FRAMES;

/// Samples per thread between two drains. The collector drains every 10 ms,
/// and a thread is sampled at most once per kernel tick (1 ms at HZ=1000).
pub(crate) const CAPACITY: u32 = 32;

/// One sample: `frames[..len]`, innermost first, and its tag.
pub(crate) struct Entry {
    pub tag: u64,
    pub len: u32,
    pub frames: [u64; MAX_FRAMES],
}

pub(crate) struct Ring {
    /// Next entry the producer writes.
    head: AtomicU32,
    /// Next entry the consumer reads.
    tail: AtomicU32,
    entries: Box<[UnsafeCell<Entry>]>,
}

// SAFETY: one producer and one consumer, synchronized by `head`/`tail`.
unsafe impl Sync for Ring {}

impl Ring {
    /// Normal context only (allocates).
    pub fn new() -> Ring {
        Ring {
            head: AtomicU32::new(0),
            tail: AtomicU32::new(0),
            entries: (0..CAPACITY)
                .map(|_| {
                    UnsafeCell::new(Entry {
                        tag: 0,
                        len: 0,
                        frames: [0; MAX_FRAMES],
                    })
                })
                .collect(),
        }
    }

    /// Producer side: fills the next entry with `fill` and publishes it.
    /// Returns false (dropping the sample) when the buffer is full.
    ///
    /// # Safety
    /// Only the owning thread's signal handler calls this.
    pub unsafe fn produce(&self, fill: impl FnOnce(&mut Entry)) -> bool {
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        if head.wrapping_sub(tail) >= CAPACITY {
            return false;
        }
        let Some(cell) = self.entries.get((head % CAPACITY) as usize) else {
            return false;
        };
        // SAFETY: the consumer reads only entries `tail..head`, and the check
        // above keeps entry `head` out of their cells; the entry this cell
        // held before is older than `tail`, so the consumer is done with it
        // (Acquire on `tail`). The consumer reads the new entry only after
        // `head` is published below.
        fill(unsafe { &mut *cell.get() });
        self.head.store(head.wrapping_add(1), Ordering::Release);
        true
    }

    /// Consumer side: passes every published entry to `consume`.
    pub fn drain(&self, mut consume: impl FnMut(&Entry)) {
        let tail = self.tail.load(Ordering::Relaxed);
        let head = self.head.load(Ordering::Acquire);
        let mut at = tail;
        while at != head {
            if let Some(cell) = self.entries.get((at % CAPACITY) as usize) {
                // SAFETY: entries in `tail..head` are published and not
                // written until `tail` moves past them.
                consume(unsafe { &*cell.get() });
            }
            at = at.wrapping_add(1);
        }
        self.tail.store(head, Ordering::Release);
    }
}
