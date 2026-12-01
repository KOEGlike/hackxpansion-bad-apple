//! Video codec shared by the firmware decoder and the host encoder.
//!
//! The encoder (`encoder/`) includes this file with `#[path]`, so both sides
//! run exactly the same model. Any change to the model needs the video to be
//! re-encoded.
//!
//! # Stream format
//!
//! A [`HEADER_LEN`]-byte header (all little endian):
//!
//! | bytes | field                      |
//! | ----- | -------------------------- |
//! | 0..4  | magic `BAPL`               |
//! | 4     | format version ([`VERSION`]) |
//! | 5..7  | width in pixels            |
//! | 7..9  | height in pixels           |
//! | 9..11 | frames per second          |
//! | 11..15| frame count                |
//!
//! followed by one range-coded payload containing every frame.
//!
//! # Model
//!
//! Frames are 1 bit per pixel (1 = white). Each frame is coded row by row.
//! Every row starts with a "row changed" flag. Unchanged rows are copied from
//! the previous frame. In changed rows every pixel is coded with an adaptive
//! probability chosen by a context made of already decoded neighbours in
//! this frame and the pixels around the same position in the previous frame.
//! The bits are entropy coded with an LZMA-style binary range coder.

extern crate alloc;

use alloc::vec;
use alloc::vec::Vec;

/// Stream magic.
pub const MAGIC: [u8; 4] = *b"BAPL";
/// Stream format version.
pub const VERSION: u8 = 1;
/// Length of the stream header in bytes.
pub const HEADER_LEN: usize = 15;

const PROB_BITS: u32 = 11;
const PROB_ONE: u16 = 1 << PROB_BITS;
const PROB_INIT: u16 = PROB_ONE / 2;
const MOVE_BITS: u32 = 5;
const RANGE_TOP: u32 = 1 << 24;

const CONTEXT_BITS: u32 = 12;
/// Rows are unpacked with this many zero pixels on each side, so context
/// lookups never need bounds checks.
const PAD: usize = 2;

/// Decoded stream header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub width: u16,
    pub height: u16,
    pub fps: u16,
    pub frame_count: u32,
}

impl Header {
    pub fn to_bytes(self) -> [u8; HEADER_LEN] {
        let mut bytes = [0; HEADER_LEN];
        bytes[0..4].copy_from_slice(&MAGIC);
        bytes[4] = VERSION;
        bytes[5..7].copy_from_slice(&self.width.to_le_bytes());
        bytes[7..9].copy_from_slice(&self.height.to_le_bytes());
        bytes[9..11].copy_from_slice(&self.fps.to_le_bytes());
        bytes[11..15].copy_from_slice(&self.frame_count.to_le_bytes());
        bytes
    }

    /// Parses the header at the start of `stream`.
    pub fn parse(stream: &[u8]) -> Option<Self> {
        let bytes = stream.get(..HEADER_LEN)?;
        if bytes[0..4] != MAGIC || bytes[4] != VERSION {
            return None;
        }
        let header = Self {
            width: u16::from_le_bytes([bytes[5], bytes[6]]),
            height: u16::from_le_bytes([bytes[7], bytes[8]]),
            fps: u16::from_le_bytes([bytes[9], bytes[10]]),
            frame_count: u32::from_le_bytes([bytes[11], bytes[12], bytes[13], bytes[14]]),
        };
        (header.width > 0 && header.height > 0 && header.fps > 0).then_some(header)
    }
}

/// One side of the range coder: the encoder codes the given bit, the decoder
/// ignores it and returns the decoded bit.
pub trait BitCoder {
    /// `true` for the decoder. Lets the shared frame coder skip work that only
    /// the encoder needs.
    const DECODING: bool;

    /// Codes one bit with the adaptive probability `prob` and updates it.
    fn code(&mut self, prob: &mut u16, bit: bool) -> bool;
}

/// Adapts `prob` (the probability of a 0 bit) after coding `bit`.
#[inline(always)]
pub fn update_prob(prob: &mut u16, bit: bool) {
    if bit {
        *prob -= *prob >> MOVE_BITS;
    } else {
        *prob += (PROB_ONE - *prob) >> MOVE_BITS;
    }
}

/// Splits the current range for a bit with probability `prob`.
#[inline(always)]
pub fn bound(range: u32, prob: u16) -> u32 {
    (range >> PROB_BITS) * u32::from(prob)
}

/// Normalization threshold shared by both coder sides.
pub const fn range_top() -> u32 {
    RANGE_TOP
}

/// Range decoder over an in-memory payload.
pub struct RangeDecoder<'a> {
    data: &'a [u8],
    pos: usize,
    range: u32,
    code: u32,
}

impl<'a> RangeDecoder<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        let mut decoder = Self {
            data,
            pos: 0,
            range: u32::MAX,
            code: 0,
        };
        for _ in 0..5 {
            decoder.code = (decoder.code << 8) | u32::from(decoder.next_byte());
        }
        decoder
    }

    #[inline(always)]
    fn next_byte(&mut self) -> u8 {
        let byte = self.data.get(self.pos).copied().unwrap_or(0);
        self.pos += 1;
        byte
    }
}

impl BitCoder for RangeDecoder<'_> {
    const DECODING: bool = true;

    #[inline(always)]
    fn code(&mut self, prob: &mut u16, _bit: bool) -> bool {
        let bound = bound(self.range, *prob);
        let bit = if self.code < bound {
            self.range = bound;
            false
        } else {
            self.range -= bound;
            self.code -= bound;
            true
        };
        update_prob(prob, bit);
        if self.range < RANGE_TOP {
            self.range <<= 8;
            self.code = (self.code << 8) | u32::from(self.next_byte());
        }
        bit
    }
}

