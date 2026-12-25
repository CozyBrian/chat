//! A Zed-style popover menu: optional search, section labels, roomy rounded rows,
//! trailing check marks, keyboard navigation and outside-click dismissal.
//!
//! Entries are rebuilt from a closure on every render, so check marks always
//! reflect live workspace state (multi-select menus can stay open while toggling).
// Ported whole from Gitflow; not every item option has a caller here yet.
#![allow(dead_code)]
use crate::theme::palette;
use crate::surface_motion::Motion;
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_component::{
    Icon, IconName, Sizable,
    input::{self, Input, InputState},
};
use std::rc::Rc;

type Handler = Rc<dyn Fn(&mut Window, &mut App)>;

pub struct Item {
    label: SharedString,
    detail: Option<SharedString>,
    /// Cut a detail that doesn't fit at its start, keeping its end.
    detail_end: bool,
    description: Option<SharedString>,
    icon: Option<Icon>,
    /// A picture in place of the icon, such as an app's.
    image: Option<std::path::PathBuf>,
    checked: bool,
    /// Levels it's nested under the item above, each the width of an icon and its gap.
    indent: u8,
    disabled: bool,
    keep_open: bool,
    font: Option<SharedString>,
    handler: Option<Handler>,
    /// A small coloured dot before the label, for a status.
    dot: Option<u32>,
    /// Entries shown beside this one when it's highlighted.
    submenu: Option<Builder>,
    /// Made from the search text, so the search doesn't filter it out.
    query: bool,
    /// A small button at the row's end, such as a favorite's star.
    accessory: Option<Accessory>,
}

/// A button at the end of a menu row that does something besides picking the
/// row, and leaves the menu open. While it is off it shows only on the
/// highlighted row.
struct Accessory {
    icon: Icon,
    on_icon: Icon,
    on: bool,
    tooltip: SharedString,
    handler: Handler,
}
impl Item {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            detail: None,
            detail_end: false,
            description: None,
            icon: None,
            image: None,
            checked: false,
            indent: 0,
            disabled: false,
            keep_open: false,
            font: None,
            handler: None,
            dot: None,
            submenu: None,
            query: false,
            accessory: None,
        }
    }
    /// A button at the row's end: `icon` while off, `on_icon` while `on`.
    /// Clicking it runs `f` and leaves the menu open, the row unpicked.
    pub fn accessory(
        mut self,
        icon: impl Into<Icon>,
        on_icon: impl Into<Icon>,
        on: bool,
        tooltip: impl Into<SharedString>,
        f: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        self.accessory = Some(Accessory { icon: icon.into(), on_icon: on_icon.into(), on, tooltip: tooltip.into(), handler: Rc::new(f) });
        self
    }
    pub fn dot(mut self, color: u32) -> Self {
        self.dot = Some(color);
        self
    }
    /// Open these entries beside the item when it's highlighted (hover or →).
    pub fn submenu(mut self, build: Builder) -> Self {
        self.submenu = Some(build);
        self
    }
    pub fn detail(mut self, detail: impl Into<SharedString>) -> Self {
        self.detail = Some(detail.into());
        self
    }
    /// When the detail doesn't fit, keep its end and cut its start: for a
    /// branch name, whose last part tells it from the others.
    pub fn keep_detail_end(mut self) -> Self {
        self.detail_end = true;
        self
    }
    /// A sentence about the item, on its own line under the label. Unlike
    /// `detail`, which shares the label's line, it can be any length.
    pub fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }
    pub fn icon(mut self, icon: impl Into<Icon>) -> Self {
        self.icon = Some(icon.into());
        self
    }
    /// Show a picture, such as an app's icon, where the icon goes.
    pub fn image(mut self, path: impl Into<std::path::PathBuf>) -> Self {
        self.image = Some(path.into());
        self
    }
    /// Nest it under the item above: its icon lines up with that item's label.
    pub fn indent(mut self, levels: u8) -> Self {
        self.indent = levels;
        self
    }
    pub fn checked(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
    /// Keep the menu open after activation, for multi-select lists.
    pub fn keep_open(mut self) -> Self {
        self.keep_open = true;
        self
    }
    /// Render the label in a specific font family (font pickers preview themselves).
    pub fn font(mut self, font: impl Into<SharedString>) -> Self {
        self.font = Some(font.into());
        self
    }
    pub fn on_click(mut self, f: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.handler = Some(Rc::new(f));
        self
    }
}

