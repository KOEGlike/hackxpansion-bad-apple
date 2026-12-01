//! Encodes raw 8-bit grayscale frames into the stream played by `bad-apple-app`.
//!
//! Extract frames with ffmpeg, then encode them:
//!
//! ```sh
//! ffmpeg -i bad_apple.mp4 -vf scale=160:120:flags=area -pix_fmt gray -f rawvideo frames.raw
//! cargo run --release -p bad-apple-encoder -- frames.raw 160 120 30 assets/bad_apple.bin
//! ```
//!
//! Pixels brighter than mid-gray become white. The encoder decodes its own
//! output afterwards and fails if any frame differs.

#[path = "../../src/codec.rs"]
#[allow(dead_code)]
mod codec;

use std::{env, fs, process::ExitCode};

use codec::{BitCoder, Frame, FrameCoder, Header, RangeDecoder, bound, range_top, update_prob};

/// LZMA-style range encoder matching `codec::RangeDecoder`.
struct RangeEncoder {
    low: u64,
    range: u32,
    cache: u8,
    cache_size: u64,
    out: Vec<u8>,
}

impl RangeEncoder {
    fn new() -> Self {
        Self {
            low: 0,
            range: u32::MAX,
            cache: 0,
            cache_size: 1,
            out: Vec::new(),
        }
    }

    fn shift_low(&mut self) {
        if (self.low as u32) < 0xFF00_0000 || (self.low >> 32) != 0 {
            let carry = (self.low >> 32) as u8;
            let mut byte = self.cache;
            loop {
                self.out.push(byte.wrapping_add(carry));
                byte = 0xFF;
                self.cache_size -= 1;
                if self.cache_size == 0 {
                    break;
                }
            }
            self.cache = ((self.low >> 24) & 0xFF) as u8;
        }
        self.cache_size += 1;
        self.low = (self.low & 0x00FF_FFFF) << 8;
    }

    fn finish(mut self) -> Vec<u8> {
        for _ in 0..5 {
            self.shift_low();
        }
        self.out
    }
}

impl BitCoder for RangeEncoder {
    const DECODING: bool = false;

    fn code(&mut self, prob: &mut u16, bit: bool) -> bool {
        let bound = bound(self.range, *prob);
        if bit {
            self.low += u64::from(bound);
            self.range -= bound;
        } else {
            self.range = bound;
        }
        update_prob(prob, bit);
        while self.range < range_top() {
            self.range <<= 8;
            self.shift_low();
        }
        bit
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().collect();
    if args.len() != 6 && args.len() != 7 {
        eprintln!("usage: {} <frames.raw> <width> <height> <fps> <out.bin> [frame step]", args[0]);
        return ExitCode::FAILURE;
    }
    let raw = fs::read(&args[1]).expect("failed to read frames");
    let width: usize = args[2].parse().expect("invalid width");
    let height: usize = args[3].parse().expect("invalid height");
    let source_fps: u16 = args[4].parse().expect("invalid fps");
    let step: usize = args.get(6).map_or(1, |s| s.parse().expect("invalid frame step"));

    let frame_len = width * height;
    assert!(raw.len() % frame_len == 0, "file size is not a whole number of frames");
    let frames: Vec<Frame> = raw
        .chunks_exact(frame_len)
        .step_by(step)
        .map(|pixels| {
            let mut frame = Frame::new(width, height);
            for (i, &luma) in pixels.iter().enumerate() {
                frame.set(i % width, i / width, luma >= 128);
            }
            frame
        })
        .collect();

    let header = Header {
        width: width as u16,
        height: height as u16,
        fps: source_fps / step as u16,
        frame_count: frames.len() as u32,
    };

    let mut encoder = RangeEncoder::new();
    let mut coder = FrameCoder::new(width, height);
    let mut prev = Frame::new(width, height);
    for frame in &frames {
        let mut cur = frame.clone();
        coder.code_frame(&mut encoder, &prev, &mut cur);
        prev = cur;
    }
    let payload = encoder.finish();

    // Round-trip check with the same decoder the firmware uses.
    let mut decoder = RangeDecoder::new(&payload);
    let mut coder = FrameCoder::new(width, height);
    let mut prev = Frame::new(width, height);
    let mut cur = Frame::new(width, height);
    for (index, expected) in frames.iter().enumerate() {
        coder.code_frame(&mut decoder, &prev, &mut cur);
        for y in 0..height {
            for x in 0..width {
                if cur.get(x, y) != expected.get(x, y) {
                    eprintln!("round trip mismatch in frame {index} at ({x}, {y})");
                    return ExitCode::FAILURE;
                }
            }
        }
        core::mem::swap(&mut prev, &mut cur);
    }

    let mut out = header.to_bytes().to_vec();
    out.extend_from_slice(&payload);
    fs::write(&args[5], &out).expect("failed to write output");
    println!(
        "{} frames, {}x{} @ {} fps: {} bytes ({:.1} KiB, {:.1} bytes/frame)",
        header.frame_count,
        width,
        height,
        header.fps,
        out.len(),
        out.len() as f64 / 1024.0,
        payload.len() as f64 / frames.len() as f64
    );
    ExitCode::SUCCESS
}
