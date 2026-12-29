//! Zstandard for the pages of a block, by the reference library. This is the crate's only foreign code: Rattle proves
//! nothing about it, so `Page::holds` checks what goes in, and the page decoders take whatever comes out.

use core::ffi::{c_int, c_uint, c_void};

#[link(name = "zstd")]
unsafe extern "C" {
    fn ZSTD_compress(
        to: *mut c_void,
        room: usize,
        from: *const c_void,
        len: usize,
        level: c_int,
    ) -> usize;
    fn ZSTD_compressBound(len: usize) -> usize;
    fn ZSTD_decompress(to: *mut c_void, room: usize, from: *const c_void, len: usize) -> usize;
    fn ZSTD_isError(code: usize) -> c_uint;
}

/// `None` if there is no memory, or the library refuses the bytes.
fn filled(room: usize, run: impl FnOnce(*mut c_void, usize) -> usize) -> Option<Vec<u8>> {
    let mut to = Vec::new();
    to.try_reserve_exact(room).ok()?;
    to.resize(room, 0u8);
    let len = run(to.as_mut_ptr().cast(), to.len());
    // SAFETY: it takes any number.
    if unsafe { ZSTD_isError(len) } != 0 {
        return None;
    }
    to.truncate(len);
    Some(to)
}

pub fn compress(raw: &[u8], level: i32) -> Option<Vec<u8>> {
    // SAFETY: it takes any number. A length that is too long gives an error or 0, where compressing fails.
    let room = unsafe { ZSTD_compressBound(raw.len()) };
    if room > isize::MAX as usize {
        return None;
    }
    // SAFETY: `to` has `room` writable bytes and `raw` has `raw.len()` readable ones. They can't overlap, and the
    // library keeps neither.
    filled(room, |to, room| unsafe {
        ZSTD_compress(to, room, raw.as_ptr().cast(), raw.len(), level)
    })
}

/// Gives exactly `raw_len` bytes, which a page's footer names. However much `stored` would decompress to, it asks for no
/// more memory than that.
pub fn decompress(stored: &[u8], raw_len: u32) -> Option<Vec<u8>> {
    let room = raw_len as usize;
    // SAFETY: as in `compress`.
    let raw = filled(room, |to, room| unsafe {
        ZSTD_decompress(to, room, stored.as_ptr().cast(), stored.len())
    })?;
    (raw.len() == room).then_some(raw)
}
