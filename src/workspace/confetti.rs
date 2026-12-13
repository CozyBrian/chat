//! A burst of confetti from the push button when a push lands.
use super::*;
use std::time::Instant;

/// Where the push button is painted, so the burst can start from it.
pub(super) const ANCHOR: &str = "git-push";
/// How long a burst lasts, in seconds; a shower has the whole window to fall through.
const LASTS: f32 = 2.6;
const SHOWER_LASTS: f32 = 4.2;
const PIECES: usize = 90;
const GRAVITY: f32 = 900.;
const COLORS: [u32; 7] = [0xff5d5d, 0xffb84d, 0xffe14d, 0x5ddc7a, 0x4db8ff, 0x9d7dff, 0xff7dd1];

/// Enough randomness to scatter paper: xorshift, seeded from the clock.
struct Jitter(u64);
impl Jitter {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / (1u64 << 24) as f32
    }
    fn range(&mut self, low: f32, high: f32) -> f32 {
        low + (high - low) * self.next()
    }
    fn pick(&mut self, n: usize) -> usize {
        ((self.next() * n as f32) as usize).min(n - 1)
    }
}

#[derive(Clone)]
struct Piece {
    /// Where it starts: off the origin in pixels, or, across the window, as fractions of it.
    start: (f32, f32),
    velocity: (f32, f32),
    size: (f32, f32),
    color: u32,
    spin: f32,
    phase: f32,
    /// How much the air slows it: paper flutters down, it doesn't fall.
    drag: f32,
}

#[derive(Clone)]
pub(super) struct Burst {
    /// From the push button; none showers the whole window.
    from: Option<Point<Pixels>>,
    at: Instant,
    pieces: Rc<Vec<Piece>>,
}

impl Burst {
    fn new(from: Option<Point<Pixels>>) -> Self {
        let mut rng = Jitter(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64) | 1);
        let count = if from.is_some() { PIECES } else { PIECES * 2 };
        let pieces = (0..count)
            .map(|_| {
                let (start, velocity) = if from.is_some() {
                    // Mostly upward, fanned either side.
                    let angle = -std::f32::consts::FRAC_PI_2 + rng.range(-1.0, 1.0);
                    let speed = rng.range(380., 820.);
                    ((0., 0.), (angle.cos() * speed, angle.sin() * speed))
                } else {
                    // Above the top edge, staggered so they arrive over a moment.
                    ((rng.range(0., 1.), rng.range(-0.5, 0.)), (rng.range(-160., 160.), rng.range(0., 250.)))
                };
                Piece {
                    start,
                    velocity,
                    size: (rng.range(5.0, 9.0), rng.range(3.0, 6.0)),
                    color: COLORS[rng.pick(COLORS.len())],
                    spin: rng.range(6.0, 16.0),
                    phase: rng.range(0.0, std::f32::consts::TAU),
                    drag: rng.range(1.4, 2.4),
                }
            })
            .collect();
        Self { from, at: Instant::now(), pieces: Rc::new(pieces) }
    }
    fn lasts(&self) -> f32 {
        if self.from.is_some() { LASTS } else { SHOWER_LASTS }
    }
    fn done(&self) -> bool {
        self.at.elapsed().as_secs_f32() >= self.lasts()
    }
    /// The pieces wherever they are; they take no room and no clicks.
    fn element(&self) -> impl IntoElement {
        let this = self.clone();
        canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let (t, lasts) = (this.at.elapsed().as_secs_f32(), this.lasts());
                if t >= lasts {
                    return;
                }
                let fade = ((lasts - t) / 0.6).min(1.);
                for p in this.pieces.iter() {
                    // Drag-damped flight: v·(1−e^(−kt))/k, with gravity settling to a terminal speed.
                    let k = p.drag;
                    let flown = (1. - (-k * t).exp()) / k;
                    let terminal = GRAVITY / k;
                    let x = p.velocity.0 * flown + (t * 3. + p.phase).sin() * 14.;
                    let y = p.velocity.1 * flown + terminal * (t - flown);
                    // Turning over: its width narrows and widens as it spins.
                    let turn = (t * p.spin + p.phase).cos().abs().max(0.15);
                    let (w, h) = (p.size.0 * turn, p.size.1);
                    let origin = match this.from {
                        Some(from) => from + point(px(p.start.0), px(p.start.1)),
                        None => bounds.origin + point(bounds.size.width * p.start.0, bounds.size.height * p.start.1),
                    };
                    let at = origin + point(px(x - w / 2.), px(y - h / 2.));
                    let mut color: Hsla = rgb(p.color).into();
                    color.a = fade;
                    window.paint_quad(fill(Bounds::new(at, size(px(w), px(h))), color).corner_radii(px(1.)));
                }
                window.request_animation_frame();
            },
        )
        .absolute()
        .inset_0()
    }
}

impl Workspace {
    /// Celebrate, as the settings ask: from the push button (the top of the window if it
    /// isn't showing), across the whole window, or not at all.
    pub(super) fn throw_confetti(&mut self, cx: &mut Context<Self>) {
        let from = match self.settings.confetti {
            Confetti::Off => return,
            Confetti::Window => None,
            Confetti::Button => Some(self.anchors.borrow().get(ANCHOR).map(|b| b.center()).unwrap_or_else(|| point(px(400.), px(80.)))),
        };
        self.confetti = Some(Burst::new(from));
        cx.notify();
    }
    pub(super) fn confetti_overlay(&mut self) -> Option<impl IntoElement> {
        if self.confetti.as_ref().is_some_and(Burst::done) {
            self.confetti = None;
        }
        let burst = self.confetti.as_ref()?;
        Some(deferred(div().absolute().inset_0().child(burst.element())).with_priority(5))
    }
}
