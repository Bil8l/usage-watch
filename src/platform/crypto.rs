//! Cross-platform cryptography & OS secret vault.
//!
//! - SHA-256, SHA-1, HMAC-SHA1, PBKDF2-HMAC-SHA1, AES-128-CBC, AES-256-GCM, Base64/Base64URL
//!   are implemented in clean, dependency-free Rust (tested against NIST & RFC vectors).
//! - OS secret storage:
//!   - Windows: DPAPI (`CryptProtectData` / `CryptUnprotectData`)
//!   - macOS: Keychain-backed 32-byte master key (`Security.framework`) + AES-256-GCM
//!   - Linux: Secret Service (`libsecret-1` via `dlopen` / `secret-tool`) + AES-256-GCM

use std::fs::File;
use std::io::Read;
use std::path::Path;

// ---------------------------------------------------------------------------
// Pure-Rust SHA-256 (FIPS 180-4)
// ---------------------------------------------------------------------------

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

const SHA256_H0: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];

pub struct Sha256Hasher {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_bits: u64,
}

impl Sha256Hasher {
    pub fn new() -> Option<Self> {
        Some(Self {
            state: SHA256_H0,
            buf: [0u8; 64],
            buf_len: 0,
            total_bits: 0,
        })
    }

    fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }

    pub fn update(&mut self, mut data: &[u8]) -> bool {
        self.total_bits = self.total_bits.wrapping_add((data.len() as u64) * 8);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                Self::compress(&mut self.state, &block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            Self::compress(&mut self.state, &block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
        true
    }

    pub fn finish(mut self) -> Option<[u8; 32]> {
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            for b in &mut self.buf[self.buf_len..64] {
                *b = 0;
            }
            let block = self.buf;
            Self::compress(&mut self.state, &block);
            self.buf = [0u8; 64];
            self.buf_len = 0;
        }
        for b in &mut self.buf[self.buf_len..56] {
            *b = 0;
        }
        self.buf[56..64].copy_from_slice(&self.total_bits.to_be_bytes());
        let block = self.buf;
        Self::compress(&mut self.state, &block);

        let mut out = [0u8; 32];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        Some(out)
    }

    pub fn finish_hex(self) -> Option<String> {
        self.finish().map(|d| bytes_to_hex(&d))
    }
}

pub fn bytes_to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0f) as usize] as char);
    }
    s
}

pub fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256Hasher::new().unwrap();
    h.update(data);
    h.finish().unwrap()
}

pub fn sha256_hex(data: &[u8]) -> String {
    bytes_to_hex(&sha256_bytes(data))
}

pub fn sha256_file_hex(path: &Path) -> Option<String> {
    let mut f = File::open(path).ok()?;
    let mut hasher = Sha256Hasher::new()?;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    hasher.finish_hex()
}

// ---------------------------------------------------------------------------
// Pure-Rust SHA-1, HMAC-SHA1, PBKDF2-HMAC-SHA1 (for Chromium safeStorage)
// ---------------------------------------------------------------------------

