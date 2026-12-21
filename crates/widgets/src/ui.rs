//! Small building blocks shared by every view, in Gitflow's visual roles.
use crate::theme::{MonoText, Palette};
use gpui::{prelude::FluentBuilder, *};
use gpui_component::{
    Icon, Sizable,
    button::{Button, ButtonVariants},
    spinner::Spinner,
};

/// Shared layout rhythm: tab strip and panel headers line up.
pub const BAR: f32 = 34.;
pub const RAIL: f32 = 52.;

/// Keep a list that scrolls one way to that way. Left alone, gpui turns a purely
/// sideways wheel or swipe into an up-and-down one (and the reverse), so a
/// sideways scroll meant for the code under the pointer moves the page instead.
pub fn own_axis<E: Styled>(mut e: E) -> E {
    e.style().restrict_scroll_to_axis = Some(true);
    e
}

pub fn row() -> Div {
    div().flex().items_center()
}
pub fn col() -> Div {
    div().flex().flex_col()
}
pub fn label(colors: Palette, text: impl Into<SharedString>) -> Div {
    div()
        .text_color(rgb(colors.muted))
        .text_size(px(crate::theme::scaled_ui(12.)))
        .child(text.into())
}
pub fn icon(name: impl Into<Icon>) -> Icon {
    name.into().size(px(14.))
}
pub fn icon_button(id: impl Into<ElementId>, name: impl Into<Icon>, tip: &'static str) -> Button {
    Button::new(id).icon(name).ghost().small().tooltip(tip)
}
/// An icon toggle that reads as "on" through color. A plain 22px square with
/// a 14px icon, the same as the status bar's other icon buttons; a `Button`
/// would shrink the icon to its own size scale.
pub fn toggle(colors: Palette, id: &'static str, name: impl Into<Icon>, tip: &'static str, on: bool) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.into())
        .size(px(22.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(5.))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(colors.hover)))
        .child(icon(name).text_color(rgb(if on { colors.blue } else { colors.muted })))
        .tooltip(move |w, cx| gpui_component::tooltip::Tooltip::new(tip).build(w, cx))
}
pub fn divider(colors: Palette) -> Div {
    div()
        .w(px(1.))
        .h(px(16.))
        .mx_1()
        .flex_shrink_0()
        .bg(rgb(colors.border))
}
pub fn pill(text: impl Into<SharedString>, fg: u32, bg: u32) -> Div {
    div()
        .flex_shrink_0()
        .px(px(6.))
        .h(px(18.))
        .flex()
        .items_center()
        .gap(px(4.))
        .rounded(px(4.))
        .bg(rgb(bg))
        .text_color(rgb(fg))
        .mono_font()
        .text_size(px(crate::theme::scaled_mono(11.)))
        .font_weight(FontWeight::MEDIUM)
        .child(text.into())
}
pub fn count_badge(colors: Palette, n: usize) -> Div {
    div()
        .flex_shrink_0()
        .min_w(px(18.))
        .h(px(16.))
        .px(px(4.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.))
        .bg(rgb(colors.hover))
        .mono_font()
        .text_size(px(crate::theme::scaled_mono(11.)))
        .text_color(rgb(colors.muted))
        .child(n.to_string())
}
/// A branch name behind its glyph, in mono on a quiet chip.
pub fn branch_chip(colors: Palette, text: impl Into<SharedString>) -> Div {
    div()
        .flex_shrink_0()
        .max_w(px(220.))
        .px(px(6.))
        .h(px(18.))
        .flex()
        .items_center()
        .gap(px(4.))
        .rounded(px(4.))
        .bg(rgb(colors.blue_tint))
        .text_color(rgb(colors.blue))
        .mono_font()
        .text_size(px(crate::theme::scaled_mono(11.5)))
        .child(icon(crate::icons::Glyph::Branch).size(px(11.)))
        .child(div().min_w_0().truncate().child(text.into()))
}
/// One line of text that ends in an ellipsis when it runs out of room. GPUI's
/// own truncation keeps whatever width the text was first measured at, which in
/// a flex row is rarely its final one, so this fits the text once bounds are known.
/// The element has no width of its own: give it one, or let a flex row stretch it.
pub fn one_line(text: impl Into<SharedString>, height: f32) -> Div {
    line_with_detail(text, None, height)
}

