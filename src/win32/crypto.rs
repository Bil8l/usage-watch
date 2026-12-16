use std::ffi::c_void;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::OnceLock;

const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
const BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO_VERSION: u32 = 1;
const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x0000_0001;
const CRED_TYPE_GENERIC: u32 = 1;

// UTF-16LE null-terminated CNG identifiers
const ALG_SHA256: &[u16] = &[
    b'S' as u16, b'H' as u16, b'A' as u16, b'2' as u16, b'5' as u16, b'6' as u16, 0,
];
const ALG_AES: &[u16] = &[b'A' as u16, b'E' as u16, b'S' as u16, 0];
const PROP_OBJECT_LENGTH: &[u16] = &[
    b'O' as u16, b'b' as u16, b'j' as u16, b'e' as u16, b'c' as u16, b't' as u16, b'L' as u16,
    b'e' as u16, b'n' as u16, b'g' as u16, b't' as u16, b'h' as u16, 0,
];
const PROP_CHAINING_MODE: &[u16] = &[
    b'C' as u16, b'h' as u16, b'a' as u16, b'i' as u16, b'n' as u16, b'i' as u16, b'n' as u16,
    b'g' as u16, b'M' as u16, b'o' as u16, b'd' as u16, b'e' as u16, 0,
];
const CHAIN_MODE_GCM: &[u16] = &[
    b'C' as u16, b'h' as u16, b'a' as u16, b'i' as u16, b'n' as u16, b'i' as u16, b'n' as u16,
    b'g' as u16, b'M' as u16, b'o' as u16, b'd' as u16, b'e' as u16, b'G' as u16, b'C' as u16,
    b'M' as u16, 0,
];

#[repr(C)]
struct DataBlob {
    cb_data: u32,
    pb_data: *mut u8,
}

#[repr(C)]
struct BcryptAuthenticatedCipherModeInfo {
    cb_size: u32,
    dw_info_version: u32,
    pb_nonce: *mut u8,
    cb_nonce: u32,
    pb_auth_data: *mut u8,
    cb_auth_data: u32,
    pb_tag: *mut u8,
    cb_tag: u32,
    pb_mac_context: *mut u8,
    cb_mac_context: u32,
    cb_aad: u32,
    cb_data: u64,
    dw_flags: u32,
}

#[link(name = "bcrypt")]
extern "system" {
    fn BCryptOpenAlgorithmProvider(
        ph_algorithm: *mut *mut c_void,
        psz_alg_id: *const u16,
        psz_implementation: *const u16,
        dw_flags: u32,
    ) -> i32;
    fn BCryptCloseAlgorithmProvider(h_algorithm: *mut c_void, dw_flags: u32) -> i32;
    fn BCryptGetProperty(
        h_object: *mut c_void,
        psz_property: *const u16,
        pb_output: *mut u8,
        cb_output: u32,
        pcb_result: *mut u32,
        dw_flags: u32,
    ) -> i32;
    fn BCryptSetProperty(
        h_object: *mut c_void,
        psz_property: *const u16,
        pb_input: *mut u8,
        cb_input: u32,
        dw_flags: u32,
    ) -> i32;
    fn BCryptCreateHash(
        h_algorithm: *mut c_void,
        ph_hash: *mut *mut c_void,
        pb_hash_object: *mut u8,
        cb_hash_object: u32,
        pb_secret: *mut u8,
        cb_secret: u32,
        dw_flags: u32,
    ) -> i32;
    fn BCryptHashData(
        h_hash: *mut c_void,
        pb_input: *mut u8,
        cb_input: u32,
        dw_flags: u32,
    ) -> i32;
    fn BCryptFinishHash(
        h_hash: *mut c_void,
        pb_output: *mut u8,
        cb_output: u32,
        dw_flags: u32,
    ) -> i32;
    fn BCryptDestroyHash(h_hash: *mut c_void) -> i32;
    fn BCryptGenRandom(
        h_algorithm: *mut c_void,
        pb_buffer: *mut u8,
        cb_buffer: u32,
        dw_flags: u32,
    ) -> i32;
    fn BCryptGenerateSymmetricKey(
        h_algorithm: *mut c_void,
        ph_key: *mut *mut c_void,
        pb_key_object: *mut u8,
        cb_key_object: u32,
        pb_secret: *mut u8,
        cb_secret: u32,
        dw_flags: u32,
    ) -> i32;
    fn BCryptDestroyKey(h_key: *mut c_void) -> i32;
    fn BCryptDecrypt(
        h_key: *mut c_void,
        pb_input: *mut u8,
        cb_input: u32,
        p_padding_info: *mut c_void,
        pb_iv: *mut u8,
        cb_iv: u32,
        pb_output: *mut u8,
        cb_output: u32,
        pcb_result: *mut u32,
        dw_flags: u32,
    ) -> i32;
}

