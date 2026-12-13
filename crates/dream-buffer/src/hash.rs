//! Zero-dependency, `#![forbid(unsafe_code)]` streaming hashers:
//! - `Sha256` (FIPS 180-4) for crash-recovery snapshot and journal record integrity.
//! - `FastHash128` (dual-seed XXH64 in a single pass) for fast, deterministic 128-bit
//!   `DiskFingerprint` accidental-change detection (~10× faster than software SHA-256).

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// Streaming SHA-256 hasher.
#[derive(Debug, Clone)]
pub struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
                0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);

        if self.buf_len > 0 {
            let need = 64 - self.buf_len;
            let take = need.min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                compress(&mut self.state, &self.buf);
                self.buf_len = 0;
            }
        }

        let mut chunks = data.chunks_exact(64);
        for block in &mut chunks {
            compress(&mut self.state, block);
        }

        let rem = chunks.remainder();
        if !rem.is_empty() {
            self.buf[..rem.len()].copy_from_slice(rem);
            self.buf_len = rem.len();
        }
    }

    #[must_use]
    pub fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_len.wrapping_mul(8);
        let mut pad = [0u8; 128];
        pad[..self.buf_len].copy_from_slice(&self.buf[..self.buf_len]);
        pad[self.buf_len] = 0x80;
        let total_len = if self.buf_len + 1 + 8 <= 64 { 64 } else { 128 };
        pad[total_len - 8..total_len].copy_from_slice(&bit_len.to_be_bytes());

        compress(&mut self.state, &pad[..64]);
        if total_len == 128 {
            compress(&mut self.state, &pad[64..128]);
        }

        let mut out = [0u8; 32];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }
}

/// Computes the 32-byte SHA-256 digest of `data`.
#[must_use]
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize()
}