/// `one_line` with a trailing note in another colour, such as a file's folder.
/// Both share one line, so the note is what gives way first.
pub fn line_with_detail(text: impl Into<SharedString>, detail: Option<(SharedString, Hsla)>, height: f32) -> Div {
    let main = single_line_text(&text.into());
    let detail = detail.map(|(text, color)| (single_line_text(&text), color));
    div().h(px(height)).child(
        canvas(
            move |bounds, window, cx| {
                let style = window.text_style();
                let size = style.font_size.to_pixels(window.rem_size());
                let mut text = main.to_string();
                let mut runs = vec![style.to_run(main.len())];
                if let Some((detail, color)) = &detail {
                    let joined = format!("  {detail}");
                    runs.push(TextRun { color: *color, ..style.to_run(joined.len()) });
                    text.push_str(&joined);
                }
                let (fitted, runs) = cx.text_system().line_wrapper(style.font(), size).truncate_line(text.into(), bounds.size.width, "…", &runs, TruncateFrom::End);
                window.text_system().shape_line(fitted, size, &runs, None)
            },
            move |bounds, line, window, cx| {
                let _ = line.paint(bounds.origin, bounds.size.height, TextAlign::Left, None, window, cx);
            },
        )
        .size_full(),
    )
}

// Normalize before computing run lengths: shape_line rejects newlines, and
// replacing Unicode separators can change the number of UTF-8 bytes.
fn single_line_text(text: &str) -> String {
    text.replace("\r\n", " ").replace(['\n', '\r', '\u{2028}', '\u{2029}'], " ")
}

/// How wide `text` is in the interface font at `size`, for sizing to content.
pub fn text_width(window: &Window, text: &str, size: f32) -> Pixels {
    text_width_in(window, text, size, crate::theme::ui_font())
}
/// How wide `text` is in `family` at `size`.
pub fn text_width_in(window: &Window, text: &str, size: f32, family: SharedString) -> Pixels {
    let text = single_line_text(text);
    let mut run = window.text_style().to_run(text.len());
    run.font.family = family;
    window.text_system().shape_line(text.to_string().into(), px(size), &[run], None).width
}

#[cfg(test)]
mod single_line_tests {
    use super::single_line_text;

    #[test]
    fn flattens_line_breaks_and_preserves_unicode() {
        assert_eq!(single_line_text("hello\r\n世界\n🙂\rnext\u{2028}line\u{2029}end"), "hello 世界 🙂 next line end");
        assert_eq!(single_line_text(""), "");
        assert_eq!(single_line_text("  café\t🙂  "), "  café\t🙂  ");
    }
}

pub fn spinner(colors: Palette) -> Spinner {
    Spinner::new().xsmall().color(rgb(colors.amber).into())
}
/// "+12 −3" in the change colors; zero sides are left out.
pub fn stat(colors: Palette, adds: u32, dels: u32) -> Div {
    row()
        .flex_shrink_0()
        .gap(px(5.))
        .mono_font()
        .text_size(px(crate::theme::scaled_mono(11.5)))
        .when(adds > 0, |s| s.child(div().text_color(rgb(colors.green)).child(format!("+{adds}"))))
        .when(dels > 0, |s| s.child(div().text_color(rgb(colors.red)).child(format!("−{dels}"))))
}
/// A centered placeholder for empty states.
pub fn empty(colors: Palette, glyph: impl Into<Icon>, title: impl Into<SharedString>, detail: impl Into<SharedString>) -> Div {
    col()
        .flex_1()
        .size_full()
        .items_center()
        .justify_center()
        .gap_2()
        .p_6()
        .child(icon(glyph).size(px(22.)).text_color(rgb(colors.quiet)))
        .child(div().font_weight(FontWeight::MEDIUM).child(title.into()))
        .child(
            label(colors, detail)
                .max_w(px(420.))
                .text_center()
                .line_height(relative(1.45)),
        )
}

/// A quiet heading inside a side panel, with a rule running to the edge.
pub fn section(colors: Palette, title: impl Into<SharedString>, count: Option<usize>) -> Div {
    row()
        .h(px(30.))
        .px_3()
        .gap_2()
        .text_size(px(crate::theme::scaled_ui(12.)))
        .text_color(rgb(colors.muted))
        .child(title.into())
        .when_some(count, |s, n| s.child(count_badge(colors, n)))
        .child(div().flex_1().h(px(1.)).bg(rgb(colors.row_border)))
}
pub fn card(colors: Palette) -> Div {
    col()
        .rounded(px(8.))
        .border_1()
        .border_color(rgb(colors.border))
        .bg(rgb(colors.background))
        .overflow_hidden()
}

/// The file name and its directory, split for "name dir" rows.
pub fn split_path(path: &str) -> (&str, &str) {
    match path.rsplit_once('/') {
        Some((dir, name)) => (name, dir),
        None => (path, ""),
    }
}

#[cfg(test)]
mod tests {
    // No glob import: `gpui::test` would shadow the built-in `#[test]`.
    use super::split_path;

    #[test]
    fn splits_paths() {
        assert_eq!(split_path("src/workspace/ui.rs"), ("ui.rs", "src/workspace"));
        assert_eq!(split_path("README.md"), ("README.md", ""));
    }
}
