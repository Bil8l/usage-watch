//! Embedded UI asset bundle decompression:
//! - Windows: LZMS via native `cabinet.dll`
//! - macOS / Linux: zlib via system `libz` (or raw uncompressed fallback)

#[cfg(windows)]
pub fn decompress_bundle(compressed: &[u8], expected_len: usize, codec: &str) -> Option<Vec<u8>> {
    if codec == "lzms" {
        crate::win32::compress::decompress_lzms(compressed, expected_len)
    } else {
        Some(compressed.to_vec())
    }
}

#[cfg(not(windows))]
pub fn decompress_bundle(compressed: &[u8], expected_len: usize, codec: &str) -> Option<Vec<u8>> {
    if codec != "zlib" {
        return Some(compressed.to_vec());
    }
    if compressed.is_empty() || expected_len == 0 {
        return Some(Vec::new());
    }
    #[link(name = "z")]
    extern "C" {
        fn uncompress(
            dest: *mut u8,
            dest_len: *mut std::ffi::c_ulong,
            source: *const u8,
            source_len: std::ffi::c_ulong,
        ) -> std::ffi::c_int;
    }
    let mut out = vec![0u8; expected_len];
    let mut dest_len = expected_len as std::ffi::c_ulong;
    let rc = unsafe {
        uncompress(
            out.as_mut_ptr(),
            &mut dest_len,
            compressed.as_ptr(),
            compressed.len() as std::ffi::c_ulong,
        )
    };
    if rc == 0 {
        out.truncate(dest_len as usize);
        Some(out)
    } else {
        None
    }
}
