# hackxpansion-bad-apple

Bad Apple!! for the [Hackxpansion](https://github.com/hackclub/hackxpansion) console.

Plays the shadow-art music video full screen at 30 fps: 80x60 pixels, scaled
4x to fill the 320x240 display. Needs an A button (press it to stop) and the
platform's direct framebuffer.

## Size

The whole video (6572 frames, 3:39) is a 218 KiB stream in flash. Frames are
1 bit per pixel and are coded row by row with an adaptive context model and an
LZMA-style binary range coder. Unchanged rows cost almost nothing, and changed
pixels are predicted from their neighbours in the current and previous frame.
The format is documented in `src/codec.rs`.

## Layout

| path                  | role                                                         |
| --------------------- | ------------------------------------------------------------ |
| `src/lib.rs`          | the app (`BadAppleApp`)                                      |
| `src/codec.rs`        | the codec, shared by the firmware decoder and the encoder    |
| `encoder/`            | host tool that turns raw frames into `assets/bad_apple.bin`  |
| `assets/bad_apple.bin`| the encoded video                                            |

## Re-encoding the video

You need ffmpeg and a copy of the video (480x360, 30 fps):

```sh
ffmpeg -i bad_apple.mp4 -vf scale=80:60:flags=area -pix_fmt gray -f rawvideo frames.raw
cargo run --release -p bad-apple-encoder -- frames.raw 80 60 30 assets/bad_apple.bin
```

The encoder decodes its output again and fails if any frame differs. An
optional sixth argument keeps only every Nth frame (for example `2` for 15 fps).

## Adding it to the firmware

Follow the "Adding your app to the firmware" steps in the Hackxpansion docs:
the crate is `bad-apple-app`, the app type is `bad_apple_app::BadAppleApp`.