fn sha1_bytes(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0];
    let total_bits = (data.len() as u64) * 8;
    let mut padded = Vec::with_capacity(((data.len() + 9 + 63) / 64) * 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&total_bits.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for i in 0..80 {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5a827999u32),
                20..=39 => (b ^ c ^ d, 0x6ed9eba1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1bbcdcu32),
                _ => (b ^ c ^ d, 0xca62c1d6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(w[i]);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn hmac_sha1(key: &[u8], msg: &[u8]) -> [u8; 20] {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        let kh = sha1_bytes(key);
        k_block[..20].copy_from_slice(&kh);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }
    let mut inner = Vec::with_capacity(64 + msg.len());
    inner.extend_from_slice(&ipad);
    inner.extend_from_slice(msg);
    let inner_hash = sha1_bytes(&inner);

    let mut outer = [0u8; 84];
    outer[..64].copy_from_slice(&opad);
    outer[64..84].copy_from_slice(&inner_hash);
    sha1_bytes(&outer)
}

pub fn pbkdf2_hmac_sha1(password: &[u8], salt: &[u8], iterations: u32, dk_len: usize) -> Vec<u8> {
    let mut dk = Vec::with_capacity(dk_len);
    let mut block_idx = 1u32;
    while dk.len() < dk_len {
        let mut salt_block = Vec::with_capacity(salt.len() + 4);
        salt_block.extend_from_slice(salt);
        salt_block.extend_from_slice(&block_idx.to_be_bytes());
        let mut u = hmac_sha1(password, &salt_block);
        let mut t = u;
        for _ in 1..iterations {
            u = hmac_sha1(password, &u);
            for j in 0..20 {
                t[j] ^= u[j];
            }
        }
        let take = (dk_len - dk.len()).min(20);
        dk.extend_from_slice(&t[..take]);
        block_idx += 1;
    }
    dk
}

// ---------------------------------------------------------------------------
// Pure-Rust AES (128 & 256), AES-256-GCM, and AES-128-CBC (FIPS 197 / SP 800-38D)
// ---------------------------------------------------------------------------

const AES_SBOX: [u8; 256] = [
    0x63, 0x7c, 0x77, 0x7b, 0xf2, 0x6b, 0x6f, 0xc5, 0x30, 0x01, 0x67, 0x2b, 0xfe, 0xd7, 0xab, 0x76,
    0xca, 0x82, 0xc9, 0x7d, 0xfa, 0x59, 0x47, 0xf0, 0xad, 0xd4, 0xa2, 0xaf, 0x9c, 0xa4, 0x72, 0xc0,
    0xb7, 0xfd, 0x93, 0x26, 0x36, 0x3f, 0xf7, 0xcc, 0x34, 0xa5, 0xe5, 0xf1, 0x71, 0xd8, 0x31, 0x15,
    0x04, 0xc7, 0x23, 0xc3, 0x18, 0x96, 0x05, 0x9a, 0x07, 0x12, 0x80, 0xe2, 0xeb, 0x27, 0xb2, 0x75,
    0x09, 0x83, 0x2c, 0x1a, 0x1b, 0x6e, 0x5a, 0xa0, 0x52, 0x3b, 0xd6, 0xb3, 0x29, 0xe3, 0x2f, 0x84,
    0x53, 0xd1, 0x00, 0xed, 0x20, 0xfc, 0xb1, 0x5b, 0x6a, 0xcb, 0xbe, 0x39, 0x4a, 0x4c, 0x58, 0xcf,
    0xd0, 0xef, 0xaa, 0xfb, 0x43, 0x4d, 0x33, 0x85, 0x45, 0xf9, 0x02, 0x7f, 0x50, 0x3c, 0x9f, 0xa8,
    0x51, 0xa3, 0x40, 0x8f, 0x92, 0x9d, 0x38, 0xf5, 0xbc, 0xb6, 0xda, 0x21, 0x10, 0xff, 0xf3, 0xd2,
    0xcd, 0x0c, 0x13, 0xec, 0x5f, 0x97, 0x44, 0x17, 0xc4, 0xa7, 0x7e, 0x3d, 0x64, 0x5d, 0x19, 0x73,
    0x60, 0x81, 0x4f, 0xdc, 0x22, 0x2a, 0x90, 0x88, 0x46, 0xee, 0xb8, 0x14, 0xde, 0x5e, 0x0b, 0xdb,
    0xe0, 0x32, 0x3a, 0x0a, 0x49, 0x06, 0x24, 0x5c, 0xc2, 0xd3, 0xac, 0x62, 0x91, 0x95, 0xe4, 0x79,
    0xe7, 0xc8, 0x37, 0x6d, 0x8d, 0xd5, 0x4e, 0xa9, 0x6c, 0x56, 0xf4, 0xea, 0x65, 0x7a, 0xae, 0x08,
    0xba, 0x78, 0x25, 0x2e, 0x1c, 0xa6, 0xb4, 0xc6, 0xe8, 0xdd, 0x74, 0x1f, 0x4b, 0xbd, 0x8b, 0x8a,
    0x70, 0x3e, 0xb5, 0x66, 0x48, 0x03, 0xf6, 0x0e, 0x61, 0x35, 0x57, 0xb9, 0x86, 0xc1, 0x1d, 0x9e,
    0xe1, 0xf8, 0x98, 0x11, 0x69, 0xd9, 0x8e, 0x94, 0x9b, 0x1e, 0x87, 0xe9, 0xce, 0x55, 0x28, 0xdf,
    0x8c, 0xa1, 0x89, 0x0d, 0xbf, 0xe6, 0x42, 0x68, 0x41, 0x99, 0x2d, 0x0f, 0xb0, 0x54, 0xbb, 0x16,
];

const AES_INV_SBOX: [u8; 256] = [
    0x52, 0x09, 0x6a, 0xd5, 0x30, 0x36, 0xa5, 0x38, 0xbf, 0x40, 0xa3, 0x9e, 0x81, 0xf3, 0xd7, 0xfb,
    0x7c, 0xe3, 0x39, 0x82, 0x9b, 0x2f, 0xff, 0x87, 0x34, 0x8e, 0x43, 0x44, 0xc4, 0xde, 0xe9, 0xcb,
    0x54, 0x7b, 0x94, 0x32, 0xa6, 0xc2, 0x23, 0x3d, 0xee, 0x4c, 0x95, 0x0b, 0x42, 0xfa, 0xc3, 0x4e,
    0x08, 0x2e, 0xa1, 0x66, 0x28, 0xd9, 0x24, 0xb2, 0x76, 0x5b, 0xa2, 0x49, 0x6d, 0x8b, 0xd1, 0x25,
    0x72, 0xf8, 0xf6, 0x64, 0x86, 0x68, 0x98, 0x16, 0xd4, 0xa4, 0x5c, 0xcc, 0x5d, 0x65, 0xb6, 0x92,
    0x6c, 0x70, 0x48, 0x50, 0xfd, 0xed, 0xb9, 0xda, 0x5e, 0x15, 0x46, 0x57, 0xa7, 0x8d, 0x9d, 0x84,
    0x90, 0xd8, 0xab, 0x00, 0x8c, 0xbc, 0xd3, 0x0a, 0xf7, 0xe4, 0x58, 0x05, 0xb8, 0xb3, 0x45, 0x06,
    0xd0, 0x2c, 0x1e, 0x8f, 0xca, 0x3f, 0x0f, 0x02, 0xc1, 0xaf, 0xbd, 0x03, 0x01, 0x13, 0x8a, 0x6b,
    0x3a, 0x91, 0x11, 0x41, 0x4f, 0x67, 0xdc, 0xea, 0x97, 0xf2, 0xcf, 0xce, 0xf0, 0xb4, 0xe6, 0x73,
    0x96, 0xac, 0x74, 0x22, 0xe7, 0xad, 0x35, 0x85, 0xe2, 0xf9, 0x37, 0xe8, 0x1c, 0x75, 0xdf, 0x6e,
    0x47, 0xf1, 0x1a, 0x71, 0x1d, 0x29, 0xc5, 0x89, 0x6f, 0xb7, 0x62, 0x0e, 0xaa, 0x18, 0xbe, 0x1b,
    0xfc, 0x56, 0x3e, 0x4b, 0xc6, 0xd2, 0x79, 0x20, 0x9a, 0xdb, 0xc0, 0xfe, 0x78, 0xcd, 0x5a, 0xf4,
    0x1f, 0xdd, 0xa8, 0x33, 0x88, 0x07, 0xc7, 0x31, 0xb1, 0x12, 0x10, 0x59, 0x27, 0x80, 0xec, 0x5f,
    0x60, 0x51, 0x7f, 0xa9, 0x19, 0xb5, 0x4a, 0x0d, 0x2d, 0xe5, 0x7a, 0x9f, 0x93, 0xc9, 0x9c, 0xef,
    0xa0, 0xe0, 0x3b, 0x4d, 0xae, 0x2a, 0xf5, 0xb0, 0xc8, 0xeb, 0xbb, 0x3c, 0x83, 0x53, 0x99, 0x61,
    0x17, 0x2b, 0x04, 0x7e, 0xba, 0x77, 0xd6, 0x26, 0xe1, 0x69, 0x14, 0x63, 0x55, 0x21, 0x0c, 0x7d,
];

const RCON: [u8; 11] = [0x00, 0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80, 0x1b, 0x36];

#[inline]
fn xtime(a: u8) -> u8 {
    (a << 1) ^ if (a & 0x80) != 0 { 0x1b } else { 0 }
}

#[inline]
fn gmul(mut a: u8, mut b: u8) -> u8 {
    let mut p = 0u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            p ^= a;
        }
        a = xtime(a);
        b >>= 1;
    }
    p
}

