//! The opened videos, laid end to end on one timeline. All times are in seconds.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};

/// Leftovers shorter than this at the edge of a video are not worth cutting out.
const SLIVER: f64 = 0.05;

#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    pub path: PathBuf,
    pub duration: f64,
    /// Describes the streams. Only videos with the same format can be joined.
    pub format: String,
}

impl Source {
    pub fn name(&self) -> String {
        file_name(&self.path)
    }
}

/// A piece of one video, in that video's own time.
#[derive(Clone, Debug, PartialEq)]
pub struct Segment {
    pub source: Source,
    pub start: f64,
    pub end: f64,
}

#[derive(Clone, Default)]
pub struct Reel {
    pub sources: Vec<Source>,
}

impl Reel {
    pub fn duration(&self) -> f64 {
        self.sources.iter().map(|s| s.duration).sum()
    }

    /// Where each video starts on the timeline.
    pub fn offsets(&self) -> impl Iterator<Item = f64> {
        self.sources.iter().scan(0.0, |next, source| {
            let offset = *next;
            *next += source.duration;
            Some(offset)
        })
    }

    /// Returns which video is at `t`, and where that video starts.
    pub fn at(&self, t: f64) -> (usize, f64) {
        self.offsets()
            .enumerate()
            .take_while(|&(_, offset)| offset <= t)
            .last()
            .unwrap_or((0, 0.0))
    }

    /// Cuts a range of the timeline into one piece for each video it touches.
    pub fn segments(&self, start: f64, end: f64) -> Vec<Segment> {
        self.sources
            .iter()
            .zip(self.offsets())
            .map(|(source, offset)| Segment {
                source: source.clone(),
                start: (start - offset).max(0.0),
                end: (end - offset).min(source.duration),
            })
            .filter(|segment| segment.end - segment.start > SLIVER)
            .collect()
    }
}

pub fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// Orders names the way people number them, so `clip 2` comes before `clip 10`.
pub fn compare_names(a: &str, b: &str) -> Ordering {
    let (a, b) = (a.to_lowercase(), b.to_lowercase());
    let (mut a, mut b) = (a.as_str(), b.as_str());
    loop {
        let (x, y) = (take_chunk(&mut a), take_chunk(&mut b));
        let order = match (x.parse::<u64>(), y.parse::<u64>()) {
            (Ok(x), Ok(y)) => x.cmp(&y),
            _ => x.cmp(y),
        };
        if order.is_ne() || (x.is_empty() && y.is_empty()) {
            return order;
        }
    }
}

/// Takes a run of digits, or a run of anything else, off the front.
fn take_chunk<'a>(text: &mut &'a str) -> &'a str {
    let digits = text.starts_with(|c: char| c.is_ascii_digit());
    let end = text
        .find(|c: char| c.is_ascii_digit() != digits)
        .unwrap_or(text.len());
    let (chunk, rest) = text.split_at(end);
    *text = rest;
    chunk
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reel() -> Reel {
        let source = |name: &str, duration| Source {
            path: name.into(),
            duration,
            format: String::new(),
        };
        Reel {
            sources: vec![source("a", 10.0), source("b", 20.0), source("c", 5.0)],
        }
    }

    #[test]
    fn times_map_to_the_right_video() {
        let reel = reel();
        assert_eq!(reel.duration(), 35.0);
        assert_eq!(reel.at(0.0), (0, 0.0));
        assert_eq!(reel.at(9.9), (0, 0.0));
        assert_eq!(reel.at(10.0), (1, 10.0));
        assert_eq!(reel.at(35.0), (2, 30.0));
    }

    #[test]
    fn ranges_are_cut_at_video_boundaries() {
        let pieces = |start, end| -> Vec<_> {
            reel()
                .segments(start, end)
                .iter()
                .map(|s| (s.source.name(), s.start, s.end))
                .collect()
        };
        assert_eq!(pieces(2.0, 8.0), [("a".into(), 2.0, 8.0)]);
        assert_eq!(pieces(10.0, 30.0), [("b".into(), 0.0, 20.0)]);
        assert_eq!(
            pieces(8.0, 32.0),
            [
                ("a".into(), 8.0, 10.0),
                ("b".into(), 0.0, 20.0),
                ("c".into(), 0.0, 2.0)
            ]
        );
        // A mark a hair past the boundary does not add an empty piece.
        assert_eq!(pieces(2.0, 10.01), [("a".into(), 2.0, 10.0)]);
    }

    #[test]
    fn names_sort_by_number() {
        let mut names = ["clip 10.mp4", "Clip 2.mp4", "clip 1.mp4", "a.mp4"];
        names.sort_by(|a, b| compare_names(a, b));
        assert_eq!(names, ["a.mp4", "clip 1.mp4", "Clip 2.mp4", "clip 10.mp4"]);
    }
}
