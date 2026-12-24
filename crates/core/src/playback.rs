//! Paced playback engine: walks display order at the speed of the
//! timestamps, decoding ahead during idle time so decode spikes (keyframes) never land
//! on the emission deadline. Used by the app's worker thread and by the
//! playback benchmarks — same code path.

use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::decode::DecodedFrame;
use crate::session::Session;
use crate::Error;

/// Time budget for the initial pre-buffer before emission starts.
const PREBUFFER_BUDGET: Duration = Duration::from_millis(800);

/// Longest wait inside one [`Playback::step`].
const MAX_WAIT: Duration = Duration::from_millis(100);

/// A longer step between two timestamps is a discontinuity (a splice, a
/// restarted clock), not a picture shown for that long.
const MAX_INTERVAL: Duration = Duration::from_secs(10);

/// Result of one [`Playback::step`].
pub enum Step {
    Frame(Arc<DecodedFrame>),
    /// The decoder produces no picture for the frame with this decode index
    /// (damaged data); playback goes on after it.
    Missing(u32),
    /// The next frame is not due yet: call again.
    Waiting,
    /// The stream end was reached.
    End,
}

/// Time between two frames in display order. The declared rate is only for
/// streams without usable timestamps: it is often missing or wrong.
fn interval(from_ns: Option<i64>, to_ns: Option<i64>, declared: Duration) -> Duration {
    from_ns
        .zip(to_ns)
        .and_then(|(from, to)| to.checked_sub(from))
        .and_then(|ns| u64::try_from(ns).ok())
        .map(Duration::from_nanos)
        .filter(|d| !d.is_zero() && *d <= MAX_INTERVAL)
        .unwrap_or(declared)
}

pub struct Playback {
    /// Next display position to emit.
    next_display: u32,
    /// Display position warmed (exclusive upper bound).
    warmed: u32,
    /// Frame interval at the declared rate.
    declared: Duration,
    /// Wait before the latest frame.
    interval: Duration,
    /// Due time and timestamp of the latest frame.
    last: Option<(Instant, Option<i64>)>,
    fast: bool,
}

impl Playback {
    /// `fast` ignores pacing (decode-bound playback).
    pub fn new(session: &Session, from_display: u32, fast: bool) -> Self {
        let fps = session
            .index()
            .info
            .frame_rate
            .map(|(n, d)| n as f64 / d as f64)
            .unwrap_or(25.0)
            .max(1.0);
        let declared = Duration::from_secs_f64(1.0 / fps);
        Self {
            next_display: from_display,
            warmed: from_display,
            declared,
            interval: declared,
            last: None,
            fast,
        }
    }

    /// Warms the cache ahead of the playhead before emission starts, so the
    /// first seconds play as smoothly as the rest.
    pub fn prebuffer(&mut self, session: &mut Session) {
        let deadline = Instant::now() + PREBUFFER_BUDGET;
        while let Some(idx) = self.next_warm_target(session) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            match session.warm_toward(idx, remaining) {
                // Budget exhausted mid-decode or decode failure: emission
                // starts anyway; step() keeps pumping (or reports the
                // error on the due frame).
                Ok(true) => {}
                Ok(false) | Err(_) => break,
            }
        }
    }

    /// Advances playback one step: warms ahead while waiting for the
    /// deadline, then decodes+returns the due frame.
    ///
    /// The call waits at most [`MAX_WAIT`], so the caller can poll its
    /// command queue between steps.
    pub fn step(&mut self, session: &mut Session) -> Result<Step, Error> {
        loop {
            let index = session.index();
            let Some(decode_index) = index.decode_for_display(self.next_display) else {
                return Ok(Step::End);
            };
            // Undecodable leading pictures (RASL at stream start) are
            // dropped by every decoder; skip them instead of ending play.
            if index.is_undecodable_leading(decode_index) {
                self.next_display += 1;
                self.warmed = self.warmed.max(self.next_display);
                continue;
            }
            return self.step_at(session, decode_index);
        }
    }

    fn step_at(&mut self, session: &mut Session, decode_index: u32) -> Result<Step, Error> {
        let pts = session.index().frames[decode_index as usize].pts;
        let now = Instant::now();
        let mut due = now;
        if let Some((last_due, last_pts)) = self.last {
            self.interval = interval(last_pts, pts, self.declared);
            // Drift-free schedule, but never accumulate a backlog after a
            // slow stretch.
            due = last_due + self.interval;
            if let Some(oldest) = now.checked_sub(self.interval) {
                due = due.max(oldest);
            }
        }
        if !self.fast {
            let until = due.min(now + MAX_WAIT);
            // Use the wait until the deadline productively: pump the
            // streaming decoder toward future frames. The pump is
            // time-budgeted and the decode proceeds on the pipeline's own
            // thread between pumps, so even frames far more expensive than
            // one interval (5K keyframes) get decoded across many gaps
            // without ever delaying emission.
            loop {
                let remaining = until.saturating_duration_since(Instant::now());
                if remaining < Duration::from_millis(3) {
                    break;
                }
                let Some(idx) = self.next_warm_target(session) else {
                    break;
                };
                match session.warm_toward(idx, remaining - Duration::from_millis(2)) {
                    Ok(true) => {}
                    // Budget spent (deadline near) or decode trouble — the
                    // due-frame path below reports real errors.
                    Ok(false) | Err(_) => break,
                }
            }
            sleep_until(until);
            if until < due {
                return Ok(Step::Waiting);
            }
        }

        let step = match session.frame(decode_index) {
            Ok(frame) => Step::Frame(frame),
            Err(Error::NoPicture(_)) => Step::Missing(decode_index),
            Err(e) => return Err(e),
        };

        self.last = Some((due, pts));
        self.next_display += 1;
        self.warmed = self.warmed.max(self.next_display);
        Ok(step)
    }

    /// Next display position that actually needs a decode, skipping over
    /// already-cached frames (decoder bursts cache frames out of order —
    /// without skipping, one cached frame would stall warm-ahead forever)
    /// and pictures that nothing can ever produce.
    fn next_warm_target(&mut self, session: &Session) -> Option<u32> {
        // Warm only as far as the decoder's emissions still land inside
        // the cache window (they run up to REORDER_AHEAD past the target);
        // warming past it drops frames as soon as they are decoded.
        let headroom = crate::decode::REORDER_AHEAD + 16;
        let ahead = session.window().ahead.saturating_sub(headroom).max(4);
        let index = session.index();
        let limit = (self.next_display + ahead).min(index.frames.len() as u32);
        while self.warmed < limit {
            let decode_index = index.decode_for_display(self.warmed)?;
            if session.is_cached(decode_index)
                || session.is_missing(decode_index)
                || index.is_undecodable_leading(decode_index)
            {
                self.warmed += 1;
            } else {
                return Some(decode_index);
            }
        }
        None
    }
}

