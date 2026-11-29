//! What the screen knows about its own speed, for `/debug`.
//!
//! A slow terminal is hard to diagnose by feel: the renderer, the event queue
//! and the model all look alike from the outside. These are counters the loop
//! actually produces — draw time per frame and the events one drain folded —
//! kept in a rolling window so a single stall does not dominate the average.

use std::time::Duration;

/// Frames the rolling average covers.
pub(crate) const WINDOW: usize = 32;

/// Draw time over the newest frames, and the last drain's event count.
pub(crate) struct FrameStats {
    window: [Duration; WINDOW],
    next: usize,
    drawn: usize,
    events: usize,
}

impl FrameStats {
    pub(crate) const fn new() -> Self {
        Self {
            window: [Duration::ZERO; WINDOW],
            next: 0,
            drawn: 0,
            events: 0,
        }
    }

    /// Record one painted frame and the events folded into it.
    pub(crate) fn record(&mut self, draw: Duration, events: usize) {
        self.window[self.next] = draw;
        self.next = (self.next + 1) % WINDOW;
        self.drawn = (self.drawn + 1).min(WINDOW);
        self.events = events;
    }

    /// The newest frame's draw time.
    pub(crate) fn last(&self) -> Duration {
        self.window[(self.next + WINDOW - 1) % WINDOW]
    }

    /// The mean draw time over the frames recorded so far.
    pub(crate) fn average(&self) -> Duration {
        if self.drawn == 0 {
            return Duration::ZERO;
        }
        let total: Duration = self.window[..self.drawn].iter().sum();
        total / u32::try_from(self.drawn).unwrap_or(1)
    }

    /// How many frames the average covers.
    pub(crate) fn frames(&self) -> usize {
        self.drawn
    }

    /// Events the last drain folded into the screen.
    pub(crate) fn events(&self) -> usize {
        self.events
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(value: u64) -> Duration {
        Duration::from_millis(value)
    }

    #[test]
    fn the_average_covers_only_frames_actually_drawn() {
        let mut stats = FrameStats::new();
        assert_eq!(stats.average(), Duration::ZERO);
        stats.record(ms(2), 1);
        stats.record(ms(4), 0);
        assert_eq!(stats.frames(), 2);
        assert_eq!(stats.average(), ms(3));
        assert_eq!(stats.last(), ms(4));
        assert_eq!(stats.events(), 0);
    }

    #[test]
    fn the_window_forgets_its_oldest_frame() {
        let mut stats = FrameStats::new();
        for value in 0..WINDOW as u64 {
            stats.record(ms(value), 0);
        }
        assert_eq!(stats.frames(), WINDOW);
        // Replace the oldest (0 ms) with 100 ms: the average moves by
        // 100 / WINDOW and the count stays at the window size.
        stats.record(ms(100), 0);
        assert_eq!(stats.frames(), WINDOW);
        let total = ms((1..WINDOW as u64).sum::<u64>() + 100);
        assert_eq!(stats.average(), total / WINDOW as u32);
        assert_eq!(stats.last(), ms(100));
    }
}
