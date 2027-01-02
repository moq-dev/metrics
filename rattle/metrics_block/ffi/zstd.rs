//! Zstandard for the pages of a block, by the reference library. This is the crate's only foreign code: Rattle proves
//! nothing about it, so `Page::holds` checks what goes in, and the page decoders take whatever comes out.

use core::cell::RefCell;
use core::ffi::{c_int, c_uint, c_void};

#[link(name = "zstd")]
unsafe extern "C" {
    fn ZSTD_createCCtx() -> *mut c_void;
    fn ZSTD_createDCtx() -> *mut c_void;
    fn ZSTD_freeCCtx(ctx: *mut c_void) -> usize;
    fn ZSTD_freeDCtx(ctx: *mut c_void) -> usize;
    fn ZSTD_compressCCtx(
        ctx: *mut c_void,
        to: *mut c_void,
        room: usize,
        from: *const c_void,
        len: usize,
        level: c_int,
    ) -> usize;
    fn ZSTD_compressBound(len: usize) -> usize;
    fn ZSTD_getFrameContentSize(from: *const c_void, len: usize) -> u64;
    fn ZSTD_decompressDCtx(
        ctx: *mut c_void,
        to: *mut c_void,
        room: usize,
        from: *const c_void,
        len: usize,
    ) -> usize;
    fn ZSTD_isError(code: usize) -> c_uint;
}

const MAX_PAGE_BYTES: usize = 0x0400_0000;
const ZSTD_CONTENTSIZE_UNKNOWN: u64 = u64::MAX;
const ZSTD_CONTENTSIZE_ERROR: u64 = u64::MAX - 1;

// Each thread retains only the workspaces it uses. ZSTD_compressCCtx starts a fresh
// frame with the supplied level on every call, even after a library error.
struct Contexts {
    encoder: *mut c_void,
    decoder: *mut c_void,
}

impl Drop for Contexts {
    fn drop(&mut self) {
        // SAFETY: each pointer is null or exclusively owned by this thread.
        unsafe {
            ZSTD_freeCCtx(self.encoder);
            ZSTD_freeDCtx(self.decoder);
        }
    }
}

thread_local! {
    static CONTEXTS: RefCell<Contexts> = const { RefCell::new(Contexts {
        encoder: core::ptr::null_mut(), decoder: core::ptr::null_mut(),
    }) };
}

/// None on allocation failure, reentry, TLS teardown, or library error.
fn filled(
    room: usize,
    run: impl FnOnce(&mut Contexts, *mut c_void) -> Option<usize>,
) -> Option<Vec<u8>> {
    let mut to = Vec::<u8>::new();
    to.try_reserve_exact(room).ok()?;
    let len = CONTEXTS
        .try_with(|slot| {
            let mut contexts = slot.try_borrow_mut().ok()?;
            run(&mut contexts, to.as_mut_ptr().cast())
        })
        .ok()??;
    // SAFETY: it takes any number.
    if unsafe { ZSTD_isError(len) } != 0 || len > room {
        return None;
    }
    // SAFETY: both callers give zstd exactly room writable bytes. A successful
    // return initializes the reported prefix, and only that prefix is exposed.
    unsafe { to.set_len(len) };
    Some(to)
}

pub fn compress(raw: &[u8], level: i32) -> Option<Vec<u8>> {
    // SAFETY: it takes any number. A length that is too long gives an error or 0, where compressing fails.
    let room = unsafe { ZSTD_compressBound(raw.len()) };
    if room == 0 || room > isize::MAX as usize {
        return None;
    }
    // SAFETY: `to` has `room` writable bytes and `raw` has `raw.len()` readable ones. They can't overlap, and the
    // library keeps neither.
    filled(room, |ctx, to| unsafe {
        if ctx.encoder.is_null() {
            ctx.encoder = ZSTD_createCCtx();
            if ctx.encoder.is_null() {
                return None;
            }
        }
        Some(ZSTD_compressCCtx(
            ctx.encoder,
            to,
            room,
            raw.as_ptr().cast(),
            raw.len(),
            level,
        ))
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
    let raw = filled(room, |ctx, to| unsafe {
        if ctx.decoder.is_null() {
            ctx.decoder = ZSTD_createDCtx();
            if ctx.decoder.is_null() {
                return None;
            }
        }
        Some(ZSTD_decompressDCtx(
            ctx.decoder,
            to,
            room,
            stored.as_ptr().cast(),
            stored.len(),
        ))
    })?;
    (raw.len() == room).then_some(raw)
}
