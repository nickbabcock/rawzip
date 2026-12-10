const fn gen_crc_table() -> [[u32; 256]; 16] {
    let mut table: [[u32; 256]; 16] = [[0; 256]; 16];
    let poly = 0xEDB88320; // Polynomial used in CRC-32

    let mut i = 0;
    while i < 256 {
        let mut crc = i as u32;
        let mut j = 0;
        while j < 8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ poly;
            } else {
                crc >>= 1;
            }
            j += 1;
        }

        table[0][i] = crc;
        i += 1;
    }

    i = 1;
    while i < 16 {
        let mut j = 0;
        while j < 256 {
            table[i][j] = (table[i - 1][j] >> 8) ^ table[0][(table[i - 1][j] & 0xFF) as usize];
            j += 1;
        }
        i += 1;
    }

    table
}

// Prefer static over const to cut test times in half
// ref: https://github.com/srijs/rust-crc32fast/commit/e61ce6a39bbe9da495198a4037292ec299e8970f
static CRC_TABLE: [[u32; 256]; 16] = gen_crc_table();

/// Folds a single byte into a running CRC32 remainder
#[inline]
pub(crate) fn crc32_byte(crc: u32, byte: u8) -> u32 {
    (crc >> 8) ^ CRC_TABLE[0][((crc ^ u32::from(byte)) & 0xFF) as usize]
}

/// Compute the CRC32 (IEEE) of a byte slice
///
/// Typically this function is used only to compute the CRC32 of data that is
/// held entirely in memory. When the bytes arrive incrementally, fold them with
/// [`Crc32`] instead, or let a [`ZipVerifier`](crate::ZipVerifier) handle the
/// streaming computation while decompressing.
///
/// On x86-64, throughput is about 7 GB/s for short inputs, and 10 GB/s or more from
/// 1 KiB, where [Chorba](https://arxiv.org/abs/2412.16398) replaces most table
/// lookups.
///
/// Hardware intrinsics like `PCLMULQDQ` are several times faster still, but would
/// require unsafe usage or a dependency (`crc32fast`). To use them, bring your own
/// CRC implementation with [`crate::ZipReader::claim_verifier`].
pub fn crc32(data: &[u8]) -> u32 {
    !crc32_update(data, !0)
}

/// Streaming CRC32 accumulator.
///
/// ```rust
/// # use rawzip::Crc32;
/// let mut crc = Crc32::new();
/// crc.update(b"Hello, ");
/// crc.update(b"world!");
/// assert_eq!(crc.checksum(), rawzip::crc32(b"Hello, world!"));
/// ```
#[derive(Debug, Clone)]
pub struct Crc32 {
    state: u32,
}

impl Crc32 {
    /// Creates a new accumulator with no data
    #[inline]
    pub fn new() -> Self {
        Crc32 { state: !0 }
    }

    /// Folds more bytes into the running checksum.
    ///
    /// Calls with at least 1 KiB are faster, and several KiB is best.
    #[inline]
    pub fn update(&mut self, data: &[u8]) {
        self.state = crc32_update(data, self.state);
    }

    /// Returns the CRC32 of the data folded in so far.
    #[inline]
    pub fn checksum(&self) -> u32 {
        !self.state
    }
}

impl Default for Crc32 {
    fn default() -> Self {
        Self::new()
    }
}

#[inline(always)]
fn crc32_slice16(data: &[u8; 16], crc: u32) -> u32 {
    let w0 = u32::from_le_bytes([data[0], data[1], data[2], data[3]]) ^ crc;
    CRC_TABLE[0x0][data[0xf] as usize]
        ^ CRC_TABLE[0x1][data[0xe] as usize]
        ^ CRC_TABLE[0x2][data[0xd] as usize]
        ^ CRC_TABLE[0x3][data[0xc] as usize]
        ^ CRC_TABLE[0x4][data[0xb] as usize]
        ^ CRC_TABLE[0x5][data[0xa] as usize]
        ^ CRC_TABLE[0x6][data[0x9] as usize]
        ^ CRC_TABLE[0x7][data[0x8] as usize]
        ^ CRC_TABLE[0x8][data[0x7] as usize]
        ^ CRC_TABLE[0x9][data[0x6] as usize]
        ^ CRC_TABLE[0xa][data[0x5] as usize]
        ^ CRC_TABLE[0xb][data[0x4] as usize]
        ^ CRC_TABLE[0xc][(w0 >> 24) as usize]
        ^ CRC_TABLE[0xd][((w0 >> 16) & 0xFF) as usize]
        ^ CRC_TABLE[0xe][((w0 >> 8) & 0xFF) as usize]
        ^ CRC_TABLE[0xf][(w0 & 0xFF) as usize]
}