fn aes_expand_key(key: &[u8]) -> (usize, Vec<[u8; 16]>) {
    let nk = key.len() / 4;
    let nr = nk + 6;
    let total_words = 4 * (nr + 1);
    let mut w = vec![0u32; total_words];
    for i in 0..nk {
        w[i] = u32::from_be_bytes([key[4 * i], key[4 * i + 1], key[4 * i + 2], key[4 * i + 3]]);
    }
    for i in nk..total_words {
        let mut temp = w[i - 1];
        if i % nk == 0 {
            temp = temp.rotate_left(8);
            let b = temp.to_be_bytes();
            temp = u32::from_be_bytes([
                AES_SBOX[b[0] as usize] ^ RCON[i / nk],
                AES_SBOX[b[1] as usize],
                AES_SBOX[b[2] as usize],
                AES_SBOX[b[3] as usize],
            ]);
        } else if nk > 6 && (i % nk) == 4 {
            let b = temp.to_be_bytes();
            temp = u32::from_be_bytes([
                AES_SBOX[b[0] as usize],
                AES_SBOX[b[1] as usize],
                AES_SBOX[b[2] as usize],
                AES_SBOX[b[3] as usize],
            ]);
        }
        w[i] = w[i - nk] ^ temp;
    }
    let mut rkeys = Vec::with_capacity(nr + 1);
    for r in 0..=nr {
        let mut rk = [0u8; 16];
        for c in 0..4 {
            rk[c * 4..c * 4 + 4].copy_from_slice(&w[r * 4 + c].to_be_bytes());
        }
        rkeys.push(rk);
    }
    (nr, rkeys)
}

