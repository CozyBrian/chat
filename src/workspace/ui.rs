//! Popover triggers, which need the workspace; the building blocks themselves
//! live in chat-widgets.
pub use chat_widgets::ui::*;
use super::*;
use crate::menu::Entry;

impl Workspace {
    /// Wrap a popover trigger so its painted bounds are known when it is clicked.
    pub(super) fn anchor(&self, id: &'static str, trigger: impl IntoElement) -> Div {
        let (anchors, windows) = (self.anchors.clone(), self.anchor_windows.clone());
        div().relative().flex_shrink_0().child(trigger).child(
            canvas(
                move |bounds, window, _| {
                    anchors.borrow_mut().insert(id, bounds);
                    windows.borrow_mut().insert(id, window.window_handle());
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0(),
        )
    }
    /// Whether the popover opened from trigger `id` is showing; its tooltip
    /// would only cover the menu then.
    pub(super) fn popover_open(&self, id: &str) -> bool {
        self.popup.is_some() && self.popup_anchor == Some(id)
    }
    /// A trigger that opens a popover built from live workspace state.
    pub(super) fn popover_trigger(
        &self,
        id: &'static str,
        trigger: Stateful<Div>,
        corner: Anchor,
        width: f32,
        search: Option<&'static str>,
        build: impl Fn(&Workspace, WeakEntity<Workspace>, &App) -> Vec<Entry> + 'static,
        cx: &mut Context<Self>,
    ) -> Div {
        let weak = cx.weak_entity();
        let build: crate::menu::Builder = Rc::new(move |cx: &App| {
            weak.upgrade().map(|w| build(w.read(cx), weak.clone(), cx)).unwrap_or_default()
        });
        self.anchor(
            id,
            trigger.on_click(cx.listener(move |s, e: &ClickEvent, w, cx| {
                // Mouse-down outside already closed this trigger's menu: treat the click as a toggle.
                if s.dismissed.take().is_some_and(|(a, at)| a == id && at.elapsed() < Duration::from_millis(400)) {
                    return;
                }
                s.open_popover(id, e.position(), corner, width, search, build.clone(), w, cx)
            })),
        )
    }
}