fn compress(state: &mut [u32; 8], block: &[u8]) {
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
            .wrapping_add(K[i])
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

const XXH_P1: u64 = 0x9E37_79B1_85EB_CA87;
const XXH_P2: u64 = 0xC2B2_AE3D_27D4_EB4F;
const XXH_P3: u64 = 0x1656_67B1_9E37_79F9;
const XXH_P4: u64 = 0x85EB_CA77_C2B2_AE63;
const XXH_P5: u64 = 0x27D4_EB2F_1656_67C5;

#[inline]
const fn xxh_round(acc: u64, input: u64) -> u64 {
    acc.wrapping_add(input.wrapping_mul(XXH_P2))
        .rotate_left(31)
        .wrapping_mul(XXH_P1)
}

#[inline]
const fn xxh_merge_round(acc: u64, val: u64) -> u64 {
    let val = xxh_round(0, val);
    (acc ^ val)
        .wrapping_mul(XXH_P1)
        .wrapping_add(XXH_P4)
}

#[inline]
const fn xxh_avalanche(mut h: u64) -> u64 {
    h ^= h >> 33;
    h = h.wrapping_mul(XXH_P2);
    h ^= h >> 29;
    h = h.wrapping_mul(XXH_P3);
    h ^= h >> 32;
    h
}

#[derive(Debug, Clone)]
struct Xxh64Lane {
    seed: u64,
    v1: u64,
    v2: u64,
    v3: u64,
    v4: u64,
}

impl Xxh64Lane {
    const fn new(seed: u64) -> Self {
        Self {
            seed,
            v1: seed.wrapping_add(XXH_P1).wrapping_add(XXH_P2),
            v2: seed.wrapping_add(XXH_P2),
            v3: seed,
            v4: seed.wrapping_sub(XXH_P1),
        }
    }

    #[inline]
    fn update_stripe(&mut self, stripe: &[u8; 32]) {
        let k1 = u64::from_le_bytes([
            stripe[0], stripe[1], stripe[2], stripe[3], stripe[4], stripe[5], stripe[6], stripe[7],
        ]);
        let k2 = u64::from_le_bytes([
            stripe[8], stripe[9], stripe[10], stripe[11], stripe[12], stripe[13], stripe[14],
            stripe[15],
        ]);
        let k3 = u64::from_le_bytes([
            stripe[16], stripe[17], stripe[18], stripe[19], stripe[20], stripe[21], stripe[22],
            stripe[23],
        ]);
        let k4 = u64::from_le_bytes([
            stripe[24], stripe[25], stripe[26], stripe[27], stripe[28], stripe[29], stripe[30],
            stripe[31],
        ]);
        self.v1 = xxh_round(self.v1, k1);
        self.v2 = xxh_round(self.v2, k2);
        self.v3 = xxh_round(self.v3, k3);
        self.v4 = xxh_round(self.v4, k4);
    }

    fn finalize(&self, total_len: u64, rem: &[u8]) -> u64 {
        let mut h = if total_len >= 32 {
            let mut acc = self
                .v1
                .rotate_left(1)
                .wrapping_add(self.v2.rotate_left(7))
                .wrapping_add(self.v3.rotate_left(12))
                .wrapping_add(self.v4.rotate_left(18));
            acc = xxh_merge_round(acc, self.v1);
            acc = xxh_merge_round(acc, self.v2);
            acc = xxh_merge_round(acc, self.v3);
            acc = xxh_merge_round(acc, self.v4);
            acc
        } else {
            self.seed.wrapping_add(XXH_P5)
        };
        h = h.wrapping_add(total_len);
        let mut i = 0usize;
        while i + 8 <= rem.len() {
            let k1 = u64::from_le_bytes([
                rem[i],
                rem[i + 1],
                rem[i + 2],
                rem[i + 3],
                rem[i + 4],
                rem[i + 5],
                rem[i + 6],
                rem[i + 7],
            ]);
            h ^= xxh_round(0, k1);
            h = h.rotate_left(27).wrapping_mul(XXH_P1).wrapping_add(XXH_P4);
            i += 8;
        }
        if i + 4 <= rem.len() {
            let k1 = u32::from_le_bytes([rem[i], rem[i + 1], rem[i + 2], rem[i + 3]]) as u64;
            h ^= k1.wrapping_mul(XXH_P1);
            h = h.rotate_left(23).wrapping_mul(XXH_P2).wrapping_add(XXH_P3);
            i += 4;
        }
        while i < rem.len() {
            h ^= (rem[i] as u64).wrapping_mul(XXH_P5);
            h = h.rotate_left(11).wrapping_mul(XXH_P1);
            i += 1;
        }
        xxh_avalanche(h)
    }
}

/// Deterministic, non-cryptographic 128-bit streaming hasher (dual-seed XXH64 in one
/// fused pass). Used for `DiskFingerprint` accidental/concurrent-change detection.
#[derive(Debug, Clone)]
pub struct FastHash128 {
    lane_a: Xxh64Lane,
    lane_b: Xxh64Lane,
    buf: [u8; 32],
    buf_len: usize,
    total_len: u64,
}

impl Default for FastHash128 {
    fn default() -> Self {
        Self::new()
    }
}

impl FastHash128 {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            lane_a: Xxh64Lane::new(0),
            lane_b: Xxh64Lane::new(XXH_P1),
            buf: [0u8; 32],
            buf_len: 0,
            total_len: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (32 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 32 {
                let stripe = self.buf;
                self.lane_a.update_stripe(&stripe);
                self.lane_b.update_stripe(&stripe);
                self.buf_len = 0;
            }
        }
        let mut chunks = data.chunks_exact(32);
        for chunk in &mut chunks {
            let stripe: &[u8; 32] = chunk.try_into().unwrap();
            self.lane_a.update_stripe(stripe);
            self.lane_b.update_stripe(stripe);
        }
        let rem = chunks.remainder();
        if !rem.is_empty() {
            self.buf[..rem.len()].copy_from_slice(rem);
            self.buf_len = rem.len();
        }
    }

    #[must_use]
    pub fn finalize(self) -> [u8; 16] {
        let rem = &self.buf[..self.buf_len];
        let a = self.lane_a.finalize(self.total_len, rem);
        let b = self.lane_b.finalize(self.total_len, rem);
        let mut out = [0u8; 16];
        out[..8].copy_from_slice(&a.to_le_bytes());
        out[8..].copy_from_slice(&b.to_le_bytes());
        out
    }
}

/// Computes a deterministic 128-bit non-cryptographic digest of `data` in one pass.
#[must_use]
pub fn fast_hash128(data: &[u8]) -> [u8; 16] {
    let mut h = FastHash128::new();
    h.update(data);
    h.finalize()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn to_hex(bytes: [u8; 32]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn test_sha256_nist_vectors_and_streaming() {
        assert_eq!(
            to_hex(sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            to_hex(sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let msg = b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq";
        let expected = "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1";
        assert_eq!(to_hex(sha256(msg)), expected);

        let mut streaming = Sha256::new();
        for chunk in msg.chunks(7) {
            streaming.update(chunk);
        }
        assert_eq!(to_hex(streaming.finalize()), expected);

        // FastHash128: streaming matches one-shot across arbitrary chunk boundaries
        let one_shot = fast_hash128(msg);
        let mut fh = FastHash128::new();
        for chunk in msg.chunks(5) {
            fh.update(chunk);
        }
        assert_eq!(fh.finalize(), one_shot);
        assert_ne!(fast_hash128(b"abc"), fast_hash128(b"abd"));
    }
}