fn aes_encrypt_block(nr: usize, rkeys: &[[u8; 16]], input: &[u8; 16]) -> [u8; 16] {
    let mut s = *input;
    for i in 0..16 {
        s[i] ^= rkeys[0][i];
    }
    for r in 1..=nr {
        // SubBytes
        for b in &mut s {
            *b = AES_SBOX[*b as usize];
        }
        // ShiftRows
        let t = s;
        s[1] = t[5];
        s[5] = t[9];
        s[9] = t[13];
        s[13] = t[1];
        s[2] = t[10];
        s[6] = t[14];
        s[10] = t[2];
        s[14] = t[6];
        s[3] = t[15];
        s[7] = t[3];
        s[11] = t[7];
        s[15] = t[11];

        if r < nr {
            // MixColumns
            for c in 0..4 {
                let i = c * 4;
                let a0 = s[i];
                let a1 = s[i + 1];
                let a2 = s[i + 2];
                let a3 = s[i + 3];
                let x = a0 ^ a1 ^ a2 ^ a3;
                s[i] = a0 ^ x ^ xtime(a0 ^ a1);
                s[i + 1] = a1 ^ x ^ xtime(a1 ^ a2);
                s[i + 2] = a2 ^ x ^ xtime(a2 ^ a3);
                s[i + 3] = a3 ^ x ^ xtime(a3 ^ a0);
            }
        }
        for i in 0..16 {
            s[i] ^= rkeys[r][i];
        }
    }
    s
}

fn aes_decrypt_block(nr: usize, rkeys: &[[u8; 16]], input: &[u8; 16]) -> [u8; 16] {
    let mut s = *input;
    for i in 0..16 {
        s[i] ^= rkeys[nr][i];
    }
    for r in (0..nr).rev() {
        // InvShiftRows
        let t = s;
        s[1] = t[13];
        s[5] = t[1];
        s[9] = t[5];
        s[13] = t[9];
        s[2] = t[10];
        s[6] = t[14];
        s[10] = t[2];
        s[14] = t[6];
        s[3] = t[7];
        s[7] = t[11];
        s[11] = t[15];
        s[15] = t[3];
        // InvSubBytes
        for b in &mut s {
            *b = AES_INV_SBOX[*b as usize];
        }
        // AddRoundKey
        for i in 0..16 {
            s[i] ^= rkeys[r][i];
        }
        if r > 0 {
            // InvMixColumns
            for c in 0..4 {
                let i = c * 4;
                let a0 = s[i];
                let a1 = s[i + 1];
                let a2 = s[i + 2];
                let a3 = s[i + 3];
                s[i] = gmul(a0, 14) ^ gmul(a1, 11) ^ gmul(a2, 13) ^ gmul(a3, 9);
                s[i + 1] = gmul(a0, 9) ^ gmul(a1, 14) ^ gmul(a2, 11) ^ gmul(a3, 13);
                s[i + 2] = gmul(a0, 13) ^ gmul(a1, 9) ^ gmul(a2, 14) ^ gmul(a3, 11);
                s[i + 3] = gmul(a0, 11) ^ gmul(a1, 13) ^ gmul(a2, 9) ^ gmul(a3, 14);
            }
        }
    }
    s
}

/// AES-128-CBC decrypt with PKCS#7 unpadding (used for macOS/Linux Electron safeStorage).
pub fn aes_128_cbc_decrypt(key: &[u8], iv: &[u8], ciphertext: &[u8]) -> Option<Vec<u8>> {
    if key.len() != 16 || iv.len() != 16 || ciphertext.is_empty() || (ciphertext.len() % 16) != 0 {
        return None;
    }
    let (nr, rkeys) = aes_expand_key(key);
    let mut prev = [0u8; 16];
    prev.copy_from_slice(iv);
    let mut out = Vec::with_capacity(ciphertext.len());
    for chunk in ciphertext.chunks_exact(16) {
        let mut blk = [0u8; 16];
        blk.copy_from_slice(chunk);
        let mut dec = aes_decrypt_block(nr, &rkeys, &blk);
        for i in 0..16 {
            dec[i] ^= prev[i];
        }
        out.extend_from_slice(&dec);
        prev = blk;
    }
    let pad = *out.last()? as usize;
    if pad == 0 || pad > 16 || pad > out.len() {
        return None;
    }
    if !out[out.len() - pad..].iter().all(|&b| b as usize == pad) {
        return None;
    }
    out.truncate(out.len() - pad);
    Some(out)
}

fn gf128_mul(x: u128, y: u128) -> u128 {
    let mut z = 0u128;
    let mut v = y;
    for i in 0..128 {
        if ((x >> (127 - i)) & 1) != 0 {
            z ^= v;
        }
        let lsb = v & 1;
        v >>= 1;
        if lsb != 0 {
            v ^= 0xe100_0000_0000_0000_0000_0000_0000_0000u128;
        }
    }
    z
}