#[link(name = "crypt32")]
extern "system" {
    fn CryptProtectData(
        p_data_in: *const DataBlob,
        sz_data_descr: *const u16,
        p_optional_entropy: *const DataBlob,
        pv_reserved: *mut c_void,
        p_prompt_struct: *mut c_void,
        dw_flags: u32,
        p_data_out: *mut DataBlob,
    ) -> i32;
    fn CryptUnprotectData(
        p_data_in: *const DataBlob,
        ppsz_data_descr: *mut *mut u16,
        p_optional_entropy: *const DataBlob,
        pv_reserved: *mut c_void,
        p_prompt_struct: *mut c_void,
        dw_flags: u32,
        p_data_out: *mut DataBlob,
    ) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn LocalFree(h_mem: *mut c_void) -> *mut c_void;
}

#[repr(C)]
struct FileTime {
    dw_low_date_time: u32,
    dw_high_date_time: u32,
}

#[repr(C)]
struct CredentialW {
    flags: u32,
    cred_type: u32,
    target_name: *mut u16,
    comment: *mut u16,
    last_written: FileTime,
    credential_blob_size: u32,
    credential_blob: *mut u8,
    persist: u32,
    attribute_count: u32,
    attributes: *mut c_void,
    target_alias: *mut u16,
    user_name: *mut u16,
}

#[link(name = "advapi32")]
extern "system" {
    fn CredReadW(
        target_name: *const u16,
        cred_type: u32,
        flags: u32,
        credential: *mut *mut CredentialW,
    ) -> i32;
    fn CredFree(buffer: *mut c_void);
}

#[inline]
fn nt_success(status: i32) -> bool {
    status >= 0
}

struct AlgGuard(*mut c_void);

impl Drop for AlgGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                BCryptCloseAlgorithmProvider(self.0, 0);
            }
        }
    }
}

struct KeyGuard(*mut c_void);

impl Drop for KeyGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                BCryptDestroyKey(self.0);
            }
        }
    }
}

fn query_object_length(h_alg: *mut c_void) -> Option<usize> {
    let mut obj_len: u32 = 0;
    let mut cb_result: u32 = 0;
    let st = unsafe {
        BCryptGetProperty(
            h_alg,
            PROP_OBJECT_LENGTH.as_ptr(),
            &mut obj_len as *mut u32 as *mut u8,
            std::mem::size_of::<u32>() as u32,
            &mut cb_result,
            0,
        )
    };
    if nt_success(st) && obj_len > 0 {
        Some(obj_len as usize)
    } else {
        None
    }
}

fn bytes_to_hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

struct CachedSha256Alg {
    h_alg: *mut c_void,
    obj_len: usize,
}

// Windows CNG algorithm handles are thread-safe for concurrent BCryptCreateHash calls.
unsafe impl Send for CachedSha256Alg {}
unsafe impl Sync for CachedSha256Alg {}

static SHA256_ALG: OnceLock<Option<CachedSha256Alg>> = OnceLock::new();

fn cached_sha256_alg() -> Option<&'static CachedSha256Alg> {
    SHA256_ALG
        .get_or_init(|| unsafe {
            let mut h_alg: *mut c_void = std::ptr::null_mut();
            if !nt_success(BCryptOpenAlgorithmProvider(
                &mut h_alg,
                ALG_SHA256.as_ptr(),
                std::ptr::null(),
                0,
            )) {
                return None;
            }
            let Some(obj_len) = query_object_length(h_alg) else {
                BCryptCloseAlgorithmProvider(h_alg, 0);
                return None;
            };
            Some(CachedSha256Alg { h_alg, obj_len })
        })
        .as_ref()
}

pub struct Sha256Hasher {
    h_hash: *mut c_void,
    _hash_obj: Box<[u8]>,
    failed: bool,
}

unsafe impl Send for Sha256Hasher {}