// Entries are rebuilt per render and short-lived; boxing items would only add noise.
#[allow(clippy::large_enum_variant)]
pub enum Entry {
    Label(SharedString),
    /// A section label with a small action at its far right, such as "Unset".
    /// Only the item's label and handler are used.
    Heading(SharedString, Item),
    Separator,
    Item(Item),
    /// An item made from what is typed in the search field (such as "Create
    /// branch …"), shown whatever the filter, and not at all while it's empty.
    Query(Rc<dyn Fn(&str) -> Option<Item>>),
}

pub type Builder = Rc<dyn Fn(&App) -> Vec<Entry>>;

/// A submenu asks to close and hand focus back (← or Escape), without
/// closing the menu it came from.
pub struct Back;

pub struct Menu {
    focus: FocusHandle,
    search: Option<Entity<InputState>>,
    build: Builder,
    highlighted: Option<usize>,
    width: Pixels,
    scroll: ScrollHandle,
    /// The submenu showing, and the item it belongs to.
    sub: Option<(usize, Entity<Menu>)>,
    /// Where the submenu was last drawn, so a press there isn't "outside".
    sub_bounds: Rc<std::cell::Cell<Option<Bounds<Pixels>>>>,
    /// Where each item with a submenu was last drawn, to open it beside.
    rows: Rc<std::cell::RefCell<std::collections::HashMap<usize, Bounds<Pixels>>>>,
    /// This menu is another's submenu: its parent decides when it closes.
    nested: bool,
    active: bool,
    sub_motion: Motion,
    closing_sub: Option<(usize, Entity<Menu>)>,
}
impl EventEmitter<DismissEvent> for Menu {}
impl EventEmitter<Back> for Menu {}
impl Focusable for Menu {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Menu {
    /// The labels of the items as built now, and of the open submenu's.
    pub fn labels(&self, cx: &App) -> (Vec<String>, Option<Vec<String>>) {
        let labels = (self.build)(cx)
            .into_iter()
            .filter_map(|e| match e {
                Entry::Item(item) => Some(format!("{}{}", item.label, if item.image.is_some() { " [img]" } else { "" })),
                Entry::Heading(_, action) => Some(format!("{} [heading]", action.label)),
                _ => None,
            })
            .collect();
        (labels, self.sub.as_ref().map(|(_, m)| m.read(cx).labels(cx).0))
    }

    /// Section labels (as `# label`) and item labels, in order, an item that is
    /// on (its accessory, such as a favorite's star) marked `*`.
    pub fn outline(&self, cx: &App) -> Vec<String> {
        (self.build)(cx)
            .into_iter()
            .filter_map(|e| match e {
                Entry::Label(text) => Some(format!("# {text}")),
                Entry::Item(item) => Some(format!("{}{}", item.label, if item.accessory.as_ref().is_some_and(|a| a.on) { " *" } else { "" })),
                _ => None,
            })
            .collect()
    }

    /// Pick the item labelled `label`, as a click on it would; whether it could be picked.
    pub fn pick(&mut self, label: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let entries = self.visible(cx);
        let heading = entries.iter().find_map(|e| match e {
            Entry::Heading(_, a) if a.label.as_ref() == label => a.handler.clone(),
            _ => None,
        });
        if let Some(handler) = heading {
            handler(window, cx);
            cx.emit(DismissEvent);
            return true;
        }
        let index = entries.iter().position(|e| matches!(e, Entry::Item(i) if i.label.as_ref() == label && !i.disabled));
        if let Some(index) = index {
            self.activate(index, window, cx);
        }
        index.is_some()
    }
}

impl Menu {
    pub fn new(
        build: Builder,
        search: Option<&str>,
        width: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = search.map(|placeholder| {
            let input =
                cx.new(|cx| InputState::new(window, cx).placeholder(placeholder.to_string()));
            // Subscribe to edits only: the input also notifies on every caret blink,
            // which would otherwise clear the hover highlight.
            cx.subscribe(&input, |m: &mut Menu, _, e: &input::InputEvent, cx| {
                if matches!(e, input::InputEvent::Change) {
                    m.highlighted = None;
                    cx.notify();
                }
            })
            .detach();
            input
        });
        Self {
            focus: cx.focus_handle(),
            search,
            build,
            highlighted: None,
            width,
            scroll: ScrollHandle::new(),
            sub: None,
            sub_bounds: Rc::default(),
            rows: Rc::default(),
            nested: false,
            active: true,
            sub_motion: Motion::opening(0),
            closing_sub: None,
        }
    }
    /// Keep the menu visible for its exit without letting it accept input.
    pub fn deactivate(&mut self, cx: &mut Context<Self>) {
        self.active = false;
        if let Some((_, sub)) = &self.sub {
            sub.update(cx, |sub, cx| sub.deactivate(cx));
        }
        cx.notify();
    }

