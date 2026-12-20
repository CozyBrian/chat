//! (chat) Smooth caret: with it on, a caret slides from where it was to where
//! it belongs instead of jumping there. Every input here glides, and Chat's
//! composer (its own text element) glides with the same [`CaretGlide`].
use gpui::{Pixels, Point, Window, point};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

static SMOOTH: AtomicBool = AtomicBool::new(false);

/// How long a caret takes to reach where it's going.
const GLIDE: Duration = Duration::from_millis(100);

/// Turn the glide on or off for every caret, from the next frame each draws.
pub fn set_smooth_caret(on: bool) {
    SMOOTH.store(on, Ordering::Relaxed);
}

pub fn smooth_caret() -> bool {
    SMOOTH.load(Ordering::Relaxed)
}

/// One caret's glide, kept by whatever draws it.
#[derive(Clone, Copy, Debug, Default)]
pub struct CaretGlide {
    /// Where the caret was when it set off.
    from: Point<Pixels>,
    /// Where it's going: unset while it's out of sight.
    to: Option<Point<Pixels>>,
    /// When it set off; unset once it's there.
    since: Option<Instant>,
}

impl CaretGlide {
    /// Where to draw a caret that belongs at `to`, in coordinates scrolling
    /// doesn't change (so a scroll moves it with the text at once). Asks for
    /// another frame while it's on its way.
    pub fn at(&mut self, to: Point<Pixels>, window: &Window) -> Point<Pixels> {
        let at = self.advance(to, Instant::now(), smooth_caret());
        if self.since.is_some() {
            window.request_animation_frame();
        }
        at
    }

    /// The caret went out of sight: it comes back where it belongs, without a glide.
    pub fn reset(&mut self) {
        self.to = None;
        self.since = None;
    }

    fn advance(&mut self, to: Point<Pixels>, now: Instant, smooth: bool) -> Point<Pixels> {
        if !smooth || self.to.is_none() {
            self.since = None;
        } else if self.to != Some(to) {
            // Off again from wherever it had got to, so fast typing keeps it moving.
            self.from = self.position(now);
            self.since = Some(now);
        }
        self.to = Some(to);
        let at = self.position(now);
        if self.since.is_some_and(|since| now.saturating_duration_since(since) >= GLIDE) {
            self.since = None;
        }
        at
    }

    fn position(&self, now: Instant) -> Point<Pixels> {
        let Some(to) = self.to else { return self.from };
        let Some(since) = self.since else { return to };
        let t = now.saturating_duration_since(since).as_secs_f32() / GLIDE.as_secs_f32();
        if t >= 1. {
            return to;
        }
        // Quick off the mark, easing in to land.
        let eased = 1. - (1. - t).powi(3);
        let from = self.from;
        point(from.x + (to.x - from.x) * eased, from.y + (to.y - from.y) * eased)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::px;

    fn at(x: f32) -> Point<Pixels> {
        point(px(x), px(0.))
    }

    #[test]
    fn jumps_when_off_and_glides_when_on() {
        let start = Instant::now();
        let mut glide = CaretGlide::default();
        assert_eq!(glide.advance(at(0.), start, false), at(0.));
        assert_eq!(glide.advance(at(10.), start, false), at(10.));

        // First sight: no glide from nowhere.
        let mut glide = CaretGlide::default();
        assert_eq!(glide.advance(at(0.), start, true), at(0.));
        assert_eq!(glide.advance(at(10.), start, true), at(0.));
        let midway = glide.advance(at(10.), start + GLIDE / 2, true);
        assert!(midway.x > px(5.) && midway.x < px(10.), "{midway:?}");
        assert_eq!(glide.advance(at(10.), start + GLIDE, true), at(10.));
        assert!(glide.since.is_none());
    }

    #[test]
    fn a_new_place_sets_off_from_where_it_had_got_to() {
        let start = Instant::now();
        let mut glide = CaretGlide::default();
        glide.advance(at(0.), start, true);
        glide.advance(at(10.), start, true);
        let midway = glide.advance(at(10.), start + GLIDE / 2, true);
        assert_eq!(glide.advance(at(20.), start + GLIDE / 2, true), midway);
        assert_eq!(glide.advance(at(20.), start + GLIDE / 2 + GLIDE, true), at(20.));
    }

    #[test]
    fn comes_back_in_place_after_a_reset() {
        let start = Instant::now();
        let mut glide = CaretGlide::default();
        glide.advance(at(0.), start, true);
        glide.reset();
        assert_eq!(glide.advance(at(50.), start, true), at(50.));
    }
}
