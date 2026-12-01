//! How much of the CPU time spent in libc and in system calls is seen, and
//! whether those samples keep their callers.
//!
//! usage: syscall_visibility [cpu_seconds_per_phase]
//!
//! Phases, each on its own thread at 99 Hz:
//! - `compute`: a pure Rust loop (the control);
//! - `memcpy`: copies 8 MiB buffers, mostly inside libc `memcpy`;
//! - `syscall`: reads `/dev/zero` in 64 KiB chunks, mostly kernel time.
//!
//! `seen` is sampled / measured CPU; `with caller` is the share of samples
//! whose stack contains the phase's work function; `to thread start` is the
//! share that reaches the thread entry (`thread_start` of std), i.e. stacks
//! that are complete up to there.

#[cfg(target_os = "linux")]
#[expect(
    clippy::undocumented_unsafe_blocks,
    reason = "a measurement program; its unsafe calls are plain libc calls"
)]
mod supported {
    use std::io::Read;
    use std::sync::mpsc;

    const FREQUENCY: u32 = 99;

    fn thread_cpu_seconds() -> f64 {
        let mut ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
        ts.tv_sec as f64 + ts.tv_nsec as f64 / 1e9
    }

    #[inline(never)]
    fn compute_work(seconds: f64) -> f64 {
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

    #[inline(never)]
    fn memcpy_work(seconds: f64) -> f64 {
        let start = thread_cpu_seconds();
        let src = vec![7u8; 8 << 20];
        let mut dst = vec![0u8; 8 << 20];
        while thread_cpu_seconds() - start < seconds {
            dst.copy_from_slice(std::hint::black_box(&src));
            std::hint::black_box(&mut dst);
        }
        thread_cpu_seconds() - start
    }

    #[inline(never)]
    fn syscall_work(seconds: f64) -> f64 {
        let start = thread_cpu_seconds();
        let mut zero = std::fs::File::open("/dev/zero").unwrap();
        let mut buf = vec![0u8; 64 << 10];
        while thread_cpu_seconds() - start < seconds {
            zero.read_exact(&mut buf).unwrap();
            std::hint::black_box(&mut buf);
        }
        thread_cpu_seconds() - start
    }

    type Phase = (&'static str, fn(f64) -> f64, &'static str);

    const PHASES: [Phase; 3] = [
        ("compute", compute_work, "compute_work"),
        ("memcpy", memcpy_work, "memcpy_work"),
        ("syscall", syscall_work, "syscall_work"),
    ];

    pub fn main() {
        let seconds: f64 = std::env::args().nth(1).map_or(3.0, |s| s.parse().unwrap());
        let profiler = sigsafe_profiler::Profiler::start(sigsafe_profiler::Config {
            frequency: FREQUENCY,
            tag: None,
        })
        .unwrap();
        let mut cpu = Vec::new();
        for (name, work, _) in PHASES {
            let (tx, rx) = mpsc::channel();
            std::thread::Builder::new()
                .name(name.to_owned())
                .spawn(move || {
                    sigsafe_profiler::register_current_thread();
                    tx.send(work(seconds)).unwrap();
                })
                .unwrap();
            cpu.push(rx.recv().unwrap());
        }
        let report = profiler.stop();
        println!("{:?}", report.stats);
        if std::env::var("DUMP").is_ok_and(|v| v == "1") {
            for (name, _, _) in PHASES {
                if let Some(sample) = report
                    .samples
                    .iter()
                    .filter(|s| s.thread_name == name)
                    .max_by_key(|s| s.count)
                {
                    println!("--- most common {name} stack ({} samples)", sample.count);
                    for address in &sample.frames {
                        println!(
                            "  {address:#x} {}",
                            sigsafe_profiler::symbolize::name(*address)
                        );
                    }
                }
            }
        }
        println!(
            "{:<8} {:>6} {:>8} {:>6} {:>12} {:>16}",
            "phase", "cpu s", "samples", "seen", "with caller", "to thread start"
        );
        for ((name, _, function), cpu) in PHASES.iter().zip(cpu) {
            let (mut samples, mut with_caller, mut complete) = (0, 0, 0);
            for sample in report.samples.iter().filter(|s| s.thread_name == *name) {
                samples += sample.count;
                let names: Vec<String> = sample
                    .frames
                    .iter()
                    .map(|a| sigsafe_profiler::symbolize::name(*a))
                    .collect();
                if names.iter().any(|n| n.contains(function)) {
                    with_caller += sample.count;
                }
                if names.iter().any(|n| n.contains("thread_start")) {
                    complete += sample.count;
                }
            }
            let pct = |n: u64| 100.0 * n as f64 / samples.max(1) as f64;
            println!(
                "{name:<8} {cpu:>6.2} {samples:>8} {:>5.0}% {:>11.0}% {:>15.0}%",
                100.0 * samples as f64 / FREQUENCY as f64 / cpu,
                pct(with_caller),
                pct(complete)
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
