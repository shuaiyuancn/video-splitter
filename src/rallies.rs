//! Confirmed rallies from rallylog, placed on the opened recordings.

use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

use crate::reel::Reel;

/// Rounding can move times by about a frame. Pieces shorter than this are only
/// that, and a recording may be this much shorter than the file says.
const TOLERANCE: f64 = 0.05;

/// The file that rallylog offers under "Download rallies".
#[derive(Clone, Debug, Deserialize)]
pub struct Rallies {
    pub title: String,
    /// Which parts of which recordings the uploaded file was made from, as
    /// written by `media::origin`. Missing if this app did not make that file.
    source: Option<String>,
    rallies: Vec<Rally>,
}

/// Times are in seconds from the start of the uploaded file.
#[derive(Clone, Copy, Debug, Deserialize)]
struct Rally {
    start_s: f64,
    end_s: f64,
}

/// A stretch of the uploaded file, and where it is on the timeline.
struct Piece {
    in_file: f64,
    in_reel: f64,
    length: f64,
}

impl Rallies {
    pub fn read(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("Could not read {}", path.display()))?;
        let rallies: Self = serde_json::from_str(&text)
            .with_context(|| format!("{} is not a rally file from rallylog", path.display()))?;
        ensure!(
            !rallies.rallies.is_empty(),
            "{} has no confirmed rallies",
            path.display()
        );
        Ok(rallies)
    }

    /// Names the recordings that still have to be opened.
    pub fn missing(&self, reel: &Reel) -> Result<Vec<String>> {
        let mut missing = Vec::new();
        for (name, ..) in self.recordings()? {
            let is_open = reel.sources.iter().any(|s| same_name(&s.name(), &name));
            if !is_open && !missing.contains(&name) {
                missing.push(name);
            }
        }
        if self.source.is_none() && reel.sources.is_empty() {
            missing.push(format!("the full-quality video of {}", self.title));
        }
        Ok(missing)
    }

    /// Returns the parts of each rally on the timeline. A rally has more than
    /// one part only if the session was cut in the middle of it.
    pub fn place(&self, reel: &Reel) -> Result<Vec<Vec<(f64, f64)>>> {
        let pieces = self.pieces(reel)?;
        let mut placed = Vec::new();
        for rally in &self.rallies {
            let parts: Vec<_> = pieces
                .iter()
                .filter_map(|piece| {
                    let start = (rally.start_s - piece.in_file).max(0.0);
                    let end = (rally.end_s - piece.in_file).min(piece.length);
                    (end - start > TOLERANCE)
                        .then_some((piece.in_reel + start, piece.in_reel + end))
                })
                .collect();
            ensure!(
                !parts.is_empty(),
                "The rally at {:.1} s is not in the recordings",
                rally.start_s
            );
            placed.push(parts);
        }
        Ok(placed)
    }

    fn pieces(&self, reel: &Reel) -> Result<Vec<Piece>> {
        if self.source.is_none() {
            ensure!(
                reel.sources.len() == 1,
                "The rally file does not say which recording it belongs to. \
                 Open only the full-quality video of {}",
                self.title
            );
            return Ok(vec![Piece {
                in_file: 0.0,
                in_reel: 0.0,
                length: reel.duration(),
            }]);
        }
        let mut pieces: Vec<Piece> = Vec::new();
        let mut in_file = 0.0;
        for (name, start, end) in self.recordings()? {
            let mut matches = reel
                .sources
                .iter()
                .zip(reel.offsets())
                .filter(|(source, _)| same_name(&source.name(), &name));
            let (source, offset) = matches
                .next()
                .with_context(|| format!("{name} is not open"))?;
            ensure!(
                matches.next().is_none(),
                "Two open videos are called {name}. Remove the wrong one"
            );
            ensure!(
                end <= source.duration + TOLERANCE,
                "{name} is too short to be the recording this session came from"
            );
            let in_reel = offset + start;
            if let Some(last) = pieces.last() {
                ensure!(
                    in_reel >= last.in_reel + last.length - TOLERANCE,
                    "The videos are in a different order than when the session was made. \
                     Move {name} down"
                );
            }
            let length = end - start;
            pieces.push(Piece {
                in_file,
                in_reel,
                length,
            });
            in_file += length;
        }
        Ok(pieces)
    }

    /// Reads `a.mp4 6.200-60.000; b.mp4 0.000-9.500`.
    fn recordings(&self) -> Result<Vec<(String, f64, f64)>> {
        let Some(source) = &self.source else {
            return Ok(Vec::new());
        };
        let parse = |piece: &str| {
            let (name, range) = piece.rsplit_once(' ')?;
            let (start, end) = range.split_once('-')?;
            let (start, end): (f64, f64) = (start.parse().ok()?, end.parse().ok()?);
            (start < end).then(|| (name.to_owned(), start, end))
        };
        let recordings: Option<Vec<_>> = source.split("; ").map(parse).collect();
        recordings.with_context(|| {
            format!("The rally file names its recordings in an unknown way: {source}")
        })
    }
}

