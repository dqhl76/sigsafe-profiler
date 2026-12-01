//! A profiling session.
//!
//! Start: build the unwind table, install the signal handler, activate it,
//! give every registered thread a buffer and a timer, start the collector
//! thread. Stop: deactivate the handler, delete the timers, wait until no
//! handler runs, drain and free the buffers.

use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::sync::Mutex;
use std::thread::JoinHandle;
use std::time::Duration;
use std::time::Instant;

use crate::linux::collector::drain;
use crate::linux::collector::lock_aggregate;
use crate::linux::collector::Aggregate;
use crate::linux::collector::DRAIN_INTERVAL;
use crate::linux::registry;
use crate::linux::signal;
use crate::linux::signal::Table;
use crate::Config;
use crate::Error;
use crate::Report;
use crate::Sample;
use crate::Stats;

static RUNNING: AtomicBool = AtomicBool::new(false);
pub struct Session {
    /// Read by the signal handlers (see [`signal::activate`]); lives until no
    /// handler can run, and is freed then: nothing stays in memory between
    /// profiling runs.
    table: Option<Box<Table>>,
    unwind_rules: u64,
    unwind_table_bytes: u64,
    unwind_table_build: Duration,
    started: Instant,
    frequency: u32,
    stop: Arc<AtomicBool>,
    collector: Option<JoinHandle<()>>,
    aggregate: Arc<Mutex<Aggregate>>,
}

impl Session {
    pub fn start(config: Config) -> Result<Session, Error> {
        if RUNNING
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(Error::AlreadyRunning);
        }
        let build_started = Instant::now();
        let table = Box::new(Table::build());
        let unwind_table_build = build_started.elapsed();
        if let Err(source) = signal::install() {
            RUNNING.store(false, Ordering::Release);
            return Err(Error::Os {
                call: "sigaction",
                source,
            });
        }
        // SAFETY: the session owns `table` and frees it only after
        // `signal::wait_idle` returns, in `stop`; on the error path below,
        // `shutdown` waits before `table` is dropped.
        unsafe { signal::activate(&*table, config.tag) };

        let frequency = config.frequency.clamp(1, 10_000);
        registry::lock().start(1_000_000_000 / u64::from(frequency));

        let stop = Arc::new(AtomicBool::new(false));
        let aggregate = Arc::new(Mutex::new(Aggregate::default()));
        let collector = {
            let stop = stop.clone();
            let aggregate = aggregate.clone();
            std::thread::Builder::new()
                .name("sigsafe-collect".to_owned())
                .spawn(move || {
                    while !stop.load(Ordering::Acquire) {
                        std::thread::sleep(DRAIN_INTERVAL);
                        drain(&mut lock_aggregate(&aggregate), &mut registry::lock());
                    }
                })
                .map_err(|source| Error::Os {
                    call: "spawn collector",
                    source,
                })
        };
        let collector = match collector {
            Ok(collector) => collector,
            Err(e) => {
                Session::shutdown();
                registry::lock().free_rings();
                RUNNING.store(false, Ordering::Release);
                return Err(e);
            }
        };
        Ok(Session {
            unwind_rules: table.rule_count() as u64,
            unwind_table_bytes: table.size_bytes() as u64,
            unwind_table_build,
            table: Some(table),
            started: Instant::now(),
            frequency,
            stop,
            collector: Some(collector),
            aggregate,
        })
    }

    /// Ends sampling: after this returns, no handler touches the table or any
    /// buffer. Deleting the timers between the two steps stops new signals, so
    /// the wait ends; one already pending finds the handler deactivated.
    fn shutdown() {
        signal::deactivate();
        registry::lock().stop_timers();
        signal::wait_idle();
    }

    /// The samples collected so far; sampling continues.
    pub fn report(&self) -> Report {
        let (samples, timer_failures) = {
            let mut aggregate = lock_aggregate(&self.aggregate);
            let mut registry = registry::lock();
            drain(&mut aggregate, &mut registry);
            (aggregate.samples(), registry.timer_failures)
        };
        self.build_report(samples, timer_failures)
    }

    pub fn stop(mut self) -> Report {
        Session::shutdown();
        self.stop.store(true, Ordering::Release);
        if let Some(collector) = self.collector.take() {
            let _ = collector.join();
        }
        let (samples, timer_failures) = {
            let mut aggregate = lock_aggregate(&self.aggregate);
            let mut registry = registry::lock();
            drain(&mut aggregate, &mut registry);
            registry.free_rings();
            (aggregate.samples(), registry.timer_failures)
        };
        let report = self.build_report(samples, timer_failures);
        // No handler reads the table once `shutdown` has returned.
        drop(self.table.take());
        RUNNING.store(false, Ordering::Release);
        report
    }

    fn build_report(&self, samples: Vec<Sample>, timer_failures: u64) -> Report {
        let counters = signal::counters();
        Report {
            samples,
            stats: Stats {
                samples: counters.samples,
                skipped: counters.skipped,
                dropped: counters.dropped,
                foreign_stack: counters.foreign_stack,
                truncated: counters.truncated,
                timer_failures,
                unwind_rules: self.unwind_rules,
                unwind_table_bytes: self.unwind_table_bytes,
                unwind_table_build: self.unwind_table_build,
            },
            frequency: self.frequency,
            duration: self.started.elapsed(),
        }
    }
}

/// Builds and frees an unwind table; returns (modules, rules, bytes).
pub fn measure_table() -> Option<(usize, usize, usize)> {
    let table = Table::build();
    Some((table.module_count(), table.rule_count(), table.size_bytes()))
}
