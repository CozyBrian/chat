//! Ambient starfield and shooting stars across the chat pane, ported from Elvis020's Chat.
//!
//! Painted through a hitless GPUI canvas so clicks, drag-selection, hover cards,
//! and scrolling pass straight through untouched. Pauses when the window is in
//! the background or when reduced motion is enabled.

use std::{f32::consts::TAU, time::Instant};

use gpui::*;

use crate::theme::Palette;

const STARS: usize = 44;
const MAX_METEORS: usize = 3;
const TRAIL_STEPS: usize = 10;
#[cfg(not(test))]
const TICK_IDLE: std::time::Duration = std::time::Duration::from_millis(40);
#[cfg(not(test))]
const TICK_METEOR: std::time::Duration = std::time::Duration::from_millis(16);

#[derive(Clone, Copy)]
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next_u32(&mut self) -> u32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        (x >> 16) as u32
    }

    fn unit(&mut self) -> f32 {
        (self.next_u32() as f32) / (u32::MAX as f32)
    }

    fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.unit()
    }
}

#[derive(Clone, Copy)]
struct Star {
    x: f32,
    y: f32,
    radius: f32,
    alpha: f32,
    twinkle_speed: f32,
    phase: f32,
    tinted: bool,
}

impl Star {
    fn random(rng: &mut Rng) -> Self {
        let big = rng.unit() > 0.82;
        Self {
            x: rng.range(0.03, 0.97),
            y: rng.range(0.03, 0.68),
            radius: if big { rng.range(1.1, 1.6) } else { rng.range(0.65, 1.1) },
            alpha: if big { rng.range(0.32, 0.55) } else { rng.range(0.14, 0.34) },
            twinkle_speed: rng.range(0.9, 2.2),
            phase: rng.range(0., TAU),
            tinted: rng.unit() > 0.65,
        }
    }
}

#[derive(Clone, Copy)]
struct Meteor {
    /// Start position normalized across the pane (`0..1`).
    x: f32,
    y: f32,
    /// Velocity in logical pixels per second.
    vx: f32,
    vy: f32,
    /// Trail length in logical pixels at peak visibility.
    length: f32,
    /// Elapsed lifetime in seconds.
    age: f32,
    /// Total lifetime in seconds.
    life: f32,
    /// Peak opacity (`0..1`).
    alpha: f32,
    /// Head radius in logical pixels.
    head_radius: f32,
    /// Whether to use the theme's accent tint instead of pure starlight.
    accent: bool,
}

impl Meteor {
    fn spawn(rng: &mut Rng) -> Self {
        // Streak diagonally downward, usually right-to-left or left-to-right.
        let rightward = rng.unit() > 0.45;
        let x = if rightward {
            rng.range(0.08, 0.62)
        } else {
            rng.range(0.38, 0.92)
        };
        let y = rng.range(0.04, 0.36);
        let speed = rng.range(520., 760.);
        let angle_deg = rng.range(24., 38.);
        let rad = angle_deg.to_radians();
        let vx = speed * rad.cos() * if rightward { 1. } else { -1. };
        let vy = speed * rad.sin();
        Self {
            x,
            y,
            vx,
            vy,
            length: rng.range(95., 155.),
            age: 0.,
            life: rng.range(0.55, 0.90),
            alpha: rng.range(0.65, 0.92),
            head_radius: rng.range(1.4, 2.1),
            accent: rng.unit() > 0.5,
        }
    }
}

pub(super) struct StarsState {
    rng: Rng,
    stars: Vec<Star>,
    meteors: Vec<Meteor>,
    next_spawn_in: f32,
    elapsed: f32,
    last: Instant,
    #[cfg(not(test))]
    ticking: bool,
}

impl StarsState {
    pub(super) fn new() -> Self {
        let mut rng = Rng::new(0x7374_6172_5f73_6b79);
        let stars = (0..STARS).map(|_| Star::random(&mut rng)).collect();
        Self {
            rng,
            stars,
            meteors: Vec::with_capacity(MAX_METEORS),
            // Spawn the first shooting star shortly after enabling.
            next_spawn_in: 0.45,
            elapsed: 0.,
            last: Instant::now(),
            #[cfg(not(test))]
            ticking: false,
        }
    }

