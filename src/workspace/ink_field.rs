// Ported from Elvis020's Chat; adapted there from Monocode ink_field.rs (MIT).
//! Subtle dithered smoke canvas for empty threads. The pointer stirs ink
//! through a small smoke field that drifts, curls, and fades; holding charges
//! a vortex that pulls the ink into a spiral, and letting go bursts it outward
//! as a shockwave. Painted on a 3px Bayer grid so it reads as halftone texture.

use crate::theme::Palette;
use chat_widgets::surface_motion;
use gpui::{
    App, Bounds, BoxShadow, Corners, DispatchPhase, Hsla, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, RenderOnce, Styled, Window,
    canvas, fill, point, px, rgb, size,
};
use std::{f32::consts::PI, time::Instant};

/// Side of a smoke cell; the dither samples the field every 3px.
const FIELD: f32 = 6.;
/// Cell side in logical pixels for the ordered Bayer dither grid.
const CELL: f32 = 3.;
/// Seconds of holding that fully charge a burst.
const CHARGE: f32 = 1.2;
/// 4x4 Bayer ordered dithering matrix.
const BAYER4: [u8; 16] = [0, 8, 2, 10, 12, 4, 14, 6, 3, 11, 1, 9, 15, 7, 13, 5];
/// Slate, peach, and pink tint ramp: wisps cool, cores warm.
const INK_TINTS: [u32; 3] = [0x94a3b8, 0xfdba74, 0xf472b6];

/// Whether the cell at `(col, row)` is inked for `tone`.
pub(crate) fn inked(col: i32, row: i32, tone: f32) -> bool {
    tone > (BAYER4[((row & 3) * 4 + (col & 3)) as usize] as f32 + 0.5) / 16.
}

struct Grid {
    origin: Point<Pixels>,
    cols: i32,
    rows: i32,
}

impl Grid {
    fn new(origin: Point<Pixels>, width: f32, height: f32) -> Self {
        Self {
            origin: point(px(origin.x.as_f32().round()), px(origin.y.as_f32().round())),
            cols: (width / CELL).floor().max(0.) as i32,
            rows: (height / CELL).floor().max(0.) as i32,
        }
    }

    fn center(col: i32, row: i32) -> (f32, f32) {
        ((col as f32 + 0.5) * CELL, (row as f32 + 0.5) * CELL)
    }

    /// Paints each cell `ink` colours, one quad per horizontal run of a colour.
    fn paint(&self, window: &mut Window, mut ink: impl FnMut(i32, i32) -> Option<Hsla>) {
        for row in 0..self.rows {
            let mut run: Option<(i32, Hsla)> = None;
            for col in 0..=self.cols {
                let next = if col < self.cols { ink(col, row) } else { None };
                if let (Some((_, a)), Some(b)) = (run, next)
                    && a == b
                {
                    continue;
                }
                if let Some((start, color)) = run {
                    window.paint_quad(fill(
                        Bounds::new(
                            self.origin + point(px(start as f32 * CELL), px(row as f32 * CELL)),
                            size(px((col - start) as f32 * CELL), px(CELL)),
                        ),
                        color,
                    ));
                }
                run = next.map(|c| (col, c));
            }
        }
    }
}

fn glow(window: &mut Window, bounds: Bounds<Pixels>, color: Hsla, strength: f32, light: bool) {
    let mut color = color;
    color.a = strength * if light { 0.4 } else { 1. };
    let spread = bounds.size.width.min(bounds.size.height) / 2.;
    window.paint_drop_shadows(
        Bounds::new(
            bounds.origin + point(spread, spread),
            size(
                bounds.size.width - spread * 2.,
                bounds.size.height - spread * 2.,
            ),
        ),
        Corners::default(),
        &[BoxShadow {
            color,
            offset: point(px(0.), px(0.)),
            blur_radius: px(14.),
            spread_radius: spread,
            inset: false,
        }],
    );
}

struct Splat {
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
}

struct Ripple {
    x: f32,
    y: f32,
    age: f32,
    strength: f32,
}

impl Ripple {
    fn life(&self) -> f32 {
        0.7 + 0.7 * self.strength
    }

    fn band(&self) -> f32 {
        7. + 12. * self.strength
    }

