#[inline(never)]
fn marker_function() {
    std::hint::black_box(());
}

/// An address at the very start of a function belongs to that function.
#[test]
fn test_function_start_resolves_to_the_function() {
    let address = marker_function as *const () as usize;
    let name = sigsafe_profiler::symbolize::name(address);
    assert!(name.contains("marker_function"), "{address:#x} is {name}");
}