/// A 1-bit-per-pixel frame, packed into 32-bit words row by row.
#[derive(Clone)]
pub struct Frame {
    width: usize,
    height: usize,
    words_per_row: usize,
    words: Vec<u32>,
}

impl Frame {
    /// Creates an all-black frame.
    pub fn new(width: usize, height: usize) -> Self {
        let words_per_row = width.div_ceil(32);
        Self {
            width,
            height,
            words_per_row,
            words: vec![0; words_per_row * height],
        }
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    #[inline(always)]
    pub fn get(&self, x: usize, y: usize) -> bool {
        let word = self.words[y * self.words_per_row + x / 32];
        (word >> (x % 32)) & 1 != 0
    }

    #[inline(always)]
    pub fn set(&mut self, x: usize, y: usize, white: bool) {
        let word = &mut self.words[y * self.words_per_row + x / 32];
        let mask = 1 << (x % 32);
        if white {
            *word |= mask;
        } else {
            *word &= !mask;
        }
    }

    fn row(&self, y: usize) -> &[u32] {
        &self.words[y * self.words_per_row..(y + 1) * self.words_per_row]
    }

    fn row_mut(&mut self, y: usize) -> &mut [u32] {
        &mut self.words[y * self.words_per_row..(y + 1) * self.words_per_row]
    }

    /// Unpacks row `y` into `out[PAD..PAD + width]`, one byte (0 or 1) per
    /// pixel. Rows outside the frame unpack as black.
    fn unpack_row(&self, y: isize, out: &mut [u8]) {
        if y < 0 || y as usize >= self.height {
            out.fill(0);
            return;
        }
        let row = self.row(y as usize);
        for x in 0..self.width {
            out[PAD + x] = ((row[x / 32] >> (x % 32)) & 1) as u8;
        }
    }
}

/// Adaptive model plus scratch rows. Used identically by the encoder and the
/// decoder.
pub struct FrameCoder {
    width: usize,
    height: usize,
    pixel_probs: Vec<u16>,
    row_probs: [u16; 4],
    /// Whether each row changed in the previous frame.
    row_changed: Vec<bool>,
    /// Unpacked rows: previous frame y-1, y, y+1, then current frame y-2, y-1,
    /// then the row being coded.
    rows: Vec<u8>,
}

impl FrameCoder {
    pub fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            pixel_probs: vec![PROB_INIT; 1 << CONTEXT_BITS],
            row_probs: [PROB_INIT; 4],
            row_changed: vec![false; height],
            rows: vec![0; 6 * (width + 2 * PAD)],
        }
    }

    /// Codes one frame.
    ///
    /// `prev` is the previous frame (all black before the first frame). For
    /// the encoder `cur` must hold the frame to encode; for the decoder its
    /// contents are ignored and it receives the decoded frame.
    pub fn code_frame<C: BitCoder>(&mut self, coder: &mut C, prev: &Frame, cur: &mut Frame) {
        debug_assert!(prev.width == self.width && prev.height == self.height);
        debug_assert!(cur.width == self.width && cur.height == self.height);

        let stride = self.width + 2 * PAD;
        let mut above_changed = false;

        for y in 0..self.height {
            let changed_hint = !C::DECODING && cur.row(y) != prev.row(y);
            let row_ctx = usize::from(above_changed) | (usize::from(self.row_changed[y]) << 1);
            let changed = coder.code(&mut self.row_probs[row_ctx], changed_hint);
            self.row_changed[y] = changed;
            above_changed = changed;

            if !changed {
                cur.row_mut(y).copy_from_slice(prev.row(y));
                continue;
            }

            let (prev_rows, rest) = self.rows.split_at_mut(3 * stride);
            let (cur_rows, line) = rest.split_at_mut(2 * stride);
            let yi = y as isize;
            prev.unpack_row(yi - 1, &mut prev_rows[..stride]);
            prev.unpack_row(yi, &mut prev_rows[stride..2 * stride]);
            prev.unpack_row(yi + 1, &mut prev_rows[2 * stride..]);
            cur.unpack_row(yi - 2, &mut cur_rows[..stride]);
            cur.unpack_row(yi - 1, &mut cur_rows[stride..]);
            if C::DECODING {
                line.fill(0);
            } else {
                cur.unpack_row(yi, line);
            }

            let (p_up, p_mid, p_down) = (
                &prev_rows[..stride],
                &prev_rows[stride..2 * stride],
                &prev_rows[2 * stride..],
            );
            let (c_up2, c_up) = (&cur_rows[..stride], &cur_rows[stride..]);

            let row = cur.row_mut(y);
            row.fill(0);
            for x in 0..self.width {
                let i = x + PAD;
                let ctx = usize::from(line[i - 1])
                    | usize::from(line[i - 2]) << 1
                    | usize::from(c_up[i - 1]) << 2
                    | usize::from(c_up[i]) << 3
                    | usize::from(c_up[i + 1]) << 4
                    | usize::from(c_up2[i]) << 5
                    | usize::from(p_mid[i]) << 6
                    | usize::from(p_mid[i - 1]) << 7
                    | usize::from(p_mid[i + 1]) << 8
                    | usize::from(p_up[i]) << 9
                    | usize::from(p_down[i]) << 10
                    | usize::from(c_up[i + 2]) << 11;
                let bit = coder.code(&mut self.pixel_probs[ctx], line[i] != 0);
                line[i] = u8::from(bit);
                if bit {
                    row[x / 32] |= 1 << (x % 32);
                }
            }
        }
    }
}