fn ghash(h_u128: u128, aad: &[u8], ciphertext: &[u8]) -> [u8; 16] {
    let mut y = 0u128;
    let mut process = |data: &[u8]| {
        let mut i = 0;
        while i < data.len() {
            let mut blk = [0u8; 16];
            let take = (data.len() - i).min(16);
            blk[..take].copy_from_slice(&data[i..i + take]);
            y = gf128_mul(y ^ u128::from_be_bytes(blk), h_u128);
            i += 16;
        }
    };
    process(aad);
    process(ciphertext);
    let mut len_blk = [0u8; 16];
    len_blk[..8].copy_from_slice(&((aad.len() as u64) * 8).to_be_bytes());
    len_blk[8..].copy_from_slice(&((ciphertext.len() as u64) * 8).to_be_bytes());
    y = gf128_mul(y ^ u128::from_be_bytes(len_blk), h_u128);
    y.to_be_bytes()
}

fn gcm_inc32(ctr: &mut [u8; 16]) {
    let v = u32::from_be_bytes([ctr[12], ctr[13], ctr[14], ctr[15]]).wrapping_add(1);
    ctr[12..16].copy_from_slice(&v.to_be_bytes());
}

/// Pure-Rust AES-256-GCM encryption (12-byte nonce, 16-byte tag, empty AAD).
pub fn aes_256_gcm_encrypt(key: &[u8], iv: &[u8], plaintext: &[u8]) -> Option<(Vec<u8>, [u8; 16])> {
    if key.len() != 32 || iv.len() != 12 {
        return None;
    }
    let (nr, rkeys) = aes_expand_key(key);
    let h = u128::from_be_bytes(aes_encrypt_block(nr, &rkeys, &[0u8; 16]));
    let mut j0 = [0u8; 16];
    j0[..12].copy_from_slice(iv);
    j0[15] = 1;

    let mut ctr = j0;
    let mut ciphertext = Vec::with_capacity(plaintext.len());
    for chunk in plaintext.chunks(16) {
        gcm_inc32(&mut ctr);
        let ks = aes_encrypt_block(nr, &rkeys, &ctr);
        for (i, &b) in chunk.iter().enumerate() {
            ciphertext.push(b ^ ks[i]);
        }
    }

    let s = ghash(h, &[], &ciphertext);
    let enc_j0 = aes_encrypt_block(nr, &rkeys, &j0);
    let mut tag = [0u8; 16];
    for i in 0..16 {
        tag[i] = s[i] ^ enc_j0[i];
    }
    Some((ciphertext, tag))
}

/// Pure-Rust AES-256-GCM decryption (12-byte nonce, 16-byte tag, empty AAD).
pub fn aes_256_gcm_decrypt(
    key: &[u8],
    iv: &[u8],
    ciphertext: &[u8],
    tag: &[u8],
) -> Option<Vec<u8>> {
    if key.len() != 32 || iv.len() != 12 || tag.len() != 16 {
        return None;
    }
    let (nr, rkeys) = aes_expand_key(key);
    let h = u128::from_be_bytes(aes_encrypt_block(nr, &rkeys, &[0u8; 16]));
    let mut j0 = [0u8; 16];
    j0[..12].copy_from_slice(iv);
    j0[15] = 1;

    let s = ghash(h, &[], ciphertext);
    let enc_j0 = aes_encrypt_block(nr, &rkeys, &j0);
    let mut diff = 0u8;
    for i in 0..16 {
        diff |= (s[i] ^ enc_j0[i]) ^ tag[i];
    }
    if diff != 0 {
        return None;
    }

    let mut ctr = j0;
    let mut plaintext = Vec::with_capacity(ciphertext.len());
    for chunk in ciphertext.chunks(16) {
        gcm_inc32(&mut ctr);
        let ks = aes_encrypt_block(nr, &rkeys, &ctr);
        for (i, &b) in chunk.iter().enumerate() {
            plaintext.push(b ^ ks[i]);
        }
    }
    Some(plaintext)
}

// ---------------------------------------------------------------------------
// Base64 / Base64URL
// ---------------------------------------------------------------------------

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

fn decode_b64_common(input: &str, url_safe: bool) -> Option<Vec<u8>> {
    let mut vals: Vec<u8> = Vec::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_whitespace() || b == b'=' {
            continue;
        }
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' if !url_safe => 62,
            b'/' if !url_safe => 63,
            b'-' if url_safe => 62,
            b'_' if url_safe => 63,
            _ => return None,
        };
        vals.push(v);
    }
    if vals.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity((vals.len() * 3) / 4);
    let mut i = 0;
    while i + 4 <= vals.len() {
        let n = ((vals[i] as u32) << 18)
            | ((vals[i + 1] as u32) << 12)
            | ((vals[i + 2] as u32) << 6)
            | (vals[i + 3] as u32);
        out.push(((n >> 16) & 0xff) as u8);
        out.push(((n >> 8) & 0xff) as u8);
        out.push((n & 0xff) as u8);
        i += 4;
    }
    match vals.len() - i {
        2 => {
            let n = ((vals[i] as u32) << 18) | ((vals[i + 1] as u32) << 12);
            out.push(((n >> 16) & 0xff) as u8);
        }
        3 => {
            let n = ((vals[i] as u32) << 18)
                | ((vals[i + 1] as u32) << 12)
                | ((vals[i + 2] as u32) << 6);
            out.push(((n >> 16) & 0xff) as u8);
            out.push(((n >> 8) & 0xff) as u8);
        }
        _ => {}
    }
    Some(out)
}

