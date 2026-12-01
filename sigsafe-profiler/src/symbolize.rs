//! Symbolization of sampled addresses, in normal context only.

use std::path::PathBuf;

/// One function at an address; an address inside inlined code yields several,
/// innermost first.
#[derive(Clone, Debug)]
pub struct Symbol {
    /// The raw (mangled) name.
    pub name: Option<Vec<u8>>,
    /// The function's start address.
    pub addr: Option<usize>,
    /// The source file, or the library for an exported symbol.
    pub filename: Option<PathBuf>,
    /// The source line.
    pub lineno: Option<u32>,
}

/// Returns the functions at `addr`, an address from
/// [`Sample::frames`][crate::Sample::frames].
///
/// Uses the debug information and symbol tables `backtrace` reads; for an
/// address it cannot name (code in a stripped shared library such as libc),
/// falls back to the library's exported symbols through `dladdr`, then to the
/// library's name.
pub fn resolve(addr: usize) -> Vec<Symbol> {
    let mut symbols = Vec::new();
    // `backtrace::resolve` takes a return address and looks up the byte before
    // it. `addr` is already exact (the interrupted instruction, or inside the
    // call instruction).
    backtrace::resolve(addr.wrapping_add(1) as *mut std::ffi::c_void, |s| {
        if s.name().is_some() {
            symbols.push(Symbol {
                name: s.name().map(|n| n.as_bytes().to_vec()),
                addr: s.addr().map(|a| a as usize),
                filename: s.filename().map(|f| f.to_owned()),
                lineno: s.lineno(),
            })
        }
    });
    if symbols.is_empty() {
        if let Some(symbol) = exported_symbol(addr) {
            symbols.push(symbol);
        }
    }
    symbols
}

/// Returns the demangled name of the innermost function at `addr`, or the
/// address in hex.
pub fn name(addr: usize) -> String {
    match resolve(addr).first().and_then(|s| s.name.clone()) {
        Some(raw) => {
            let raw = String::from_utf8_lossy(&raw).into_owned();
            format!("{:#}", backtrace::SymbolName::new(raw.as_bytes()))
        }
        None => format!("{addr:#x}"),
    }
}

/// An exported symbol at `addr`, or else the name of the library, as
/// `[libc.so.6]`, so that time in a library without symbols stays visible.
#[cfg(unix)]
fn exported_symbol(addr: usize) -> Option<Symbol> {
    // SAFETY: dladdr only reads the loader's tables; the returned strings
    // belong to loaded modules.
    unsafe {
        let mut info: libc::Dl_info = std::mem::zeroed();
        if libc::dladdr(addr as *const libc::c_void, &mut info) == 0 {
            return None;
        }
        let filename = (!info.dli_fname.is_null()).then(|| {
            PathBuf::from(
                std::ffi::CStr::from_ptr(info.dli_fname)
                    .to_string_lossy()
                    .into_owned(),
            )
        });
        let name = if info.dli_sname.is_null() {
            let file = filename.as_ref()?.file_name()?.to_string_lossy();
            format!("[{file}]").into_bytes()
        } else {
            std::ffi::CStr::from_ptr(info.dli_sname).to_bytes().to_vec()
        };
        Some(Symbol {
            name: Some(name),
            addr: Some(info.dli_saddr as usize),
            filename,
            lineno: None,
        })
    }
}

#[cfg(not(unix))]
fn exported_symbol(_addr: usize) -> Option<Symbol> {
    None
}