/// Windows does not tell upper and lower case apart in file names.
fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reel::Source;

    fn reel(videos: &[(&str, f64)]) -> Reel {
        let sources = videos.iter().map(|&(name, duration)| Source {
            path: name.into(),
            duration,
            format: String::new(),
        });
        Reel {
            sources: sources.collect(),
        }
    }

    fn rallies(source: Option<&str>, times: &[(f64, f64)]) -> Rallies {
        let times: Vec<_> = times
            .iter()
            .map(|(start, end)| serde_json::json!({"start_s": start, "end_s": end, "extra": 1}))
            .collect();
        let json = serde_json::json!({"title": "Game", "source": source, "rallies": times});
        serde_json::from_value(json).unwrap()
    }

    const SOURCE: Option<&str> = Some("DJI 1.mp4 10.000-20.000; DJI 2.mp4 5.000-30.000");

    #[test]
    fn times_are_mapped_through_the_pieces() {
        let reel = reel(&[
            ("other.mp4", 100.0),
            ("dji 1.MP4", 20.0),
            ("DJI 2.mp4", 40.0),
        ]);
        let rallies = rallies(SOURCE, &[(1.0, 4.0), (8.0, 12.0), (10.0, 35.04)]);
        assert!(rallies.missing(&reel).unwrap().is_empty());
        assert_eq!(
            rallies.place(&reel).unwrap(),
            [
                vec![(111.0, 114.0)],
                vec![(118.0, 120.0), (125.0, 127.0)],
                vec![(125.0, 150.0)],
            ]
        );
    }

    #[test]
    fn wrong_recordings_are_refused() {
        let rallies = rallies(SOURCE, &[(1.0, 4.0)]);
        let place = |videos: &[_]| rallies.place(&reel(videos)).unwrap_err().to_string();
        let (one, two) = (("DJI 1.mp4", 20.0), ("DJI 2.mp4", 40.0));
        assert!(place(&[two, one]).contains("different order"));
        assert!(place(&[one, two, one]).contains("Two open videos"));
        assert!(place(&[one, ("DJI 2.mp4", 29.0)]).contains("too short"));
        assert_eq!(rallies.missing(&reel(&[one])).unwrap(), ["DJI 2.mp4"]);
    }

    #[test]
    fn without_a_source_the_only_open_video_is_used() {
        let rallies = rallies(None, &[(1.0, 4.0)]);
        assert_eq!(rallies.missing(&reel(&[])).unwrap().len(), 1);
        let placed = rallies.place(&reel(&[("a.mp4", 9.0)])).unwrap();
        assert_eq!(placed, [[(1.0, 4.0)]]);
        assert!(
            rallies
                .place(&reel(&[("a.mp4", 9.0), ("b.mp4", 9.0)]))
                .is_err()
        );
    }

    #[test]
    fn times_outside_the_recordings_are_refused() {
        let reel = reel(&[("a.mp4", 9.0)]);
        assert!(rallies(None, &[(10.0, 12.0)]).place(&reel).is_err());
        assert!(
            rallies(Some("nonsense"), &[(1.0, 2.0)])
                .missing(&reel)
                .is_err()
        );
    }
}