pub fn base64_decode(input: &str) -> Option<Vec<u8>> {
    decode_b64_common(input, false)
}

pub fn base64url_decode(input: &str) -> Option<Vec<u8>> {
    decode_b64_common(input, true)
}

// ---------------------------------------------------------------------------
// OS CSPRNG + UUID v4
// ---------------------------------------------------------------------------

#[cfg(windows)]
pub fn random_bytes(len: usize) -> Vec<u8> {
    crate::win32::crypto::random_bytes(len)
}

#[cfg(not(windows))]
pub fn random_bytes(len: usize) -> Vec<u8> {
    let mut buf = vec![0u8; len];
    if len == 0 {
        return buf;
    }
    if let Ok(mut f) = File::open("/dev/urandom") {
        let mut pos = 0;
        while pos < len {
            match f.read(&mut buf[pos..]) {
                Ok(0) | Err(_) => break,
                Ok(n) => pos += n,
            }
        }
        if pos == len {
            return buf;
        }
    }
    // Fallback entropy mixer if /dev/urandom is somehow unavailable
    let seed = format!(
        "{:?}-{}-{}",
        std::time::SystemTime::now(),
        std::process::id(),
        len
    );
    let mut digest = sha256_bytes(seed.as_bytes());
    for (i, b) in buf.iter_mut().enumerate() {
        if i > 0 && i % 32 == 0 {
            digest = sha256_bytes(&digest);
        }
        *b = digest[i % 32];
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
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13],
        b[14], b[15]
    )
}

// ---------------------------------------------------------------------------
// OS Secret Storage (DPAPI / macOS Keychain / Linux Secret Service)
// ---------------------------------------------------------------------------

#[cfg(windows)]
pub fn dpapi_protect(plaintext: &[u8]) -> Option<Vec<u8>> {
    crate::win32::crypto::dpapi_protect(plaintext)
}

#[cfg(windows)]
pub fn dpapi_unprotect(ciphertext: &[u8]) -> Option<Vec<u8>> {
    crate::win32::crypto::dpapi_unprotect(ciphertext)
}

