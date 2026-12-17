//! The saved light and dark palettes and their controls in Settings.
use super::{ui::*, *};
use crate::settings::{AppearanceMode, ColorTheme};
use gpui_component::{IconName, tooltip::Tooltip};

impl Workspace {
    pub(super) fn apply_appearance(&self, window: &Window, cx: &mut Context<Self>) {
        crate::theme::set_appearance(self.settings.appearance, self.settings.glass != Some(false), window, cx);
    }

    pub(super) fn preview_theme(&self, theme: ColorTheme, window: &Window, cx: &mut Context<Self>) {
        let mut selection = self.settings.appearance;
        selection.select(theme, crate::theme::resolved_dark(selection.appearance_mode, window.appearance()));
        crate::theme::set_appearance(selection, self.settings.glass != Some(false), window, cx);
    }

    pub(super) fn select_theme(&mut self, theme: ColorTheme, window: &Window, cx: &mut Context<Self>) {
        let selection = &mut self.settings.appearance;
        selection.select(theme, crate::theme::resolved_dark(selection.appearance_mode, window.appearance()));
        self.save_appearance(window, cx);
    }

    pub(super) fn set_appearance_mode(&mut self, mode: AppearanceMode, window: &Window, cx: &mut Context<Self>) {
        self.settings.appearance.appearance_mode = mode;
        self.save_appearance(window, cx);
    }

    pub(super) fn save_appearance(&self, window: &Window, cx: &mut Context<Self>) {
        let _ = self.settings.save();
        self.apply_appearance(window, cx);
        cx.notify();
    }

    pub(super) fn toggle_light_dark(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.set_appearance_mode(if palette(cx).dark { AppearanceMode::Light } else { AppearanceMode::Dark }, window, cx);
    }

    pub(super) fn appearance_mode_pill(&self, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let mut track = row().p(px(3.)).gap(px(2.)).rounded_full()
            .bg(rgb(colors.chrome)).border_1().border_color(rgb(colors.border));
        for (mode, glyph, id) in [
            (AppearanceMode::System, IconName::LayoutDashboard, "pref-mode-system"),
            (AppearanceMode::Light, IconName::Sun, "pref-mode-light"),
            (AppearanceMode::Dark, IconName::Moon, "pref-mode-dark"),
        ] {
            let active = self.settings.appearance.appearance_mode == mode;
            track = track.child(
                row().id(id).debug_selector(move || id.into()).h(px(26.)).rounded_full()
                    .justify_center().cursor_pointer()
                    .text_color(rgb(if active { colors.blue } else { colors.muted }))
                    .child(icon(glyph).size(px(13.)))
                    .when(active, |s| s.px(px(10.)).gap(px(6.)).bg(rgb(colors.background))
                        .border_1().border_color(rgb(colors.border))
                        .child(label(colors, mode.label()).font_weight(FontWeight::MEDIUM).text_color(rgb(colors.text))))
                    .when(!active, |s| s.w(px(30.)).hover(|s| s.bg(rgb(colors.hover))))
                    .tooltip(move |window, cx| Tooltip::new(mode.label()).build(window, cx))
                    .on_click(cx.listener(move |s, _, window, cx| s.set_appearance_mode(mode, window, cx))),
            );
        }
        track
    }

    pub(super) fn theme_gallery(&self, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let mut gallery = col().gap_2().pt_4().pb_2();
        for (dark, title, themes) in [
            (false, "Light themes", ColorTheme::LIGHT),
            (true, "Dark themes", ColorTheme::DARK),
        ] {
            let selected = self.settings.appearance.palette(dark);
            gallery = gallery.child(label(colors, title).font_weight(FontWeight::MEDIUM)).child(
                div().flex().flex_wrap().gap(px(10.)).children(themes.iter().enumerate().map(|(index, &theme)| {
                    let saved = theme == selected;
                    let active = saved && colors.dark == dark;
                    let preview = crate::theme::preview_palette(theme);
                    let line = |width, color| div().w(px(width)).h(px(4.)).rounded_full().bg(rgb(color));
                    let miniature = row().h(px(54.)).w_full().rounded(px(6.)).overflow_hidden()
                        .border_1().border_color(rgb(preview.border)).bg(preview.surface_bg())
                        .child(
                            col().w(px(14.)).h_full().pt(px(6.)).items_center().gap(px(4.)).bg(rgb(preview.chrome))
                                .children([preview.lane(0), preview.lane(1), preview.lane(2)].map(|color| {
                                    div().size(px(5.)).rounded_full().bg(rgb(color))
                                })),
                        )
                        .child(
                            col().flex_1().h_full().min_w_0()
                                .child(row().h(px(13.)).px(px(5.)).gap_1().bg(rgb(preview.chrome))
                                    .child(line(28., preview.background)).child(line(18., preview.muted)))
                                .child(col().flex_1().px(px(6.)).justify_center().gap_1()
                                    .child(row().gap_1().child(line(26., preview.blue)).child(line(44., preview.text)))
                                    .child(row().gap_1().child(line(54., preview.muted)).child(line(16., preview.green)))
                                    .child(row().gap_1().child(line(18., preview.amber)).child(line(30., preview.quiet)))),
                        );
                    col().id((if dark { "pref-dark-swatch" } else { "pref-light-swatch" }, index))
                        .debug_selector(move || format!("pref-theme-swatch:{}", theme.label()))
                        .w(px(180.)).p_2().gap(px(6.)).rounded(px(9.)).cursor_pointer()
                        .bg(rgb(if saved { colors.selected } else { colors.panel }))
                        .border_1().border_color(rgb(if active { colors.blue } else { colors.row_border }))
                        .hover(|s| s.border_color(rgb(colors.blue)))
                        .child(miniature)
                        .child(row().gap_1()
                            .child(label(colors, theme.label()).text_color(rgb(colors.text)).truncate().flex_1().min_w_0())
                            .when(saved, |s| s.child(icon(IconName::Check).size(px(13.)).text_color(rgb(colors.blue)))))
                        .on_click(cx.listener(move |s, _, window, cx| s.select_theme(theme, window, cx)))
                })),
            );
        }
        gallery
    }
}
