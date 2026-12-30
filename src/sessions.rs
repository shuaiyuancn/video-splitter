//! The marks the user places on the timeline. All times are in seconds.

/// Marks closer together than this are treated as the same moment.
const MIN_LENGTH: f64 = 0.1;

/// A continuous stretch of the timeline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Part {
    pub start: f64,
    /// `None` while the part has a start but no end yet.
    pub end: Option<f64>,
}

impl Part {
    pub fn end_or(&self, default: f64) -> f64 {
        self.end.unwrap_or(default)
    }
}

/// What becomes one exported file: usually one part, more after a join.
#[derive(Clone, Debug, PartialEq)]
pub struct Session {
    /// Never empty, in order, without overlaps. Only the last can be open.
    parts: Vec<Part>,
    pub name: String,
    /// The start of the file name, if it does not follow from the video.
    pub file: Option<String>,
}

impl Session {
    fn new(start: f64, end: Option<f64>) -> Self {
        Self {
            parts: vec![Part { start, end }],
            name: String::new(),
            file: None,
        }
    }

    pub fn parts(&self) -> &[Part] {
        &self.parts
    }

    pub fn start(&self) -> f64 {
        self.parts[0].start
    }

    pub fn end(&self) -> Option<f64> {
        self.last().end
    }

    fn last(&self) -> Part {
        *self.parts.last().expect("a session has a part")
    }

    fn last_mut(&mut self) -> &mut Part {
        self.parts.last_mut().expect("a session has a part")
    }

    /// Restores the order of the parts and merges those that touch.
    fn tidy(&mut self) {
        self.parts.sort_by(|a, b| a.start.total_cmp(&b.start));
        self.parts.dedup_by(|next, kept| {
            let touching = kept.end.is_none_or(|end| next.start - end < MIN_LENGTH);
            if touching {
                kept.end = kept.end.zip(next.end).map(|(a, b)| a.max(b));
            }
            touching
        });
    }

    /// Moves everything after `t` into a new session. Returns `None`, changing
    /// nothing, if `t` is not inside this one.
    fn split_off(&mut self, t: f64) -> Option<Self> {
        let inside =
            t - self.start() >= MIN_LENGTH && self.end().is_none_or(|end| end - t >= MIN_LENGTH);
        if !inside {
            return None;
        }
        let mut before = Vec::new();
        let mut after = Vec::new();
        for part in self.parts.drain(..) {
            if part.end.is_some_and(|end| end - t < MIN_LENGTH) {
                before.push(part);
            } else if t - part.start < MIN_LENGTH {
                after.push(part);
            } else {
                before.push(Part {
                    end: Some(t),
                    ..part
                });
                after.push(Part { start: t, ..part });
            }
        }
        self.parts = before;
        Some(Self {
            parts: after,
            name: String::new(),
            file: None,
        })
    }
}

#[derive(Default)]
pub struct Sessions {
    list: Vec<Session>,
    undo: Vec<Vec<Session>>,
}

impl Sessions {
    pub fn list(&self) -> &[Session] {
        &self.list
    }

    /// Names are edited in place and are not part of the undo history.
    pub fn name_mut(&mut self, index: usize) -> &mut String {
        &mut self.list[index].name
    }

    /// Starts a session. If one is already open, its start moves instead.
    pub fn start(&mut self, t: f64) {
        self.edit(|list| {
            match list.iter_mut().find(|s| s.end().is_none()) {
                Some(open) => open.last_mut().start = t,
                None => list.push(Session::new(t, None)),
            }
            Ok(())
        })
        .expect("starting a session cannot fail");
    }

