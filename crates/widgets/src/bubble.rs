//! Popovers that open like a drop of liquid: a bright droplet pinches out of
//! the trigger, swells into an egg (height leads width), overshoots a touch
//! and settles into the menu, whose contents are revealed through it. Closing
//! runs back into the trigger, shape only.
//!
//! Everything is a function of the time since opening, so nothing is stepped
//! or stored per frame: the element asks for frames while it's moving.
use gpui::*;
use std::time::Instant;

/// Height's spring: quick, with a little bounce.
const HEIGHT: Spring = Spring { stiffness: 520., damping: 0.72 };
/// Width's spring: slower and a beat later, so the drop is an egg first.
const WIDTH: Spring = Spring { stiffness: 340., damping: 0.72 };
const WIDTH_LAG: f32 = 0.035;
/// The drop's centre glides from the trigger to the menu's without overshoot.
const TRAVEL: Spring = Spring { stiffness: 572., damping: 1. };
const CLOSE: Spring = Spring { stiffness: 700., damping: 1. };
/// Past this the springs are within a hair of rest.
const OPEN_FOR: f32 = 0.6;
const CLOSE_FOR: f32 = 0.22;
const DROP: f32 = 18.;
const RADIUS: f32 = 10.;

#[derive(Clone, Copy)]
struct Spring {
    stiffness: f32,
    /// Ratio to critical: 1 settles without overshoot, less bounces.
    damping: f32,
}
impl Spring {
    /// Progress from 0 to 1 (and past it, when bouncing) `t` seconds in.
    fn at(self, t: f32) -> f32 {
        if t <= 0. {
            return 0.;
        }
        let w = self.stiffness.sqrt();
        let z = self.damping;
        if z >= 1. {
            return 1. - (-w * t).exp() * (1. + w * t);
        }
        let wd = w * (1. - z * z).sqrt();
        1. - (-z * w * t).exp() * ((wd * t).cos() + (z * w / wd) * (wd * t).sin())
    }
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}
fn smooth(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0., 1.);
    t * t * (3. - 2. * t)
}

/// Where the shape is `t` seconds after opening: progress along height and
/// width, and how far it has travelled from the trigger.
fn opening(t: f32) -> (f32, f32, f32) {
    (HEIGHT.at(t), WIDTH.at(t - WIDTH_LAG), TRAVEL.at(t))
}

/// How visible the menu's contents are `t` seconds after opening: they come
/// through once the drop is most of the way to its size.
pub fn reveal(opened: Instant) -> f32 {
    let (h, w, _) = opening(opened.elapsed().as_secs_f32());
    smooth(0.45, 0.9, h.min(w))
}

/// The colours of the shape, the menu's own surface.
#[derive(Clone, Copy)]
pub struct Look {
    pub surface: Hsla,
    pub border: Hsla,
    pub dark: bool,
}

/// The drop's rectangle and corner radius between `from` (a point on the
/// trigger) and `to` (the menu), with height, width and travel progress.
fn shape(from: Point<Pixels>, to: Bounds<Pixels>, h: f32, w: f32, c: f32) -> (Bounds<Pixels>, f32, f32) {
    let width = lerp(DROP, f32::from(to.size.width), w).max(2.);
    let height = lerp(DROP * 1.15, f32::from(to.size.height), h).max(2.);
    let centre = to.center();
    let cx = lerp(f32::from(from.x), f32::from(centre.x), c);
    let cy = lerp(f32::from(from.y), f32::from(centre.y), c);
    let bounds = Bounds::new(point(px(cx - width / 2.), px(cy - height / 2.)), size(px(width), px(height)));
    // A pill while it's a drop, tightening to the menu's corners as it settles.
    let settle = smooth(0.55, 1., h.min(w));
    (bounds, lerp(width.min(height) / 2., RADIUS, settle), settle)
}

/// Paint the drop: shadow, surface brightened while it's liquid, and a lit rim.
fn paint_drop(bounds: Bounds<Pixels>, radius: f32, settle: f32, fade: f32, look: Look, window: &mut Window) {
    let lift = settle.max(0.3);
    let radii = Corners::all(px(radius));
    window.paint_drop_shadows(
        bounds,
        radii,
        &[
            BoxShadow {
                color: hsla(0., 0., 0., (0.04 + 0.08 * lift) * fade),
                offset: point(px(0.), px(2. + 8. * lift)),
                blur_radius: px(6. + 14. * lift),
                spread_radius: px(-3.),
                inset: false,
            },
            BoxShadow {
                color: hsla(0., 0., 0., 0.08 * fade),
                offset: point(px(0.), px(2. + 2. * lift)),
                blur_radius: px(4. + 2. * lift),
                spread_radius: px(-2.),
                inset: false,
            },
        ],
    );
    let sheen = 1. - settle;
    let white = hsla(0., 0., 1., 1.);
    let shine = if look.dark { 0.22 } else { 0.85 };
    let mix = |c: Hsla, by: f32| {
        let (a, b) = (c.to_rgb(), white.to_rgb());
        let by = by.clamp(0., 1.);
        Hsla::from(Rgba { r: lerp(a.r, b.r, by), g: lerp(a.g, b.g, by), b: lerp(a.b, b.b, by), a: a.a * fade })
    };
    window.paint_quad(quad(
        bounds,
        radii,
        mix(look.surface, sheen * shine),
        px(1.),
        mix(look.border, sheen * shine * 0.8),
        BorderStyle::Solid,
    ));
    // The lit top edge of a drop, fading as it becomes a menu.
    if sheen > 0.01 {
        let inner = bounds.dilate(px(-1.));
        window.paint_quad(quad(
            inner,
            Corners::all(px((radius - 1.).max(0.))),
            transparent_black(),
            Edges { top: px(1.5), ..Default::default() },
            hsla(0., 0., 1., sheen * fade * if look.dark { 0.35 } else { 0.9 }),
            BorderStyle::Solid,
        ));
    }
}

