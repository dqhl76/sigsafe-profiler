#!/usr/bin/env python3
"""Checks a release binary: nothing the signal handler can reach calls outside
this crate, except atomics helpers and the user's tag callback.

usage: check_handler_calls.py [binary ...]

Without arguments, builds the release examples in EXAMPLES and checks them.

Follows direct calls and tail calls from on_signal in `objdump -d -C` output.
Fails on a call to any function outside the allow-list, or on any indirect
call other than the tag callback.

One exception is verified rather than forbidden: the compiler gives the
`extern "C"` handler a landing pad that calls panic_cannot_unwind. It runs only
if a callee unwinds, and no callee can: the tag callback is `extern "C"`, and
this check proves that no other reachable function calls a panic entry. On
x86_64 that call goes through the GOT, so the slot is resolved through the
dynamic relocations.
"""
import json
import pathlib
import re
import subprocess
import sys

# Release examples whose signal handler is checked when no binary is given.
EXAMPLES = ("sampling_accuracy", "alt_stack_usage")
WORKSPACE = pathlib.Path(__file__).resolve().parent.parent

ALLOWED = (
    "sigsafe_profiler::linux::signal::",
    "<sigsafe_profiler::linux::signal::",
    # Atomics helpers of compiler-builtins on aarch64 (no libc, no locks).
    "__aarch64_",
)
LANDING_PAD = "core::panicking::panic_cannot_unwind"

HEADER = re.compile(r"^([0-9a-f]+) <(.+)>:$")
DIRECT = re.compile(r"^(?:call|callq|bl|jmp|jmpq|b)\s+[0-9a-f]+ <(.+?)(?:\+0x[0-9a-f]+)?>$")
INDIRECT = re.compile(r"^(?:call|callq)\s+\*|^blr\s|^br\s|^(?:jmp|jmpq)\s+\*")


def run(*command):
    return subprocess.run(
        command, check=True, capture_output=True, text=True, errors="replace"
    ).stdout


def disassemble(binary):
    """(instructions by function name, function name by address)"""
    functions, addresses, current = {}, {}, None
    for line in run("objdump", "-d", "-C", "--no-show-raw-insn", binary).splitlines():
        header = HEADER.match(line.strip())
        if header:
            current = header.group(2)
            addresses[int(header.group(1), 16)] = current
            functions.setdefault(current, [])
        elif current and ":\t" in line:
            functions[current].append(line.split(":\t", 1)[1].strip())
    return functions, addresses


def got_slots(binary):
    """The address each GOT slot holds, from the relative relocations."""
    slots = {}
    for line in run("readelf", "-rW", binary).splitlines():
        fields = line.split()
        if len(fields) >= 4 and fields[2].endswith("RELATIVE"):
            try:
                slots[int(fields[0], 16)] = int(fields[3], 16)
            except ValueError:
                pass
    return slots


def got_call_target(instruction, slots, addresses):
    """The function an x86_64 `call *off(%rip)   # slot <...>` calls, or None."""
    slot = re.search(r"#\s*([0-9a-f]+)", instruction)
    if not slot:
        return None
    return addresses.get(slots.get(int(slot.group(1), 16)))


def build_examples():
    """Builds EXAMPLES in release and returns their executables."""
    command = ["cargo", "build", "--release", "--package", "examples",
               "--message-format=json-render-diagnostics"]
    for example in EXAMPLES:
        command += ["--example", example]
    output = subprocess.run(
        command, check=True, stdout=subprocess.PIPE, text=True, cwd=WORKSPACE
    ).stdout
    executables = []
    for line in output.splitlines():
        message = json.loads(line)
        if (
            message.get("reason") == "compiler-artifact"
            and message["target"]["name"] in EXAMPLES
            and message.get("executable")
        ):
            executables.append(message["executable"])
    if len(executables) != len(EXAMPLES):
        sys.exit(f"built {executables}, expected {EXAMPLES}")
    return executables


def check(binary):
    """Prints what the handler in `binary` reaches; returns whether it passes."""
    print(f"== {binary}")
    functions, addresses = disassemble(binary)
    slots = got_slots(binary)
    roots = [name for name in functions if name.endswith("handler::on_signal")]
    if not roots:
        print("FAILED: on_signal not found (binutils older than 2.36 cannot demangle Rust names)")
        return False
    seen, stack, indirect, errors = set(), list(roots), [], []
    while stack:
        name = stack.pop()
        if name in seen:
            continue
        seen.add(name)
        if not name.startswith(ALLOWED):
            errors.append(f"calls outside the crate: {name}")
            continue
        for instruction in functions.get(name, []):
            direct = DIRECT.match(instruction)
            if direct:
                target = direct.group(1)
            elif INDIRECT.match(instruction):
                target = got_call_target(instruction, slots, addresses)
                if target is None:
                    indirect.append((name, instruction))
                    continue
            else:
                continue
            if target == name:
                continue
            if target == LANDING_PAD and name in roots:
                print(f"landing pad in {name}: {instruction}")
                continue
            stack.append(target)
    if len(indirect) > 1:
        errors.append(f"more indirect calls than the tag callback: {indirect}")
    print("reachable from the handler:")
    for name in sorted(seen):
        print(f"  {name} ({len(functions.get(name, []))} instructions)")
    print(f"indirect calls: {indirect}")
    if errors:
        print("\n".join(["FAILED:"] + errors))
        return False
    print("ok")
    return True


def main():
    binaries = sys.argv[1:] or build_examples()
    results = [check(binary) for binary in binaries]
    if not all(results):
        sys.exit(1)


main()
