//! Everything that touches the video goes through the ffmpeg executable.

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};

use crate::rallylog::Rallylog;
use crate::reel::{Reel, Segment, Source};

/// Every preview frame is letterboxed to this size, so no video size is needed.
pub const PREVIEW: (usize, usize) = (1280, 720);
pub const THUMB: (usize, usize) = (160, 90);

const PREVIEW_FPS: f64 = 30.0;
/// From this speed on, playback decodes only keyframes so it can keep up.
const KEYFRAME_SPEED: f64 = 8.0;
/// Stills are taken this far from the end at the latest, where a frame exists.
const END_MARGIN: f64 = 0.1;

/// The folder for the small files, inside the folder the user picked.
pub const SMALL_FOLDER: &str = "for rallylog";
/// rallylog uses a file as it is only if it is no larger or faster than this.
const SMALL_FILTER: &str =
    "fps=30:start_time=0,scale=-2:'trunc(min(720,ih)/2)*2':out_range=tv,format=yuv420p";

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

/// Reads the length and format of a video.
pub fn open(path: PathBuf) -> Result<Source> {
    // Without an output file ffmpeg prints what it knows and exits with an error.
    let output = ffmpeg()
        .arg("-i")
        .arg(&path)
        .stderr(Stdio::piped())
        .output()
        .context("Could not run ffmpeg. Keep ffmpeg.exe in the same folder as this program")?;
    let text = String::from_utf8_lossy(&output.stderr);
    let format = parse_format(&text)
        .with_context(|| format!("{} is not a video ffmpeg can read", path.display()))?;
    let duration = parse_duration(&text)
        .with_context(|| format!("{} does not say how long it is", path.display()))?;
    Ok(Source {
        path,
        duration,
        format,
    })
}