/// Updates a running CRC32 remainder with table lookups
///
/// Not inlined, as LLVM can turn inlined lookups into slower vector code.
#[inline(never)]
fn crc32_table(mut data: &[u8], mut crc: u32) -> u32 {
    while let Some((chunk, rest)) = data.split_first_chunk::<16>() {
        crc = crc32_slice16(chunk, crc);
        data = rest;
    }

    data.iter().fold(crc, |crc, &x| crc32_byte(crc, x))
}

/// How many bytes ahead each byte is folded: the exponents of the polynomial in
/// [`crc32_fold`].
const DISTANCES: [usize; 4] = [145, 183, 211, 300];

/// How many folded bytes to keep for the next ones, in whole table lookups.
const WINDOW: usize = DISTANCES[3].next_multiple_of(16);

/// How many bytes are folded at once, in words that do not fold into each other.
const BLOCK: usize = DISTANCES[0] / 8 * 8;

/// How many bytes are folded before the window moves back to the front.
const CHUNK: usize = 8 * BLOCK;

/// Inputs shorter than this are faster with only table lookups.
const FOLD_MIN: usize = 768;

/// Updates a running CRC32 remainder
#[inline]
fn crc32_update(data: &[u8], state: u32) -> u32 {
    if data.len() < FOLD_MIN {
        crc32_table(data, state)
    } else {
        crc32_fold(data, state)
    }
}

/// Updates a running CRC32 remainder with xors in place of most table lookups
///
/// This is [Chorba](https://arxiv.org/abs/2412.16398) with the polynomial from
/// section III-D, `x^300 + x^211 + x^183 + x^145 + 1`, in bytes instead of bits.
/// Xoring a byte into the bytes that far after it removes it from the data, and
/// keeps the remainder. LLVM can vectorize this, unlike lookups. The tables take
/// the tail.
///
/// Not inlined, so that short inputs do not pay for the buffers.
#[inline(never)]
fn crc32_fold(mut data: &[u8], state: u32) -> u32 {
    // The window is the last folded bytes, zero at first, and moves through `buf`
    let mut buf = [0u8; WINDOW + CHUNK];
    let mut at = 0;

    // Placed so that the state only folds into the first 4 bytes of the data
    buf[WINDOW - DISTANCES[3]..][..4].copy_from_slice(&state.to_le_bytes());

    while let Some((block, rest)) = data
        .split_first_chunk::<BLOCK>()
        .filter(|(_, rest)| rest.len() >= WINDOW)
    {
        if at >= CHUNK {
            buf.copy_within(CHUNK.., 0);
            at = 0;
        }

        // Always fits, but the optimizer cannot tell
        let Some((window, out)) = buf[at..]
            .split_first_chunk_mut::<WINDOW>()
            .and_then(|(window, out)| Some((window, out.first_chunk_mut::<BLOCK>()?)))
        else {
            debug_assert!(false, "a block fits in the buffer");
            break;
        };

        fold_words(block, window, out);
        data = rest;
        at += BLOCK;
    }

    let Some((head, rest)) = data.split_first_chunk::<WINDOW>() else {
        // Too short for anything to have been folded
        return crc32_table(data, state);
    };

    // Zeros past the window keep the head from folding into itself
    let at = at.min(CHUNK); // Only to avoid a panic path
    buf.copy_within(at..at + WINDOW, 0);
    buf[WINDOW..2 * WINDOW].fill(0);
    let mut tail = [0u8; WINDOW];
    fold_words(head, &buf, &mut tail);

    crc32_table(rest, crc32_table(&tail, 0))
}

