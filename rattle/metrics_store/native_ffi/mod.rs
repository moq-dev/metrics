//! The I/O of `metrics_store`. The generated crate decides what is written, when, and what counts.

pub mod disk;
pub mod driver;
pub mod object_store;
/// The one binding that `metrics_block` has, with its bounds on what a page may ask for.
#[path = "../../metrics_block/ffi/zstd.rs"]
pub mod zstd;
