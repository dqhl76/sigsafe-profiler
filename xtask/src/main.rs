use std::path::Path;
use std::process;

use clap::Parser;
use clap::Subcommand;

const PACKAGE_NAME: &str = "sigsafe-profiler";

/// Targets that lint and doc always cover besides the host: the sampler only
/// compiles for them, and each has its own half of `signal/arch.rs`.
const LINUX_TARGETS: &[&str] = &["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"];

/// Release examples whose signal handler `check-calls` inspects.
const CHECK_CALLS_EXAMPLES: &[&str] = &["sampling_accuracy", "alt_stack_usage"];

#[derive(Parser)]
struct Command {
    #[command(subcommand)]
    sub: SubCommand,
}

impl Command {
    fn run(self) {
        match self.sub {
            SubCommand::CheckCalls(cmd) => cmd.run(),
            SubCommand::Lint(cmd) => cmd.run(),
            SubCommand::Test(cmd) => cmd.run(),
        }
    }
}

#[derive(Subcommand)]
enum SubCommand {
    #[command(about = "Check what the signal handler calls in release binaries (Linux only).")]
    CheckCalls(CommandCheckCalls),
    #[command(about = "Run workspace quality checks.")]
    Lint(CommandLint),
    #[command(about = "Run workspace tests, and the fault injection example on Linux.")]
    Test(CommandTest),
}

#[derive(Parser)]
struct CommandCheckCalls;

impl CommandCheckCalls {
    fn run(self) {
        let mut cmd = cargo();
        cmd.args(["build", "--release", "--package", "examples"]);
        for example in CHECK_CALLS_EXAMPLES {
            cmd.args(["--example", example]);
        }
        run_command(cmd);
        for example in CHECK_CALLS_EXAMPLES {
            let mut cmd = find_command("python3");
            cmd.arg("scripts/check_handler_calls.py");
            cmd.arg(format!("target/release/examples/{example}"));
            run_command(cmd);
        }
    }
}

#[derive(Parser)]
struct CommandTest {
    #[arg(long, help = "Run tests serially and do not capture output.")]
    no_capture: bool,
}

impl CommandTest {
    fn run(self) {
        // Release only: the handler is meant to run optimized; at opt-level 0
        // it nearly fills the alternate stack space reserved for it.
        let mut cmd = cargo();
        cmd.args(["test", "--workspace", "--release"]);
        if self.no_capture {
            cmd.args(["--", "--nocapture", "--test-threads=1"]);
        }
        run_command(cmd);

        // The only example that asserts; the others print measurements.
        if cfg!(target_os = "linux") {
            let mut cmd = cargo();
            cmd.args([
                "run",
                "--release",
                "--package",
                "examples",
                "--example",
                "hostile_stacks",
            ]);
            run_command(cmd);
        }
    }
}

#[derive(Parser)]
#[command(name = "lint")]
struct CommandLint {
    #[arg(long, help = "Automatically apply lint and formatting suggestions.")]
    fix: bool,
}

impl CommandLint {
    fn run(self) {
        for target in targets() {
            run_command(make_clippy_cmd(target, self.fix));
        }
        run_command(make_format_cmd(self.fix));
        run_command(make_taplo_cmd(self.fix));
        run_command(make_typos_cmd());
        for target in targets() {
            run_command(make_doc_cmd(target));
        }
    }
}

/// The host (`None`) and the Linux targets it is not.
fn targets() -> Vec<Option<&'static str>> {
    let host_is_linux_gnu = cfg!(all(target_os = "linux", target_env = "gnu"));
    let mut targets = vec![None];
    for target in LINUX_TARGETS {
        let is_host = host_is_linux_gnu && target.starts_with(std::env::consts::ARCH);
        if !is_host {
            targets.push(Some(*target));
        }
    }
    targets
}

fn find_command(command: &str) -> process::Command {
    match which::which(command) {
        Ok(executable) => {
            let mut cmd = process::Command::new(executable);
            cmd.current_dir(Path::new(env!("CARGO_WORKSPACE_DIR")));
            cmd
        }
        Err(err) => panic!("{command} not found: {err}"),
    }
}

fn ensure_installed(binary: &str, crate_name: &str) {
    if which::which(binary).is_err() {
        let mut cmd = cargo();
        cmd.args(["install", crate_name]);
        run_command(cmd);
    }
}

fn cargo() -> process::Command {
    find_command("cargo")
}

fn run_command(mut cmd: process::Command) {
    println!("{cmd:?}");
    let status = cmd.status().expect("failed to execute process");
    assert!(status.success(), "command failed: {status}");
}

fn add_target(cmd: &mut process::Command, target: Option<&str>) {
    if let Some(target) = target {
        cmd.args(["--target", target]);
    }
}

fn make_format_cmd(fix: bool) -> process::Command {
    let mut cmd = cargo();
    cmd.args(["+nightly", "fmt", "--all"]);
    if !fix {
        cmd.args(["--", "--check"]);
    }
    cmd
}

fn make_clippy_cmd(target: Option<&str>, fix: bool) -> process::Command {
    let mut cmd = cargo();
    cmd.args([
        "+nightly",
        "clippy",
        "--workspace",
        "--all-targets",
        "--all-features",
    ]);
    add_target(&mut cmd, target);
    if fix {
        cmd.args(["--allow-staged", "--allow-dirty", "--fix"]);
    } else {
        cmd.args(["--", "-D", "warnings"]);
    }
    cmd
}

fn make_typos_cmd() -> process::Command {
    ensure_installed("typos", "typos-cli");
    find_command("typos")
}

fn make_taplo_cmd(fix: bool) -> process::Command {
    ensure_installed("taplo", "taplo-cli");
    let mut cmd = find_command("taplo");
    if fix {
        cmd.arg("format");
    } else {
        cmd.args(["format", "--check"]);
    }
    cmd
}

fn make_doc_cmd(target: Option<&str>) -> process::Command {
    let mut cmd = cargo();
    cmd.env("RUSTDOCFLAGS", "-D warnings");
    cmd.args([
        "doc",
        "--package",
        PACKAGE_NAME,
        "--all-features",
        "--no-deps",
    ]);
    add_target(&mut cmd, target);
    cmd
}

fn main() {
    Command::parse().run();
}