    fn close_sub(&mut self, cx: &mut Context<Self>) {
        if let Some((index, sub)) = self.sub.take() {
            sub.update(cx, |sub, cx| sub.deactivate(cx));
            self.sub_motion = self.sub_motion.closing(90);
            self.closing_sub = Some((index, sub));
        }
    }
    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        match &self.search {
            Some(s) => s.update(cx, |s, cx| s.focus(window, cx)),
            None => self.focus.focus(window, cx),
        }
    }
    /// While searching, show only matching items, without section chrome.
    fn visible(&self, cx: &App) -> Vec<Entry> {
        let typed = self
            .search
            .as_ref()
            .map(|s| s.read(cx).value().trim().to_string())
            .unwrap_or_default();
        let query = typed.to_lowercase();
        let entries = (self.build)(cx).into_iter().filter_map(|e| match e {
            Entry::Query(make) if !typed.is_empty() => make(&typed).map(|i| Entry::Item(Item { query: true, ..i })),
            Entry::Query(_) => None,
            e => Some(e),
        });
        if query.is_empty() {
            return entries.collect();
        }
        // A section's label stays above whatever in it matches, so a match
        // still says which section it is from.
        let mut label = None;
        let mut shown = Vec::new();
        for e in entries {
            let matches = match &e {
                Entry::Label(_) => {
                    label = Some(e);
                    continue;
                }
                Entry::Item(i) if i.query => true,
                Entry::Item(i) => {
                    i.label.to_lowercase().contains(&query)
                        || i.detail
                            .as_ref()
                            .is_some_and(|d| d.to_lowercase().contains(&query))
                        || i.description
                            .as_ref()
                            .is_some_and(|d| d.to_lowercase().contains(&query))
                }
                _ => false,
            };
            if matches {
                shown.extend(label.take());
                shown.push(e);
            }
        }
        shown
    }
    fn selectable(entries: &[Entry]) -> Vec<usize> {
        entries
            .iter()
            .enumerate()
            .filter(|(_, e)| matches!(e, Entry::Item(i) if !i.disabled))
            .map(|(i, _)| i)
            .collect()
    }
    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let entries = self.visible(cx);
        let Some(Entry::Item(item)) = entries.get(index) else {
            return;
        };
        if item.disabled {
            return;
        }
        if item.submenu.is_some() {
            self.open_sub(index, true, window, cx);
            return;
        }
        if let Some(handler) = item.handler.clone() {
            handler(window, cx);
        }
        if item.keep_open {
            cx.notify();
        } else {
            cx.emit(DismissEvent);
        }
    }
    /// Show the submenu of item `index`, if it has one, closing any other;
    /// with `focus`, keys go to it.
    fn open_sub(&mut self, index: usize, focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.sub.as_ref().is_some_and(|(i, _)| *i == index) {
            if focus && let Some((_, sub)) = &self.sub {
                sub.update(cx, |m, cx| m.focus(window, cx));
            }
            return;
        }
        self.close_sub(cx);
        let entries = self.visible(cx);
        let Some(Entry::Item(Item { submenu: Some(build), .. })) = entries.get(index) else {
            cx.notify();
            return;
        };
        let build = build.clone();
        let sub = cx.new(|cx| {
            let mut m = Menu::new(build, None, px(220.), window, cx);
            m.nested = true;
            m
        });
        // Picking something in the submenu closes the whole menu; backing out
        // of it returns here.
        cx.subscribe(&sub, |_, _, _: &DismissEvent, cx| cx.emit(DismissEvent)).detach();
        cx.subscribe_in(&sub, window, |m: &mut Menu, _, _: &Back, window, cx| {
            m.close_sub(cx);
            m.focus.focus(window, cx);
            cx.notify();
        })
        .detach();
        if focus {
            sub.update(cx, |m, cx| {
                m.focus(window, cx);
                m.step(true, cx);
            });
        }
        self.sub_motion = Motion::opening(125);
        self.closing_sub = None;
        self.sub = Some((index, sub));
        cx.notify();
    }
    /// Draw again, with any submenu: the state it shows has changed.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if let Some((_, sub)) = &self.sub {
            sub.update(cx, |m, cx| m.refresh(cx));
        }
        cx.notify();
    }
    fn step(&mut self, down: bool, cx: &mut Context<Self>) {
        let entries = self.visible(cx);
        let items = Self::selectable(&entries);
        if items.is_empty() {
            return;
        }
        let pos = self
            .highlighted
            .and_then(|h| items.iter().position(|i| *i == h));
        let next = match (pos, down) {
            (None, true) => 0,
            (None, false) => items.len() - 1,
            (Some(p), true) => (p + 1) % items.len(),
            (Some(p), false) => (p + items.len() - 1) % items.len(),
        };
        self.highlighted = Some(items[next]);
        self.scroll.scroll_to_item(items[next]);
        cx.notify();
    }
    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let first = Self::selectable(&self.visible(cx)).first().copied();
        if let Some(i) = self.highlighted.or(first) {
            self.activate(i, window, cx);
        }
    }
    /// Without a search field the menu itself holds focus and sees raw keys.
    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // The submenu sits inside this menu, so its keys pass here first: leave
        // them to it while it has focus.
        if let Some((_, sub)) = &self.sub
            && sub.read(cx).focus.is_focused(window)
        {
            return;
        }
        match event.keystroke.key.as_str() {
            "down" => self.step(true, cx),
            "up" => self.step(false, cx),
            "enter" => self.confirm(window, cx),
            "right" => match self.highlighted {
                Some(i) => self.open_sub(i, true, window, cx),
                None => return,
            },
            "left" if self.nested => cx.emit(Back),
            "escape" if self.nested => cx.emit(Back),
            "escape" => cx.emit(DismissEvent),
            _ => return,
        }
        cx.stop_propagation();
    }
}

