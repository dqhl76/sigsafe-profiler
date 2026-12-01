//! Is CPU time booked to the function that spent it?
//!
//! usage: attribution [seconds]
//!
//! One thread alternates short bursts of `short_bursts` with sleeps, and long
//! bursts of `long_bursts`. Both measure their own CPU time. A sampler that books
//! earlier CPU time to whatever runs later would under-report `short_bursts` and
//! over-report `long_bursts`.

#[cfg(target_os = "linux")]
#[expect(
    clippy::undocumented_unsafe_blocks,
    reason = "a measurement program; its unsafe calls are plain libc calls"
)]
mod supported {
    use std::time::Duration;
    use std::time::Instant;

    fn thread_cpu_seconds() -> f64 {
        let mut ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
        ts.tv_sec as f64 + ts.tv_nsec as f64 / 1e9
    }

    /// Spins with a multiplier of its own, so that the two functions below keep
    /// different code and the compiler cannot fold them into one.
    #[inline(always)]
    fn spin(seconds: f64, multiplier: u64) -> f64 {
        let start = thread_cpu_seconds();
        let mut x: u64 = 0;
        while thread_cpu_seconds() - start < seconds {
            for i in 0..1_000u64 {
                x = x.wrapping_mul(multiplier).wrapping_add(i);
            }
            std::hint::black_box(x);
        }
        thread_cpu_seconds() - start
    }

    #[inline(never)]
    fn short_bursts(seconds: f64) -> f64 {
        std::hint::black_box(spin(seconds, 6364136223846793005))
    }

    #[inline(never)]
    fn long_bursts(seconds: f64) -> f64 {
        std::hint::black_box(spin(seconds, 1099511628211))
    }

    fn run(
        name: &str,
        short_s: f64,
        sleep_ms: u64,
        shorts_per_long: u32,
        long_s: f64,
        seconds: u64,
    ) {
        let profiler = sigsafe_profiler::Profiler::start(Default::default()).unwrap();
        let (short_cpu, long_cpu) = std::thread::spawn(move || {
            sigsafe_profiler::register_current_thread();
            let deadline = Instant::now() + Duration::from_secs(seconds);
            let (mut short_cpu, mut long_cpu) = (0.0, 0.0);
            while Instant::now() < deadline {
                for _ in 0..shorts_per_long {
                    short_cpu += short_bursts(short_s);
                    std::thread::sleep(Duration::from_millis(sleep_ms));
                }
                long_cpu += long_bursts(long_s);
            }
            (short_cpu, long_cpu)
        })
        .join()
        .unwrap();
        let report = profiler.stop();
        let (mut short_samples, mut long_samples) = (0u64, 0u64);
        for sample in &report.samples {
            let names: Vec<String> = sample
                .frames
                .iter()
                .map(|a| sigsafe_profiler::symbolize::name(*a))
                .collect();
            if names.iter().any(|n| n.contains("short_bursts")) {
                short_samples += sample.count;
            } else if names.iter().any(|n| n.contains("long_bursts")) {
                long_samples += sample.count;
            }
        }
        let f = f64::from(report.frequency);
        let pct = |a: f64, b: f64| 100.0 * a / (a + b).max(1e-9);
        println!(
            "{name:<22} measured short {:5.2} s long {:5.2} s ({:4.1}% short) | sampled short {:5.2} s long {:5.2} s ({:4.1}% short)",
            short_cpu,
            long_cpu,
            pct(short_cpu, long_cpu),
            short_samples as f64 / f,
            long_samples as f64 / f,
            pct(short_samples as f64, long_samples as f64),
        );
    }

    pub fn main() {
        let seconds: u64 = std::env::args().nth(1).map_or(8, |s| s.parse().unwrap());
        println!("{} {}", std::env::consts::OS, std::env::consts::ARCH);
        run("2ms/20ms + 200ms", 0.002, 20, 5, 0.2, seconds);
        run("5ms/5ms + 20ms", 0.005, 5, 10, 0.02, seconds);
        run("500us/1ms + 50ms", 0.0005, 1, 40, 0.05, seconds);
    }
}

fn main() {
    #[cfg(target_os = "linux")]
    supported::main();
    #[cfg(not(target_os = "linux"))]
    eprintln!("this example needs Linux");
}