    /// The ring's radius and how strongly it still shows, once it has started.
    fn front(&self) -> Option<(f32, f32)> {
        if self.age < 0. {
            return None;
        }
        let t = (self.age / self.life()).min(1.);
        let reach = (260. + 300. * self.strength) * self.life() * 0.5;
        Some((
            reach * (1. - (1. - t).powi(3)),
            self.strength.min(1.) * (1. - t).powf(1.5),
        ))
    }
}

struct Press {
    x: f32,
    y: f32,
    held: f32,
}

impl Press {
    fn charge(&self) -> f32 {
        (self.held / CHARGE).min(1.)
    }
}

#[derive(Default)]
pub(crate) struct Sim {
    origin: Point<Pixels>,
    width: f32,
    height: f32,
    cols: usize,
    rows: usize,
    ink: Vec<f32>,
    vx: Vec<f32>,
    vy: Vec<f32>,
    scratch: Vec<f32>,
    splats: Vec<Splat>,
    pointer: Option<(f32, f32, Instant)>,
    press: Option<Press>,
    ripples: Vec<Ripple>,
    peak: f32,
    time: f32,
    last: Option<Instant>,
    greeted: bool,
}

impl Sim {
    fn quiet(&self) -> bool {
        self.peak < 0.01
            && self.ripples.is_empty()
            && self.press.is_none()
            && self.splats.is_empty()
    }

    fn local(&self, at: Point<Pixels>) -> (f32, f32) {
        (
            (at.x - self.origin.x).as_f32(),
            (at.y - self.origin.y).as_f32(),
        )
    }

    fn resize(&mut self, bounds: Bounds<Pixels>) {
        self.origin = bounds.origin;
        self.width = bounds.size.width.as_f32();
        self.height = bounds.size.height.as_f32();
        let cols = (self.width / FIELD).ceil() as usize + 1;
        let rows = (self.height / FIELD).ceil() as usize + 1;
        if (cols, rows) != (self.cols, self.rows) {
            self.cols = cols;
            self.rows = rows;
            for field in [&mut self.ink, &mut self.vx, &mut self.vy, &mut self.scratch] {
                field.clear();
                field.resize(cols * rows, 0.);
            }
            self.peak = 0.;
        }
        // A soft ring on arrival hints that the space is alive.
        if !self.greeted && self.width > 0. {
            self.greeted = true;
            self.ripples.push(Ripple {
                x: self.width / 2.,
                y: self.height * 0.38,
                age: 0.,
                strength: 0.2,
            });
        }
    }

    /// Records a pointer move. Returns whether the field was asleep.
    fn moved(&mut self, at: Point<Pixels>) -> bool {
        let woke = self.quiet();
        let (x, y) = self.local(at);
        let now = Instant::now();
        if let Some((px, py, then)) = self.pointer {
            let dt = now.duration_since(then).as_secs_f32().max(1. / 240.);
            let (dx, dy) = (x - px, y - py);
            let (vx, vy) = (
                (dx / dt).clamp(-3000., 3000.),
                (dy / dt).clamp(-3000., 3000.),
            );
            let steps = (dx.hypot(dy) / 3.).ceil().clamp(1., 200.) as usize;
            for i in 1..=steps {
                let t = i as f32 / steps as f32;
                self.splats.push(Splat {
                    x: px + dx * t,
                    y: py + dy * t,
                    vx,
                    vy,
                });
            }
        }
        self.pointer = Some((x, y, now));
        if let Some(press) = &mut self.press {
            press.x = x;
            press.y = y;
        }
        woke
    }

    fn pressed(&mut self, at: Point<Pixels>) -> bool {
        let woke = self.quiet();
        let (x, y) = self.local(at);
        self.press = Some(Press { x, y, held: 0. });
        woke
    }

    fn released(&mut self) {
        let Some(press) = self.press.take() else {
            return;
        };
        let charge = press.charge();
        let strength = 0.3 + 0.7 * charge;
        self.ripples.push(Ripple {
            x: press.x,
            y: press.y,
            age: 0.,
            strength,
        });
        // A charged burst echoes.
        if charge > 0.4 {
            self.ripples.push(Ripple {
                x: press.x,
                y: press.y,
                age: -0.14,
                strength: strength * 0.55,
            });
        }
    }

    fn left(&mut self) {
        self.pointer = None;
    }