    fn has_active_meteor(&self) -> bool {
        !self.meteors.is_empty()
    }

    #[cfg(not(test))]
    fn tick_interval(&self) -> std::time::Duration {
        if self.has_active_meteor() {
            TICK_METEOR
        } else {
            TICK_IDLE
        }
    }

    fn advance(&mut self) {
        let now = Instant::now();
        let dt = (now - self.last).as_secs_f32().min(0.08);
        self.last = now;
        if dt > 0. {
            self.step(dt);
        }
    }

    fn step(&mut self, dt: f32) {
        self.elapsed += dt;
        self.next_spawn_in -= dt;
        if self.next_spawn_in <= 0. {
            if self.meteors.len() < MAX_METEORS {
                self.meteors.push(Meteor::spawn(&mut self.rng));
            }
            self.next_spawn_in = self.rng.range(2.2, 4.8);
        }

        for m in &mut self.meteors {
            m.age += dt;
        }
        self.meteors.retain(|m| m.age < m.life);
    }
}

#[derive(IntoElement)]
pub(super) struct ShootingStarsField {
    colors: Palette,
}

impl ShootingStarsField {
    pub(super) fn new(colors: Palette) -> Self {
        Self { colors }
    }
}

impl RenderOnce for ShootingStarsField {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state("chat-shooting-stars", cx, |_, _| StarsState::new());
        let colors = self.colors;
        canvas(
            |_, _, _| {},
            move |bounds, _, window, cx| {
                paint(&state, bounds, colors, window, cx);
            },
        )
        .absolute()
        .inset_0()
    }
}