/// The open popover: draws its child (the menu, without its own chrome) inside
/// a drop that grows from `from`. Notes where the menu settled in `settled`,
/// for the drop to close from.
pub struct Bubble {
    child: AnyElement,
    from: Point<Pixels>,
    opened: Instant,
    look: Look,
    settled: std::rc::Rc<std::cell::Cell<Option<Bounds<Pixels>>>>,
}

pub fn bubble(
    child: impl IntoElement,
    from: Point<Pixels>,
    opened: Instant,
    look: Look,
    settled: std::rc::Rc<std::cell::Cell<Option<Bounds<Pixels>>>>,
) -> Bubble {
    Bubble { child: child.into_any_element(), from, opened, look, settled }
}


impl Element for Bubble {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }
    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }
    fn prepaint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, _: Bounds<Pixels>, _: &mut (), window: &mut Window, cx: &mut App) {
        self.child.prepaint(window, cx);
    }
    fn paint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, bounds: Bounds<Pixels>, _: &mut (), _: &mut (), window: &mut Window, cx: &mut App) {
        self.settled.set(Some(bounds));
        let t = self.opened.elapsed().as_secs_f32();
        if t >= OPEN_FOR {
            paint_drop(bounds, RADIUS, 1., 1., self.look, window);
            self.child.paint(window, cx);
            return;
        }
        let (h, w, c) = opening(t);
        let (drop, radius, settle) = shape(self.from, bounds, h, w, c);
        paint_drop(drop, radius, settle, 1., self.look, window);
        // The contents show through the drop only: keep them inside its
        // rounded corners (the mask itself is square).
        let inset = px(radius * (1. - std::f32::consts::FRAC_1_SQRT_2));
        window.with_content_mask(Some(ContentMask { bounds: drop.dilate(-inset) }), |window| self.child.paint(window, cx));
        window.request_animation_frame();
    }
}

/// A popover on its way out: its drop running back into the trigger.
#[derive(Clone)]
pub struct Closing {
    pub from: Point<Pixels>,
    pub bounds: Bounds<Pixels>,
    pub at: Instant,
    pub look: Look,
    pub window: AnyWindowHandle,
}
impl Closing {
    pub fn done(&self) -> bool {
        self.at.elapsed().as_secs_f32() >= CLOSE_FOR
    }
    /// The drop, drawn wherever it is; it takes no room and no clicks.
    pub fn element(&self) -> impl IntoElement {
        let this = self.clone();
        canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                let t = this.at.elapsed().as_secs_f32();
                if t >= CLOSE_FOR {
                    return;
                }
                let p = 1. - CLOSE.at(t);
                let (drop, radius, settle) = shape(this.from, this.bounds, p, p, p);
                paint_drop(drop, radius, settle, smooth(0., 0.5, p), this.look, window);
                window.request_animation_frame();
            },
        )
        .absolute()
        .size_0()
    }
}

#[cfg(test)]
mod tests {
    use super::{CLOSE, CLOSE_FOR, HEIGHT, OPEN_FOR, TRAVEL, WIDTH, WIDTH_LAG, opening};

    #[test]
    fn springs_start_at_rest_and_settle() {
        for s in [HEIGHT, WIDTH, TRAVEL, CLOSE] {
            assert_eq!(s.at(0.), 0.);
        }
        for s in [HEIGHT, WIDTH, TRAVEL] {
            assert!((s.at(OPEN_FOR - WIDTH_LAG) - 1.).abs() < 0.01);
        }
        assert!(CLOSE.at(CLOSE_FOR) > 0.97);
    }

    #[test]
    fn the_drop_is_an_egg_then_overshoots() {
        let (h, w, _) = opening(0.07);
        assert!(h > w, "height leads width");
        let peak = (0..60).map(|i| HEIGHT.at(i as f32 / 100.)).fold(0., f32::max);
        assert!(peak > 1.01 && peak < 1.08, "a small overshoot, got {peak}");
    }
}
