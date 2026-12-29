# Video Splitter

A Windows app for cutting long recordings into separate sessions by hand. A session can also be put together from several recordings. The app copies the video instead of re-encoding it, so exports are fast and lose no quality.

## Install

Download `video-splitter-windows.zip` from [Releases](https://github.com/shuaiyuancn/video-splitter/releases), unzip it and run `video-splitter.exe`. Keep `ffmpeg.exe` in the same folder.

Windows may warn about an unknown publisher the first time, because the program is not signed. Choose More info, then Run anyway.

## Use

1. Drop one or more videos on the window, or press Ctrl+O. They are placed one after another on a single timeline, sorted by name. Add videos… puts more at the end.
2. Find the sessions with the thumbnail strip, the arrow keys or fast playback.
3. Press S where a session starts and E where it ends. If you want to keep everything, press X at each break instead.
4. Give the sessions names if you like, then press Export.

A session can run from the end of one video into the next. To make one file out of separate sessions, press Join next: what lies between them is left out. Pressing X in that gap takes them apart again.

You can reorder and remove videos in the list until you place the first mark.

## Output

Each session becomes an MP4 file with the original picture and no sound, which is what [rallylog](https://github.com/shuaiyuancn/rallylog) needs. For rallylog, make one file per game.

The files are saved next to the first video, named after the video they start in: `match_01.mp4`, `match_02 name.mp4` and so on. Existing files are never overwritten.

## Keys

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
- A session can only combine videos recorded with the same camera settings.
- A join needs free disk space for a second copy of that session while it is being written.
- Marks are not saved when you close the app or open other videos.

## Build

You need Rust, and `ffmpeg` on the PATH or next to the built program.

```
cargo test
cargo run --release
```

Pushing a tag such as `v0.1.0` publishes a release.

The release bundles an LGPL build of [FFmpeg](https://ffmpeg.org) from [BtbN/FFmpeg-Builds](https://github.com/BtbN/FFmpeg-Builds).
