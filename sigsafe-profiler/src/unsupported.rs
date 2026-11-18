//! Platforms without an implementation: nothing can start.

use std::sync::atomic::AtomicU64;

use crate::Config;
use crate::Error;
use crate::Report;

pub(crate) const SUPPORTED: bool = false;

pub(crate) fn register_current_thread(_tag_cell: *const AtomicU64) {}

pub(crate) fn measure_table() -> Option<(usize, usize, usize)> {
    None
}

pub(crate) enum Session {}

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
