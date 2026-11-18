//! On platforms without support everything stays harmless.

#![cfg(not(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]

use sigsafe_profiler::is_supported;
use sigsafe_profiler::register_current_thread;
use sigsafe_profiler::Config;
use sigsafe_profiler::Error;
use sigsafe_profiler::Profiler;

#[test]
fn test_start_reports_unsupported() {
    assert!(!is_supported());
    register_current_thread();
    assert!(sigsafe_profiler::measure_unwind_table().is_none());
    assert!(matches!(
        Profiler::start(Config::default()),
        Err(Error::Unsupported)
    ));
}
