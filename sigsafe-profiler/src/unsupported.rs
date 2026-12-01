//! Platforms without an implementation: nothing can start.

use std::sync::atomic::AtomicU64;

use crate::Config;
use crate::Error;
use crate::Report;

pub const SUPPORTED: bool = false;

pub fn register_current_thread(_tag_cell: *const AtomicU64) {}

pub fn measure_table() -> Option<(usize, usize, usize)> {
    None
}

pub enum Session {}

impl Session {
    pub fn start(_config: Config) -> Result<Session, Error> {
        Err(Error::Unsupported)
    }

    pub fn report(&self) -> Report {
        match *self {}
    }

    pub fn stop(self) -> Report {
        match self {}
    }
}