    fn around(
        &mut self,
        x: f32,
        y: f32,
        radius: f32,
        mut visit: impl FnMut(&mut Self, usize, f32, f32, f32),
    ) {
        let (c0, c1) = (
            ((x - radius) / FIELD).floor().max(0.) as usize,
            (((x + radius) / FIELD).ceil() as usize).min(self.cols.saturating_sub(1)),
        );
        let (r0, r1) = (
            ((y - radius) / FIELD).floor().max(0.) as usize,
            (((y + radius) / FIELD).ceil() as usize).min(self.rows.saturating_sub(1)),
        );
        for row in r0..=r1 {
            for col in c0..=c1 {
                let dx = (col as f32 + 0.5) * FIELD - x;
                let dy = (row as f32 + 0.5) * FIELD - y;
                let d = dx.hypot(dy);
                if d < radius {
                    let w = 1. - d / radius;
                    visit(self, row * self.cols + col, dx, dy, w * w);
                }
            }
        }
    }

    fn step(&mut self) {
        let now = Instant::now();
        let dt = self
            .last
            .map_or(0., |last| now.duration_since(last).as_secs_f32().min(0.05));
        self.last = Some(now);
        if self.cols == 0 || self.quiet() || dt == 0. {
            return;
        }
        self.time += dt;

        // Trails: ink thickens with speed and inherits the pointer's motion.
        for s in std::mem::take(&mut self.splats) {
            let radius = (6. + s.vx.hypot(s.vy) * 0.006).min(16.);
            self.around(s.x, s.y, radius, |sim, i, _, _, w| {
                sim.ink[i] += (1. - sim.ink[i]) * w * 0.28;
                sim.vx[i] += (s.vx * 0.45 - sim.vx[i]) * w * 0.5;
                sim.vy[i] += (s.vy * 0.45 - sim.vy[i]) * w * 0.5;
            });
        }

        // Holding spins a vortex that drinks nearby ink, shedding two arms.
        if let Some((x, y, charge)) = self.press.as_mut().map(|press| {
            press.held += dt;
            (press.x, press.y, press.charge())
        }) {
            let reach = 40. + 80. * charge;
            let spin = 140. + 320. * charge;
            let blend = (dt * 8.).min(1.);
            self.around(x, y, reach, |sim, i, dx, dy, w| {
                let d = dx.hypot(dy).max(1.);
                let (tx, ty) = (-dy / d * spin * w, dx / d * spin * w);
                let pull = 70. * w;
                sim.vx[i] += (tx - dx / d * pull - sim.vx[i]) * blend * w.sqrt();
                sim.vy[i] += (ty - dy / d * pull - sim.vy[i]) * blend * w.sqrt();
            });
            for arm in [0., PI] {
                let a = self.time * (5. + 6. * charge) + arm;
                let r = reach * 0.55;
                self.around(x + a.cos() * r, y + a.sin() * r, 7., |sim, i, _, _, w| {
                    sim.ink[i] += (1. - sim.ink[i]) * w * 0.5;
                });
            }
        }

        // Shockwaves shove the ink outward and leave a faint wake.
        let ripples = std::mem::take(&mut self.ripples);
        for ripple in &ripples {
            let Some((radius, amp)) = ripple.front() else {
                continue;
            };
            let band = ripple.band();
            self.around(
                ripple.x,
                ripple.y,
                radius + band * 2.5,
                |sim, i, dx, dy, _| {
                    let d = dx.hypot(dy).max(1.);
                    let g = (-((d - radius) / band).powi(2)).exp() * amp;
                    if g > 0.02 {
                        let push = 800. * ripple.strength * g * dt;
                        sim.vx[i] += dx / d * push;
                        sim.vy[i] += dy / d * push;
                        sim.ink[i] += (1. - sim.ink[i]) * g * 3. * dt;
                    }
                },
            );
        }
        self.ripples = ripples
            .into_iter()
            .map(|mut r| {
                r.age += dt;
                r
            })
            .filter(|r| r.age < r.life())
            .collect();

        // A slow curl keeps resting smoke wandering.
        let t = self.time;
        for row in 0..self.rows {
            for col in 0..self.cols {
                let i = row * self.cols + col;
                if self.ink[i] > 0.01 {
                    let (x, y) = (col as f32 * FIELD, row as f32 * FIELD);
                    let a = ((x * 0.021 + t * 0.37).sin()
                        + (y * 0.027 - t * 0.29).cos()
                        + ((x + y) * 0.013 + t * 0.21).sin())
                        * 1.4;
                    self.vx[i] += a.cos() * 45. * dt;
                    self.vy[i] += a.sin() * 45. * dt;
                }
            }
        }

        // Carry the ink along its velocity, then soften and fade it.
        let (cols, rows) = (self.cols, self.rows);
        for row in 0..rows {
            for col in 0..cols {
                let i = row * cols + col;
                self.scratch[i] = sample(
                    &self.ink,
                    cols,
                    rows,
                    col as f32 - self.vx[i] * dt / FIELD,
                    row as f32 - self.vy[i] * dt / FIELD,
                );
            }
        }
        let fade = (-dt * 1.6).exp();
        let calm = (-dt * 1.8).exp();
        let mut peak = 0f32;
        for row in 0..rows {
            for col in 0..cols {
                let i = row * cols + col;
                let at = |c: usize, r: usize| self.scratch[r * cols + c];
                let near = at(col.saturating_sub(1), row)
                    + at((col + 1).min(cols - 1), row)
                    + at(col, row.saturating_sub(1))
                    + at(col, (row + 1).min(rows - 1));
                let v = ((self.scratch[i] * 0.84 + near * 0.04) * fade - 0.002).clamp(0., 1.);
                self.ink[i] = v;
                peak = peak.max(v);
                self.vx[i] *= calm;
                self.vy[i] *= calm;
            }
        }
        self.peak = peak;
    }

