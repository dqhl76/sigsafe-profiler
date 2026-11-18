//! What building the unwind table costs: time, rules, memory.
//!
//! usage: table_cost [shared_library ...]
//!
//! Loads the given libraries first, so a large one can stand in for a large
//! program.

#![allow(clippy::undocumented_unsafe_blocks)]

#[cfg(target_os = "linux")]
mod linux_only {
    use std::ffi::CString;
    use std::time::Instant;

    fn rss_kib() -> u64 {
        let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
        status
            .lines()
            .find(|l| l.starts_with("VmRSS:"))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    }

    fn peak_kib() -> u64 {
        let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
        status
            .lines()
            .find(|l| l.starts_with("VmHWM:"))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    }

    pub fn main() {
        for path in std::env::args().skip(1) {
            let c_path = CString::new(path.clone()).unwrap();
            // SAFETY: loads a library; RTLD_LAZY avoids resolving its symbols.
            let handle =
                unsafe { libc::dlopen(c_path.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
            if handle.is_null() {
                // SAFETY: dlopen just failed, so dlerror returns a message.
                let error = unsafe { std::ffi::CStr::from_ptr(libc::dlerror()) };
                panic!("cannot load {path}: {error:?}");
            }
            println!("loaded {path}");
        }
        let before = rss_kib();
        let started = Instant::now();
        let size = sigsafe_profiler::measure_unwind_table();
        println!(
        "build: {:?}, (modules, rules, bytes) = {size:?}; RSS {} MiB before, {} MiB after, peak {} MiB",
        started.elapsed(),
        before / 1024,
        rss_kib() / 1024,
        peak_kib() / 1024
    );
    }
}

fn main() {
    #[cfg(target_os = "linux")]
    linux_only::main();
    #[cfg(not(target_os = "linux"))]
    eprintln!("this example needs Linux");
}
