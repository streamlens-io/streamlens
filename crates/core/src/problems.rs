//! The problems of a stream, equal ones in one group.

use std::collections::{BTreeSet, HashMap};

use crate::{Severity, StreamIndex};

/// Problems that differ only in their numbers.
pub struct ProblemGroup {
    pub severity: Severity,
    /// Message of the first problem.
    pub message: String,
    pub count: u32,
    /// Decode indices.
    pub frames: BTreeSet<u32>,
}

#[derive(Default)]
pub struct Problems {
    groups: Vec<ProblemGroup>,
    /// Severity and message without its numbers → position in `groups`.
    known: HashMap<(Severity, String), usize>,
    /// Frames with an error or a warning (decode indices).
    marked: BTreeSet<u32>,
    /// Diagnostics of the index read so far.
    read: usize,
}

impl Problems {
    /// Forgets the stream.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Adds what a new snapshot of the index has found.
    pub fn read(&mut self, index: &StreamIndex) {
        for d in index.diagnostics.iter_from(self.read) {
            self.add(d.severity, &d.message, d.decode_index);
        }
        self.read = index.diagnostics.len();
    }

    pub fn add(&mut self, severity: Severity, message: &str, decode_index: u32) {
        let i = self.group(severity, message);
        self.groups[i].count += 1;
        self.groups[i].frames.insert(decode_index);
        if severity > Severity::Info {
            self.marked.insert(decode_index);
        }
    }

    /// [`Self::add`] for the sweep, which can go over the stream again.
    pub fn add_once(&mut self, severity: Severity, message: &str, decode_index: u32) {
        let i = self.group(severity, message);
        if !self.groups[i].frames.contains(&decode_index) {
            self.add(severity, message, decode_index);
        }
    }

    /// Position of the row for problems like this one.
    fn group(&mut self, severity: Severity, message: &str) -> usize {
        let kind = message.replace(|c: char| c.is_ascii_digit(), "");
        *self.known.entry((severity, kind)).or_insert_with(|| {
            self.groups.push(ProblemGroup {
                severity,
                message: message.into(),
                count: 0,
                frames: BTreeSet::new(),
            });
            self.groups.len() - 1
        })
    }

    /// The groups, the worst first, each with the position that
    /// [`Self::next`] takes.
    pub fn sorted(&self) -> Vec<(usize, &ProblemGroup)> {
        let mut groups: Vec<_> = self.groups.iter().enumerate().collect();
        groups.sort_by_key(|(_, g)| (std::cmp::Reverse(g.severity), g.frames.first().copied()));
        groups
    }

    /// Problems that are errors or warnings.
    pub fn count(&self) -> u32 {
        let serious = self.groups.iter().filter(|g| g.severity > Severity::Info);
        serious.map(|g| g.count).sum()
    }

    pub fn marked(&self) -> &BTreeSet<u32> {
        &self.marked
    }

    /// The first frame of a group after `current`, from the start again
    /// after the last one.
    pub fn next(&self, group: usize, current: u32) -> Option<u32> {
        let frames = &self.groups.get(group)?.frames;
        let after = frames.range(current + 1..).next();
        after.or_else(|| frames.first()).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_problems_share_a_row_and_a_click_goes_to_the_next_frame() {
        let mut problems = Problems::default();
        problems.add(Severity::Error, "ended at bit 17", 3);
        problems.add(Severity::Error, "ended at bit 230", 9);
        problems.add(Severity::Error, "ended at bit 230", 9);
        problems.add(Severity::Info, "ended at bit 1", 5);
        problems.add_once(Severity::Error, "ended at bit 8", 3);
        assert_eq!(problems.groups.len(), 2);
        assert_eq!(problems.count(), 3);
        assert!(problems.marked().iter().eq(&[3, 9]));
        assert_eq!(problems.next(0, 0), Some(3));
        assert_eq!(problems.next(0, 3), Some(9));
        assert_eq!(problems.next(0, 9), Some(3));
        assert_eq!(problems.next(7, 0), None);
    }
}
