//! A profiling session.
//!
//! Start: build the unwind table, install the signal handler, set
//! `ACTIVE`, give every registered thread a buffer and a timer, start the
//! collector thread. Stop: clear `ACTIVE`, delete the timers, wait until no
//! handler runs, drain and free the buffers.
//!
//! The handler stays installed after a run: a signal still pending from a
//! deleted timer then returns at once instead of terminating the process.

use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::sync::Mutex;
use std::thread::JoinHandle;
use std::time::Duration;
use std::time::Instant;

use super::collector::drain;
use super::collector::lock_aggregate;
use super::collector::Aggregate;
use super::collector::DRAIN_INTERVAL;
use super::registry;
use super::signal::handler;
use super::signal::table::Table;
use super::signal::SIGNAL;
use crate::Config;
use crate::Error;
use crate::Report;
use crate::Sample;
use crate::Stats;

static RUNNING: AtomicBool = AtomicBool::new(false);
pub(crate) struct Session {
    /// Read by the signal handlers through `handler::TABLE`; lives until no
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

fn install_handler() -> Result<(), Error> {
    // SAFETY: installs `on_signal` with a valid sigaction.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = handler::on_signal as *const () as usize;
        // SA_ONSTACK: a signal must be deliverable even when the thread is
        // about to run out of stack, so the handler runs on the alternate
        // stack that registration guarantees.
        action.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART | libc::SA_ONSTACK;
        libc::sigemptyset(&mut action.sa_mask);
        libc::sigaddset(&mut action.sa_mask, SIGNAL);
        if libc::sigaction(SIGNAL, &action, std::ptr::null_mut()) != 0 {
            return Err(Error::Os("sigaction", std::io::Error::last_os_error()));
        }
    }
    Ok(())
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
        if let Err(e) = install_handler() {
            RUNNING.store(false, Ordering::Release);
            return Err(e);
        }
        handler::reset_stats();
        // Published before `ACTIVE` is set: a handler that sees `ACTIVE` set
        // (its SeqCst load acquires the SeqCst store) also sees these.
        handler::TABLE.store(&*table as *const Table as *mut Table, Ordering::Release);
        handler::TAG.store(
            config.tag.map_or(0, |f| f as *const () as usize),
            Ordering::Release,
        );
        handler::ACTIVE.store(true, Ordering::SeqCst);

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
                .map_err(|e| Error::Os("spawn collector", e))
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

    /// Ends sampling: after this returns, no handler touches any buffer.
    ///
    /// A handler raises `IN_FLIGHT`, then reads `ACTIVE`; this clears
    /// `ACTIVE`, then reads `IN_FLIGHT`. All four accesses are `SeqCst`, so
    /// they fall into one order that both threads agree on. In it, either the
    /// handler's read comes after the clear (the handler does nothing), or its
    /// raise comes before the read below (the loop waits until it lowers
    /// `IN_FLIGHT` again). With weaker orderings each side could miss the
    /// other's store. Deleting the timers stops new signals; one already
    /// pending finds `ACTIVE` cleared.
    fn shutdown() {
        handler::ACTIVE.store(false, Ordering::SeqCst);
        registry::lock().stop_timers();
        while handler::IN_FLIGHT.load(Ordering::SeqCst) != 0 {
            std::thread::yield_now();
        }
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
        handler::TAG.store(0, Ordering::Release);
        // No handler reads the table once `shutdown` has returned; a signal
        // still pending finds ACTIVE cleared.
        handler::TABLE.store(std::ptr::null_mut(), Ordering::Release);
        drop(self.table.take());
        RUNNING.store(false, Ordering::Release);
        report
    }

    fn build_report(&self, samples: Vec<Sample>, timer_failures: u64) -> Report {
        Report {
            samples,
            stats: Stats {
                samples: handler::SAMPLES.load(Ordering::Relaxed),
                skipped: handler::SKIPPED.load(Ordering::Relaxed),
                dropped: handler::DROPPED.load(Ordering::Relaxed),
                foreign_stack: handler::FOREIGN_STACK.load(Ordering::Relaxed),
                truncated: handler::TRUNCATED.load(Ordering::Relaxed),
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
pub(crate) fn measure_table() -> Option<(usize, usize, usize)> {
    let table = Table::build();
    Some((table.module_count(), table.rule_count(), table.size_bytes()))
}
