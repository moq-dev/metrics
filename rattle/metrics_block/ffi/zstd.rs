//! Zstandard for the pages of a block, by the reference library. This is the crate's only foreign code: Rattle proves
//! nothing about it, so `Page::holds` checks what goes in, and the page decoders take whatever comes out.

use core::ffi::{c_int, c_uint, c_void};
use core::mem::MaybeUninit;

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
    fn ZSTD_getFrameContentSize(from: *const c_void, len: usize) -> u64;
    fn ZSTD_decompress(to: *mut c_void, room: usize, from: *const c_void, len: usize) -> usize;
    fn ZSTD_isError(code: usize) -> c_uint;
}

const MAX_PAGE_BYTES: usize = 0x0400_0000;
const ZSTD_CONTENTSIZE_UNKNOWN: u64 = u64::MAX;
const ZSTD_CONTENTSIZE_ERROR: u64 = u64::MAX - 1;

/// `None` if there is no memory, or the library refuses the bytes.
fn filled(room: usize, run: impl FnOnce(*mut c_void, usize) -> usize) -> Option<Vec<u8>> {
    // The foreign call writes exactly the prefix it reports. Keeping the vector length at zero until that report means
    // an error or a short write never exposes an uninitialized byte to Rust or to a destructor.
    let mut to = Vec::<MaybeUninit<u8>>::new();
    to.try_reserve_exact(room).ok()?;
    let ptr = to.as_mut_ptr().cast::<u8>();
    let capacity = to.capacity();
    let len = run(ptr.cast(), room);
    // SAFETY: it takes any number.
    if unsafe { ZSTD_isError(len) } != 0 {
        return None;
    }
    if len > room {
        return None;
    }
    // SAFETY: zstd initialized every byte in the reported prefix, and no byte beyond that prefix is made readable. The
    // allocation came from this vector and has the same capacity and element alignment.
    core::mem::forget(to);
    Some(unsafe { Vec::from_raw_parts(ptr, len, capacity) })
}

pub fn compress(raw: &[u8], level: i32) -> Option<Vec<u8>> {
    // SAFETY: it takes any number. A length that is too long gives an error or 0, where compressing fails.
    let room = unsafe { ZSTD_compressBound(raw.len()) };
    if room == 0 || room > isize::MAX as usize {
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
    if raw_len as usize > MAX_PAGE_BYTES || stored.is_empty() {
        return None;
    }
    let room = raw_len as usize;
    // A footer gives us the exact output size. Reject unknown, malformed, or mismatched frames before allocating.
    // SAFETY: the library reads at most the supplied slice and retains no pointer.
    let frame_len = unsafe { ZSTD_getFrameContentSize(stored.as_ptr().cast(), stored.len()) };
    if frame_len == ZSTD_CONTENTSIZE_UNKNOWN
        || frame_len == ZSTD_CONTENTSIZE_ERROR
        || frame_len != room as u64
    {
        return None;
    }
    // SAFETY: as in `compress`.
    let raw = filled(room, |to, room| unsafe {
        ZSTD_decompress(to, room, stored.as_ptr().cast(), stored.len())
    })?;
    (raw.len() == room).then_some(raw)
}
