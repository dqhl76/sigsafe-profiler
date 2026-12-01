//! Sampled CPU time against measured CPU time, for the same work done by one
//! thread and by many threads at once.
//!
//! usage: sampling_accuracy [frequency] [threads] [cpu_seconds_per_phase]
//!
//! Prints the share of each phase's CPU time the profiler saw; both should be
//! close to 100%.

#[cfg(target_os = "linux")]
#[expect(
    clippy::undocumented_unsafe_blocks,
    reason = "a measurement program; its unsafe calls are plain libc calls"
)]
mod supported {
    use std::sync::mpsc;

    fn thread_cpu_seconds() -> f64 {
        let mut ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
        ts.tv_sec as f64 + ts.tv_nsec as f64 / 1e9
    }

    #[inline(never)]
    fn burn(seconds: f64) -> f64 {
        let start = thread_cpu_seconds();
        let mut x: u64 = 0;
        while thread_cpu_seconds() - start < seconds {
            for i in 0..10_000u64 {
                x = x.wrapping_mul(6364136223846793005).wrapping_add(i);
            }
            std::hint::black_box(x);
        }
        thread_cpu_seconds() - start
    }

    fn phase(name: &str, threads: usize, seconds: f64) -> f64 {
        let (tx, rx) = mpsc::channel();
        for _ in 0..threads {
            let tx = tx.clone();
            std::thread::Builder::new()
                .name(name.to_owned())
                .spawn(move || {
                    sigsafe_profiler::register_current_thread();
                    tx.send(burn(seconds)).unwrap();
                })
                .unwrap();
        }
        rx.iter().take(threads).sum()
    }

    pub fn main() {
        let args: Vec<String> = std::env::args().collect();
        let frequency: u32 = args.get(1).map_or(99, |s| s.parse().unwrap());
        let threads: usize = args.get(2).map_or_else(
            || std::thread::available_parallelism().unwrap().get(),
            |s| s.parse().unwrap(),
        );
        let total: f64 = args.get(3).map_or(4.0, |s| s.parse().unwrap());

        let profiler = sigsafe_profiler::Profiler::start(sigsafe_profiler::Config {
            frequency,
            tag: None,
        })
        .unwrap();
        let serial = phase("serial", 1, total);
        let parallel = phase("parallel", threads, total / threads as f64);
        let report = profiler.stop();

        println!(
            "frequency {frequency} Hz, parallel threads {threads}, {:?}",
            report.stats
        );
        for (name, cpu) in [("serial", serial), ("parallel", parallel)] {
            let samples: u64 = report
                .samples
                .iter()
                .filter(|s| s.thread_name == name)
                .map(|s| s.count)
                .sum();
            let sampled = samples as f64 / frequency as f64;
            println!(
                "{name:<9} cpu {cpu:6.2} s  samples {samples:6}  seen {:4.0}%",
                100.0 * sampled / cpu
            );
        }
    }
}

fn main() {
    #[cfg(target_os = "linux")]
    supported::main();
    #[cfg(not(target_os = "linux"))]
    eprintln!("this example needs Linux");
}