/// Keeps what has to match before videos can be joined without re-encoding.
/// Bit rate and average frame rate differ between takes and do not matter.
fn parse_format(text: &str) -> Option<String> {
    let stream = text
        .lines()
        .filter(|line| !line.contains("(attached pic)"))
        .find_map(|line| line.split_once("Video: "))?
        .1
        .replace("(default)", "");
    let mut kept: Vec<_> = stream
        .split(',')
        .map(str::trim)
        .filter(|d| {
            ![" kb/s", " fps", " tbr"]
                .iter()
                .any(|unit| d.ends_with(unit))
        })
        .collect();
    kept.extend(
        text.lines()
            .map(str::trim)
            .find(|line| line.starts_with("displaymatrix:")),
    );
    Some(kept.join(", "))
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
    pub fn new(reel: Reel, repaint: impl Fn() + Send + 'static) -> Self {
        let (requests, receiver) = channel();
        let latest = Arc::new(Mutex::new(Latest::default()));
        let worker = PlayerThread {
            reel,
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
    reel: Reel,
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
        if let Some(rgba) = still(&self.reel, time, PREVIEW, false) {
            self.publish(Frame {
                time,
                request,
                rgba,
            });
        }
    }

    fn play(&self, request: u64, from: f64, speed: f64, requests: &Receiver<(u64, Show)>) -> Next {
        let mut clock = Clock::default();
        let mut position = from;
        // Each video has its own ffmpeg, started when the one before it ends.
        for segment in self.reel.segments(from, self.reel.duration()) {
            let length = segment.end - segment.start;
            let Ok((_child, mut stdout)) = play_segment(&segment, speed) else {
                return Next::Wait;
            };
            for n in 0u32.. {
                let Some(rgba) = read_frame(&mut stdout, PREVIEW) else {
                    break;
                };
                match requests.try_recv() {
                    Ok(newer) => return Next::Request(newer),
                    Err(TryRecvError::Disconnected) => return Next::Stop,
                    Err(TryRecvError::Empty) => {}
                }
                clock.wait();
                self.publish(Frame {
                    time: position + (f64::from(n) * speed / PREVIEW_FPS).min(length),
                    request,
                    rgba,
                });
            }
            position += length;
        }
        self.latest.lock().unwrap().ended = Some(request);
        (self.repaint)();
        Next::Wait
    }
}

/// Starts decoding a segment as raw preview frames, already sped up.
fn play_segment(segment: &Segment, speed: f64) -> std::io::Result<(KillOnDrop, ChildStdout)> {
    let mut command = ffmpeg();
    if speed >= KEYFRAME_SPEED {
        command.args(["-skip_frame", "nokey"]);
    }
    let filter = format!(
        "setpts=PTS/{speed},fps={PREVIEW_FPS}:start_time=0,{}",
        fit(PREVIEW)
    );
    let mut child = command
        .args(["-ss", &segment.start.to_string(), "-i"])
        .arg(&segment.source.path)
        .args(["-map", "0:V:0", "-vf", &filter, "-f", "rawvideo", "-"])
        .stdout(Stdio::piped())
        .spawn()?;
    let stdout = child.stdout.take().expect("stdout is piped");
    Ok((KillOnDrop(child), stdout))
}

/// Spaces frames evenly. When decoding falls behind, it goes on from there
/// instead of rushing to catch up.
#[derive(Default)]
struct Clock {
    next: Option<Instant>,
}

impl Clock {
    fn wait(&mut self) {
        let now = Instant::now();
        let due = self.next.unwrap_or(now).max(now);
        std::thread::sleep(due - now);
        self.next = Some(due + Duration::from_secs_f64(1.0 / PREVIEW_FPS));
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
fn still(reel: &Reel, t: f64, size: (usize, usize), keyframe: bool) -> Option<Vec<u8>> {
    let (index, offset) = reel.at(t);
    let source = reel.sources.get(index)?;
    let at = (t - offset).min(source.duration - END_MARGIN).max(0.0);
    let mut command = ffmpeg();
    if keyframe {
        command.args(["-noaccurate_seek", "-skip_frame", "nokey"]);
    }
    let output = command
        .args(["-ss", &at.to_string(), "-i"])
        .arg(&source.path)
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
    reel: Reel,
    count: usize,
    repaint: impl Fn() + Send + Sync + 'static,
) -> Receiver<(usize, Vec<u8>)> {
    const WORKERS: usize = 3;
    let (sender, receiver) = channel();
    let duration = reel.duration();
    let repaint = Arc::new(repaint);
    for worker in 0..WORKERS {
        let (reel, sender, repaint) = (reel.clone(), sender.clone(), repaint.clone());
        std::thread::spawn(move || {
            for i in (worker..count).step_by(WORKERS) {
                let t = (i as f64 + 0.5) * duration / count as f64;
                let Some(rgba) = still(&reel, t, THUMB, true) else {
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

/// One session to export, made of one or more pieces.
#[derive(Clone, Debug)]
pub struct Clip {
    pub segments: Vec<Segment>,
    /// The small file for rallylog, if wanted.
    pub small: Option<PathBuf>,
    /// The full-quality file, if wanted.
    pub full: Option<PathBuf>,
}

/// A session as the user marked it.
#[derive(Clone, Default)]
pub struct Request {
    pub segments: Vec<Segment>,
    /// The start of the file name. By default it is made from the first video.
    pub file: Option<String>,
    /// Added to the file name.
    pub name: String,
}

/// Which files to make for each session.
#[derive(Clone, Copy)]
pub struct Quality {
    pub small: bool,
    pub full: bool,
}

impl Clip {
    fn duration(&self) -> f64 {
        self.segments.iter().map(|s| s.end - s.start).sum()
    }
}

/// Plans the files for each session. They never overwrite anything.
pub fn clips(folder: &Path, sessions: Vec<Request>, quality: Quality) -> Result<Vec<Clip>> {
    let mut clips: Vec<Clip> = Vec::new();
    for (i, session) in sessions.into_iter().enumerate() {
        let segments = session.segments;
        let number = i + 1;
        let first = &segments
            .first()
            .with_context(|| format!("Session {number} is empty"))?
            .source;
        if let Some(other) = segments.iter().find(|s| s.source.format != first.format) {
            bail!(
                "Session {number} joins {} and {}, which were recorded with different settings",
                first.name(),
                other.source.name()
            );
        }
        let mut base = match session.file {
            Some(file) => safe_name(&file),
            None => {
                let stem = first.path.file_stem().unwrap_or_default();
                format!("{}_{number:02}", stem.to_string_lossy())
            }
        };
        let name = safe_name(&session.name);
        if !name.is_empty() {
            base = format!("{base} {name}");
        }
        // Both files always get the same name, so check both places.
        let paths = |file: String| (folder.join(SMALL_FOLDER).join(&file), folder.join(&file));
        let (mut small, mut full) = paths(format!("{base}.mp4"));
        for n in 2.. {
            if !small.exists() && !full.exists() {
                break;
            }
            (small, full) = paths(format!("{base} ({n}).mp4"));
        }
        clips.push(Clip {
            segments,
            small: quality.small.then_some(small),
            full: quality.full.then_some(full),
        });
    }
    Ok(clips)
}

/// Drops the characters Windows does not allow in file names.
fn safe_name(name: &str) -> String {
    let kept: String = name
        .chars()
        .filter(|c| !c.is_control() && !r#"<>:"/\|?*"#.contains(*c))
        .collect();
    kept.trim().trim_end_matches('.').to_owned()
}

/// Writes the full-quality file without re-encoding.
fn export_full(
    clip: &Clip,
    output: &Path,
    cancel: &AtomicBool,
    progress: impl Fn(f64),
) -> Result<()> {
    let result = match clip.segments.as_slice() {
        [segment] => copy_segment(segment, output, cancel, progress),
        _ => join_segments(clip, output, cancel, progress),
    };
    clean_up(result, output)
}

/// Encodes the small file for rallylog.
fn export_small(
    clip: &Clip,
    output: &Path,
    cancel: &AtomicBool,
    progress: impl Fn(f64),
) -> Result<()> {
    if let Some(folder) = output.parent() {
        std::fs::create_dir_all(folder)
            .with_context(|| format!("Could not create the folder {}", folder.display()))?;
    }
    let mut command = ffmpeg();
    command.args(["-v", "error", "-n"]);
    let inputs = if let Some(full) = &clip.full {
        // The full file can start before the mark. Encoding that file, not the
        // recording, keeps times in both the same.
        command.arg("-i").arg(full);
        let source = open(full.clone())?;
        vec![Segment {
            start: 0.0,
            end: source.duration,
            source,
        }]
    } else {
        for segment in &clip.segments {
            command
                .args(["-ss", &segment.start.to_string()])
                .args(["-t", &(segment.end - segment.start).to_string(), "-i"])
                .arg(&segment.source.path);
        }
        clip.segments.clone()
    };
    // Remember where the picture came from, so that times in the small file can
    // be found in full quality again.
    command.args(["-metadata", &format!("comment={}", origin(&inputs))]);
    let mut filter = String::new();
    for i in 0..inputs.len() {
        filter += &format!("[{i}:V:0]{SMALL_FILTER}[v{i}];");
    }
    for i in 0..inputs.len() {
        filter += &format!("[v{i}]");
    }
    filter += &format!("concat=n={}:v=1[out]", inputs.len());
    command
        .args(["-filter_complex", &filter, "-map", "[out]"])
        .args(["-c:v", "libx264", "-preset", "veryfast", "-crf", "23"])
        .args(["-maxrate", "4M", "-bufsize", "8M"])
        // A keyframe every second keeps seeking quick in the browser.
        .args(["-g", "30", "-movflags", "+faststart"]);
    let result = run_export(command, output, clip.duration(), cancel, progress);
    clean_up(result, output)
}

/// Lists the pieces with their times in seconds: `a.mp4 6.200-60.000; b.mp4 0.000-9.500`.
fn origin(segments: &[Segment]) -> String {
    let pieces: Vec<_> = segments
        .iter()
        .map(|s| format!("{} {:.3}-{:.3}", s.source.name(), s.start, s.end))
        .collect();
    pieces.join("; ")
}

/// Deletes the unfinished file of a failed export and says which one it was.
fn clean_up(result: Result<()>, output: &Path) -> Result<()> {
    if result.is_err() {
        let _ = std::fs::remove_file(output);
    }
    result.with_context(|| format!("Could not write {}", output.display()))
}

/// Copies the pieces to a temporary folder first and then joins those files.
/// ffmpeg can also cut and join in one go, but cuts between keyframes then
/// leave overlapping timestamps.
fn join_segments(
    clip: &Clip,
    output: &Path,
    cancel: &AtomicBool,
    progress: impl Fn(f64),
) -> Result<()> {
    let folder = TempFolder::create(output.with_extension("parts"))?;
    let mut list = String::new();
    let mut copied = 0.0;
    for (i, segment) in clip.segments.iter().enumerate() {
        let name = format!("{i}.mp4");
        let length = segment.end - segment.start;
        copy_segment(segment, &folder.0.join(&name), cancel, |part| {
            progress((copied + part * length) / clip.duration() / 2.0);
        })?;
        copied += length;
        list += &format!("file '{name}'\n");
    }
    let list_path = folder.0.join("list.txt");
    std::fs::write(&list_path, list)?;

    let mut command = ffmpeg();
    command
        .args(["-v", "error", "-n", "-f", "concat", "-i"])
        .arg(&list_path)
        // The list has no metadata, so take the recording date from the first piece.
        .arg("-i")
        .arg(folder.0.join("0.mp4"))
        .args(["-map", "0", "-map_metadata", "1", "-c", "copy"]);
    run_export(command, output, clip.duration(), cancel, |part| {
        progress(0.5 + part / 2.0);
    })
}

/// A folder that is deleted again when this is dropped.
struct TempFolder(PathBuf);

impl TempFolder {
    /// Fails if the folder exists, so it never deletes files of the user.
    fn create(path: PathBuf) -> Result<Self> {
        std::fs::create_dir(&path)
            .with_context(|| format!("Could not create the folder {}", path.display()))?;
        Ok(Self(path))
    }
}

impl Drop for TempFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Copies the picture of a piece, without sound. The copy starts at the last
/// keyframe before the piece, so it can begin slightly early.
fn copy_segment(
    segment: &Segment,
    output: &Path,
    cancel: &AtomicBool,
    progress: impl Fn(f64),
) -> Result<()> {
    let length = segment.end - segment.start;
    let mut command = ffmpeg();
    command
        .args(["-v", "error", "-n", "-ss", &segment.start.to_string(), "-i"])
        .arg(&segment.source.path)
        .args(["-t", &length.to_string(), "-map", "0:V:0", "-c", "copy"])
        .args(["-avoid_negative_ts", "make_zero"]);
    run_export(command, output, length, cancel, progress)
}

/// Runs an ffmpeg command that writes `length` seconds of video to `output`.
fn run_export(
    mut command: Command,
    output: &Path,
    length: f64,
    cancel: &AtomicBool,
    progress: impl Fn(f64),
) -> Result<()> {
    let mut child = command
        .args(["-progress", "pipe:1"])
        .arg(output)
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
    if cancel.load(Ordering::Relaxed) {
        bail!("The export was cancelled");
    }
    let status = child.0.wait()?;
    let errors = errors.join().unwrap_or_default();
    ensure!(status.success(), "{errors}");
    Ok(())
}

/// A running export of several clips.
pub struct Export {
    pub total: usize,
    pub folder: PathBuf,
    state: Arc<Mutex<ExportState>>,
    cancel: Arc<AtomicBool>,
}

/// What an export is doing, in this order.
#[derive(Clone, Copy, Default, PartialEq)]
pub enum Stage {
    Full,
    #[default]
    Small,
    Send,
}

#[derive(Clone, Default)]
pub struct ExportState {
    pub stage: Stage,
    /// Finished files, plus the finished part of the current one.
    pub done: f64,
    /// How many sessions rallylog has received.
    pub sent: usize,
    /// Files that were written but that rallylog did not receive.
    pub unsent: Vec<PathBuf>,
    pub result: Option<Result<(), String>>,
}

impl Export {
    /// Writes the files of each clip. With an address, the small ones then go
    /// to rallylog.
    pub fn start(
        folder: PathBuf,
        clips: Vec<Clip>,
        send_to: Option<String>,
        repaint: impl Fn() + Send + 'static,
    ) -> Self {
        Self::spawn(clips.len(), folder, repaint, move |run| {
            let rallylog = send_to.as_deref().map(Rallylog::connect).transpose()?;
            for (i, clip) in clips.iter().enumerate() {
                if let Some(full) = &clip.full {
                    let progress = |part| run.report(Stage::Full, i as f64 + part);
                    export_full(clip, full, run.cancel, progress)?;
                }
            }
            let mut small_files = Vec::new();
            for (i, clip) in clips.iter().enumerate() {
                if let Some(small) = &clip.small {
                    run.report(Stage::Small, i as f64);
                    let progress = |part| run.report(Stage::Small, i as f64 + part);
                    export_small(clip, small, run.cancel, progress)?;
                    small_files.push(small.clone());
                }
            }
            match rallylog {
                Some(rallylog) => run.send(&rallylog, small_files),
                None => Ok(()),
            }
        })
    }

    /// Sends files that were written before.
    pub fn send(
        folder: PathBuf,
        files: Vec<PathBuf>,
        address: String,
        repaint: impl Fn() + Send + 'static,
    ) -> Self {
        Self::spawn(files.len(), folder, repaint, move |run| {
            run.state.lock().unwrap().unsent.clone_from(&files);
            run.send(&Rallylog::connect(&address)?, files)
        })
    }

    fn spawn(
        total: usize,
        folder: PathBuf,
        repaint: impl Fn() + Send + 'static,
        work: impl FnOnce(&Run) -> Result<()> + Send + 'static,
    ) -> Self {
        let export = Self {
            total,
            folder,
            state: Arc::default(),
            cancel: Arc::default(),
        };
        let (state, cancel) = (export.state.clone(), export.cancel.clone());
        std::thread::spawn(move || {
            let result = work(&Run {
                state: &state,
                cancel: &cancel,
                repaint: &repaint,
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

/// The export as its own thread sees it.
struct Run<'a> {
    state: &'a Mutex<ExportState>,
    cancel: &'a AtomicBool,
    repaint: &'a dyn Fn(),
}

impl Run<'_> {
    fn report(&self, stage: Stage, done: f64) {
        let mut state = self.state.lock().unwrap();
        state.stage = stage;
        state.done = done;
        drop(state);
        (self.repaint)();
    }

    /// Sends the files one by one and keeps track of the ones still to go.
    fn send(&self, rallylog: &Rallylog, files: Vec<PathBuf>) -> Result<()> {
        self.state.lock().unwrap().unsent.clone_from(&files);
        for (i, file) in files.iter().enumerate() {
            self.report(Stage::Send, i as f64);
            let progress = |part| self.report(Stage::Send, i as f64 + part);
            rallylog.send(file, self.cancel, progress)?;
            let mut state = self.state.lock().unwrap();
            state.sent += 1;
            state.unsent.remove(0);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Makes a folder with 20 second test videos that have a keyframe every second.
    fn samples(test: &str, sizes: &[&str]) -> (PathBuf, Reel) {
        let folder = std::env::temp_dir().join(format!("splitter-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let mut reel = Reel::default();
        for (i, size) in sizes.iter().enumerate() {
            let path = folder.join(format!("court's {}.mp4", i + 1));
            let status = ffmpeg()
                .args(["-f", "lavfi", "-i", &format!("testsrc=s={size}:r=30:d=20")])
                .args(["-f", "lavfi", "-i", "sine=d=20"])
                .args(["-c:v", "mpeg4", "-g", "30", "-c:a", "aac"])
                .arg(&path)
                .status()
                .unwrap();
            assert!(status.success());
            reel.sources.push(open(path).unwrap());
        }
        (folder, reel)
    }

    const SMALL: Quality = Quality {
        small: true,
        full: false,
    };
    const FULL: Quality = Quality {
        small: false,
        full: true,
    };

    fn request(segments: Vec<Segment>, name: &str) -> Request {
        Request {
            segments,
            file: None,
            name: name.to_owned(),
        }
    }

    fn comment(path: &Path) -> String {
        let output = ffmpeg()
            .arg("-i")
            .arg(path)
            .stderr(Stdio::piped())
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stderr).into_owned();
        let line = text
            .lines()
            .find(|l| l.trim().starts_with("comment"))
            .unwrap();
        line.split_once(": ").unwrap().1.to_owned()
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

    fn export(folder: &Path, clips: Vec<Clip>) -> Result<(), String> {
        let export = Export::start(folder.to_owned(), clips, None, || ());
        wait_for(|| export.state().result)
    }

    /// Decodes every frame that is stored, without filling gaps.
    fn count_frames(path: &Path, skip: &str) -> usize {
        let output = ffmpeg()
            .args(["-skip_frame", skip])
            .arg("-i")
            .arg(path)
            .args(["-vf", "scale=16:16,format=gray", "-fps_mode", "passthrough"])
            .args(["-f", "rawvideo", "-"])
            .stdout(Stdio::piped())
            .output()
            .unwrap();
        output.stdout.len() / (16 * 16)
    }

    #[test]
    fn stream_information_is_parsed() {
        let text = "  Duration: 01:02:03.50, start: 0.000000, bitrate: 1 kb/s
  Stream #0:0(und): Video: h264 (High), yuv420p, 1920x1080, 8 kb/s, 59.94 fps, 59.94 tbr, 60k tbn (default)
      displaymatrix: rotation of 90.00 degrees
  Stream #0:1(und): Audio: aac (LC), 48000 Hz, stereo, fltp, 128 kb/s (default)";
        assert_eq!(parse_duration(text), Some(3723.5));
        assert_eq!(parse_duration("Duration: N/A, start"), None);
        assert_eq!(
            parse_format(text).unwrap(),
            "h264 (High), yuv420p, 1920x1080, 60k tbn, displaymatrix: rotation of 90.00 degrees"
        );
        assert_eq!(parse_format("Stream #0:0: Audio: mp3"), None);
    }

    #[test]
    fn names_are_safe_and_nothing_is_overwritten() {
        assert_eq!(safe_name(" vs. A/B: final? "), "vs. AB final");
        let (folder, reel) = samples("names", &["320x180"]);
        std::fs::write(folder.join("court's 1_01.mp4"), "").unwrap();
        let sessions = vec![
            request(reel.segments(0.0, 1.0), ""),
            request(reel.segments(1.0, 2.0), "Ann"),
            Request {
                file: Some("A/B rally 1".to_owned()),
                ..request(reel.segments(2.0, 3.0), "")
            },
        ];
        let clips = clips(&folder, sessions, SMALL).unwrap();
        let small = folder.join(SMALL_FOLDER);
        assert_eq!(clips[0].small, Some(small.join("court's 1_01 (2).mp4")));
        assert_eq!(clips[1].small, Some(small.join("court's 1_02 Ann.mp4")));
        assert_eq!(clips[2].small, Some(small.join("AB rally 1.mp4")));
        assert_eq!(clips[1].full, None);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn full_files_are_silent_and_have_the_marked_length() {
        let (folder, reel) = samples("export", &["320x180", "320x180"]);
        let mut skipping = reel.segments(3.0, 6.0);
        skipping.extend(reel.segments(10.0, 12.0));
        skipping.extend(reel.segments(30.0, 34.0));
        let clips = clips(
            &folder,
            vec![
                request(reel.segments(2.0, 7.0), ""),
                // Starts at the keyframe half a second earlier.
                request(reel.segments(10.5, 20.0), "late"),
                request(reel.segments(15.0, 25.0), "across"),
                request(skipping, "joined"),
            ],
            FULL,
        )
        .unwrap();
        export(&folder, clips.clone()).unwrap();
        for (clip, seconds) in clips.iter().zip([5usize, 10, 10, 9]) {
            let full = clip.full.as_ref().unwrap();
            let length = open(full.clone()).unwrap().duration;
            assert!(
                (length - seconds as f64).abs() < 0.2,
                "{length} vs {seconds}"
            );
            let frames = count_frames(full, "default");
            assert!(
                frames.abs_diff(seconds * 30) <= 3,
                "{frames} in {seconds} s"
            );
            let sound = ffmpeg()
                .arg("-i")
                .arg(full)
                .args(["-map", "0:a", "-f", "null", "-"])
                .status()
                .unwrap();
            assert!(!sound.success(), "there is an audio track");
        }
        // The temporary folders are gone. Two inputs and four full
        // files are left.
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 6);
        std::fs::remove_dir_all(folder).unwrap();
    }

    fn check_rules_of_rallylog(path: &Path, size: &str, seconds: f64) {
        let video = open(path.to_owned()).unwrap();
        assert!(
            (video.duration - seconds).abs() < 0.05,
            "{}",
            video.duration
        );
        for expected in ["h264", "yuv420p", size] {
            assert!(video.format.contains(expected), "{}", video.format);
        }
        assert!(!video.format.contains("yuv420p10"));
        let frames = count_frames(path, "default");
        let keyframes = count_frames(path, "nokey");
        assert!((frames as f64 / 30.0 - seconds).abs() < 0.05, "{frames}");
        assert!(keyframes >= frames.div_ceil(30), "{keyframes} of {frames}");
    }

    #[test]
    fn small_files_come_straight_from_the_recording() {
        let (folder, reel) = samples("small", &["1920x1080", "1920x1080", "320x180"]);
        let mut joined = reel.segments(2.5, 5.0);
        joined.extend(reel.segments(18.5, 23.0));
        let sessions = vec![
            request(joined, "joined"),
            request(reel.segments(42.5, 45.0), ""),
        ];
        let clips = clips(&folder, sessions, SMALL).unwrap();
        export(&folder, clips.clone()).unwrap();
        // The cuts are exact, although they are not at keyframes.
        let small = |i: usize| clips[i].small.as_ref().unwrap();
        check_rules_of_rallylog(small(0), "1280x720", 7.0);
        check_rules_of_rallylog(small(1), "320x180", 2.5);
        assert_eq!(
            comment(small(0)),
            "court's 1.mp4 2.500-5.000; court's 1.mp4 18.500-20.000; court's 2.mp4 0.000-3.000"
        );
        // Three inputs and the folder with the small files, but no full files.
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 4);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn small_and_full_files_have_the_same_times() {
        let (folder, reel) = samples("both", &["320x180"]);
        let both = Quality {
            small: true,
            full: true,
        };
        let clips = clips(&folder, vec![request(reel.segments(2.5, 6.0), "")], both).unwrap();
        export(&folder, clips.clone()).unwrap();
        let full = clips[0].full.as_ref().unwrap();
        let small = clips[0].small.as_ref().unwrap();
        assert_eq!(small.file_name(), full.file_name());
        assert!(
            comment(small).starts_with("court's 1_01.mp4 0.000-4.0"),
            "{}",
            comment(small)
        );
        let length = open(full.clone()).unwrap().duration;
        check_rules_of_rallylog(small, "320x180", length);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn videos_with_different_settings_are_not_joined() {
        let (folder, reel) = samples("mismatch", &["320x180", "640x360"]);
        let error =
            clips(&folder, vec![request(reel.segments(15.0, 25.0), "")], SMALL).unwrap_err();
        assert!(error.to_string().contains("different settings"), "{error}");
        let separate = vec![
            request(reel.segments(0.0, 5.0), ""),
            request(reel.segments(20.0, 25.0), ""),
        ];
        assert!(clips(&folder, separate, SMALL).is_ok());
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_failed_export_reports_the_error() {
        let (folder, reel) = samples("failure", &["320x180"]);
        let missing = folder.join("missing");
        let clips = clips(&missing, vec![request(reel.segments(0.0, 5.0), "")], FULL).unwrap();
        let error = export(&missing, clips).unwrap_err();
        assert!(error.contains("Could not write"), "{error}");
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn the_player_shows_stills_and_plays_across_videos() {
        let (folder, reel) = samples("player", &["320x180", "640x360"]);
        let mut player = Player::new(reel.clone(), || ());
        player.still(3.0);
        player.still(40.0);
        let frame = wait_for(|| player.take_frame().filter(|f| player.is_current(f)));
        assert_eq!(frame.time, 40.0);
        assert!(frame.rgba.iter().any(|&b| b != frame.rgba[0]));

        player.play(8.0, 16.0);
        let started = Instant::now();
        let mut times = Vec::new();
        wait_for(|| {
            let frame = player.take_frame().filter(|f| player.is_current(f));
            times.extend(frame.map(|f| f.time));
            player.ended().then_some(())
        });
        let took = started.elapsed().as_secs_f64();
        assert!((1.5..8.0).contains(&took), "32 seconds at 16x took {took}");
        assert!(times.is_sorted(), "{times:?}");
        assert!(
            times[0] < 14.0 && times[times.len() - 1] > 34.0,
            "{times:?}"
        );

        let thumbs: Vec<_> = thumbnails(reel, 5, || ()).iter().collect();
        assert_eq!(thumbs.len(), 5);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn small_files_are_sent_and_the_rest_can_follow_later() {
        use crate::rallylog::tests::{CREATED, FULL_DISK, HEALTHY, server};

        let (folder, reel) = samples("send", &["320x180"]);
        let sessions = [(1.0, 3.0), (5.0, 8.0), (10.0, 12.0)];
        let requests = sessions.map(|(a, b)| request(reel.segments(a, b), ""));
        let clips = clips(&folder, requests.to_vec(), SMALL).unwrap();
        let files: Vec<_> = clips.iter().filter_map(|c| c.small.clone()).collect();
        let finish = |export: Export| {
            while export.state().result.is_none() {
                std::thread::sleep(Duration::from_millis(20));
            }
            export.state()
        };

        // The second upload fails, so that one and the third are still to go.
        let (address, _requests) = server(vec![HEALTHY, CREATED, FULL_DISK]);
        let state = finish(Export::start(folder.clone(), clips, Some(address), || ()));
        assert!(state.result.unwrap().unwrap_err().contains("500"));
        assert_eq!(state.sent, 1);
        assert_eq!(state.unsent, files[1..]);
        assert!(files.iter().all(|file| file.exists()));

        let (address, _requests) = server(vec![HEALTHY, CREATED, CREATED]);
        let state = finish(Export::send(folder.clone(), state.unsent, address, || ()));
        assert_eq!(state.result, Some(Ok(())));
        assert_eq!(state.sent, 2);
        assert_eq!(state.unsent, Vec::<PathBuf>::new());

        // Without rallylog nothing is written, and nothing is lost.
        let (address, _requests) = server(vec![FULL_DISK]);
        let more = super::clips(&folder, requests.to_vec(), SMALL).unwrap();
        let file = more[0].small.clone().unwrap();
        let state = finish(Export::start(folder.clone(), more, Some(address), || ()));
        assert!(state.result.unwrap().is_err());
        assert!(!file.exists());
        std::fs::remove_dir_all(folder).unwrap();
    }

    /// Sends to a running rallylog: `RALLYLOG=http://… cargo test -- --ignored`.
    #[test]
    #[ignore = "needs a rallylog"]
    fn a_real_rallylog_takes_the_file() {
        let (folder, reel) = samples("real", &["1280x720"]);
        let clips = clips(
            &folder,
            vec![request(reel.segments(2.0, 9.0), "real")],
            SMALL,
        )
        .unwrap();
        let address = std::env::var("RALLYLOG").unwrap();
        let export = Export::start(folder.clone(), clips, Some(address), || ());
        while export.state().result.is_none() {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(export.state().result, Some(Ok(())));
        assert_eq!(export.state().sent, 1);
        std::fs::remove_dir_all(folder).unwrap();
    }
}
