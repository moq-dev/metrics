//! The I/O of `metrics_store`. The generated crate decides what is written, when, and what counts.

pub mod disk;
pub mod driver;
pub mod object_store;
pub mod zstd;