    /// Ends the open session.
    pub fn end(&mut self, t: f64) -> Result<(), &'static str> {
        let open = self
            .list
            .iter()
            .position(|s| s.end().is_none())
            .ok_or("Press S to mark a start first")?;
        self.set_end(open, t)
    }

    /// Cuts at `t`: one session ends there and the next one starts there.
    /// Between the parts of a joined session, this takes the join apart.
    pub fn split(&mut self, t: f64) -> Result<(), &'static str> {
        self.edit(|list| {
            if t < MIN_LENGTH {
                return Err("Move past the beginning before splitting");
            }
            if list.is_empty() {
                list.push(Session::new(0.0, None));
            }
            let after = list
                .iter_mut()
                .find_map(|s| s.split_off(t))
                .ok_or("There is no session here to split")?;
            list.push(after);
            Ok(())
        })
    }

    /// Joins a session with the one after it. What lies between them is left out.
    pub fn join_next(&mut self, index: usize) -> Result<(), &'static str> {
        self.edit(|list| {
            if index + 1 >= list.len() {
                return Err("There is no session after this one to join");
            }
            let next = list.remove(index + 1);
            let session = &mut list[index];
            session.parts.extend(next.parts);
            if session.name.is_empty() {
                session.name = next.name;
            }
            Ok(())
        })
    }

    /// Joins all sessions into one. What lies between them is left out.
    pub fn join_all(&mut self) {
        self.edit(|list| {
            let rest = list.split_off(1.min(list.len()));
            if let Some(first) = list.first_mut() {
                first.parts.extend(rest.into_iter().flat_map(|s| s.parts));
                // "game rally 01" becomes "game rallies".
                let title = first.file.as_ref().and_then(|f| f.rsplit_once(" rally "));
                match title.map(|(title, _)| format!("{title} rallies")) {
                    Some(file) => first.file = Some(file),
                    None => first.name = "joined".to_owned(),
                }
            }
            Ok(())
        })
        .expect("joining all sessions cannot fail");
    }

    /// Replaces all sessions. Each new one has a file name and closed parts.
    pub fn replace(&mut self, sessions: Vec<(String, Vec<(f64, f64)>)>) {
        self.edit(|list| {
            *list = sessions
                .into_iter()
                .map(|(file, parts)| Session {
                    parts: parts
                        .into_iter()
                        .map(|(start, end)| Part {
                            start,
                            end: Some(end),
                        })
                        .collect(),
                    name: String::new(),
                    file: Some(file),
                })
                .collect();
            Ok(())
        })
        .expect("replacing sessions cannot fail");
    }

    pub fn set_start(&mut self, index: usize, t: f64) -> Result<(), &'static str> {
        self.edit(|list| {
            let first = &mut list[index].parts[0];
            if first.end.is_some_and(|end| end - t < MIN_LENGTH) {
                return Err("The start has to come before the end");
            }
            first.start = t;
            Ok(())
        })
    }

    pub fn set_end(&mut self, index: usize, t: f64) -> Result<(), &'static str> {
        self.edit(|list| {
            let last = list[index].last_mut();
            if t - last.start < MIN_LENGTH {
                return Err("The end has to come after the start");
            }
            last.end = Some(t);
            Ok(())
        })
    }

    pub fn remove(&mut self, index: usize) {
        self.edit(|list| {
            list.remove(index);
            Ok(())
        })
        .expect("removing a session cannot fail");
    }

    pub fn undo(&mut self) {
        if let Some(previous) = self.undo.pop() {
            self.list = previous;
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    /// Applies a change, keeping the list sorted and remembering the old one.
    /// A change that fails leaves the list as it was.
    fn edit(
        &mut self,
        change: impl FnOnce(&mut Vec<Session>) -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        let mut next = self.list.clone();
        change(&mut next)?;
        next.iter_mut().for_each(Session::tidy);
        next.sort_by(|a, b| a.start().total_cmp(&b.start()));
        self.undo.push(std::mem::replace(&mut self.list, next));
        Ok(())
    }
}

/// `1:02:03.4`, or `2:03.4` under an hour.
pub fn format_time(t: f64) -> String {
    let tenths = (t.max(0.0) * 10.0).round() as u64;
    let (h, m, s) = (tenths / 36_000, tenths / 600 % 60, tenths / 10 % 60);
    let d = tenths % 10;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}.{d}")
    } else {
        format!("{m}:{s:02}.{d}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The parts of every session, as start and end pairs.
    fn ranges(s: &Sessions) -> Vec<Vec<(f64, Option<f64>)>> {
        s.list()
            .iter()
            .map(|s| s.parts().iter().map(|p| (p.start, p.end)).collect())
            .collect()
    }

    fn marked(sessions: &[(f64, f64)]) -> Sessions {
        let mut s = Sessions::default();
        for &(start, end) in sessions {
            s.start(start);
            s.end(end).unwrap();
        }
        s
    }

    #[test]
    fn start_and_end_mark_a_session() {
        let mut s = marked(&[(10.0, 20.0)]);
        s.start(30.0);
        assert_eq!(ranges(&s), [[(10.0, Some(20.0))], [(30.0, None)]]);
    }

    #[test]
    fn starting_twice_moves_the_open_start() {
        let mut s = Sessions::default();
        s.start(10.0);
        s.start(12.0);
        assert_eq!(ranges(&s), [[(12.0, None)]]);
    }

    #[test]
    fn a_rejected_end_changes_nothing() {
        let mut s = Sessions::default();
        assert!(s.end(5.0).is_err());
        s.start(10.0);
        assert!(s.end(9.0).is_err());
        assert_eq!(ranges(&s), [[(10.0, None)]]);
        s.undo();
        assert!(s.list().is_empty());
        assert!(!s.can_undo());
    }

    #[test]
    fn splitting_an_unmarked_recording_covers_all_of_it() {
        let mut s = Sessions::default();
        s.split(100.0).unwrap();
        s.split(200.0).unwrap();
        assert_eq!(
            ranges(&s),
            [
                [(0.0, Some(100.0))],
                [(100.0, Some(200.0))],
                [(200.0, None)]
            ]
        );
    }

    #[test]
    fn splitting_a_closed_session_keeps_its_end() {
        let mut s = marked(&[(10.0, 50.0)]);
        s.split(30.0).unwrap();
        assert_eq!(ranges(&s), [[(10.0, Some(30.0))], [(30.0, Some(50.0))]]);
        assert!(s.split(60.0).is_err());
    }

    #[test]
    fn joining_leaves_out_the_gap() {
        let mut s = marked(&[(10.0, 20.0), (30.0, 40.0), (50.0, 60.0)]);
        *s.name_mut(1) = "final".to_owned();
        s.join_next(0).unwrap();
        assert_eq!(
            ranges(&s),
            [
                vec![(10.0, Some(20.0)), (30.0, Some(40.0))],
                vec![(50.0, Some(60.0))]
            ]
        );
        assert_eq!(s.list()[0].name, "final");
        assert!(s.join_next(1).is_err());
    }

    #[test]
    fn joining_sessions_that_touch_makes_one_part() {
        let mut s = marked(&[(10.0, 50.0)]);
        s.split(30.0).unwrap();
        s.join_next(0).unwrap();
        assert_eq!(ranges(&s), [[(10.0, Some(50.0))]]);
    }

    #[test]
    fn replaced_sessions_can_be_joined_and_undone() {
        let mut s = marked(&[(1.0, 2.0)]);
        let file = |n| format!("game rally {n}");
        s.replace(vec![
            (file(1), vec![(10.0, 20.0)]),
            (file(2), vec![(30.0, 40.0), (50.0, 60.0)]),
        ]);
        s.join_all();
        assert_eq!(s.list().len(), 1);
        assert_eq!(s.list()[0].parts().len(), 3);
        assert_eq!(s.list()[0].file.as_deref(), Some("game rallies"));
        s.undo();
        assert_eq!(s.list()[1].file, Some(file(2)));
        s.undo();
        assert_eq!(ranges(&s), [[(1.0, Some(2.0))]]);
    }

    #[test]
    fn a_joined_session_can_be_split_anywhere() {
        let mut s = marked(&[(10.0, 20.0), (30.0, 40.0)]);
        s.join_next(0).unwrap();
        s.split(35.0).unwrap();
        assert_eq!(
            ranges(&s),
            [
                vec![(10.0, Some(20.0)), (30.0, Some(35.0))],
                vec![(35.0, Some(40.0))]
            ]
        );
        s.undo();
        s.split(25.0).unwrap();
        assert_eq!(ranges(&s), [[(10.0, Some(20.0))], [(30.0, Some(40.0))]]);
    }

    #[test]
    fn an_open_session_can_be_joined_and_then_ended() {
        let mut s = marked(&[(10.0, 20.0)]);
        s.start(30.0);
        s.join_next(0).unwrap();
        assert_eq!(s.list()[0].end(), None);
        s.end(40.0).unwrap();
        assert_eq!(ranges(&s), [[(10.0, Some(20.0)), (30.0, Some(40.0))]]);
    }

    #[test]
    fn edits_keep_the_order_and_can_be_undone() {
        let mut s = marked(&[(50.0, 60.0), (10.0, 20.0)]);
        assert_eq!(ranges(&s), [[(10.0, Some(20.0))], [(50.0, Some(60.0))]]);
        assert!(s.set_start(0, 25.0).is_err());
        s.set_end(0, 25.0).unwrap();
        s.remove(1);
        assert_eq!(ranges(&s), [[(10.0, Some(25.0))]]);
        s.undo();
        s.undo();
        assert_eq!(ranges(&s), [[(10.0, Some(20.0))], [(50.0, Some(60.0))]]);
    }

    #[test]
    fn times_are_readable() {
        assert_eq!(format_time(0.0), "0:00.0");
        assert_eq!(format_time(59.96), "1:00.0");
        assert_eq!(format_time(3723.4), "1:02:03.4");
    }
}
