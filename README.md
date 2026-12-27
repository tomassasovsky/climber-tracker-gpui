# Climber Tracker (GPUI)

A GPUI desktop app that follows one climber through a climbing video and exports a smooth crop. This is the Rust/GPUI version of [Climber Tracker](https://github.com/tomassasovsky/climber-tracker).

Open a clip, click the climber, and the app follows them up the wall.

## What it does

- **Follows one person.** Everyone in the clip is told apart, so the shot stays on your climber.
- **Corrections.** If the track goes wrong, click the right person at that moment.
- **Track timeline.** Shows where the climber was seen, guessed or lost. Press N to go to the next lost part.
- **Climbs.** Lists every climb in the clip.
- **Framing.** 16:9, 9:16, 1:1 and 4:5, with zoom, automatic zoom, headroom and smoothing.
- **Picture.** 3D LUTs (`.cube`), manual lens correction, and an optional skeleton overlay.
- **Export.** Trim, slow motion, HEVC or H.264, source frame rate, 30 or 24 fps, in a background queue.
- **Saved work.** Reopening a clip brings back its track and settings.

## Requirements

- Rust 1.100.1 (`rust-toolchain.toml` selects it)
- FFmpeg libraries and `pkg-config`
- The YOLO26 pose model, exported as ONNX

On macOS:

```bash
brew install ffmpeg pkg-config
```

On Linux, install the packages listed in `linux/Dockerfile`.

## Build and run

```bash
Scripts/get-model.sh
cargo run --release -- clip.mp4
```

The model is not stored in this repository. You can also point at a file you already have:

```bash
CLIMBER_TRACKER_MODEL=/path/to/yolo26s-pose.onnx cargo run --release
```

Without a clip, use **Open…** or drop a video on the window.

- Space: play or pause. Left and right: one frame, with Shift one second.
- I and O: in and out points. N: next lost part.
- Command-O / Ctrl-O: open. Command-T / Ctrl-T: track. Command-E / Ctrl-E: export.

## Test

```bash
cargo test --release --lib --bins
```

The tests use made-up people and small generated videos, so they need neither the model nor any footage. They do need the `ffmpeg` program.

`linux/run.sh` builds and tests in a container with a virtual screen.

GitHub Actions builds and tests on macOS and Ubuntu, and uploads the release binaries.

## Code

- `src/main.rs` and `src/view`: the GPUI window
- `src/`: detection, tracking, framing, playback and export
- `src/bin`: command-line tools for detection, picks and export

## Licence

The code is under the [MIT licence](LICENSE).

The YOLO26 pose model by Ultralytics is not part of this repository and is AGPL-3.0. If you distribute the app with the model inside, those terms apply; see <https://ultralytics.com/license>.
