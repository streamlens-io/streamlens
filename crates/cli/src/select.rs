//! Selects frames. Every command understands the same forms.

use streamlens_core::goto::{self, Resolved, Target};
use streamlens_core::StreamIndex;

use crate::output::{usage, Failure};

pub const HELP: &str = "\
Frames:
  132          frame 132 in the order of the file (decode order), from 0
  disp:130     frame 130 in the order of display, from 0
  key:3        the third keyframe
  1:23.5  90s  the picture on the screen at this time from the start
  100..120     from one to the other, both included; each end is one of the
               above. 100.. goes to the end, ..20 starts at the first frame.
               disp:3..5 is the same as disp:3..disp:5. A range of times or
               disp: goes by the order of display.";

/// For the commands that work on one frame.
pub const ONE_HELP: &str = "\
Frame:
  132          frame 132 in the order of the file (decode order), from 0
  disp:130     frame 130 in the order of display, from 0
  key:3        the third keyframe
  1:23.5  90s  the picture on the screen at this time from the start";

/// One frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Point {
    Decode(u32),
    Display(u32),
    /// Number of the keyframe, from 1.
    Key(u32),
    /// Nanoseconds from the start of the stream.
    Time(i64),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Selection {
    One(Point),
    Range(Option<Point>, Option<Point>),
}

fn invalid(text: &str) -> String {
    match text.contains("..") {
        true => "this command works on one frame, not on a range".into(),
        false => "use a number, disp:130, key:3 or a time such as 1:23.5".into(),
    }
}

pub fn parse_point(text: &str) -> Result<Point, String> {
    let number = |digits: &str| digits.parse().map_err(|_| invalid(text));
    if let Some(n) = text.strip_prefix("disp:") {
        return Ok(Point::Display(number(n)?));
    }
    if let Some(n) = text.strip_prefix("key:") {
        return match number(n)? {
            0 => Err("keyframes count from 1: use key:1".into()),
            n => Ok(Point::Key(n)),
        };
    }
    if let Ok(n) = text.parse() {
        return Ok(Point::Decode(n));
    }
    match goto::parse(text) {
        Ok(Target::Time(t)) => Ok(Point::Time(t)),
        _ => Err(invalid(text)),
    }
}

pub fn parse_selection(text: &str) -> Result<Selection, String> {
    let Some((from, to)) = text.split_once("..") else {
        return parse_point(text).map(Selection::One);
    };
    let end = |text: &str| match text {
        "" => Ok(None),
        text => parse_point(text).map(Some),
    };
    let (from, to) = (end(from)?, end(to)?);
    let to = match (from, to) {
        (Some(Point::Display(_)), Some(Point::Decode(n))) => Some(Point::Display(n)),
        _ => to,
    };
    Ok(Selection::Range(from, to))
}

impl Point {
    /// Decode index of the frame.
    pub fn find(self, index: &StreamIndex) -> Result<u32, Failure> {
        let count = index.frames.len() as u32;
        let range = format!("the stream has the frames 0..{}", count - 1);
        match self {
            Point::Decode(n) if n < count => Ok(n),
            Point::Decode(n) => Err(usage(format!("no frame {n}: {range}"))),
            Point::Display(n) => index
                .decode_for_display(n)
                .ok_or_else(|| usage(format!("no frame disp:{n}: {range}"))),
            Point::Key(n) => {
                let mut keyframes = index.frames.iter().filter(|f| f.is_keyframe);
                let frame = keyframes.nth(n as usize - 1);
                frame.map(|f| f.decode_index).ok_or_else(|| {
                    let count = index.frames.iter().filter(|f| f.is_keyframe).count();
                    usage(format!("no key:{n}: the stream has {count} keyframes"))
                })
            }
            Point::Time(t) => match goto::resolve(index, Target::Time(t)) {
                Ok(Resolved::Frame(n)) => Ok(n),
                // The index is complete, so nothing is outside of it.
                Ok(Resolved::Outside(_)) => Err(usage("this time is not in the stream")),
                Err(e) => Err(usage(e)),
            },
        }
    }

    fn is_past_the_end(self, index: &StreamIndex) -> bool {
        let count = index.frames.len() as u32;
        match self {
            Point::Decode(n) | Point::Display(n) => n >= count,
            Point::Key(n) => n as usize > index.frames.iter().filter(|f| f.is_keyframe).count(),
            Point::Time(t) => goto::end(index).is_some_and(|end| t >= end),
        }
    }

