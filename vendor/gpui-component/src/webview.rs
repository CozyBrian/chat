use std::{cell::Cell, ops::Deref, rc::Rc};

use wry::{
    Rect,
    dpi::{self, LogicalSize},
};

use gpui::{
    App, Bounds, ContentMask, DismissEvent, Element, ElementId, Entity, EventEmitter, FocusHandle,
    Focusable, GlobalElementId, Hitbox, InteractiveElement, IntoElement, LayoutId, MouseDownEvent,
    ParentElement as _, Pixels, Render, Size, Style, Styled as _, Window, canvas, div,
};

use crate::PixelsExt;

/// A webview based on wry WebView.
///
/// [experimental]
pub struct WebView {
    focus_handle: FocusHandle,
    webview: Rc<wry::WebView>,
    host: Rc<Host>,
    visible: bool,
    bounds: Bounds<Pixels>,
}

impl Drop for WebView {
    fn drop(&mut self) {
        self.hide();
        self.host.remove();
    }
}

/// (chat) Where the native view sits. On macOS the WKWebView is hosted in a
/// plain view of its own: the host takes the place it's given, and the page
/// is laid out `1 / scale` times larger and drawn scaled down into it (the
/// host's bounds are scaled), so a screen bigger than the pane is laid out at
/// its true size, at the screen's own pixel ratio, and clicks land where
/// they're drawn. WebKit's page zoom does neither: it scales CSS pixels, so
/// devicePixelRatio drops and its minimum font size swells small text.
struct Host {
    #[cfg(target_os = "macos")]
    view: Option<objc2::rc::Retained<objc2_app_kit::NSView>>,
    webview: Rc<wry::WebView>,
    scale: Cell<f64>,
}

impl Host {
    fn new(webview: Rc<wry::WebView>) -> Self {
        #[cfg(target_os = "macos")]
        let view = (|| {
            use objc2_app_kit::NSView;
            use wry::WebViewExtMacOS;
            let mtm = objc2::MainThreadMarker::new()?;
            let page = webview.webview();
            let parent = unsafe { page.superview() }?;
            let host = NSView::new(mtm);
            host.setAutoresizesSubviews(false);
            parent.addSubview(&host);
            page.removeFromSuperview();
            host.addSubview(&page);
            Some(host)
        })();
        Self {
            #[cfg(target_os = "macos")]
            view,
            webview,
            scale: Cell::new(1.),
        }
    }

    /// Lay the view at `(x, y)`, `width` by `height` points, in the window.
    fn place(&self, x: f64, y: f64, width: f64, height: f64) {
        #[cfg(target_os = "macos")]
        if let Some(host) = &self.view {
            use objc2_core_foundation::{CGPoint, CGRect, CGSize};
            use wry::WebViewExtMacOS;
            let Some(parent) = (unsafe { host.superview() }) else { return };
            let y = if parent.isFlipped() { y } else { parent.frame().size.height - y - height };
            let scale = self.scale.get().max(0.01);
            let page = CGSize::new(width / scale, height / scale);
            // (chat) Only when it moves: this is asked on every frame the app
            // draws, and AppKit and WebKit answer each change of geometry
            // with work on the main thread, which the page's scrolling and
            // typing wait behind.
            let frame = CGRect::new(CGPoint::new(x, y), CGSize::new(width, height));
            if !same_rect(host.frame(), frame) {
                host.setFrame(frame);
            }
            if !same_size(host.bounds().size, page) {
                host.setBoundsSize(page);
            }
            let inner = CGRect::new(CGPoint::new(0., 0.), page);
            let view = self.webview.webview();
            if !same_rect(view.frame(), inner) {
                view.setFrame(inner);
            }
            return;
        }
        let _ = self.webview.set_bounds(Rect {
            size: dpi::Size::Logical(LogicalSize { width, height }),
            position: dpi::Position::Logical(dpi::LogicalPosition::new(x, y)),
        });
    }

    fn set_visible(&self, visible: bool) {
        #[cfg(target_os = "macos")]
        if let Some(host) = &self.view {
            host.setHidden(!visible);
        }
        let _ = self.webview.set_visible(visible);
    }

    fn remove(&self) {
        #[cfg(target_os = "macos")]
        if let Some(host) = &self.view {
            host.removeFromSuperview();
        }
    }
}

/// (chat) Whether two sizes are one, to well under a device pixel.
#[cfg(target_os = "macos")]
fn same_size(a: objc2_core_foundation::CGSize, b: objc2_core_foundation::CGSize) -> bool {
    (a.width - b.width).abs() < 1e-3 && (a.height - b.height).abs() < 1e-3
}

#[cfg(target_os = "macos")]
fn same_rect(a: objc2_core_foundation::CGRect, b: objc2_core_foundation::CGRect) -> bool {
    (a.origin.x - b.origin.x).abs() < 1e-3 && (a.origin.y - b.origin.y).abs() < 1e-3 && same_size(a.size, b.size)
}