impl Render for Menu {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::hot_render(|| self.render_menu(window, cx))
    }
}

impl Menu {
    fn render_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let colors = palette(cx);
        let entries = self.visible(cx);
        let searching = self
            .search
            .as_ref()
            .is_some_and(|s| !s.read(cx).value().trim().is_empty());
        let mut list = div()
            .id("menu-list")
            .track_scroll(&self.scroll)
            .flex()
            .flex_col()
            .max_h(px(360.))
            .overflow_y_scroll().map(crate::ui::own_axis)
            .p(px(4.));
        let empty = entries.is_empty();
        // The open submenu, once its item has been drawn somewhere to open beside.
        if self.sub_motion.finished() {
            self.closing_sub = None;
        }
        let sub = self.sub.as_ref().or(self.closing_sub.as_ref())
            .and_then(|(i, m)| Some((m.clone(), *self.rows.borrow().get(i)?)));
        // The submenu opens to the right of its item, or to the left when it
        // wouldn't fit there: snapping it back inside the window would cover
        // the menu it came from.
        let sub = sub.map(|(menu, at)| {
            let width = menu.read(cx).width;
            // Include the parent menu's inset and leave room for the 4px slide.
            let gap = px(10.);
            let fits_right = at.right() + gap + width + px(8.) <= window.viewport_size().width;
            let (corner, x) = if fits_right { (Anchor::TopLeft, at.right() + gap) } else { (Anchor::TopRight, at.left() - gap) };
            let visible = self.sub_motion.frame(window);
            let slide = if fits_right { -4. } else { 4. };
            (menu, corner, point(x + px(slide * (1. - visible)), at.top() - px(5.)), visible)
        });
        for (i, entry) in entries.into_iter().enumerate() {
            list = list.child(match entry {
                Entry::Heading(text, action) => {
                    let handler = action.handler.clone();
                    div()
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .justify_between()
                        .px(px(8.))
                        .pt(px(if i == 0 { 2. } else { 6. }))
                        .pb(px(3.))
                        .text_size(px(crate::theme::scaled_ui(12.)))
                        .text_color(rgb(colors.muted))
                        .child(text)
                        .child(
                            div()
                                .id(("heading-action", i))
                                .px(px(5.))
                                .mr(px(-5.))
                                .rounded(px(4.))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                                .on_click(cx.listener(move |_, _, window, cx| {
                                    if let Some(handler) = &handler {
                                        handler(window, cx);
                                    }
                                    cx.emit(DismissEvent);
                                }))
                                .child(action.label),
                        )
                        .into_any_element()
                }
                Entry::Label(text) => div()
                    .flex_shrink_0()
                    .px(px(8.))
                    .pt(px(if i == 0 { 2. } else { 6. }))
                    .pb(px(3.))
                    .text_size(px(crate::theme::scaled_ui(12.)))
                    .text_color(rgb(colors.muted))
                    .child(text)
                    .into_any_element(),
                // Resolved (or dropped) by `visible`.
                Entry::Query(_) => div().into_any_element(),
                Entry::Separator => div()
                    .my(px(4.))
                    .mx(px(-4.))
                    .h(px(1.))
                    .bg(rgb(colors.popover_border))
                    .into_any_element(),
                Entry::Item(item) => {
                    let highlighted = self.highlighted == Some(i);
                    let has_sub = item.submenu.is_some();
                    let rows = self.rows.clone();
                    div()
                        .id(("menu-item", i))
                        .relative()
                        // The list scrolls; rows keep their height rather than squeeze.
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .min_h(px(28.))
                        .px(px(8.))
                        // An icon (14) and the gap after it (8) per level.
                        .pl(px(8. + 22. * f32::from(item.indent)))
                        .rounded(px(6.))
                        .text_size(px(crate::theme::scaled_ui(13.)))
                        .when(item.disabled, |s| s.text_color(rgb(colors.quiet)))
                        .when(!item.disabled && highlighted, |s| s.bg(rgb(colors.popover_hover)))
                        .when(!item.disabled && self.active, |s| {
                            s.cursor_pointer()
                                .on_mouse_move(cx.listener(move |m, _, window, cx| {
                                    if m.highlighted != Some(i) {
                                        m.highlighted = Some(i);
                                        // Hovering another item closes a submenu, or opens its own.
                                        m.open_sub(i, false, window, cx);
                                        cx.notify();
                                    }
                                }))
                                .on_click(cx.listener(move |m, _, w, cx| m.activate(i, w, cx)))
                        })
                        .when_some(item.image, |s, path| s.child(img(path).flex_shrink_0().size(px(16.))))
                        .when_some(item.icon, |s, icon| {
                            s.child(icon.size(px(14.)).text_color(rgb(colors.muted)))
                        })
                        .when_some(item.dot, |s, dot| {
                            s.child(div().flex_shrink_0().size(px(7.)).rounded_full().bg(rgb(dot)))
                        })
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                // Beside a detail the label keeps its width; the detail gives way.
                                // (`flex_1` alone starts it from no width, which a long detail then takes.)
                                .when(item.detail.is_some(), |s| s.flex_auto().flex_shrink_0())
                                .when(item.description.is_some(), |s| s.py(px(5.)).gap(px(1.)))
                                .child(
                                    div()
                                        .truncate()
                                        .debug_selector({
                                            let label = item.label.clone();
                                            move || format!("menu-label {label}")
                                        })
                                        .when_some(item.font, |s, f| s.font_family(f))
                                        .child(item.label),
                                )
                                .when_some(item.description, |s, d| {
                                    s.child(
                                        div()
                                            .text_size(px(crate::theme::scaled_ui(12.)))
                                            .line_height(relative(1.35))
                                            .text_color(rgb(colors.muted))
                                            .child(d),
                                    )
                                }),
                        )
                        .when_some(item.accessory.filter(|a| a.on || highlighted), |s, accessory| {
                            let Accessory { icon, on_icon, on, tooltip, handler } = accessory;
                            s.child(
                                div()
                                    .id(("menu-accessory", i))
                                    .flex_shrink_0()
                                    .p(px(3.))
                                    .rounded(px(4.))
                                    .cursor_pointer()
                                    .text_color(rgb(if on { colors.amber } else { colors.muted }))
                                    .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(if on { colors.amber } else { colors.text })))
                                    .child(if on { on_icon } else { icon }.size(px(13.)))
                                    .tooltip(move |w, cx| gpui_component::tooltip::Tooltip::new(tooltip.clone()).build(w, cx))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                    .on_click(cx.listener(move |_, _, w, cx| {
                                        cx.stop_propagation();
                                        handler(w, cx);
                                        cx.notify();
                                    })),
                            )
                        })
                        .when(item.checked, |s| {
                            s.child(
                                Icon::new(IconName::Check)
                                    .flex_shrink_0()
                                    .size(px(14.))
                                    .text_color(rgb(colors.blue)),
                            )
                        })
                        .when_some(item.detail, |s, d| {
                            s.child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .map(|s| if item.detail_end { s.text_ellipsis_start() } else { s.text_ellipsis() })
                                    .text_size(px(crate::theme::scaled_ui(12.)))
                                    .text_color(rgb(colors.muted))
                                    .child(d),
                            )
                        })
                        .when(has_sub, |s| {
                            s.child(
                                Icon::new(IconName::ChevronRight)
                                    .flex_shrink_0()
                                    .size(px(14.))
                                    .text_color(rgb(colors.muted)),
                            )
                        })
                        // Note where it is, for its submenu to open beside.
                        .when(has_sub, |s| {
                            s.child(
                                canvas(
                                    move |bounds, _, _| {
                                        rows.borrow_mut().insert(i, bounds);
                                    },
                                    |_, _, _, _| {},
                                )
                                .absolute()
                                .inset_0(),
                            )
                        })
                        .into_any_element()
                }
            });
        }
        if empty {
            list = list.child(
                div()
                    .px(px(8.))
                    .py(px(6.))
                    .text_color(rgb(colors.muted))
                    .child(if searching {
                        "No matches"
                    } else {
                        "Nothing here yet"
                    }),
            );
        }
        div().when(self.active, |s| s
            .track_focus(&self.focus)
            .key_context("ChatMenu")
            .capture_key_down(cx.listener(Self::key))
            .capture_action(cx.listener(|m, _: &input::MoveDown, _, cx| {
                cx.stop_propagation();
                m.step(true, cx)
            }))
            .capture_action(cx.listener(|m, _: &input::MoveUp, _, cx| {
                cx.stop_propagation();
                m.step(false, cx)
            }))
            .capture_action(cx.listener(|m, _: &input::Enter, w, cx| {
                cx.stop_propagation();
                m.confirm(w, cx)
            }))
            .capture_action(cx.listener(|_, _: &input::Escape, _, cx| {
                cx.stop_propagation();
                cx.emit(DismissEvent)
            }))
            .on_mouse_down_out(cx.listener(|m, e: &MouseDownEvent, _, cx| {
                // A submenu is its parent's to close; a press in it isn't outside.
                let in_sub = m.sub.is_some() && m.sub_bounds.get().is_some_and(|b| b.contains(&e.position));
                if !m.nested && !in_sub {
                    cx.emit(DismissEvent)
                }
            }))
            .occlude())
            .debug_selector({
                let nested = self.nested;
                move || if nested { "submenu".into() } else { "menu".into() }
            })
            .w(self.width)
            .flex()
            .flex_col()
            .bg(rgb(colors.popover)).border_1().border_color(rgb(colors.popover_border)).rounded(px(10.)).shadow_lg()
            .text_color(rgb(colors.text))
            .font_family(crate::theme::ui_font())
            .when_some(self.search.clone(), |s, search| {
                s.child(
                    div()
                        .h(px(38.))
                        .px(px(6.))
                        .flex()
                        .items_center()
                        .border_b_1()
                        .border_color(rgb(colors.popover_border))
                        .child(Input::new(&search).appearance(false).small().disabled(!self.active)),
                )
            })
            .child(div().rounded(px(10.)).overflow_hidden().child(list))
            // The submenu, beside its item and level with it. Drawn last and
            // outside the list, so nothing covers or clips it; menus are
            // already drawn deferred, so it can't be deferred again.
            .when_some(sub, |s, (sub, corner, at, visible)| {
                let sub_bounds = self.sub_bounds.clone();
                s.child(
                    anchored()
                        .anchor(corner)
                        .position(at)
                        .snap_to_window_with_margin(px(8.))
                        .child(
                            div().relative().opacity(visible).child(sub).child(
                                canvas(move |bounds, _, _| sub_bounds.set(Some(bounds)), |_, _, _, _| {})
                                    .absolute()
                                    .inset_0(),
                            ),
                        ),
                )
            })
    }
}