/// Folds `window` into `data`, which lines up with `window[WINDOW..]`
#[inline(always)]
fn fold_words<const N: usize, const W: usize>(data: &[u8; N], window: &[u8; W], out: &mut [u8; N]) {
    // Ranges and slicing are not inlined when optimizing for size
    let mut i = 0;
    while i < N {
        let folded = word(data, i)
            ^ word(window, WINDOW - DISTANCES[0] + i)
            ^ word(window, WINDOW - DISTANCES[1] + i)
            ^ word(window, WINDOW - DISTANCES[2] + i)
            ^ word(window, WINDOW - DISTANCES[3] + i);
        let out = out
            .split_at_mut_checked(i)
            .and_then(|(_, out)| out.first_chunk_mut());
        if let Some(out) = out {
            *out = folded.to_le_bytes();
        }
        i += 8;
    }
}

/// Loads the word at `at`, which must be in bounds
///
/// Indexing can prevent inlining or vectorization.
#[inline(always)]
fn word<const N: usize>(data: &[u8; N], at: usize) -> u64 {
    debug_assert!(at + 8 <= N);
    data.split_at_checked(at)
        .and_then(|(_, data)| data.first_chunk())
        .map_or(0, |word| u64::from_le_bytes(*word))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_crc() {
        let table = gen_crc_table();
        assert_eq!(table[0][0], 0x0000_0000);
        assert_eq!(table[0][1], 0x77073096);
        assert_eq!(table[0][2], 0xee0e612c);
        assert_eq!(table[1][1], 0x191B3141);
        assert_eq!(table[1][2], 0x32366282);

        let abc = b"EU4txt\nchecksum=\"ced5411e2d4a5ec724595c2c4f1b7347\"";
        assert_eq!(crc32(abc), 1702863696);
    }

    fn reference_crc32(data: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &b in data {
            crc = (crc >> 8) ^ CRC_TABLE[0][((crc ^ u32::from(b)) & 0xFF) as usize];
        }
        !crc
    }

    #[test]
    fn test_crc_sizes() {
        let data: Vec<u8> = (0u8..=255).cycle().take(65536).collect();
        for &size in &[
            0, 1, 4, 15, 16, 17, 31, 32, 33, 64, 256, 1024, 4096, 16384, 65536,
        ] {
            let slice = &data[..size];
            assert_eq!(
                crc32(slice),
                reference_crc32(slice),
                "mismatch at size {size}"
            );
        }
    }

    #[test]
    fn test_crc32_accumulator_streaming() {
        let data: Vec<u8> = (0u8..=255).cycle().take(4096).collect();
        let full = crc32(&data);
        let mut streamed = Crc32::new();
        streamed.update(&data[..2048]);
        streamed.update(&data[2048..]);
        assert_eq!(full, streamed.checksum());
    }

    fn random_bytes(len: usize) -> Vec<u8> {
        // xorshift
        let mut state = 1u64;
        std::iter::repeat_with(|| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as u8
        })
        .take(len)
        .collect()
    }

    #[test]
    fn test_crc_fold_every_length() {
        // Enough for each remainder of a block after more than one chunk
        let data = random_bytes(WINDOW + 2 * CHUNK + 3 * BLOCK);
        let mut expected = !0;
        for len in 0..=data.len() {
            let slice = &data[..len];
            assert_eq!(crc32(slice), !expected, "crc32 mismatch at {len}");
            assert_eq!(crc32_fold(slice, !0), expected, "fold mismatch at {len}");
            if let Some(&b) = data.get(len) {
                expected = crc32_byte(expected, b);
            }
        }
    }

    #[test]
    fn test_crc_fold_streaming() {
        let data = random_bytes(100_000);
        let expected = reference_crc32(&data);
        for step in [
            1,
            7,
            FOLD_MIN - 1,
            FOLD_MIN,
            FOLD_MIN + 1,
            4096,
            8192,
            32_768,
            100_000,
        ] {
            let mut crc = Crc32::new();
            for part in data.chunks(step) {
                crc.update(part);
            }
            assert_eq!(crc.checksum(), expected, "mismatch at step {step}");
        }
    }
}
