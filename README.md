# Video Splitter

A Windows app for cutting long recordings into separate sessions by hand, ready to upload to [rallylog](https://github.com/shuaiyuancn/rallylog). A session can also be put together from several recordings.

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

Each session becomes one small MP4 file in the folder `for rallylog`, next to the first video. Upload that file to rallylog, which uses it as it is. It is H.264 at up to 720p and 30 fps, without sound, and it starts exactly at your mark. Make one file per game.

Files are named after the video they start in: `match_01.mp4`, `match_02 name.mp4` and so on. Existing files are never overwritten. The comment in each file says which part of which recording it holds, such as `match.mp4 6.200-60.000` in seconds.

Tick "Send them to rallylog to be analysed" and enter the address of your rallylog to have the files uploaded as well. The button then says Export and analyse. rallylog finds the rallies and makes the summaries by itself, unless it has to ask for the corners of the court first. The app remembers the address. If an upload fails, the files stay in the folder and Send again sends the ones that are missing.

Tick "Full-quality files" to get the original picture too, or instead. Those files are copied without re-encoding and go next to the first video. They can only begin at a keyframe, so they can start up to about a second before your mark. If you make both kinds, the small file starts at that same moment, so that times in both agree.

## Cut rallies in full quality

Once you have confirmed rallies in rallylog, you can cut them out of the original recordings.

1. On the game page in rallylog, choose Rally times under Download rallies.
2. Drop that file on the window together with the recordings, or press Load rallies… when they are open. If a recording is missing, the app names it.
3. Check the rallies on the timeline and change them if you like. Press Join all if you want one video without the breaks instead of a file for each rally.
4. Press Export.

The files are named after the game, such as `match_01 rally 03.mp4`. The recordings are found by file name, so do not rename them.

A game that was not exported with this app, or was exported before it noted its recordings, does not say where it came from. In that case, open only the video that has the same times as the uploaded one.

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

- A session can only combine videos recorded with the same camera settings.
- A joined full-quality file needs free disk space for a second copy of that session while it is being written.
- Marks are not saved when you close the app or open other videos.

## Build

You need Rust, and `ffmpeg` with libx264 on the PATH or next to the built program.

```
cargo test
cargo run --release
```

Pushing a tag such as `v0.1.0` publishes a release.

The release bundles a build of [FFmpeg](https://ffmpeg.org) from [BtbN/FFmpeg-Builds](https://github.com/BtbN/FFmpeg-Builds), as a separate program under the GPL. It has to be the GPL build, because the small files are made with x264.