/// Sleeps to a deadline without the ~1-2 ms `thread::sleep` overshoot that
/// would eat the whole pacing budget at 120 fps: coarse sleep, then spin
/// the final stretch.
fn sleep_until(deadline: Instant) {
    let coarse = deadline - Duration::from_micros(1800);
    let now = Instant::now();
    if coarse > now {
        std::thread::sleep(coarse - now);
    }
    while Instant::now() < deadline {
        std::hint::spin_loop();
    }
}

/// Smoothness statistics from a measured playback run.
#[derive(Debug, Clone)]
pub struct PlayStats {
    pub frames: usize,
    pub duration: Duration,
    /// Delivered frames per second of wall time.
    pub fps: f64,
    pub mean_gap: Duration,
    pub p99_gap: Duration,
    pub max_gap: Duration,
    /// Frame position (within the measured run) of the worst gap.
    pub max_gap_at: usize,
    /// Emissions later than 1.5x the frame interval.
    pub late: usize,
}

/// Runs playback (paced unless `fast`) and measures emission smoothness —
/// used by the playback benchmarks and the smoothness tests, exercising the
/// exact code path the app's worker runs.
pub fn measure_playback(
    session: &mut Session,
    from_display: u32,
    fast: bool,
    max_frames: usize,
) -> Result<PlayStats, Error> {
    let mut playback = Playback::new(session, from_display, fast);
    playback.prebuffer(session);

    let start = Instant::now();
    let mut last = start;
    let mut gaps: Vec<Duration> = Vec::with_capacity(max_frames);
    let mut late = 0;
    while gaps.len() < max_frames {
        match playback.step(session)? {
            Step::Frame(_) => {
                let now = Instant::now();
                let gap = now - last;
                // The first gap has nothing before it.
                if !gaps.is_empty() && gap > playback.interval.mul_f32(1.5) {
                    late += 1;
                }
                gaps.push(gap);
                last = now;
            }
            Step::Missing(_) | Step::Waiting => {}
            Step::End => break,
        }
    }
    let duration = start.elapsed();
    // The first gap includes nothing meaningful; drop it.
    if !gaps.is_empty() {
        gaps.remove(0);
    }
    let mut sorted = gaps.clone();
    sorted.sort_unstable();
    let frames = gaps.len() + 1;
    Ok(PlayStats {
        frames,
        duration,
        fps: frames as f64 / duration.as_secs_f64().max(1e-9),
        mean_gap: gaps
            .iter()
            .sum::<Duration>()
            .checked_div(gaps.len().max(1) as u32)
            .unwrap_or_default(),
        p99_gap: sorted
            .get(sorted.len().saturating_sub(1).min(sorted.len() * 99 / 100))
            .copied()
            .unwrap_or_default(),
        max_gap: sorted.last().copied().unwrap_or_default(),
        max_gap_at: gaps
            .iter()
            .enumerate()
            .max_by_key(|(_, g)| **g)
            .map(|(i, _)| i + 1)
            .unwrap_or_default(),
        late,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interval_uses_the_declared_rate_without_usable_timestamps() {
        let declared = Duration::from_millis(40);
        let ms = |v: i64| Some(v * 1_000_000);
        let at = |from, to| interval(from, to, declared).as_millis();
        assert_eq!(at(ms(100), ms(117)), 17);
        assert_eq!(at(ms(-20), ms(500)), 520);
        assert_eq!(at(None, ms(500)), 40);
        assert_eq!(at(ms(100), None), 40);
        assert_eq!(at(ms(100), ms(100)), 40);
        assert_eq!(at(ms(100), ms(0)), 40);
        assert_eq!(at(ms(0), ms(3_600_000)), 40);
        assert_eq!(at(Some(i64::MIN), Some(i64::MAX)), 40);
    }
}
