//! The marks the user places on a recording. All times are in seconds.

/// Marks closer together than this are treated as the same moment.
const MIN_LENGTH: f64 = 0.1;

#[derive(Clone, Debug, PartialEq)]
pub struct Session {
    pub start: f64,
    /// `None` while the session has a start but no end yet.
    pub end: Option<f64>,
    pub name: String,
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
            match list.iter_mut().find(|s| s.end.is_none()) {
                Some(open) => open.start = t,
                None => list.push(new_session(t, None)),
            }
            Ok(())
        })
        .expect("starting a session cannot fail");
    }

    /// Ends the open session.
    pub fn end(&mut self, t: f64) -> Result<(), &'static str> {
        self.edit(|list| {
            let open = list
                .iter_mut()
                .find(|s| s.end.is_none())
                .ok_or("Press S to mark a start first")?;
            if t - open.start < MIN_LENGTH {
                return Err("The end has to come after the start");
            }
            open.end = Some(t);
            Ok(())
        })
    }

    /// Cuts at `t`: one session ends there and the next one starts there.
    pub fn split(&mut self, t: f64) -> Result<(), &'static str> {
        self.edit(|list| {
            if t < MIN_LENGTH {
                return Err("Move past the beginning before splitting");
            }
            if list.is_empty() {
                list.push(new_session(0.0, Some(t)));
                list.push(new_session(t, None));
                return Ok(());
            }
            let session = list
                .iter_mut()
                .find(|s| t - s.start >= MIN_LENGTH && s.end.is_none_or(|e| e - t >= MIN_LENGTH))
                .ok_or("There is no session here to split")?;
            let end = session.end.replace(t);
            list.push(new_session(t, end));
            Ok(())
        })
    }

    pub fn set_start(&mut self, index: usize, t: f64) -> Result<(), &'static str> {
        self.edit(|list| {
            if list[index].end.is_some_and(|e| e - t < MIN_LENGTH) {
                return Err("The start has to come before the end");
            }
            list[index].start = t;
            Ok(())
        })
    }

    pub fn set_end(&mut self, index: usize, t: f64) -> Result<(), &'static str> {
        self.edit(|list| {
            if t - list[index].start < MIN_LENGTH {
                return Err("The end has to come after the start");
            }
            list[index].end = Some(t);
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
        next.sort_by(|a, b| a.start.total_cmp(&b.start));
        self.undo.push(std::mem::replace(&mut self.list, next));
        Ok(())
    }
}

fn new_session(start: f64, end: Option<f64>) -> Session {
    Session {
        start,
        end,
        name: String::new(),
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

    fn ranges(s: &Sessions) -> Vec<(f64, Option<f64>)> {
        s.list().iter().map(|s| (s.start, s.end)).collect()
    }

    #[test]
    fn start_and_end_mark_a_session() {
        let mut s = Sessions::default();
        s.start(10.0);
        s.end(20.0).unwrap();
        s.start(30.0);
        assert_eq!(ranges(&s), [(10.0, Some(20.0)), (30.0, None)]);
    }

    #[test]
    fn starting_twice_moves_the_open_start() {
        let mut s = Sessions::default();
        s.start(10.0);
        s.start(12.0);
        assert_eq!(ranges(&s), [(12.0, None)]);
    }

    #[test]
    fn a_rejected_end_changes_nothing() {
        let mut s = Sessions::default();
        assert!(s.end(5.0).is_err());
        s.start(10.0);
        assert!(s.end(9.0).is_err());
        assert_eq!(ranges(&s), [(10.0, None)]);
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
            [(0.0, Some(100.0)), (100.0, Some(200.0)), (200.0, None)]
        );
    }

    #[test]
    fn splitting_a_closed_session_keeps_its_end() {
        let mut s = Sessions::default();
        s.start(10.0);
        s.end(50.0).unwrap();
        s.split(30.0).unwrap();
        assert_eq!(ranges(&s), [(10.0, Some(30.0)), (30.0, Some(50.0))]);
        assert!(s.split(60.0).is_err());
    }

    #[test]
    fn edits_keep_the_order_and_can_be_undone() {
        let mut s = Sessions::default();
        s.start(50.0);
        s.end(60.0).unwrap();
        s.start(10.0);
        s.end(20.0).unwrap();
        assert_eq!(ranges(&s), [(10.0, Some(20.0)), (50.0, Some(60.0))]);
        assert!(s.set_start(0, 25.0).is_err());
        s.set_end(0, 25.0).unwrap();
        s.remove(1);
        assert_eq!(ranges(&s), [(10.0, Some(25.0))]);
        s.undo();
        s.undo();
        assert_eq!(ranges(&s), [(10.0, Some(20.0)), (50.0, Some(60.0))]);
    }

    #[test]
    fn times_are_readable() {
        assert_eq!(format_time(0.0), "0:00.0");
        assert_eq!(format_time(59.96), "1:00.0");
        assert_eq!(format_time(3723.4), "1:02:03.4");
    }
}