impl WebView {
    /// Create a new WebView from a wry WebView.
    pub fn new(webview: wry::WebView, _: &mut Window, cx: &mut App) -> Self {
        let _ = webview.set_bounds(Rect::default());
        let webview = Rc::new(webview);

        Self {
            focus_handle: cx.focus_handle(),
            visible: true,
            bounds: Bounds::default(),
            host: Rc::new(Host::new(webview.clone())),
            webview,
        }
    }

    /// Show the webview.
    pub fn show(&mut self) {
        self.host.set_visible(true);
        self.visible = true;
    }

    /// Hide the webview.
    pub fn hide(&mut self) {
        _ = self.webview.focus_parent();
        self.host.set_visible(false);
        self.visible = false;
    }

    /// (chat) Show or hide the native view for a moment, as for a picture,
    /// without changing whether the element shows it.
    pub fn set_native_visible(&self, visible: bool) {
        self.host.set_visible(visible);
    }

    /// (chat) Lay the native view at `(x, y)`, `width` by `height` points in
    /// the window, as a page out of sight is.
    pub fn place(&self, x: f64, y: f64, width: f64, height: f64) {
        self.host.place(x, y, width, height);
    }

    /// (chat) How far the page is drawn scaled down: it's laid out at the
    /// view's size divided by this. Takes effect when it's next laid out.
    pub fn set_scale(&self, scale: f64) {
        self.host.scale.set(scale);
    }

    pub fn scale(&self) -> f64 {
        self.host.scale.get()
    }

    /// Get whether the webview is visible.
    pub fn visible(&self) -> bool {
        self.visible
    }

    /// Get the current bounds of the webview.
    pub fn bounds(&self) -> Bounds<Pixels> {
        self.bounds
    }

    /// Go back in the webview history.
    pub fn back(&mut self) -> anyhow::Result<()> {
        Ok(self.webview.evaluate_script("history.back();")?)
    }

    /// Load a URL in the webview.
    pub fn load_url(&mut self, url: &str) {
        self.webview.load_url(url).unwrap();
    }

    /// Get the raw wry webview.
    pub fn raw(&self) -> &wry::WebView {
        &self.webview
    }
}

impl Deref for WebView {
    type Target = wry::WebView;

    fn deref(&self) -> &Self::Target {
        &self.webview
    }
}

impl Focusable for WebView {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<DismissEvent> for WebView {}

impl Render for WebView {
    fn render(
        &mut self,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) -> impl IntoElement {
        let view = cx.entity().clone();

        div()
            .track_focus(&self.focus_handle)
            .size_full()
            .child({
                let view = cx.entity().clone();
                canvas(
                    move |bounds, _, cx| view.update(cx, |r, _| r.bounds = bounds),
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full()
            })
            .child(WebViewElement::new(self.host.clone(), view, window, cx))
    }
}

/// A webview element can display a wry webview.
pub struct WebViewElement {
    parent: Entity<WebView>,
    view: Rc<Host>,
}

impl WebViewElement {
    /// Create a new webview element from a wry WebView's host.
    fn new(
        view: Rc<Host>,
        parent: Entity<WebView>,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Self {
        Self { view, parent }
    }
}

impl IntoElement for WebViewElement {
    type Element = WebViewElement;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for WebViewElement {
    type RequestLayoutState = ();
    type PrepaintState = Option<Hitbox>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.flex_grow = 0.0;
        style.flex_shrink = 1.;
        style.size = Size::full();
        // If the parent view is no longer visible, we don't need to layout the webview

        let id = window.request_layout(style, [], cx);
        (id, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        if !self.parent.read(cx).visible() {
            return None;
        }

        // (chat) Edges rounded inward to whole device pixels: a native view on a
        // fractional edge bleeds a pixel over what's beside it.
        let scale = window.scale_factor() as f64;
        let inward = |start: f32, end: f32| {
            let start = (start as f64 * scale).ceil() / scale;
            let end = (end as f64 * scale).floor() / scale;
            (start, (end - start).max(0.))
        };
        let (x, width) = inward(bounds.origin.x.as_f32(), (bounds.origin.x + bounds.size.width).as_f32());
        let (y, height) = inward(bounds.origin.y.as_f32(), (bounds.origin.y + bounds.size.height).as_f32());
        self.view.place(x, y, width, height);

        // Create a hitbox to handle mouse event
        Some(window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal))
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        _: &mut App,
    ) {
        let bounds = hitbox.clone().map(|h| h.bounds).unwrap_or(bounds);
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            let webview = self.view.webview.clone();
            window.on_mouse_event(move |event: &MouseDownEvent, _, _, _| {
                if !bounds.contains(&event.position) {
                    // Click white space to blur the input focus
                    let _ = webview.focus_parent();
                }
            });
        });
    }
}