fn paint(
    state: &Entity<StarsState>,
    bounds: Bounds<Pixels>,
    colors: Palette,
    window: &mut Window,
    cx: &mut App,
) {
    #[cfg(test)]
    let _ = &window;
    let reduced = chat_widgets::surface_motion::reduced();
    state.update(cx, |s, _| {
        if reduced {
            s.last = Instant::now();
        } else {
            s.advance();
        }
    });

    let (stars, meteors, elapsed) = {
        let s = state.read(cx);
        (s.stars.clone(), s.meteors.clone(), s.elapsed)
    };

    let w = f32::from(bounds.size.width).max(1.);
    let h = f32::from(bounds.size.height).max(1.);
    let left = f32::from(bounds.left());
    let top = f32::from(bounds.top());

    let star_base = if colors.dark {
        Hsla::from(rgb(0xf8fafc))
    } else {
        Hsla::from(rgb(colors.muted))
    };
    let star_tint = Hsla::from(rgb(colors.blue));
    let meteor_gold = Hsla::from(rgb(colors.amber));
    let alpha_scale = if colors.dark { 1.0 } else { 0.45 };

    for star in &stars {
        let x = left + star.x * w;
        let y = top + star.y * h;
        let twinkle = if reduced {
            1.
        } else {
            0.68 + 0.32 * (elapsed * star.twinkle_speed + star.phase).sin()
        };
        let vertical_fade = (1. - (star.y / 0.72)).clamp(0., 1.);
        let alpha = (star.alpha * twinkle * vertical_fade * alpha_scale).clamp(0., 1.);
        if alpha <= 0.01 {
            continue;
        }
        let color = if star.tinted { star_tint } else { star_base };
        let r = star.radius;
        let node = Bounds::new(point(px(x - r), px(y - r)), size(px(r * 2.), px(r * 2.)));
        window.paint_quad(fill(node, color.opacity(alpha)).corner_radii(px(r)));
    }

    if !reduced {
        for meteor in &meteors {
            let t = (meteor.age / meteor.life).clamp(0., 1.);
            // Smooth fade-in and longer fade-out envelope.
            let env = if t < 0.18 {
                t / 0.18
            } else {
                1. - ((t - 0.18) / 0.82).powf(1.35)
            };
            let alpha = (meteor.alpha * env * alpha_scale).clamp(0., 1.);
            if alpha <= 0.01 {
                continue;
            }

            let hx = left + meteor.x * w + meteor.vx * meteor.age;
            let hy = top + meteor.y * h + meteor.vy * meteor.age;
            let speed = (meteor.vx * meteor.vx + meteor.vy * meteor.vy).sqrt().max(1.);
            let dx = meteor.vx / speed;
            let dy = meteor.vy / speed;
            let tail_len = meteor.length * (0.45 + 0.55 * env);

            let base_color = if meteor.accent {
                star_tint
            } else if colors.dark {
                star_base
            } else {
                meteor_gold
            };

            // Paint tapered tail segments from tail tip toward head.
            for step in 0..TRAIL_STEPS {
                let f0 = step as f32 / TRAIL_STEPS as f32;
                let f1 = (step + 1) as f32 / TRAIL_STEPS as f32;
                let p0 = point(
                    px(hx - dx * tail_len * (1. - f0)),
                    px(hy - dy * tail_len * (1. - f0)),
                );
                let p1 = point(
                    px(hx - dx * tail_len * (1. - f1)),
                    px(hy - dy * tail_len * (1. - f1)),
                );
                let seg_alpha = alpha * f1 * f1 * 0.72;
                let width = 0.5 + 1.45 * f1;
                let mut stroke = PathBuilder::stroke(px(width));
                stroke.move_to(p0);
                stroke.line_to(p1);
                if let Ok(path) = stroke.build() {
                    window.paint_path(path, base_color.opacity(seg_alpha));
                }
            }

            // Soft glow + bright core at the meteor head.
            let glow_r = meteor.head_radius * 2.8;
            let glow_bounds = Bounds::new(
                point(px(hx - glow_r), px(hy - glow_r)),
                size(px(glow_r * 2.), px(glow_r * 2.)),
            );
            window.paint_quad(
                fill(glow_bounds, base_color.opacity(alpha * 0.22)).corner_radii(px(glow_r)),
            );
            let r = meteor.head_radius;
            let head_bounds = Bounds::new(
                point(px(hx - r), px(hy - r)),
                size(px(r * 2.), px(r * 2.)),
            );
            window.paint_quad(
                fill(head_bounds, star_base.opacity(alpha)).corner_radii(px(r)),
            );
        }
    }

    #[cfg(not(test))]
    if !reduced {
        schedule(state, window, cx);
    }
}

#[cfg(not(test))]
fn schedule(state: &Entity<StarsState>, window: &mut Window, cx: &mut App) {
    let interval = state.read(cx).tick_interval();
    if state.update(cx, |s, _| std::mem::replace(&mut s.ticking, true)) {
        return;
    }
    let weak = state.downgrade();
    window
        .spawn(cx, async move |cx| {
            loop {
                let tick = weak
                    .update(cx, |s, _| s.tick_interval())
                    .unwrap_or(interval);
                cx.background_executor().timer(tick).await;
                if weak.upgrade().is_none() {
                    return;
                }
                let active = cx.update(|window, _| window.is_window_active()).unwrap_or(false);
                if active {
                    let _ = weak.update(cx, |s, cx| {
                        s.ticking = false;
                        cx.notify();
                    });
                    return;
                }
            }
        })
        .detach();
}

#[cfg(test)]
mod tests {
    use super::{MAX_METEORS, STARS, StarsState};

    #[test]
    fn spawns_and_expires_shooting_stars() {
        let mut state = StarsState::new();
        assert_eq!(state.stars.len(), STARS);
        assert!(state.meteors.is_empty());

        // Advance past initial spawn delay.
        state.step(0.6);
        assert!(!state.meteors.is_empty());
        assert!(state.meteors.len() <= MAX_METEORS);

        // Advance past meteor lifetime without hitting next spawn.
        for _ in 0..10 {
            state.step(0.1);
        }
        assert!(state.meteors.is_empty());
    }
}