impl Sha256Hasher {
    pub fn new() -> Option<Self> {
        let alg = cached_sha256_alg()?;
        unsafe {
            let mut hash_obj = vec![0u8; alg.obj_len].into_boxed_slice();
            let mut h_hash: *mut c_void = std::ptr::null_mut();
            if !nt_success(BCryptCreateHash(
                alg.h_alg,
                &mut h_hash,
                hash_obj.as_mut_ptr(),
                hash_obj.len() as u32,
                std::ptr::null_mut(),
                0,
                0,
            )) {
                return None;
            }
            Some(Self {
                h_hash,
                _hash_obj: hash_obj,
                failed: false,
            })
        }
    }

    pub fn update(&mut self, data: &[u8]) {
        if self.failed || data.is_empty() {
            return;
        }
        let mut offset = 0usize;
        while offset < data.len() {
            let chunk = (data.len() - offset).min(u32::MAX as usize);
            let st = unsafe {
                BCryptHashData(
                    self.h_hash,
                    data.as_ptr().add(offset) as *mut u8,
                    chunk as u32,
                    0,
                )
            };
            if !nt_success(st) {
                self.failed = true;
                return;
            }
            offset += chunk;
        }
    }

    fn finish_bytes(self) -> [u8; 32] {
        let mut digest = [0u8; 32];
        if !self.failed {
            let st = unsafe {
                BCryptFinishHash(
                    self.h_hash,
                    digest.as_mut_ptr(),
                    digest.len() as u32,
                    0,
                )
            };
            if !nt_success(st) {
                digest = [0u8; 32];
            }
        }
        digest
    }

    pub fn finish(self) -> String {
        let digest = self.finish_bytes();
        bytes_to_hex_lower(&digest)
    }
}

impl Drop for Sha256Hasher {
    fn drop(&mut self) {
        unsafe {
            if !self.h_hash.is_null() {
                BCryptDestroyHash(self.h_hash);
                self.h_hash = std::ptr::null_mut();
            }
        }
    }
}

/// Reads a Windows Generic Credential blob directly via `advapi32!CredReadW` (<0.2ms, zero subprocesses).
pub fn read_windows_generic_credential(target: &str) -> Option<Vec<u8>> {
    if target.is_empty() {
        return None;
    }
    let target_w: Vec<u16> = target.encode_utf16().chain(std::iter::once(0)).collect();
    let mut cred_ptr: *mut CredentialW = std::ptr::null_mut();
    let ok = unsafe { CredReadW(target_w.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred_ptr) };
    if ok == 0 || cred_ptr.is_null() {
        return None;
    }
    let result = unsafe {
        let cred = &*cred_ptr;
        if cred.credential_blob.is_null() || cred.credential_blob_size == 0 {
            Vec::new()
        } else {
            std::slice::from_raw_parts(cred.credential_blob, cred.credential_blob_size as usize)
                .to_vec()
        }
    };
    unsafe {
        CredFree(cred_ptr as *mut c_void);
    }
    Some(result)
}

