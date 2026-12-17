//! In-app confirmations with the same fade and slight slide as other surfaces.
use chat_widgets::{surface_motion::Motion, theme};
use gpui::*;
use gpui_component::{Disableable, button::{Button, ButtonVariants}};

pub fn install(cx: &mut App) {
    cx.set_prompt_builder(|_, message, detail, actions, handle, window, cx| {
        let dialog = cx.new(|cx| Dialog {
            focus: cx.focus_handle(),
            message: message.to_owned(),
            detail: detail.map(str::to_owned),
            actions: actions.to_vec(),
            selected: 0,
            closing: false,
            motion: Motion::opening(170),
        });
        handle.with_view(dialog, window, cx)
    });
}

struct Dialog {
    focus: FocusHandle,
    message: String,
    detail: Option<String>,
    actions: Vec<PromptButton>,
    selected: usize,
    closing: bool,
    motion: Motion,
}

impl EventEmitter<PromptResponse> for Dialog {}

impl Focusable for Dialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Dialog {
    fn choose(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.closing || index >= self.actions.len() {
            return;
        }
        self.closing = true;
        self.motion = self.motion.closing(120);
        let duration = self.motion.duration();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(duration).await;
            let _ = this.update(cx, |_, cx| cx.emit(PromptResponse(index)));
        })
        .detach();
        cx.notify();
    }

    fn key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let count = self.actions.len();
        if self.closing || count == 0 {
            return;
        }
        match event.keystroke.key.as_str() {
            "escape" => {
                if let Some(cancel) = self.actions.iter().position(|action| matches!(action, PromptButton::Cancel(_))) {
                    self.choose(cancel, cx);
                }
            }
            "enter" | "space" => self.choose(self.selected, cx),
            "left" | "right" | "tab" => {
                let backward = event.keystroke.key == "left"
                    || (event.keystroke.key == "tab" && event.keystroke.modifiers.shift);
                self.selected = (self.selected + if backward { count - 1 } else { 1 }) % count;
            }
            _ => {}
        }
        cx.notify();
    }
}

impl Render for Dialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme::palette(cx);
        let visible = self.motion.frame(window);
        div()
            .size_full()
            .occlude()
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(Self::key))
            .flex()
            .items_center()
            .justify_center()
            .bg(hsla(0., 0., 0., 0.38 * visible))
            .child(
                div()
                    .relative()
                    .top(px(20. * (1. - visible)))
                    .opacity(visible)
                    .w(px(410.))
                    .max_w(relative(0.9))
                    .p_5()
                    .rounded_lg()
                    .border_1()
                    .border_color(rgb(colors.popover_border))
                    .bg(rgb(colors.popover))
                    .shadow_lg()
                    .text_color(rgb(colors.text))
                    .font_family(theme::ui_font())
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(self.message.clone()))
                    .children(self.detail.clone().map(|detail| {
                        div().mt_2().text_sm().text_color(rgb(colors.muted)).child(detail)
                    }))
                    .child(
                        div().mt_4().flex().flex_row_reverse().flex_wrap().gap_2()
                            .children(self.actions.iter().enumerate().map(|(index, action)| {
                                let button = Button::new(("dialog-action", index))
                                    .label(action.label().clone())
                                    .disabled(self.closing)
                                    .on_click(cx.listener(move |dialog, _, _, cx| dialog.choose(index, cx)));
                                if index == self.selected { button.primary() } else { button.outline() }
                            })),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::install;
    use gpui::{Context, IntoElement, PromptLevel, Render, Styled, TestAppContext, Window, div};

    #[gpui::test]
    fn animated_confirmation_can_be_cancelled_from_the_keyboard(cx: &mut TestAppContext) {
        struct Empty;
        impl Render for Empty {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full()
            }
        }

        cx.update(|cx| {
            gpui_component::init(cx);
            super::theme::init(cx);
            install(cx);
        });
        let (_, view) = cx.add_window_view(|_, _| Empty);
        let mut answer = view.update(|window, cx| {
            window.prompt(PromptLevel::Warning, "Discard changes?", None, &["Discard", "Cancel"], cx)
        });
        view.run_until_parked();
        view.simulate_keystrokes("escape");
        view.run_until_parked();
        view.executor().advance_clock(std::time::Duration::from_millis(200));
        view.run_until_parked();
        assert_eq!(answer.try_recv().unwrap(), Some(1));
    }
}
