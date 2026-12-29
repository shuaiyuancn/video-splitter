//! Everything that touches the video goes through the ffmpeg executable.

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

/// Every preview frame is letterboxed to this size, so no video size is needed.
pub const PREVIEW: (usize, usize) = (1280, 720);
pub const THUMB: (usize, usize) = (160, 90);

const PREVIEW_FPS: f64 = 30.0;
/// From this speed on, playback decodes only keyframes so it can keep up.
const KEYFRAME_SPEED: f64 = 8.0;
/// Stills are taken this far from the end at the latest, where a frame exists.
const END_MARGIN: f64 = 0.1;

/// Finds ffmpeg next to this program first, then on the PATH.
fn ffmpeg() -> Command {
    let name = format!("ffmpeg{}", std::env::consts::EXE_SUFFIX);
    let bundled = std::env::current_exe()
        .ok()
        .map(|exe| exe.with_file_name(&name))
        .filter(|path| path.is_file());
    let mut command = Command::new(bundled.unwrap_or_else(|| PathBuf::from(name)));
    command
        .args(["-hide_banner", "-nostdin"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// Returns the length of the video in seconds.
pub fn duration(path: &Path) -> Result<f64> {
    // Without an output file ffmpeg prints what it knows and exits with an error.
    let output = ffmpeg()
        .arg("-i")
        .arg(path)
        .stderr(Stdio::piped())
        .output()
        .context("Could not run ffmpeg. Keep ffmpeg.exe in the same folder as this program")?;
    let text = String::from_utf8_lossy(&output.stderr);
    if !text.contains("Video:") {
        bail!("{} is not a video ffmpeg can read", path.display());
    }
    parse_duration(&text).context("The video does not say how long it is")
}

fn parse_duration(text: &str) -> Option<f64> {
    let value = text.split("Duration: ").nth(1)?.split(',').next()?;
    let mut parts = value.trim().split(':');
    let hours: f64 = parts.next()?.parse().ok()?;
    let minutes: f64 = parts.next()?.parse().ok()?;
    let seconds: f64 = parts.next()?.parse().ok()?;
    Some(hours * 3600.0 + minutes * 60.0 + seconds)
}

fn fit((w, h): (usize, usize)) -> String {
    format!(
        "scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2,format=rgba"
    )
}

/// Reads one raw RGBA frame. `None` means the stream ended.
fn read_frame(from: &mut impl Read, (w, h): (usize, usize)) -> Option<Vec<u8>> {
    let mut rgba = vec![0; w * h * 4];
    from.read_exact(&mut rgba).ok()?;
    Some(rgba)
}

pub struct Frame {
    pub time: f64,
    /// The number of the request this frame answers.
    pub request: u64,
    pub rgba: Vec<u8>,
}

#[derive(Clone, Copy)]
enum Show {
    Still(f64),
    Play { from: f64, speed: f64 },
}

#[derive(Default)]
struct Latest {
    frame: Option<Frame>,
    /// The request whose playback ran to the end of the video.
    ended: Option<u64>,
}

/// Decodes preview frames on its own thread. A new request replaces the old one,
/// so dragging along the timeline never builds up a queue.
pub struct Player {
    requests: Sender<(u64, Show)>,
    latest: Arc<Mutex<Latest>>,
    request: u64,
}

impl Player {
    pub fn new(path: PathBuf, duration: f64, repaint: impl Fn() + Send + 'static) -> Self {
        let (requests, receiver) = channel();
        let latest = Arc::new(Mutex::new(Latest::default()));
        let worker = PlayerThread {
            path,
            duration,
            latest: latest.clone(),
            repaint: Box::new(repaint),
        };
        std::thread::spawn(move || worker.run(&receiver));
        Self {
            requests,
            latest,
            request: 0,
        }
    }

    pub fn still(&mut self, t: f64) {
        self.send(Show::Still(t));
    }

    pub fn play(&mut self, from: f64, speed: f64) {
        self.send(Show::Play { from, speed });
    }

    fn send(&mut self, show: Show) {
        self.request += 1;
        // The thread only stops when this sender is dropped.
        let _ = self.requests.send((self.request, show));
    }

    pub fn take_frame(&self) -> Option<Frame> {
        self.latest.lock().unwrap().frame.take()
    }

    pub fn is_current(&self, frame: &Frame) -> bool {
        frame.request == self.request
    }

    pub fn ended(&self) -> bool {
        self.latest.lock().unwrap().ended == Some(self.request)
    }
}

struct PlayerThread {
    path: PathBuf,
    duration: f64,
    latest: Arc<Mutex<Latest>>,
    repaint: Box<dyn Fn() + Send>,
}

impl PlayerThread {
    fn run(&self, requests: &Receiver<(u64, Show)>) {
        let mut next = requests.recv().ok();
        while let Some(mut current) = next {
            while let Ok(newer) = requests.try_recv() {
                current = newer;
            }
            next = match current {
                (id, Show::Still(t)) => {
                    self.still(id, t);
                    requests.recv().ok()
                }
                (id, Show::Play { from, speed }) => match self.play(id, from, speed, requests) {
                    Next::Request(request) => Some(request),
                    Next::Wait => requests.recv().ok(),
                    Next::Stop => None,
                },
            };
        }
    }

    fn publish(&self, frame: Frame) {
        self.latest.lock().unwrap().frame = Some(frame);
        (self.repaint)();
    }

    fn still(&self, request: u64, time: f64) {
        let at = time.min(self.duration - END_MARGIN).max(0.0);
        if let Some(rgba) = still(&self.path, at, PREVIEW, false) {
            self.publish(Frame {
                time,
                request,
                rgba,
            });
        }
    }

    fn play(&self, request: u64, from: f64, speed: f64, requests: &Receiver<(u64, Show)>) -> Next {
        let mut command = ffmpeg();
        if speed >= KEYFRAME_SPEED {
            command.args(["-skip_frame", "nokey"]);
        }
        let filter = format!(
            "setpts=PTS/{speed},fps={PREVIEW_FPS}:start_time=0,{}",
            fit(PREVIEW)
        );
        command
            .args(["-ss", &from.to_string(), "-i"])
            .arg(&self.path)
            .args(["-map", "0:V:0", "-vf", &filter, "-f", "rawvideo", "-"])
            .stdout(Stdio::piped());
        let Ok(child) = command.spawn() else {
            return Next::Wait;
        };
        let mut child = KillOnDrop(child);
        let mut stdout = child.0.stdout.take().expect("stdout is piped");

        let mut clock: Option<Instant> = None;
        for n in 0u32.. {
            let Some(rgba) = read_frame(&mut stdout, PREVIEW) else {
                self.latest.lock().unwrap().ended = Some(request);
                (self.repaint)();
                return Next::Wait;
            };
            match requests.try_recv() {
                Ok(newer) => return Next::Request(newer),
                Err(TryRecvError::Disconnected) => return Next::Stop,
                Err(TryRecvError::Empty) => {}
            }
            let offset = Duration::from_secs_f64(f64::from(n) / PREVIEW_FPS);
            let now = Instant::now();
            match clock {
                Some(start) if start + offset > now => {
                    std::thread::sleep(start + offset - now);
                }
                // The first frame, or decoding fell behind: go on from here
                // instead of rushing to catch up.
                _ => clock = now.checked_sub(offset),
            }
            self.publish(Frame {
                time: (from + f64::from(n) * speed / PREVIEW_FPS).min(self.duration),
                request,
                rgba,
            });
        }
        Next::Wait
    }
}

enum Next {
    Request((u64, Show)),
    Wait,
    Stop,
}

struct KillOnDrop(Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Decodes the frame at `t`, or with `keyframe` the closest one that is quick to get.
fn still(path: &Path, t: f64, size: (usize, usize), keyframe: bool) -> Option<Vec<u8>> {
    let mut command = ffmpeg();
    if keyframe {
        command.args(["-noaccurate_seek", "-skip_frame", "nokey"]);
    }
    let output = command
        .args(["-ss", &t.to_string(), "-i"])
        .arg(path)
        .args(["-map", "0:V:0", "-frames:v", "1", "-vf", &fit(size)])
        .args(["-f", "rawvideo", "-"])
        .stdout(Stdio::piped())
        .output()
        .ok()?;
    read_frame(&mut output.stdout.as_slice(), size)
}

/// Decodes `count` evenly spaced thumbnails, sending each with its position.
/// Stops when the receiver is dropped.
pub fn thumbnails(
    path: PathBuf,
    duration: f64,
    count: usize,
    repaint: impl Fn() + Send + Sync + 'static,
) -> Receiver<(usize, Vec<u8>)> {
    const WORKERS: usize = 3;
    let (sender, receiver) = channel();
    let repaint = Arc::new(repaint);
    for worker in 0..WORKERS {
        let (path, sender, repaint) = (path.clone(), sender.clone(), repaint.clone());
        std::thread::spawn(move || {
            for i in (worker..count).step_by(WORKERS) {
                let t = (i as f64 + 0.5) * duration / count as f64;
                let Some(rgba) = still(&path, t, THUMB, true) else {
                    continue;
                };
                if sender.send((i, rgba)).is_err() {
                    return;
                }
                repaint();
            }
        });
    }
    receiver
}

#[derive(Clone, Debug)]
pub struct Clip {
    pub start: f64,
    pub end: f64,
    pub output: PathBuf,
}

/// Picks an output path for each session that does not overwrite anything.
pub fn clips(source: &Path, folder: &Path, sessions: &[(f64, f64, &str)]) -> Vec<Clip> {
    let stem = source.file_stem().unwrap_or_default().to_string_lossy();
    let extension = source.extension().unwrap_or_default().to_string_lossy();
    sessions
        .iter()
        .enumerate()
        .map(|(i, &(start, end, name))| {
            let mut base = format!("{stem}_{:02}", i + 1);
            let name = safe_name(name);
            if !name.is_empty() {
                base = format!("{base} {name}");
            }
            let mut output = folder.join(format!("{base}.{extension}"));
            for n in 2.. {
                if !output.exists() {
                    break;
                }
                output = folder.join(format!("{base} ({n}).{extension}"));
            }
            Clip { start, end, output }
        })
        .collect()
}

/// Drops the characters Windows does not allow in file names.
fn safe_name(name: &str) -> String {
    let kept: String = name
        .chars()
        .filter(|c| !c.is_control() && !r#"<>:"/\|?*"#.contains(*c))
        .collect();
    kept.trim().trim_end_matches('.').to_owned()
}

/// Copies one clip out of `source` without re-encoding. The copy starts at the
/// last keyframe before `clip.start`, so it can begin slightly early.
fn export_clip(
    source: &Path,
    clip: &Clip,
    cancel: &AtomicBool,
    progress: impl Fn(f64),
) -> Result<()> {
    let length = clip.end - clip.start;
    let mut child = ffmpeg()
        .args(["-v", "error", "-n", "-ss", &clip.start.to_string(), "-i"])
        .arg(source)
        .args(["-t", &length.to_string()])
        // Cameras add data tracks that ffmpeg cannot copy, so take only these.
        .args(["-map", "0:V:0", "-map", "0:a?", "-c", "copy"])
        .args(["-avoid_negative_ts", "make_zero", "-progress", "pipe:1"])
        .arg(&clip.output)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map(KillOnDrop)
        .context("Could not run ffmpeg")?;

    let mut stderr = child.0.stderr.take().expect("stderr is piped");
    let errors = std::thread::spawn(move || {
        let mut text = Vec::new();
        let _ = stderr.read_to_end(&mut text);
        String::from_utf8_lossy(&text).trim().to_owned()
    });
    let stdout = child.0.stdout.take().expect("stdout is piped");
    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        if let Some(Ok(us)) = line.strip_prefix("out_time_us=").map(str::parse::<f64>) {
            progress((us / 1e6 / length).clamp(0.0, 1.0));
        }
    }
    let cancelled = cancel.load(Ordering::Relaxed);
    if cancelled {
        let _ = child.0.kill();
    }
    let status = child.0.wait()?;
    let errors = errors.join().unwrap_or_default();
    if cancelled || !status.success() {
        let _ = std::fs::remove_file(&clip.output);
        if cancelled {
            bail!("Cancelled");
        }
        bail!("Could not write {}: {errors}", clip.output.display());
    }
    Ok(())
}

/// A running export of several clips.
pub struct Export {
    pub total: usize,
    pub folder: PathBuf,
    state: Arc<Mutex<ExportState>>,
    cancel: Arc<AtomicBool>,
}

#[derive(Clone, Default)]
pub struct ExportState {
    /// Finished clips, plus the finished part of the current one.
    pub done: f64,
    pub result: Option<Result<(), String>>,
}

impl Export {
    pub fn start(
        source: PathBuf,
        folder: PathBuf,
        clips: Vec<Clip>,
        repaint: impl Fn() + Send + 'static,
    ) -> Self {
        let export = Self {
            total: clips.len(),
            folder,
            state: Arc::default(),
            cancel: Arc::default(),
        };
        let (state, cancel) = (export.state.clone(), export.cancel.clone());
        std::thread::spawn(move || {
            let result = clips.iter().enumerate().try_for_each(|(i, clip)| {
                export_clip(&source, clip, &cancel, |part| {
                    state.lock().unwrap().done = i as f64 + part;
                    repaint();
                })
            });
            state.lock().unwrap().result = Some(result.map_err(|e| format!("{e:#}")));
            repaint();
        });
        export
    }

    pub fn state(&self) -> ExportState {
        self.state.lock().unwrap().clone()
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 20 second test video with a keyframe every second.
    fn sample(name: &str) -> (PathBuf, PathBuf) {
        let folder = std::env::temp_dir().join(format!("splitter-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("court 1.mp4");
        let status = ffmpeg()
            .args(["-f", "lavfi", "-i", "testsrc=s=320x180:r=30:d=20"])
            .args(["-f", "lavfi", "-i", "sine=d=20"])
            .args(["-c:v", "mpeg4", "-g", "30", "-c:a", "aac"])
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success());
        (folder, path)
    }

    fn wait_for<T>(mut check: impl FnMut() -> Option<T>) -> T {
        let start = Instant::now();
        loop {
            if let Some(value) = check() {
                return value;
            }
            assert!(start.elapsed() < Duration::from_secs(20), "timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn durations_are_parsed() {
        let text = "  Duration: 01:02:03.50, start: 0.000000, bitrate: 1 kb/s";
        assert_eq!(parse_duration(text), Some(3723.5));
        assert_eq!(parse_duration("Duration: N/A, start"), None);
    }

    #[test]
    fn names_are_safe_and_nothing_is_overwritten() {
        assert_eq!(safe_name(" vs. A/B: final? "), "vs. AB final");
        let (folder, path) = sample("names");
        std::fs::write(folder.join("court 1_01.mp4"), "").unwrap();
        let clips = clips(&path, &folder, &[(0.0, 1.0, ""), (1.0, 2.0, "Ann")]);
        assert_eq!(clips[0].output, folder.join("court 1_01 (2).mp4"));
        assert_eq!(clips[1].output, folder.join("court 1_02 Ann.mp4"));
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn exported_clips_have_the_marked_length() {
        let (folder, path) = sample("export");
        assert!((duration(&path).unwrap() - 20.0).abs() < 0.2);
        let clips = clips(&path, &folder, &[(2.0, 7.0, ""), (10.5, 20.0, "last")]);
        let export = Export::start(path, folder.clone(), clips.clone(), || ());
        wait_for(|| export.state().result).unwrap();
        // The second one starts at the keyframe half a second earlier.
        for (clip, expected) in clips.iter().zip([5.0, 10.0]) {
            let actual = duration(&clip.output).unwrap();
            assert!((actual - expected).abs() < 0.2, "{actual} vs {expected}");
        }
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_failed_export_reports_the_error() {
        let (folder, path) = sample("failure");
        let missing = folder.join("missing");
        let clips = clips(&path, &missing, &[(0.0, 5.0, "")]);
        let export = Export::start(path, missing, clips, || ());
        let error = wait_for(|| export.state().result).unwrap_err();
        assert!(error.contains("Could not write"), "{error}");
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn the_player_shows_stills_and_plays_to_the_end() {
        let (folder, path) = sample("player");
        let mut player = Player::new(path.clone(), 20.0, || ());
        player.still(3.0);
        player.still(20.0);
        let frame = wait_for(|| player.take_frame().filter(|f| player.is_current(f)));
        assert_eq!(frame.time, 20.0);
        assert!(frame.rgba.iter().any(|&b| b != frame.rgba[0]));

        player.play(4.0, 16.0);
        let started = Instant::now();
        let frame = wait_for(|| player.take_frame().filter(|f| player.is_current(f)));
        assert!((4.0..8.0).contains(&frame.time), "{}", frame.time);
        wait_for(|| player.ended().then_some(()));
        let took = started.elapsed().as_secs_f64();
        assert!((0.7..5.0).contains(&took), "16 seconds at 16x took {took}");

        let thumbs: Vec<_> = thumbnails(path, 20.0, 5, || ()).iter().collect();
        assert_eq!(thumbs.len(), 5);
        std::fs::remove_dir_all(folder).unwrap();
    }
}
