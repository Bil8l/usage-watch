use std::ffi::c_void;

const COMPRESS_ALGORITHM_LZMS: u32 = 5;

#[link(name = "cabinet")]
extern "system" {
    fn CreateDecompressor(
        algorithm: u32,
        allocation_routines: *const c_void,
        decompressor_handle: *mut *mut c_void,
    ) -> i32;
    fn Decompress(
        decompressor_handle: *mut c_void,
        compressed_data: *const u8,
        compressed_data_size: usize,
        uncompressed_buffer: *mut u8,
        uncompressed_buffer_size: usize,
        uncompressed_data_size: *mut usize,
    ) -> i32;
    fn CloseDecompressor(decompressor_handle: *mut c_void) -> i32;
}

struct DecompressorGuard(*mut c_void);

impl Drop for DecompressorGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CloseDecompressor(self.0);
            }
        }
    }
}

pub fn decompress_lzms(compressed: &[u8], expected_len: usize) -> Option<Vec<u8>> {
    if compressed.is_empty() {
        return if expected_len == 0 {
            Some(Vec::new())
        } else {
            None
        };
    }

    unsafe {
        let mut handle: *mut c_void = std::ptr::null_mut();
        if CreateDecompressor(COMPRESS_ALGORITHM_LZMS, std::ptr::null(), &mut handle) == 0 {
            return None;
        }
        let _guard = DecompressorGuard(handle);

        let mut target_len = expected_len;
        if target_len == 0 {
            let mut needed: usize = 0;
            let _ = Decompress(
                handle,
                compressed.as_ptr(),
                compressed.len(),
                std::ptr::null_mut(),
                0,
                &mut needed,
            );
            if needed == 0 {
                return None;
            }
            target_len = needed;
        }

        let mut buf = vec![0u8; target_len];
        let mut out_len: usize = 0;
        let ok = Decompress(
            handle,
            compressed.as_ptr(),
            compressed.len(),
            buf.as_mut_ptr(),
            buf.len(),
            &mut out_len,
        );
        if ok != 0 {
            buf.truncate(out_len);
            return Some(buf);
        }

        // If expected_len was too small, retry with the reported required size.
        if out_len > buf.len() {
            buf.resize(out_len, 0);
            let mut written: usize = 0;
            let ok2 = Decompress(
                handle,
                compressed.as_ptr(),
                compressed.len(),
                buf.as_mut_ptr(),
                buf.len(),
                &mut written,
            );
            if ok2 != 0 {
                buf.truncate(written);
                return Some(buf);
            }
        }

        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[link(name = "cabinet")]
    extern "system" {
        fn CreateCompressor(
            algorithm: u32,
            allocation_routines: *const c_void,
            compressor_handle: *mut *mut c_void,
        ) -> i32;
        fn Compress(
            compressor_handle: *mut c_void,
            uncompressed_data: *const u8,
            uncompressed_data_size: usize,
            compressed_buffer: *mut u8,
            compressed_buffer_size: usize,
            compressed_data_size: *mut usize,
        ) -> i32;
        fn CloseCompressor(compressor_handle: *mut c_void) -> i32;
    }

    #[test]
    fn lzms_roundtrip() {
        let original: Vec<u8> = b"Usage Watch LZMS compression test payload! ".repeat(64);
        let compressed = unsafe {
            let mut h: *mut c_void = std::ptr::null_mut();
            assert_ne!(CreateCompressor(COMPRESS_ALGORITHM_LZMS, std::ptr::null(), &mut h), 0);
            let mut needed = 0usize;
            let _ = Compress(
                h,
                original.as_ptr(),
                original.len(),
                std::ptr::null_mut(),
                0,
                &mut needed,
            );
            assert!(needed > 0);
            let mut out = vec![0u8; needed];
            let mut written = 0usize;
            let ok = Compress(
                h,
                original.as_ptr(),
                original.len(),
                out.as_mut_ptr(),
                out.len(),
                &mut written,
            );
            CloseCompressor(h);
            assert_ne!(ok, 0);
            out.truncate(written);
            out
        };

        assert!(compressed.len() < original.len());
        let decompressed = decompress_lzms(&compressed, original.len()).expect("decompress exact");
        assert_eq!(decompressed, original);

        let decompressed_auto = decompress_lzms(&compressed, 0).expect("decompress auto size");
        assert_eq!(decompressed_auto, original);
    }
}
