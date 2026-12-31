//! Audited storage-edge compression seam. Rattle page invariants validate the
//! decompressed length and checksum before a page reaches a decoder.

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

fn filled(room: usize, run: impl FnOnce(*mut c_void, usize) -> usize) -> Option<Vec<u8>> {
    let mut output = Vec::new();
    output.try_reserve_exact(room).ok()?;
    output.resize(room, 0);
    let len = run(output.as_mut_ptr().cast(), room);
    if unsafe { ZSTD_isError(len) } != 0 {
        return None;
    }
    output.truncate(len);
    Some(output)
}

pub fn compress(raw: &[u8], level: i32) -> Option<Vec<u8>> {
    let room = unsafe { ZSTD_compressBound(raw.len()) };
    if room > isize::MAX as usize {
        return None;
    }
    filled(room, |to, room| unsafe {
        ZSTD_compress(to, room, raw.as_ptr().cast(), raw.len(), level)
    })
}

pub fn decompress(stored: &[u8], raw_len: u32) -> Option<Vec<u8>> {
    let room = raw_len as usize;
    if room > isize::MAX as usize {
        return None;
    }
    let output = filled(room, |to, room| unsafe {
        ZSTD_decompress(to, room, stored.as_ptr().cast(), stored.len())
    })?;
    (output.len() == room).then_some(output)
}