    fn paint(&mut self, bounds: Bounds<Pixels>, colors: Palette, window: &mut Window) {
        self.resize(bounds);
        self.step();
        if self.quiet() {
            return;
        }
        let light = !colors.dark;
        let tint = |hex: u32, alpha: f32| -> Hsla {
            let mut color: Hsla = rgb(hex).into();
            color.a = alpha * if light { 1.3 } else { 1. };
            color
        };
        let [slate, peach, pink] = INK_TINTS;
        let ink = [tint(slate, 0.10), tint(peach, 0.13), tint(pink, 0.18)];
        let lit_ink = [tint(slate, 0.14), tint(peach, 0.18), tint(pink, 0.24)];
        let level = |tone: f32| (tone * 3.).clamp(0., 2.) as usize;

        let rings: Vec<_> = self
            .ripples
            .iter()
            .filter_map(|r| r.front().map(|(radius, amp)| (r.x, r.y, radius, r.band(), amp)))
            .collect();
        let orb = self.press.as_ref().map(|p| {
            let charge = p.charge();
            let breath = (self.time * 9.).sin() * 1.5;
            (p.x, p.y, 4. + 14. * charge + breath, 0.4 + 0.5 * charge)
        });
        if let Some((x, y, radius, amp)) = orb {
            let r = px(radius * 1.4);
            glow(
                window,
                Bounds::new(
                    self.origin + point(px(x) - r, px(y) - r),
                    size(r * 2., r * 2.),
                ),
                tint(pink, 1.),
                0.08 * amp,
                light,
            );
        }

        let (cols, rows) = (self.cols, self.rows);
        let field = &self.ink;
        Grid::new(self.origin, self.width, self.height).paint(window, |col, row| {
            let (x, y) = Grid::center(col, row);
            let tone = sample(field, cols, rows, x / FIELD - 0.5, y / FIELD - 0.5);
            let mut lit = 0f32;
            for &(rx, ry, radius, band, amp) in &rings {
                let off = (x - rx).hypot(y - ry) - radius;
                if off.abs() < band * 2.5 {
                    lit = lit.max((-(off / band).powi(2)).exp() * amp);
                }
            }
            if let Some((ox, oy, radius, amp)) = orb {
                let d = (x - ox).hypot(y - oy);
                if d < radius {
                    lit = lit.max((1. - d / radius).sqrt() * amp);
                }
            }
            // Coverage stays sparse, so the halftone never fills in solid.
            if lit > tone && inked(col, row, lit * 0.5) {
                Some(lit_ink[level(lit)])
            } else if inked(col, row, tone * 0.55) {
                Some(ink[level(tone)])
            } else {
                None
            }
        });
    }
}

/// The field at fractional cell coordinates, interpolated between cells.
fn sample(field: &[f32], cols: usize, rows: usize, x: f32, y: f32) -> f32 {
    let x = x.clamp(0., cols as f32 - 1.001);
    let y = y.clamp(0., rows as f32 - 1.001);
    let (c, r) = (x as usize, y as usize);
    let (fx, fy) = (x - c as f32, y - r as f32);
    let at = |c: usize, r: usize| field[r * cols + c];
    let top = at(c, r) + (at(c + 1, r) - at(c, r)) * fx;
    let bottom = at(c, r + 1) + (at(c + 1, r + 1) - at(c, r + 1)) * fx;
    top + (bottom - top) * fy
}