/// Reads a generic secret from the OS credential store without spawning external CLIs on Windows:
/// - Windows: native `advapi32!CredReadW` (`service:account` or `service`)
/// - macOS: Keychain (`security find-generic-password`)
/// - Linux: Secret Service (`secret-tool lookup`)
pub fn read_os_generic_secret(service: &str, account: Option<&str>) -> Option<String> {
    #[cfg(windows)]
    {
        if let Some(acct) = account {
            let target = format!("{}:{}", service, acct);
            if let Some(val) = crate::win32::crypto::read_windows_generic_credential_str(&target) {
                return Some(val);
            }
        }
        crate::win32::crypto::read_windows_generic_credential_str(service)
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(val) = read_macos_keychain_password(service, account) {
            return Some(val);
        }
        if let Some(acct) = account {
            let combined = format!("{}:{}", service, acct);
            return read_macos_keychain_password(&combined, None);
        }
        None
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(acct) = account {
            let out = crate::platform::process::run_hidden_cmd(
                Path::new("secret-tool"),
                &["lookup", "service", service, "username", acct],
                None,
                &[],
                2000,
                false,
            );
            if out.ok {
                let trimmed = out.stdout.trim_end_matches(&['\r', '\n'][..]);
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
        read_linux_secret("service", service)
    }
}

#[cfg(target_os = "macos")]
pub fn read_macos_keychain_password(service: &str, account: Option<&str>) -> Option<String> {
    let mut args = vec!["find-generic-password", "-s", service, "-w"];
    if let Some(acct) = account {
        args.push("-a");
        args.push(acct);
    }
    let out = crate::platform::process::run_hidden_cmd(
        Path::new("/usr/bin/security"),
        &args,
        None,
        &[],
        2500,
        false,
    );
    if out.ok {
        let trimmed = out.stdout.trim_end_matches(&['\r', '\n'][..]);
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    None
}

#[cfg(not(target_os = "macos"))]
pub fn read_macos_keychain_password(_service: &str, _account: Option<&str>) -> Option<String> {
    None
}

#[cfg(target_os = "macos")]
fn write_macos_keychain_password(service: &str, account: &str, secret: &str) -> bool {
    let out = crate::platform::process::run_hidden_cmd(
        Path::new("/usr/bin/security"),
        &[
            "add-generic-password",
            "-s",
            service,
            "-a",
            account,
            "-w",
            secret,
        ],
        None,
        &[],
        3000,
        false,
    );
    out.ok
}

#[cfg(target_os = "linux")]
pub fn read_linux_secret(attr_key: &str, attr_val: &str) -> Option<String> {
    let out = crate::platform::process::run_hidden_cmd(
        Path::new("secret-tool"),
        &["lookup", attr_key, attr_val],
        None,
        &[],
        2000,
        false,
    );
    if out.ok {
        let trimmed = out.stdout.trim_end_matches(&['\r', '\n'][..]);
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn write_linux_secret(label: &str, attr_key: &str, attr_val: &str, secret: &str) -> bool {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let Ok(mut child) = Command::new("secret-tool")
        .args(["store", "--label", label, attr_key, attr_val])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(secret.as_bytes());
    }
    child.wait().map(|s| s.success()).unwrap_or(false)
}

// A failed read must never be treated as permission to rotate a vault key.
#[cfg(any(not(windows), test))]
fn resolve_vault_key(
    lookup: Result<Option<String>, ()>,
    can_create: impl FnOnce() -> bool,
    store: impl FnOnce(&str) -> bool,
) -> Option<Vec<u8>> {
    if let Some(encoded) = lookup.ok()? {
        let key = base64_decode(&encoded)?;
        return (key.len() == 32 && base64_encode(&key) == encoded).then_some(key);
    }
    if !can_create() {
        return None;
    }
    let key = random_bytes(32);
    store(&base64_encode(&key)).then_some(key)
}

#[cfg(any(not(windows), test))]
fn vault_lookup(status: Option<i32>, timed_out: bool, out: &str, err: &str, missing: i32)
    -> Result<Option<String>, ()>
{
    if timed_out {
        return Err(());
    }
    match status {
        Some(0) => Ok(Some(out.trim_end_matches(&['\r', '\n'][..]).to_owned())),
        Some(code) if code == missing && out.is_empty() && (code == 44 || err.is_empty()) => Ok(None),
        _ => Err(()),
    }
}

#[cfg(not(windows))]
fn load_unix_master_key(create: bool) -> Option<&'static [u8]> {
    use std::sync::{Mutex, OnceLock};
    static KEY: OnceLock<Vec<u8>> = OnceLock::new();
    static INIT: Mutex<()> = Mutex::new(());
    let _guard = INIT.lock().ok()?;
    if let Some(key) = KEY.get() {
        return Some(key);
    }
    #[cfg(target_os = "macos")]
    let (cmd, missing) = (crate::platform::process::run_hidden_cmd(
        Path::new("/usr/bin/security"),
        &["find-generic-password", "-s", "UsageWatch", "-a", "token-vault-key", "-w"],
        None, &[], 2500, false,
    ), 44);
    #[cfg(target_os = "linux")]
    let (cmd, missing) = (crate::platform::process::run_hidden_cmd(
        Path::new("secret-tool"), &["lookup", "application", "usage-watch-vault"],
        None, &[], 2000, false,
    ), 1);
    let key = resolve_vault_key(
        vault_lookup(cmd.status, cmd.timed_out, &cmd.stdout, &cmd.stderr, missing),
        || {
            if !create {
                return false;
            }
            // A locked collection can look empty. Never provision over saved ciphertext.
            let registry = crate::core::config::default_cache_dir().join("accounts_registry.json");
            match std::fs::read_to_string(registry) {
                Ok(raw) => crate::json::Json::parse(&raw).ok().is_some_and(|data| {
                    data.get("accounts").and_then(|a| a.as_object()).is_some_and(|entries| {
                        entries.iter().all(|(_, entry)| entry.get("encryptedToken").is_none())
                    })
                }),
                Err(error) => error.kind() == std::io::ErrorKind::NotFound,
            }
        },
        |encoded| {
            #[cfg(target_os = "macos")]
            return write_macos_keychain_password("UsageWatch", "token-vault-key", encoded);
            #[cfg(target_os = "linux")]
            return write_linux_secret("Usage Watch Account Vault", "application", "usage-watch-vault", encoded);
        },
    )?;
    Some(KEY.get_or_init(|| key))
}

/// Checks if the platform OS secret vault (DPAPI / Keychain / Secret Service) is usable.
pub fn os_secret_available() -> bool {
    #[cfg(windows)]
    {
        true
    }
    #[cfg(not(windows))]
    {
        load_unix_master_key(true).is_some()
    }
}

/// Encrypts `plaintext` using the OS secret vault.
pub fn os_secret_protect(plaintext: &[u8]) -> Option<Vec<u8>> {
    #[cfg(windows)]
    {
        dpapi_protect(plaintext)
    }
    #[cfg(not(windows))]
    {
        let key = load_unix_master_key(true)?;
        let iv = random_bytes(12);
        let (ct, tag) = aes_256_gcm_encrypt(key, &iv, plaintext)?;
        let mut out = Vec::with_capacity(3 + 12 + ct.len() + 16);
        out.extend_from_slice(b"UW1");
        out.extend_from_slice(&iv);
        out.extend_from_slice(&ct);
        out.extend_from_slice(&tag);
        Some(out)
    }
}

/// Decrypts `ciphertext` protected by `os_secret_protect`.
pub fn os_secret_unprotect(ciphertext: &[u8]) -> Option<Vec<u8>> {
    #[cfg(windows)]
    {
        dpapi_unprotect(ciphertext)
    }
    #[cfg(not(windows))]
    {
        if ciphertext.len() < 3 + 12 + 16 || &ciphertext[0..3] != b"UW1" {
            return None;
        }
        let key = load_unix_master_key(false)?;
        let iv = &ciphertext[3..15];
        let ct = &ciphertext[15..ciphertext.len() - 16];
        let tag = &ciphertext[ciphertext.len() - 16..];
        aes_256_gcm_decrypt(key, iv, ct, tag)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_nist_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn aes_256_gcm_encrypt_decrypt_roundtrip_and_nist_vector() {
        // NIST SP 800-38D Test Case 13 (256-bit zero key, 96-bit zero IV, empty PT)
        let key = [0u8; 32];
        let iv = [0u8; 12];
        let (ct, tag) = aes_256_gcm_encrypt(&key, &iv, b"").unwrap();
        assert!(ct.is_empty());
        assert_eq!(
            bytes_to_hex(&tag),
            "530f8afbc74536b9a963b4f1c4cb738b"
        );
        assert_eq!(aes_256_gcm_decrypt(&key, &iv, &ct, &tag).unwrap(), b"");

        let msg = b"Usage Watch cross-platform secret token";
        let key2 = sha256_bytes(b"test-master-key");
        let iv2 = [1u8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
        let (ct2, tag2) = aes_256_gcm_encrypt(&key2, &iv2, msg).unwrap();
        assert_eq!(aes_256_gcm_decrypt(&key2, &iv2, &ct2, &tag2).unwrap(), msg);

        // Tampered tag must fail
        let mut bad_tag = tag2;
        bad_tag[0] ^= 0xff;
        assert!(aes_256_gcm_decrypt(&key2, &iv2, &ct2, &bad_tag).is_none());
    }

    #[test]
    fn pbkdf2_and_aes_128_cbc_vectors() {
        // RFC 6070 PBKDF2-HMAC-SHA1 test vector: password="password", salt="salt", c=1, dkLen=20
        let dk = pbkdf2_hmac_sha1(b"password", b"salt", 1, 20);
        assert_eq!(bytes_to_hex(&dk), "0c60c80f961f0e71f3a9b524af6012062fe037a6");

        // Chromium Linux default safeStorage key ("peanuts", "saltysalt", 1 iter, 16 bytes)
        let chromium_key = pbkdf2_hmac_sha1(b"peanuts", b"saltysalt", 1, 16);
        assert_eq!(chromium_key.len(), 16);
        // Encrypt a block manually via AES-128-CBC and verify decrypt + PKCS7 unpad
        let iv = [b' '; 16];
        let (nr, rkeys) = aes_expand_key(&chromium_key);
        let mut block = [0u8; 16];
        block[..5].copy_from_slice(b"hello");
        for b in &mut block[5..16] {
            *b = 11; // PKCS#7 padding
        }
        for i in 0..16 {
            block[i] ^= iv[i];
        }
        let ct = aes_encrypt_block(nr, &rkeys, &block);
        assert_eq!(aes_128_cbc_decrypt(&chromium_key, &iv, &ct).unwrap(), b"hello");
    }

    #[test]
    fn base64_roundtrip() {
        let orig = b"Usage Watch v1.5.0\x00\xff";
        let enc = base64_encode(orig);
        assert_eq!(base64_decode(&enc).unwrap(), orig);
    }
}

#[test]
fn vault_failures_preserve_the_existing_key() {
    for lookup in [
        vault_lookup(Some(1), true, "", "", 1),
        vault_lookup(Some(1), false, "", "denied", 1),
        vault_lookup(None, false, "", "", 44),
        vault_lookup(Some(36), false, "", "locked", 44),
        vault_lookup(Some(0), false, "malformed", "", 1),
        vault_lookup(Some(0), false, "", "", 44),
    ] {
        assert!(resolve_vault_key(lookup, || true, |_| panic!("unexpected write")).is_none());
    }
    for code in [1, 44] {
        let missing = vault_lookup(Some(code), false, "", "", code);
        assert_eq!(missing, Ok(None));
        assert!(resolve_vault_key(missing.clone(), || false, |_| panic!("overwrite")).is_none());
        let mut saved = String::new();
        let key = resolve_vault_key(missing, || true, |s| { saved = s.into(); true }).unwrap();
        let restored = resolve_vault_key(Ok(Some(saved)), || false, |_| panic!("rotate")).unwrap();
        assert_eq!(key, restored);
    }
}
