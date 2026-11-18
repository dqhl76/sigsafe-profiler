//! The collector: a thread that drains the per-thread buffers every
//! [`DRAIN_INTERVAL`] and counts distinct stacks, in normal context.

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Mutex;
use std::time::Duration;

use super::registry::Registry;
use super::signal::ring;
use super::signal::slot::SLOTS;
use crate::Sample;

/// How often the collector drains the per-thread buffers.
pub(crate) const DRAIN_INTERVAL: Duration = Duration::from_millis(10);

type Key = (String, i32, u64, Vec<usize>);

#[derive(Default)]
pub(crate) struct Aggregate {
    counts: HashMap<Key, u64>,
}

impl Aggregate {
    pub fn add(&mut self, name: &str, tid: i32, tag: u64, frames: Vec<usize>, count: u64) {
        *self
            .counts
            .entry((name.to_owned(), tid, tag, frames))
            .or_default() += count;
    }

    pub fn samples(&self) -> Vec<Sample> {
        self.counts
            .iter()
            .map(|((thread_name, tid, tag, frames), count)| Sample {
                thread_name: thread_name.clone(),
                tid: *tid,
                tag: *tag,
                frames: frames.clone(),
                count: *count,
            })
            .collect()
    }
}

fn add_entry(aggregate: &mut Aggregate, name: &str, tid: i32, entry: &ring::Entry) {
    let len = (entry.len as usize).min(entry.frames.len());
    let frames = entry.frames[..len].iter().map(|a| *a as usize).collect();
    aggregate.add(name, tid, entry.tag, frames, 1);
}

pub(crate) fn drain(aggregate: &mut Aggregate, registry: &mut Registry) {
    for thread in &registry.threads {
        let ring = SLOTS[thread.index as usize].ring.load(Ordering::Acquire);
        if !ring.is_null() {
            // SAFETY: buffers are freed only under the registry lock, which the
            // caller holds.
            unsafe { &*ring }.drain(|entry| add_entry(aggregate, &thread.name, thread.tid, entry));
        }
    }
    for retired in registry.retired.drain(..) {
        retired
            .ring
            .drain(|entry| add_entry(aggregate, &retired.name, retired.tid, entry));
    }
}

pub(crate) fn lock_aggregate(aggregate: &Mutex<Aggregate>) -> std::sync::MutexGuard<'_, Aggregate> {
    aggregate.lock().unwrap_or_else(|e| e.into_inner())
}
