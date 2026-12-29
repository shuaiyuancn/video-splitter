# Video Splitter

A Windows app for cutting one long recording into separate sessions by hand. It copies the video instead of re-encoding it, so exports are fast and lose no quality.

## Install

Download `video-splitter-windows.zip` from [Releases](https://github.com/shuaiyuancn/video-splitter/releases), unzip it and run `video-splitter.exe`. Keep `ffmpeg.exe` in the same folder.

Windows may warn about an unknown publisher the first time, because the program is not signed. Choose More info, then Run anyway.

## Use

1. Drop a video on the window, or press Ctrl+O.
2. Find the sessions with the thumbnail strip, the arrow keys or fast playback.
3. Press S where a session starts and E where it ends. If you want to keep everything, press X at each break instead.
4. Give the sessions names if you like, then press Export.

The files are saved next to the video as `match_01.mp4`, `match_02 name.mp4` and so on. Existing files are never overwritten.

| Key | Action |
| --- | --- |
| Space | Play or pause |
| Left, Right | Move 5 seconds (Shift: 1 second, Ctrl: 1 minute) |
| Home, End | Go to the beginning or the end |
| Up, Down | Change speed, from 1× to 16× |
| S | Start a session here |
| E | End the session here |
| X | Split here |
| Ctrl+Z | Undo |

## Limits

- An exported file can start slightly before your mark. Without re-encoding, a cut can only begin at a keyframe, and most cameras write one every second or less.
- The preview has no sound. Exported files keep theirs.
- Marks are not saved when you close the app or open another video.

## Build

You need Rust, and `ffmpeg` on the PATH or next to the built program.

```
cargo test
cargo run --release
```

Pushing a tag such as `v0.1.0` publishes a release.

The release bundles an LGPL build of [FFmpeg](https://ffmpeg.org) from [BtbN/FFmpeg-Builds](https://github.com/BtbN/FFmpeg-Builds).