/// Non-blocking dithered smoke canvas for empty threads.
#[derive(IntoElement)]
pub(crate) struct InkField {
    colors: Palette,
    thread_id: usize,
}

impl InkField {
    pub(crate) fn new(colors: Palette, thread_id: usize) -> Self {
        Self { colors, thread_id }
    }
}

impl RenderOnce for InkField {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state(("empty-session-ink", self.thread_id), cx, |_, _| Sim::default());
        let colors = self.colors;
        canvas(
            |_, _, _| {},
            move |bounds, _, window, cx| {
                if cfg!(test) || surface_motion::reduced()
                    || bounds.size.width <= px(0.) || bounds.size.height <= px(0.)
                {
                    return;
                }
                let active = state.update(cx, |sim, _| {
                    sim.paint(bounds, colors, window);
                    !sim.quiet()
                });
                if active {
                    window.request_animation_frame();
                }

                // Listen via window.on_mouse_event so clicks and input pass straight through.
                let weak_move = state.downgrade();
                window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
                    if phase != DispatchPhase::Bubble {
                        return;
                    }
                    let _ = weak_move.update(cx, |sim, cx| {
                        if e.pressed_button != Some(MouseButton::Left) {
                            sim.press = None;
                        }
                        if bounds.contains(&e.position) {
                            if sim.moved(e.position) {
                                cx.notify();
                            }
                        } else {
                            sim.left();
                        }
                    });
                });

                let weak_down = state.downgrade();
                window.on_mouse_event(move |e: &MouseDownEvent, phase, _, cx| {
                    if phase != DispatchPhase::Bubble
                        || e.button != MouseButton::Left
                        || !bounds.contains(&e.position)
                    {
                        return;
                    }
                    let _ = weak_down.update(cx, |sim, cx| {
                        if sim.pressed(e.position) {
                            cx.notify();
                        }
                    });
                });

                let weak_up = state.downgrade();
                window.on_mouse_event(move |e: &MouseUpEvent, phase, _, cx| {
                    if phase != DispatchPhase::Capture || e.button != MouseButton::Left {
                        return;
                    }
                    let _ = weak_up.update(cx, |sim, cx| {
                        let was_quiet = sim.quiet();
                        sim.released();
                        if was_quiet && !sim.quiet() {
                            cx.notify();
                        }
                    });
                });
            },
        )
        .absolute()
        .inset_0()
        .size_full()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn sim() -> Sim {
        let mut sim = Sim::default();
        sim.resize(Bounds::new(point(px(0.), px(0.)), size(px(600.), px(400.))));
        sim.ripples.clear();
        sim
    }

    #[test]
    fn tones_ink_their_share_of_a_tile() {
        for steps in 0..=16 {
            let tone = steps as f32 / 16.;
            let count = (0..4)
                .flat_map(|y| (0..4).map(move |x| (x, y)))
                .filter(|&(x, y)| inked(x, y, tone))
                .count();
            assert_eq!(count, steps);
        }
    }

    #[test]
    fn a_trail_inks_the_field_then_fades_to_sleep() {
        let mut sim = sim();
        assert!(sim.quiet());
        sim.moved(point(px(100.), px(100.)));
        sim.moved(point(px(300.), px(120.)));
        sim.last = Some(Instant::now() - Duration::from_millis(33));
        sim.step();
        assert!(sim.peak > 0.3);
        for _ in 0..400 {
            sim.last = Some(Instant::now() - Duration::from_millis(33));
            sim.step();
        }
        assert!(sim.quiet());
    }

    #[test]
    fn a_longer_hold_bursts_harder() {
        let mut sim = sim();
        sim.pressed(point(px(300.), px(200.)));
        sim.released();
        let tap = sim.ripples[0].strength;
        sim.ripples.clear();
        sim.pressed(point(px(300.), px(200.)));
        sim.press.as_mut().unwrap().held = CHARGE;
        sim.released();
        assert!(sim.ripples[0].strength > tap);
        assert_eq!(sim.ripples.len(), 2, "a charged burst echoes");
    }
}