    fn is_in_display_order(self) -> bool {
        matches!(self, Point::Display(_) | Point::Time(_))
    }
}

impl Selection {
    pub const ALL: Selection = Selection::Range(None, None);

    /// Decode indices of the frames, ascending.
    pub fn find(self, index: &StreamIndex) -> Result<Vec<u32>, Failure> {
        let (from, to) = match self {
            Selection::One(point) => return Ok(vec![point.find(index)?]),
            Selection::Range(from, to) => (from, to),
        };
        // Trimmed frames have no time.
        let by_time = [from, to].iter().any(|p| matches!(p, Some(Point::Time(_))));
        // The end of a range can be past the end of the stream.
        let to = to.filter(|to| !to.is_past_the_end(index));
        let last = index.frames.len() as u32 - 1;
        let ends = [from, to].map(|p| p.map(|p| p.find(index)).transpose());
        let [from_frame, to_frame] = ends;
        let (from_frame, to_frame) = (from_frame?, to_frame?);

        let given = [from, to].into_iter().flatten();
        let by_display =
            given.clone().count() > 0 && given.clone().all(|p| p.is_in_display_order());
        let position = |i: u32| match by_display {
            true => index.frames[i as usize].display_index,
            false => i,
        };
        let from = from_frame.map_or(0, position);
        let to = to_frame.map_or(last, position);
        if from > to {
            return Err(usage("the range ends before it starts"));
        }
        let frames = index.frames.iter().filter(|f| !(by_time && f.is_trimmed));
        let frames = frames.map(|f| f.decode_index);
        Ok(frames
            .filter(|&i| (from..=to).contains(&position(i)))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: i64 = 1_000_000_000;

    #[test]
    fn reads_every_form() {
        let one = |p| Ok(Selection::One(p));
        assert_eq!(parse_selection("132"), one(Point::Decode(132)));
        assert_eq!(parse_selection("disp:7"), one(Point::Display(7)));
        assert_eq!(parse_selection("key:3"), one(Point::Key(3)));
        assert_eq!(parse_selection("1:23.5"), one(Point::Time(83 * S + S / 2)));
        let range = |a, b| Ok(Selection::Range(a, b));
        let (a, b) = (Point::Decode(100), Point::Decode(120));
        assert_eq!(parse_selection("100..120"), range(Some(a), Some(b)));
        assert_eq!(parse_selection("100.."), range(Some(a), None));
        assert_eq!(parse_selection("..120"), range(None, Some(b)));
        let (a, b) = (Point::Time(S + S / 2), Point::Key(2));
        assert_eq!(parse_selection("1.5s..key:2"), range(Some(a), Some(b)));
        for text in ["", "x", "key:0", "key:", "disp:x", "1...3", "-1", "#5"] {
            assert!(parse_selection(text).is_err(), "{text:?}");
        }
    }

    #[test]
    fn finds_the_frames() {
        // 75 frames at 25 fps with B-frames, keyframes every second.
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/h264_prog.mp4");
        let (index, _) = streamlens_core::Indexer
            .index(std::path::Path::new(path), |_| {})
            .unwrap();
        let find = |text: &str| parse_selection(text).unwrap().find(&index);
        assert_eq!(find("3..5").unwrap(), [3, 4, 5]);
        assert_eq!(find("..").unwrap().len(), 75);
        assert_eq!(find("70..500").unwrap(), [70, 71, 72, 73, 74]);
        assert_eq!(find("key:2").unwrap(), [25]);
        assert_eq!(find("key:2..").unwrap().len(), 50);
        assert_eq!(find("key:2..key:9").unwrap().len(), 50);
        assert_eq!(find("2.98s").unwrap(), [73]);

        // 1 s to 1.2 s are six pictures, whatever their decode order is.
        for text in ["1s..1.2s", "disp:25..disp:30", "disp:25..30"] {
            let frames = find(text).unwrap();
            let mut shown: Vec<_> = frames
                .iter()
                .map(|&i| index.frames[i as usize].display_index)
                .collect();
            shown.sort();
            assert_eq!(shown, [25, 26, 27, 28, 29, 30], "{text}");
            assert!(frames.is_sorted());
        }
        assert_eq!(find("2.9s..10m").unwrap().len(), 3);
        for text in ["75", "disp:75", "key:4", "10s", "5..3", "80..90"] {
            assert!(matches!(find(text), Err(Failure::Usage(_))), "{text}");
        }
    }
}