/// Reads a Windows Generic Credential as a UTF-8 string (also handling UTF-16LE blobs written by Windows tools).
pub fn read_windows_generic_credential_str(target: &str) -> Option<String> {
    let bytes = read_windows_generic_credential(target)?;
    if bytes.is_empty() {
        return None;
    }
    if bytes.len() >= 4 && bytes.len() % 2 == 0 {
        let odd_zeros = bytes.iter().skip(1).step_by(2).filter(|&&b| b == 0).count();
        let pairs = bytes.len() / 2;
        if odd_zeros * 2 >= pairs {
            let u16s: Vec<u16> = bytes
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            let s = String::from_utf16_lossy(&u16s);
            let trimmed = s.trim_end_matches('\0');
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    let s = String::from_utf8(bytes).ok()?;
    let trimmed = s.trim_end_matches('\0');
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

pub fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    match Sha256Hasher::new() {
        Some(mut h) => {
            h.update(data);
            h.finish_bytes()
        }
        None => [0u8; 32],
    }
}

pub fn sha256_hex(data: &[u8]) -> String {
    bytes_to_hex_lower(&sha256_bytes(data))
}

pub fn sha256_file_hex(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let mut hasher = Sha256Hasher::new()?;
    let mut buf = [0u8; 65536];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    if hasher.failed {
        return None;
    }
    Some(hasher.finish())
}

pub fn random_bytes(len: usize) -> Vec<u8> {
    if len == 0 {
        return Vec::new();
    }
    let mut buf = vec![0u8; len];
    let mut offset = 0usize;
    while offset < len {
        let chunk = (len - offset).min(u32::MAX as usize);
        let st = unsafe {
            BCryptGenRandom(
                std::ptr::null_mut(),
                buf.as_mut_ptr().add(offset),
                chunk as u32,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        if !nt_success(st) {
            break;
        }
        offset += chunk;
    }
    buf
}

pub fn random_uuid_v4() -> String {
    let mut b = random_bytes(16);
    if b.len() < 16 {
        b.resize(16, 0);
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3],
        b[4], b[5],
        b[6], b[7],
        b[8], b[9],
        b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

pub fn dpapi_protect(plaintext: &[u8]) -> Option<Vec<u8>> {
    if plaintext.len() > u32::MAX as usize {
        return None;
    }
    let in_blob = DataBlob {
        cb_data: plaintext.len() as u32,
        pb_data: plaintext.as_ptr() as *mut u8,
    };
    let mut out_blob = DataBlob {
        cb_data: 0,
        pb_data: std::ptr::null_mut(),
    };
    let ok = unsafe {
        CryptProtectData(
            &in_blob,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    if ok == 0 {
        return None;
    }
    let res = if out_blob.pb_data.is_null() || out_blob.cb_data == 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(out_blob.pb_data, out_blob.cb_data as usize).to_vec() }
    };
    if !out_blob.pb_data.is_null() {
        unsafe {
            LocalFree(out_blob.pb_data as *mut c_void);
        }
    }
    Some(res)
}

pub fn dpapi_unprotect(ciphertext: &[u8]) -> Option<Vec<u8>> {
    if ciphertext.is_empty() || ciphertext.len() > u32::MAX as usize {
        return None;
    }
    let in_blob = DataBlob {
        cb_data: ciphertext.len() as u32,
        pb_data: ciphertext.as_ptr() as *mut u8,
    };
    let mut out_blob = DataBlob {
        cb_data: 0,
        pb_data: std::ptr::null_mut(),
    };
    let ok = unsafe {
        CryptUnprotectData(
            &in_blob,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    if ok == 0 {
        return None;
    }
    let res = if out_blob.pb_data.is_null() || out_blob.cb_data == 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(out_blob.pb_data, out_blob.cb_data as usize).to_vec() }
    };
    if !out_blob.pb_data.is_null() {
        unsafe {
            LocalFree(out_blob.pb_data as *mut c_void);
        }
    }
    Some(res)
}

pub fn aes_256_gcm_decrypt(
    key: &[u8],
    iv: &[u8],
    ciphertext: &[u8],
    tag: &[u8],
) -> Option<Vec<u8>> {
    if key.len() != 32 || iv.is_empty() || tag.is_empty() {
        return None;
    }
    if ciphertext.len() > u32::MAX as usize
        || iv.len() > u32::MAX as usize
        || tag.len() > u32::MAX as usize
    {
        return None;
    }

    unsafe {
        let mut h_alg: *mut c_void = std::ptr::null_mut();
        if !nt_success(BCryptOpenAlgorithmProvider(
            &mut h_alg,
            ALG_AES.as_ptr(),
            std::ptr::null(),
            0,
        )) {
            return None;
        }
        let _alg_guard = AlgGuard(h_alg);

        let st_mode = BCryptSetProperty(
            h_alg,
            PROP_CHAINING_MODE.as_ptr(),
            CHAIN_MODE_GCM.as_ptr() as *mut u8,
            std::mem::size_of_val(CHAIN_MODE_GCM) as u32,
            0,
        );
        if !nt_success(st_mode) {
            return None;
        }

        let key_obj_len = query_object_length(h_alg)?;
        let mut key_obj = vec![0u8; key_obj_len];
        let mut h_key: *mut c_void = std::ptr::null_mut();
        let st_key = BCryptGenerateSymmetricKey(
            h_alg,
            &mut h_key,
            key_obj.as_mut_ptr(),
            key_obj.len() as u32,
            key.as_ptr() as *mut u8,
            key.len() as u32,
            0,
        );
        if !nt_success(st_key) {
            return None;
        }
        let _key_guard = KeyGuard(h_key);

        let mut iv_buf = iv.to_vec();
        let mut tag_buf = tag.to_vec();
        let mut auth_info = BcryptAuthenticatedCipherModeInfo {
            cb_size: std::mem::size_of::<BcryptAuthenticatedCipherModeInfo>() as u32,
            dw_info_version: BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO_VERSION,
            pb_nonce: iv_buf.as_mut_ptr(),
            cb_nonce: iv_buf.len() as u32,
            pb_auth_data: std::ptr::null_mut(),
            cb_auth_data: 0,
            pb_tag: tag_buf.as_mut_ptr(),
            cb_tag: tag_buf.len() as u32,
            pb_mac_context: std::ptr::null_mut(),
            cb_mac_context: 0,
            cb_aad: 0,
            cb_data: 0,
            dw_flags: 0,
        };

        let mut plaintext = vec![0u8; ciphertext.len()];
        let mut out_len: u32 = 0;
        let in_ptr = if ciphertext.is_empty() {
            std::ptr::null_mut()
        } else {
            ciphertext.as_ptr() as *mut u8
        };
        let out_ptr = if plaintext.is_empty() {
            std::ptr::null_mut()
        } else {
            plaintext.as_mut_ptr()
        };

        let st_dec = BCryptDecrypt(
            h_key,
            in_ptr,
            ciphertext.len() as u32,
            &mut auth_info as *mut BcryptAuthenticatedCipherModeInfo as *mut c_void,
            std::ptr::null_mut(),
            0,
            out_ptr,
            plaintext.len() as u32,
            &mut out_len,
            0,
        );
        if !nt_success(st_dec) {
            return None;
        }
        plaintext.truncate(out_len as usize);
        Some(plaintext)
    }
}

pub fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(((data.len() + 2) / 3) * 4);
    let mut i = 0;
    while i + 3 <= data.len() {
        let n = ((data[i] as u32) << 16) | ((data[i + 1] as u32) << 8) | (data[i + 2] as u32);
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        out.push(TABLE[(n & 0x3f) as usize] as char);
        i += 3;
    }
    let rem = data.len() - i;
    if rem == 1 {
        let n = (data[i] as u32) << 16;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push('=');
        out.push('=');
    } else if rem == 2 {
        let n = ((data[i] as u32) << 16) | ((data[i + 1] as u32) << 8);
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        out.push('=');
    }
    out
}

fn decode_b64_impl(input: &str, url_safe: bool) -> Option<Vec<u8>> {
    let mut vals: Vec<u8> = Vec::with_capacity(input.len());
    let mut seen_pad = false;
    let mut pad_count = 0usize;

    for b in input.bytes() {
        if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
            continue;
        }
        if b == b'=' {
            seen_pad = true;
            pad_count += 1;
            continue;
        }
        if seen_pad {
            return None;
        }
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' if !url_safe => 62,
            b'/' if !url_safe => 63,
            b'-' | b'+' if url_safe => 62,
            b'_' | b'/' if url_safe => 63,
            _ => return None,
        };
        vals.push(v);
    }

    if pad_count > 2 {
        return None;
    }
    let rem = vals.len() % 4;
    if rem == 1 {
        return None;
    }
    if pad_count > 0 && (vals.len() + pad_count) % 4 != 0 {
        return None;
    }

    let mut out = Vec::with_capacity((vals.len() * 3) / 4);
    let mut i = 0;
    while i + 4 <= vals.len() {
        let n = ((vals[i] as u32) << 18)
            | ((vals[i + 1] as u32) << 12)
            | ((vals[i + 2] as u32) << 6)
            | (vals[i + 3] as u32);
        out.push((n >> 16) as u8);
        out.push(((n >> 8) & 0xff) as u8);
        out.push((n & 0xff) as u8);
        i += 4;
    }
    match rem {
        2 => {
            let n = ((vals[i] as u32) << 18) | ((vals[i + 1] as u32) << 12);
            out.push((n >> 16) as u8);
        }
        3 => {
            let n = ((vals[i] as u32) << 18)
                | ((vals[i + 1] as u32) << 12)
                | ((vals[i + 2] as u32) << 6);
            out.push((n >> 16) as u8);
            out.push(((n >> 8) & 0xff) as u8);
        }
        _ => {}
    }
    Some(out)
}

pub fn base64_decode(input: &str) -> Option<Vec<u8>> {
    decode_b64_impl(input, false)
}

pub fn base64url_decode(input: &str) -> Option<Vec<u8>> {
    decode_b64_impl(input, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex_to_bytes(s: &str) -> Vec<u8> {
        let b = s.as_bytes();
        let mut out = Vec::with_capacity(b.len() / 2);
        let mut i = 0;
        while i + 1 < b.len() {
            out.push(u8::from_str_radix(&s[i..i + 2], 16).unwrap());
            i += 2;
        }
        out
    }

    #[test]
    fn sha256_vectors_and_streaming() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        let mut h = Sha256Hasher::new().expect("Sha256Hasher::new");
        h.update(b"a");
        h.update(b"");
        h.update(b"bc");
        assert_eq!(
            h.finish(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        let tmp = std::env::temp_dir().join(format!("uw_sha_test_{}.bin", random_uuid_v4()));
        std::fs::write(&tmp, b"abc").unwrap();
        let file_hash = sha256_file_hex(&tmp);
        let _ = std::fs::remove_file(&tmp);
        assert_eq!(
            file_hash.as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
    }

    #[test]
    fn random_and_uuid() {
        let a = random_bytes(32);
        let b = random_bytes(32);
        assert_eq!(a.len(), 32);
        assert_ne!(a, b);
        assert!(random_bytes(0).is_empty());

        let u = random_uuid_v4();
        assert_eq!(u.len(), 36);
        let bytes = u.as_bytes();
        assert_eq!(bytes[8], b'-');
        assert_eq!(bytes[13], b'-');
        assert_eq!(bytes[14], b'4');
        assert_eq!(bytes[18], b'-');
        assert!(matches!(bytes[19], b'8' | b'9' | b'a' | b'b'));
        assert_eq!(bytes[23], b'-');
    }

    #[test]
    fn dpapi_roundtrip() {
        let secret = b"usage-watch-dpapi-secret-payload-12345";
        let protected = dpapi_protect(secret).expect("dpapi_protect");
        assert_ne!(protected.as_slice(), secret);
        let recovered = dpapi_unprotect(&protected).expect("dpapi_unprotect");
        assert_eq!(recovered.as_slice(), secret);

        // Empty plaintext roundtrip
        let prot_empty = dpapi_protect(b"").expect("dpapi_protect empty");
        let rec_empty = dpapi_unprotect(&prot_empty).expect("dpapi_unprotect empty");
        assert!(rec_empty.is_empty());

        // Corrupted data fails
        assert!(dpapi_unprotect(b"not-valid-dpapi").is_none());
    }

    #[test]
    fn aes_256_gcm_nist_vector() {
        // NIST SP 800-38D Test Case 13 (empty plaintext)
        let key0 = [0u8; 32];
        let iv0 = [0u8; 12];
        let tag0 = hex_to_bytes("530f8afbc74536b9a963b4f1c4cb738b");
        let pt0 = aes_256_gcm_decrypt(&key0, &iv0, &[], &tag0).expect("GCM empty decrypt");
        assert!(pt0.is_empty());

        // NIST SP 800-38D Test Case 14 (16-byte zero plaintext)
        let ct1 = hex_to_bytes("cea7403d4d606b6e074ec5d3baf39d18");
        let tag1 = hex_to_bytes("d0d1c8a799996bf0265b98b5d48ab919");
        let pt1 = aes_256_gcm_decrypt(&key0, &iv0, &ct1, &tag1).expect("GCM decrypt");
        assert_eq!(pt1, vec![0u8; 16]);

        // Tampered tag must fail authentication
        let mut bad_tag = tag1.clone();
        bad_tag[0] ^= 0xff;
        assert!(aes_256_gcm_decrypt(&key0, &iv0, &ct1, &bad_tag).is_none());
    }

    #[test]
    fn base64_and_base64url() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");

        assert_eq!(base64_decode("Zm9vYmFy").as_deref(), Some(&b"foobar"[..]));
        assert_eq!(base64_decode("Zm8=\r\n").as_deref(), Some(&b"fo"[..]));
        assert_eq!(base64_decode("Zg==").as_deref(), Some(&b"f"[..]));
        assert!(base64_decode("invalid!").is_none());
        assert!(base64_decode("a").is_none());

        // Base64url without padding containing '-' and '_'
        let raw = vec![0xfb, 0xff, 0xfe];
        let std_b64 = base64_encode(&raw);
        assert_eq!(std_b64, "+//+");
        let url_b64 = std_b64.replace('+', "-").replace('/', "_");
        assert_eq!(base64url_decode(&url_b64), Some(raw));

        // JWT-like unpadded payload
        let jwt_payload = "eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4gRG9lIn0";
        let decoded = base64url_decode(jwt_payload).unwrap();
        assert_eq!(
            String::from_utf8(decoded).unwrap(),
            r#"{"sub":"1234567890","name":"John Doe"}"#
        );
    }

    #[test]
    fn windows_generic_credential_missing_returns_none() {
        assert!(read_windows_generic_credential("usage-watch-nonexistent-target-xyz-999").is_none());
        assert!(read_windows_generic_credential("").is_none());
    }
}
