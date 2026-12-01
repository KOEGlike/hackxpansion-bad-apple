//! Bad Apple!! video player for the hackxpansion console.
//!
//! Plays the shadow-art music video full screen (80x60, scaled 4x) at 30 fps
//! through the direct RGB565 framebuffer. Press A to stop.
//!
//! The video is stored in flash as a ~220 KiB stream produced by the host
//! encoder in `encoder/`; see [`codec`] for the format.

#![no_std]

extern crate alloc;

pub mod codec;

use alloc::boxed::Box;
use core::{future::Future, pin::Pin};

use codec::{Frame, FrameCoder, HEADER_LEN, Header, RangeDecoder};
use xpanse_api::{
    app::App,
    interfaces::{
        buttons::{A, Button},
        video::{Rgb565FrameBuffer, Rgb565FrameSession, Rgb565Pixel},
    },
    reexports::{
        defmt,
        embassy_time::{Duration, Instant, Timer},
    },
    registry::{Registry, ResourceLease},
};

/// The encoded video, see [`codec`].
static VIDEO: &[u8] = include_bytes!("../assets/bad_apple.bin");

const SCREEN_WIDTH: u16 = 320;
const SCREEN_HEIGHT: u16 = 240;
const WHITE: Rgb565Pixel = Rgb565Pixel(0xFFFF);
const BLACK: Rgb565Pixel = Rgb565Pixel(0x0000);
/// How long the last frame stays on screen before the app exits.
const END_HOLD: Duration = Duration::from_secs(1);

type Resources = (Box<dyn Button<A>>, Rgb565FrameBuffer);

pub struct BadAppleApp {
    exit_button: ResourceLease<Box<dyn Button<A>>>,
    frame_buffer: ResourceLease<Rgb565FrameBuffer>,
}

impl App for BadAppleApp {
    const NAME: &'static str = "Bad Apple!!";

    fn can_run(registry: &Registry) -> bool {
        registry.has_resource_set::<Resources>()
    }

    fn new(registry: &mut Registry) -> Option<Self> {
        let (exit_button, frame_buffer) = registry.take_resource_set::<Resources>()?;
        Some(Self {
            exit_button,
            frame_buffer,
        })
    }

    fn run<'a>(&'a mut self) -> Pin<Box<dyn Future<Output = ()> + 'a>> {
        Box::pin(async move {
            let Some(header) = Header::parse(VIDEO) else {
                defmt::error!("Bad Apple: invalid video stream");
                return;
            };

            let session = match self
                .frame_buffer
                .resource_mut()
                .start(SCREEN_WIDTH, SCREEN_HEIGHT)
            {
                Ok(session) => session,
                Err(error) => {
                    defmt::error!("Bad Apple: failed to start framebuffer: {}", error);
                    return;
                }
            };

            play(&header, &session, self.exit_button.resource().as_ref()).await;
        })
    }

    fn release(self, registry: &mut Registry) {
        registry.return_resource(self.exit_button);
        registry.return_resource(self.frame_buffer);
    }
}

async fn play(header: &Header, session: &Rgb565FrameSession<'_>, exit_button: &dyn Button<A>) {
    let width = usize::from(header.width);
    let height = usize::from(header.height);
    let scale = (SCREEN_WIDTH / header.width)
        .min(SCREEN_HEIGHT / header.height)
        .max(1);
    let origin_x = SCREEN_WIDTH.saturating_sub(header.width * scale) / 2;
    let origin_y = SCREEN_HEIGHT.saturating_sub(header.height * scale) / 2;
    let frame_time_us = 1_000_000 / u64::from(header.fps);

    let mut decoder = RangeDecoder::new(&VIDEO[HEADER_LEN..]);
    let mut coder = FrameCoder::new(width, height);
    let mut prev = Frame::new(width, height);
    let mut cur = Frame::new(width, height);

    // A is usually still held from selecting the app in the picker, so only
    // a fresh press stops playback.
    let mut exit_armed = !exit_button.is_pressed();
    let start = Instant::now();
    let mut decoded: u32 = 0;

    while decoded < header.frame_count {
        if exit_button.is_pressed() {
            if exit_armed {
                return;
            }
        } else {
            exit_armed = true;
        }

        // Decode every frame that is due. If drawing fell behind, frames are
        // still decoded (each depends on the previous one), but only the
        // latest is presented, so playback stays in time.
        let due = (start.elapsed().as_micros() / frame_time_us + 1) as u32;
        while decoded < due.min(header.frame_count) {
            coder.code_frame(&mut decoder, &prev, &mut cur);
            draw_changes(session, &prev, &cur, scale, origin_x, origin_y);
            core::mem::swap(&mut prev, &mut cur);
            decoded += 1;
        }
        session.present();

        Timer::at(start + Duration::from_micros(u64::from(decoded) * frame_time_us)).await;
    }

    Timer::after(END_HOLD).await;
}

/// Redraws only the pixels that differ between `prev` and `cur`.
fn draw_changes(
    session: &Rgb565FrameSession<'_>,
    prev: &Frame,
    cur: &Frame,
    scale: u16,
    origin_x: u16,
    origin_y: u16,
) {
    for y in 0..cur.height() {
        for x in 0..cur.width() {
            let white = cur.get(x, y);
            if white == prev.get(x, y) {
                continue;
            }
            let color = if white { WHITE } else { BLACK };
            let screen_x = origin_x + x as u16 * scale;
            let screen_y = origin_y + y as u16 * scale;
            for dy in 0..scale {
                for dx in 0..scale {
                    session.set_pixel(screen_x + dx, screen_y + dy, color);
                }
            }
        }
    }
}
