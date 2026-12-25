//! The frame around a thread: title bar, project rail, thread list, tab strip
//! and status bar.
use super::ui::*;
use super::*;
use crate::icons::Glyph;
use gpui::{Animation, AnimationExt};
use std::time::Duration;
use gpui_component::{
    Icon, IconName, Sizable, TitleBar,
    input::Input,
    scroll::ScrollableElement,
    tooltip::Tooltip,
};

/// How tall the fade is where the rail's projects meet the pill below.
const RAIL_FADE: f32 = 24.;

/// One end of the pill at the foot of the rail (`top` or bottom), lit in blue
/// when `lit`, with a count in the corner when `count` isn't zero.
/// Where a rail button sits in its pill, which decides the corners it rounds.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Cap {
    Top,
    Middle,
    Bottom,
}

pub(super) fn rail_button(
    colors: Palette,
    id: &'static str,
    glyph: impl Into<Icon>,
    lit: bool,
    count: usize,
    tip: Option<&'static str>,
    cap: Cap,
) -> Stateful<Div> {
    tinted_rail_button(colors, colors.blue, id, glyph, lit, count, tip, cap)
}

/// A rail button lit, and its count drawn, in `accent` rather than blue.
#[allow(clippy::too_many_arguments)]
pub(super) fn tinted_rail_button(
    colors: Palette,
    accent: u32,
    id: &'static str,
    glyph: impl Into<Icon>,
    lit: bool,
    count: usize,
    tip: Option<&'static str>,
    cap: Cap,
) -> Stateful<Div> {
    div()
        .id(id)
        .relative()
        .size(px(28.))
        .flex()
        .items_center()
        .justify_center()
        .when(cap == Cap::Top, |s| s.rounded_t_full())
        .when(cap == Cap::Bottom, |s| s.rounded_b_full())
        .when(lit, |s| s.bg(rgb(colors.selected)))
        .text_color(rgb(if lit { accent } else { colors.muted }))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(colors.popover_hover)).text_color(rgb(if lit { accent } else { colors.text })))
        .child(glyph.into().size(px(15.)))
        .when(count > 0, |b| {
            b.child(
                div()
                    .absolute()
                    .top(px(-3.))
                    .right(px(-3.))
                    .min_w(px(14.))
                    .h(px(14.))
                    .px(px(3.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(rgb(accent))
                    .text_color(rgb(colors.primary_text))
                    .text_size(px(8.))
                    .font_weight(FontWeight::BOLD)
                    .child(count.to_string()),
            )
        })
        .when_some(tip, |b, tip| b.tooltip(move |w, cx| Tooltip::new(tip).build(w, cx)))
}

/// Threads with nothing new for this long fade back in the list: three days.
const STALE_THREAD_MS: i64 = 3 * 24 * 60 * 60 * 1000;

/// The thread list's sections, by the day a thread's sort time falls on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Day {
    Today,
    Yesterday,
    Older,
}
impl Day {
    fn title(self) -> &'static str {
        match self {
            Day::Today => "Today",
            Day::Yesterday => "Yesterday",
            Day::Older => "Older",
        }
    }
}

/// The order the list shows `threads` in, newest first by `sort`, each with
/// its section, leaving out hand-offs' children. A thread with nothing in it yet is new: it leads. One with no
/// times to go on goes last, among the older ones. Ties keep the stored order.
pub(super) fn thread_order(threads: &[Thread], sort: ThreadSort, now: chrono::DateTime<chrono::Local>) -> Vec<(Day, usize)> {
    use chrono::TimeZone;
    let key = |t: &Thread| {
        if t.is_blank() {
            return Some(now.timestamp_millis());
        }
        match sort {
            ThreadSort::LastActive => t.last_active(),
            ThreadSort::Created => t.started(),
        }
    };
    let today = now.date_naive();
    let day = |at: Option<i64>| {
        let Some(date) = at.and_then(|ms| chrono::Local.timestamp_millis_opt(ms).single()).map(|d| d.date_naive()) else {
            return Day::Older;
        };
        if date >= today {
            Day::Today
        } else if Some(date) == today.pred_opt() {
            Day::Yesterday
        } else {
            Day::Older
        }
    };
    // A hand-off's child opens from its card in the parent, not the list.
    let mut order: Vec<(Option<i64>, usize)> = threads.iter().enumerate().filter(|(_, t)| !t.hidden).map(|(i, t)| (key(t), i)).collect();
    // `None` sorts below every time.
    order.sort_by(|a, b| b.0.cmp(&a.0));
    order.into_iter().map(|(at, i)| (day(at), i)).collect()
}

pub fn tab_glyph(kind: &TabKind) -> Icon {
    match kind {
        TabKind::Chat => Glyph::Message.into(),
        TabKind::File(_) => Glyph::FileCode.into(),
        TabKind::Diff(_) | TabKind::GitDiff(..) | TabKind::CommitDiff(..) => Glyph::FileDiff.into(),
        TabKind::Terminal(_) => Glyph::Terminal.into(),
        TabKind::ServerLog(..) => Glyph::Zap.into(),
        TabKind::GitOutput(_) => Glyph::Branch.into(),
        TabKind::Browser(_) => Glyph::Globe.into(),
        TabKind::Commits(_) => Glyph::Graph.into(),
        TabKind::Subagent(_) | TabKind::Thread(_) => Glyph::Subagent.into(),
        TabKind::Search => IconName::Search.into(),
    }
}

/// An agent's mark: Claude's or OpenAI's for theirs, a robot for anything else.
pub fn agent_glyph(spec: Option<&crate::settings::AgentSpec>) -> Icon {
    match spec.and_then(|s| s.brand()) {
        Some(glyph) => glyph.into(),
        None => IconName::Bot.into(),
    }
}

/// A thread's state as a small leading mark.
fn state_mark(colors: Palette, state: ThreadState, unread: bool) -> AnyElement {
    match state {
        ThreadState::Running => spinner(colors).into_any_element(),
        ThreadState::Waiting => icon(Glyph::CircleDot).size(px(13.)).text_color(rgb(colors.blue)).into_any_element(),
        ThreadState::Done => div()
            .size(px(13.))
            .flex()
            .items_center()
            .justify_center()
            .child(div().size(px(6.)).rounded_full().bg(rgb(if unread { colors.blue } else { colors.quiet })))
            .into_any_element(),
        ThreadState::Idle => icon(Glyph::CircleDashed).size(px(13.)).text_color(rgb(colors.quiet)).into_any_element(),
        ThreadState::Failed => icon(IconName::TriangleAlert)
            .size(px(13.))
            .text_color(rgb(if unread { colors.red } else { colors.quiet }))
            .into_any_element(),
    }
}

/// The widest a tab's label grows before it ends in an ellipsis.
const TAB_LABEL: f32 = 200.;

/// A project's avatar letters: the first letter of each of its first two words
/// when its name has several (split on spaces, dashes and underscores), or
/// else its first two letters.
fn initials(name: &str) -> String {
    let mut words = name.split([' ', '-', '_']).filter(|w| !w.is_empty());
    let picked: String = match (words.next(), words.next()) {
        (Some(a), Some(b)) => a.chars().take(1).chain(b.chars().take(1)).collect(),
        (Some(a), None) => a.chars().take(2).collect(),
        _ => name.chars().take(2).collect(),
    };
    picked.to_uppercase()
}

/// How long a project goes without activity before its colour greys out.
const STALE_MS: i64 = 48 * 60 * 60 * 1000;

/// A project's colour, from its whole path, so no two folders on disk share
/// one by name alone. FNV-1a, so it doesn't change between Rust releases. Any hue
/// on the wheel, with a little play in saturation and lightness, kept bright
/// enough to read on the theme.
fn project_hue(colors: Palette, path: &Path) -> u32 {
    let key = path.to_string_lossy();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in key.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    let h = (hash % 360) as f32 / 360.;
    let s = 0.55 + ((hash >> 16) % 30) as f32 / 100.;
    let l = if colors.dark { 0.62 } else { 0.40 } + ((hash >> 32) % 10) as f32 / 100.;
    let c = Rgba::from(hsla(h, s, l, 1.));
    let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u32;
    byte(c.r) << 16 | byte(c.g) << 8 | byte(c.b)
}

/// A project's initials on a folder of its colour: a tab over a body, the
/// body squared off where the tab joins it so the two read as one shape.
/// `fill` is the body's opacity; `hover` lifts it under the group "project".
fn face(name: &str, hue: u32, size: f32, fill: f32, hover: Option<f32>) -> Div {
    let paint = |d: Div| {
        d.bg(Hsla::from(rgb(hue)).opacity(fill))
            .when_some(hover, |d, h| d.group_hover("project", move |s| s.bg(Hsla::from(rgb(hue)).opacity(h))))
    };
    let tab = size * 0.1;
    div()
        .relative()
        .size(px(size))
        .child(paint(div().absolute().top(px(size * 0.16)).left_0().w(px(size * 0.4)).h(px(tab)).rounded_t(px(3.))))
        .child(
            paint(
                div()
                    .absolute()
                    .top(px(size * 0.16 + tab))
                    .left_0()
                    .right_0()
                    .bottom(px(size * 0.06))
                    .rounded_tr(px(5.))
                    .rounded_b(px(5.)),
            )
            .flex()
            .items_center()
            .justify_center()
            .text_color(rgb(hue))
            .text_size(px(crate::theme::scaled_ui(11.)))
            .font_weight(FontWeight::SEMIBOLD)
            .child(initials(name)),
        )
}

/// `core` breathing while an agent works: a halo swells out of it, fading as
/// it goes, once every 2.4s. The halo is painted rather than laid out, so it
/// grows by fractions of a pixel instead of stepping a whole one at a time, and
/// it fades over the whole beat, so there's no still gap before the next one.
/// `t` is how far through the beat it is; with none, the window is in the
/// background and `core` sits still.
fn pulse(t: Option<f32>, color: u32, core: Div) -> Div {
    const REACH: f32 = 4.;
    let Some(t) = t else {
        return div().relative().child(core);
    };
    let inset = REACH * (1. - t).powi(3);
    let alpha = 0.5 * (1. - t).powf(1.5);
    let halo = div().absolute().top(px(-REACH)).left(px(-REACH)).right(px(-REACH)).bottom(px(-REACH)).child(
        canvas(
            |_, _, _| {},
            move |b, _, window, _| {
                let ring = Bounds::new(
                    point(b.left() + px(inset), b.top() + px(inset)),
                    size(b.size.width - px(2. * inset), b.size.height - px(2. * inset)),
                );
                window.paint_quad(fill(ring, Hsla::from(rgb(color)).opacity(alpha)).corner_radii(ring.size.height / 2.));
            },
        )
        .size_full(),
    );
    div().relative().child(halo).child(core)
}

/// A project being dragged along the rail, to a new place.
#[derive(Clone)]
struct DraggedProject {
    index: usize,
    name: String,
    hue: u32,
}
impl Render for DraggedProject {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().opacity(0.85).child(face(&self.name, self.hue, 34., 0.24, None))
    }
}

/// New file… and New folder…, made in `dir`; the name is asked for at `position`.
fn new_file_entries(weak: &WeakEntity<Workspace>, dir: &Path, position: Point<Pixels>) -> Vec<crate::menu::Entry> {
    let item = |label: &'static str, icon: Icon, folder: bool| {
        let (weak, dir) = (weak.clone(), dir.to_path_buf());
        crate::menu::Entry::Item(crate::menu::Item::new(label).icon(icon).on_click(move |window, cx| {
            let _ = weak.update(cx, |s, cx| s.start_create(dir.clone(), folder, position, window, cx));
        }))
    };
    vec![item("New file…", IconName::File.into(), false), item("New folder…", Glyph::FolderPlus.into(), true)]
}

/// The end of `path` that fits in about `max` characters, whole folders at a
/// time, with "…/" where the rest was; the file's name stays however long.
fn tail(path: &Path, max: usize) -> String {
    let parts: Vec<String> = path.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    let mut kept = 0;
    let mut len = 0;
    for part in parts.iter().rev() {
        let more = part.chars().count() + (kept > 0) as usize;
        if kept > 0 && len + more + 2 > max {
            break;
        }
        len += more;
        kept += 1;
    }
    let shown = parts[parts.len() - kept..].join("/");
    if kept < parts.len() { format!("…/{shown}") } else { shown }
}

/// The foot of a project's menu: pictures found in its files to use as its
/// icon, the one in use checked, then any picture on disk; "Unset" in the
/// header goes back to its initials.
fn icon_entries(
    weak: &WeakEntity<Workspace>,
    project: &crate::model::Project,
    icons: &[(PathBuf, crate::project_icon::Suggestion)],
) -> Vec<crate::menu::Entry> {
    let id = project.id;
    // With a picture in use, the header offers to go back to the initials.
    let header = match project.icon.is_some() {
        true => {
            let reset = weak.clone();
            crate::menu::Entry::Heading(
                "Icon".into(),
                crate::menu::Item::new("Unset").on_click(move |_, cx| {
                    let _ = reset.update(cx, |s, cx| s.set_project_icon(id, None, cx));
                }),
            )
        }
        false => crate::menu::Entry::Label("Icon".into()),
    };
    let mut entries = vec![crate::menu::Entry::Separator, header];
    let item = |label: String, detail: String, source: PathBuf, drawn: PathBuf| {
        let weak = weak.clone();
        let checked = project.icon.as_ref() == Some(&source);
        crate::menu::Entry::Item(
            crate::menu::Item::new(label).detail(detail).image(drawn).checked(checked).on_click(move |_, cx| {
                let _ = weak.update(cx, |s, cx| s.set_project_icon(id, Some(source.clone()), cx));
            }),
        )
    };
    // One picked by hand, from outside what was found, stays on offer.
    if let (Some(icon), Some(drawn)) = (&project.icon, &project.icon_drawn)
        && !icons.iter().any(|(_, s)| &s.path == icon)
    {
        let name = icon.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        entries.push(item("Chosen image".into(), name, icon.clone(), drawn.clone()));
    }
    for (drawn, suggestion) in icons {
        let shown = tail(&project.relative(&suggestion.path), 30);
        entries.push(item(suggestion.kind.into(), shown, suggestion.path.clone(), drawn.clone()));
    }
    let choose = weak.clone();
    entries.push(crate::menu::Entry::Item(crate::menu::Item::new("Choose image…").icon(IconName::Folder).on_click(
        move |window, cx| {
            let _ = choose.update(cx, |s, cx| s.choose_project_icon(id, window, cx));
        },
    )));
    entries
}

impl Workspace {
    pub(super) fn agent_glyph(&self, agent: usize) -> Icon {
        agent_glyph(self.settings.agents.get(agent))
    }
    /// What a right-click on a project offers. Its files are looked through
    /// for icons first, off the main thread; the menu opens once that's done.
    fn project_menu(&mut self, index: usize, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.projects.get(index) else { return };
        let (id, roots) = (project.id, project.roots());
        let scan = cx.background_executor().spawn(async move {
            crate::project_icon::suggest(&roots)
                .into_iter()
                .filter_map(|s| Some((crate::project_icon::drawable(&s.path)?, s)))
                .collect::<Vec<_>>()
        });
        self.icon_scan = Some(cx.spawn_in(window, async move |this, cx| {
            let icons = scan.await;
            let _ = this.update_in(cx, |s, window, cx| {
                // The rail may have changed while the files were read.
                if let Some(index) = s.projects.iter().position(|p| p.id == id) {
                    s.open_project_menu(index, icons, position, window, cx);
                }
            });
        }));
    }
    fn open_project_menu(
        &mut self,
        index: usize,
        icons: Vec<(PathBuf, crate::project_icon::Suggestion)>,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let weak = cx.weak_entity();
        let icons = Rc::new(icons);
        let build: crate::menu::Builder = Rc::new(move |cx: &App| {
            let Some(this) = weak.upgrade() else { return Vec::new() };
            let Some(project) = this.read(cx).projects.get(index) else { return Vec::new() };
            let mut entries = vec![crate::menu::Entry::Label(project.name.clone().into())];
            let rename = weak.clone();
            entries.push(crate::menu::Entry::Item(
                crate::menu::Item::new("Rename…").icon(Glyph::Pencil).on_click(move |window, cx| {
                    let _ = rename.update(cx, |s, cx| s.start_rename(index, position, window, cx));
                }),
            ));
            let add = weak.clone();
            entries.push(crate::menu::Entry::Item(
                crate::menu::Item::new("Add folder…").icon(Glyph::FolderPlus).on_click(move |window, cx| {
                    let _ = add.update(cx, |s, cx| s.add_folders(index, window, cx));
                }),
            ));
            if project.path.is_some() {
                let remove = weak.clone();
                entries.push(crate::menu::Entry::Separator);
                entries.push(crate::menu::Entry::Item(
                    crate::menu::Item::new("Remove project…").icon(IconName::Delete).on_click(move |window, cx| {
                        let _ = remove.update(cx, |s, cx| s.confirm_remove_project(index, window, cx));
                    }),
                ));
            }
            entries.extend(icon_entries(&weak, project, &icons));
            entries
        });
        self.open_popover("project-menu", position, Anchor::TopLeft, 280., None, build, window, cx);
    }

    /// A right-click on a file or folder in the Files page.
    pub(super) fn file_menu(&mut self, path: PathBuf, dir: bool, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let editors = self.editors.clone();
        let weak = cx.weak_entity();
        let relative = self.path_relative_to_project(&path);
        // New files go into a folder, or beside a file.
        let into = if dir { path.clone() } else { path.parent().map(Path::to_path_buf).unwrap_or_default() };
        // A project's own folder is removed from the rail, not thrown away.
        let trashable = !self.current_project().roots().contains(&path);
        let pinned = self.file_pinned(&path);
        let build: crate::menu::Builder = Rc::new(move |_: &App| {
            let mut entries = new_file_entries(&weak, &into, position);
            entries.push(crate::menu::Entry::Separator);
            entries.push(open_with_item(&editors, &path, dir));
            entries.push(reveal_item(&editors, &path));
            if !dir {
                let (weak, path) = (weak.clone(), path.clone());
                entries.push(crate::menu::Entry::Item(
                    crate::menu::Item::new("Open in new window").icon(IconName::ExternalLink).on_click(move |_, cx| {
                        let _ = weak.update(cx, |s, cx| s.open_detached(path.clone(), cx));
                    }),
                ));
            }
            if !dir {
                let (weak, path) = (weak.clone(), path.clone());
                entries.push(crate::menu::Entry::Item(
                    crate::menu::Item::new(if pinned { "Unpin tab" } else { "Pin tab" }).icon(Glyph::Pin).on_click(move |_, cx| {
                        let _ = weak.update(cx, |s, cx| s.toggle_pin_file(path.clone(), cx));
                    }),
                ));
            }
            entries.push(crate::menu::Entry::Separator);
            entries.extend(copy_path_entries(&path, relative.as_deref()));
            if !dir {
                entries.extend(link_entries(&weak, &path, None, position));
            }
            if trashable {
                let (weak, path) = (weak.clone(), path.clone());
                entries.push(crate::menu::Entry::Separator);
                entries.push(crate::menu::Entry::Item(
                    crate::menu::Item::new(chat_core::text!("Move to {TRASH}")).icon(IconName::Delete).on_click(move |window, cx| {
                        let _ = weak.update(cx, |s, cx| s.confirm_trash(path.clone(), window, cx));
                    }),
                ));
            }
            entries
        });
        self.open_popover("file-menu", position, Anchor::TopLeft, 200., None, build, window, cx);
    }

    /// A right-click on the Files page off its rows: new files in `dir`.
    pub(super) fn files_menu(&mut self, dir: PathBuf, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.weak_entity();
        let build: crate::menu::Builder = Rc::new(move |_: &App| new_file_entries(&weak, &dir, position));
        self.open_popover("file-menu", position, Anchor::TopLeft, 200., None, build, window, cx);
    }

    /// The right-click menu on a diff — a row that opens one, or its tab.
    pub(super) fn diff_menu(&mut self, path: PathBuf, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        self.diff_menu_with(path, position, None, window, cx);
    }

    /// The diff menu, with `extra` entries after a separator.
    pub(super) fn diff_menu_with(&mut self, path: PathBuf, position: Point<Pixels>, extra: Option<crate::menu::Builder>, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.weak_entity();
        let editors = self.editors.clone();
        let relative = self.path_relative_to_project(&path);
        let build: crate::menu::Builder = Rc::new(move |cx: &App| {
            let open = weak.clone();
            let target = path.clone();
            let mut entries = vec![crate::menu::Entry::Item(
                crate::menu::Item::new("View file").icon(Glyph::FileCode).disabled(!path.is_file()).on_click(move |_, cx| {
                    let _ = open.update(cx, |s, cx| s.open(TabKind::File(target.clone()), cx));
                }),
            )];
            if path.is_file() {
                entries.push(open_with_item(&editors, &path, false));
            }
            entries.extend(copy_path_entries(&path, relative.as_deref()));
            if path.is_file() {
                entries.extend(link_entries(&weak, &path, None, position));
            }
            if let Some(extra) = &extra {
                entries.push(crate::menu::Entry::Separator);
                entries.extend(extra(cx));
            }
            entries
        });
        self.open_popover("diff-menu", position, Anchor::TopLeft, 180., None, build, window, cx);
    }

    /// A thread's right-click menu in the list.
    fn thread_menu(&mut self, id: usize, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        use crate::menu::{Entry, Item};
        let can_detach = self.store.is_some();
        let weak = cx.weak_entity();
        let build: crate::menu::Builder = Rc::new(move |_: &App| {
            let open = weak.clone();
            let delete = weak.clone();
            vec![
                Entry::Item(Item::new("Open in new window").icon(IconName::ExternalLink).disabled(!can_detach).on_click(move |_, cx| {
                    let _ = open.update(cx, |s, cx| {
                        if let Some(row) = s.thread_at(id).and_then(|at| s.row_id(at)) {
                            s.open_thread_window(row, cx);
                        }
                    });
                })),
                Entry::Separator,
                Entry::Item(Item::new("Delete thread…").icon(IconName::Delete).on_click(move |window, cx| {
                    let _ = delete.update(cx, |s, cx| s.confirm_delete_thread(id, window, cx));
                })),
            ]
        });
        self.open_popover("thread-menu", position, Anchor::TopLeft, 180., None, build, window, cx);
    }

    /// A tab's right-click menu. The tab is found by id when an item is picked,
    /// as its place in the strip may have changed since the menu opened.
    pub(super) fn tab_menu(&mut self, id: usize, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.iter().find(|t| t.id == id) else { return };
        let (kind, pinned) = (tab.kind.clone(), tab.pinned);
        let others = self.tabs.iter().any(|t| t.id != id && !t.fixed());
        let weak = cx.weak_entity();
        let editors = self.editors.clone();
        let file = match &kind {
            TabKind::File(path) | TabKind::Diff(path) | TabKind::GitDiff(path, _) => Some(path.clone()),
            TabKind::CommitDiff(root, _, path) => Some(root.join(path)),
            _ => None,
        };
        let relative = file.as_deref().and_then(|path| self.path_relative_to_project(path));
        let build: crate::menu::Builder = Rc::new(move |_: &App| {
            let act = |f: fn(&mut Workspace, usize, &mut Context<Workspace>)| {
                let weak = weak.clone();
                move |_: &mut Window, cx: &mut App| {
                    let _ = weak.update(cx, |s, cx| {
                        if let Some(i) = s.tabs.iter().position(|t| t.id == id) {
                            f(s, i, cx);
                        }
                    });
                }
            };
            let mut entries = Vec::new();
            if let TabKind::Diff(path) | TabKind::GitDiff(path, _) = &kind {
                let open = weak.clone();
                let target = path.clone();
                entries.push(crate::menu::Entry::Item(
                    crate::menu::Item::new("View file").icon(Glyph::FileCode).disabled(!path.is_file()).on_click(move |_, cx| {
                        let _ = open.update(cx, |s, cx| s.open(TabKind::File(target.clone()), cx));
                    }),
                ));
            }
            if let Some(path) = &file {
                if path.is_file() {
                    entries.push(open_with_item(&editors, path, false));
                }
                entries.extend(copy_path_entries(path, relative.as_deref()));
                if path.is_file() {
                    entries.extend(link_entries(&weak, path, None, position));
                }
            }
            if matches!(kind, TabKind::File(_) | TabKind::Thread(_)) {
                entries.push(crate::menu::Entry::Item(
                    crate::menu::Item::new("Open in new window").icon(IconName::ExternalLink).on_click(act(Workspace::detach)),
                ));
            }
            if matches!(kind, TabKind::Terminal(_) | TabKind::Browser(_) | TabKind::File(_)) {
                entries.push(crate::menu::Entry::Item(
                    crate::menu::Item::new(if pinned { "Unpin" } else { "Pin" }).icon(Glyph::Pin).on_click(act(Workspace::toggle_pin)),
                ));
            }
            if !entries.is_empty() {
                entries.push(crate::menu::Entry::Separator);
            }
            entries.push(crate::menu::Entry::Item(
                crate::menu::Item::new("Close others").icon(IconName::Close).disabled(!others).on_click(act(Workspace::close_others)),
            ));
            entries
        });
        self.open_popover("tab-menu", position, Anchor::TopLeft, 180., None, build, window, cx);
    }

    /// A right-click on a file's code: the usual edits on its text, then links
    /// to the lines picked, or the one under the pointer.
    pub(super) fn code_menu(&mut self, path: PathBuf, lines: (usize, usize), position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        use gpui_component::input::{Copy, Cut, Paste, SelectAll};
        let weak = cx.weak_entity();
        let relative = self.path_relative_to_project(&path);
        let input = self.edits.get(&path).map(|e| e.input.clone());
        self.menu_editor = input.clone();
        let build: crate::menu::Builder = Rc::new(move |cx: &App| {
            let links = link_entries(&weak, &path, Some(lines), position);
            let paths = copy_path_entries(&path, relative.as_deref());
            let Some(input) = &input else {
                let mut entries = Vec::from(paths);
                entries.extend(links);
                return entries;
            };
            let selected = !input.read(cx).selected_range().is_empty();
            let pasteable = cx.read_from_clipboard().is_some_and(|c| c.text().is_some_and(|t| !t.is_empty()));
            let item = |label: &'static str, keys: &'static str, disabled: bool, action: fn() -> Box<dyn gpui::Action>| {
                let input = input.clone();
                crate::menu::Entry::Item(crate::menu::Item::new(label).detail(keys).disabled(disabled).on_click(move |window, cx| {
                    // The editor's own edit, which goes to whatever has focus.
                    input.update(cx, |i, cx| i.focus(window, cx));
                    window.dispatch_action(action(), cx);
                }))
            };
            let mut entries = vec![
                item("Cut", chat_core::text!("{}", menu_keys("secondary-x")), !selected, || Box::new(Cut)),
                item("Copy", chat_core::text!("{}", menu_keys("secondary-c")), !selected, || Box::new(Copy)),
                item("Paste", chat_core::text!("{}", menu_keys("secondary-v")), !pasteable, || Box::new(Paste)),
                crate::menu::Entry::Separator,
                item("Select All", chat_core::text!("{}", menu_keys("secondary-a")), false, || Box::new(SelectAll)),
                crate::menu::Entry::Separator,
            ];
            entries.extend(paths);
            entries.extend(links);
            entries
        });
        self.open_popover("code-menu", position, Anchor::TopLeft, 200., None, build, window, cx);
    }

    fn path_relative_to_project(&self, path: &Path) -> Option<PathBuf> {
        std::iter::once(self.current_project()).chain(&self.projects)
            .find_map(|project| {
                project.path.iter().chain(&project.folders)
                    .filter(|root| path.starts_with(root))
                    .max_by_key(|root| root.components().count())
                    .and_then(|root| path.strip_prefix(root).ok())
            })
            .map(|rest| if rest.as_os_str().is_empty() { PathBuf::from(".") } else { rest.to_path_buf() })
    }

    /// The composer's right-click menu: the usual edits on its text.
    pub(super) fn composer_menu(&mut self, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let composer = self.composer.clone();
        let build: crate::menu::Builder = Rc::new(move |cx: &App| {
            let selected = composer.read(cx).has_selection();
            let pasteable = cx.read_from_clipboard().is_some_and(|c| c.text().is_some_and(|t| !t.is_empty()));
            let item = |label: &'static str, keys: &'static str, disabled: bool, f: fn(&mut composer::Composer, &mut Window, &mut Context<composer::Composer>)| {
                let composer = composer.clone();
                crate::menu::Entry::Item(
                    crate::menu::Item::new(label).detail(keys).disabled(disabled).on_click(move |window, cx| composer.update(cx, |c, cx| f(c, window, cx))),
                )
            };
            vec![
                item("Cut", chat_core::text!("{}", menu_keys("secondary-x")), !selected, |c, w, cx| c.cut(&gpui_component::input::Cut, w, cx)),
                item("Copy", chat_core::text!("{}", menu_keys("secondary-c")), !selected, |c, w, cx| c.copy(&gpui_component::input::Copy, w, cx)),
                item("Paste", chat_core::text!("{}", menu_keys("secondary-v")), !pasteable, |c, w, cx| c.paste(&gpui_component::input::Paste, w, cx)),
                crate::menu::Entry::Separator,
                item("Select All", chat_core::text!("{}", menu_keys("secondary-a")), false, |c, w, cx| c.select_all(&gpui_component::input::SelectAll, w, cx)),
            ]
        });
        self.open_popover("composer-menu", position, Anchor::TopLeft, 180., None, build, window, cx);
    }

    /// Copy a link to `path` on its remote, saying how it went by the pointer.
    fn copy_link(&mut self, path: &Path, lines: Option<(usize, usize)>, permalink: bool, point: Point<Pixels>, cx: &mut Context<Self>) {
        match crate::git::remote_link(path, lines, permalink) {
            Ok(url) => {
                cx.write_to_clipboard(ClipboardItem::new_string(url));
                self.notice(if permalink { "Permalink copied" } else { "Link copied" }, point, cx);
            }
            Err(why) => self.notice(why, point, cx),
        }
    }

    pub(super) fn title(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let project = self.current_project();
        let dashboard = self.dashboard_open();
        TitleBar::new()
            .bg(colors.shell_bg())
            .border_b_1()
            .border_color(rgb(colors.border))
            .child(
                row()
                    .w_full()
                    .min_w_0()
                    .pr_2()
                    .gap(px(6.))
                    .text_size(px(crate::theme::scaled_ui(13.)))
                    .child(
                        // "Chat" opens the dashboard, and closes it again.
                        row()
                            .id("open-dashboard")
                            .debug_selector(|| "open-dashboard".into())
                            .gap(px(6.))
                            .px(px(5.))
                            .ml(px(-5.))
                            .py(px(1.))
                            .rounded(px(5.))
                            .when(dashboard, |s| s.bg(rgb(colors.hover)))
                            // A click, not part of the title bar Windows drags by.
                            .occlude()
                            .hover(|s| s.bg(rgb(colors.hover)))
                            .on_click(cx.listener(|s, _, window, cx| {
                                // Occluded, the click doesn't reach the workspace to focus it.
                                s.focus.focus(window, cx);
                                s.toggle_dashboard(cx)
                            }))
                            .tooltip(move |w, cx| gpui_component::tooltip::Tooltip::new(if dashboard { "Back to threads" } else { "Usage dashboard" }).build(w, cx))
                            .child(icon(Glyph::Sparkle).text_color(rgb(colors.blue)))
                            .child(div().font_weight(FontWeight::MEDIUM).child("Chat")),
                    )
                    .child(div().text_color(rgb(colors.quiet)).child("/"))
                    .when(dashboard, |s| s.child(div().text_color(rgb(colors.muted)).child("Overview")))
                    .when(!dashboard, |s| s.child(div().text_color(rgb(colors.muted)).child(project.name.clone())))
                    .when_some(self.current_thread().filter(|_| !dashboard), |s, t| {
                        s.child(div().text_color(rgb(colors.quiet)).child("/"))
                            .child(div().min_w_0().truncate().child(t.title.clone()))
                    })
                    .child(div().flex_1())
                    .child(
                        // A click, not part of the title bar Windows drags by.
                        div().occlude().child(
                            toggle(colors, "toggle-side", IconName::PanelRight, chat_core::text!("Toggle side panel · {}", keys("secondary-alt-b")), self.side_open)
                                .on_click(cx.listener(|s, _, window, cx| {
                                    s.focus.focus(window, cx);
                                    s.set_side_open(!s.side_open, cx);
                                })),
                        ),
                    ),
            )
            .into_any_element()
    }

    /// Which projects fold away at the foot of the rail, by index: stale ones
    /// with nothing to show, once there are more than two of them. The one
    /// open never folds.
    pub(super) fn rail_folds(&self) -> Vec<bool> {
        let folds: Vec<bool> = self
            .projects
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let last = p.threads.iter().filter_map(|t| t.last_active()).max();
                p.path.is_some()
                    && self.project != i
                    && last.is_some_and(|at| crate::model::now_ms() - at > STALE_MS)
                    && !p.threads.iter().any(|t| t.unread || matches!(t.state, ThreadState::Running | ThreadState::Waiting))
            })
            .collect();
        if folds.iter().filter(|f| **f).count() > 2 { folds } else { vec![false; folds.len()] }
    }

    /// Projects pinned down the far left; regular chat sits above them.
    pub(super) fn rail(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let mut list = col().items_center().pt_2().gap(px(2.));
        let folds = self.rail_folds();
        let mut folded = Vec::new();
        for (i, p) in self.projects.iter().enumerate() {
            let active = self.project == i;
            // Projects untouched for two days fade to grey. One with no times at
            // all, like one just added, keeps its colour.
            let last = p.threads.iter().filter_map(|t| t.last_active()).max();
            let stale = last.is_some_and(|at| crate::model::now_ms() - at > STALE_MS);
            let hue = match p.path.as_deref() {
                Some(path) if !stale => project_hue(colors, path),
                _ => colors.muted,
            };
            // Where a dragged project would land: a dash above this one (gap `i`),
            // or below the last (gap `len`). Gaps either side of the dragged
            // project would leave it where it is, so they show nothing.
            let dash = self.drop_slot.filter(|_| cx.has_active_drag()).and_then(|(from, slot)| {
                let still = slot == from || slot == from + 1;
                match () {
                    _ if still || p.path.is_none() => None,
                    _ if slot == i => Some(false),
                    _ if slot == i + 1 && i + 1 == self.projects.len() => Some(true),
                    _ => None,
                }
            });
            let running = p.threads.iter().any(|t| t.state == ThreadState::Running);
            let review = p.threads.iter().any(|t| t.state == ThreadState::Waiting);
            let unread = p.threads.iter().filter(|t| t.unread).count();
            let project_id = p.id;
            let bounds = Rc::new(std::cell::Cell::new(None));
            let painted = bounds.clone();
            let item = row()
                .id(("project", i))
                .debug_selector(move || format!("project:{i}"))
                .relative()
                .w(px(RAIL))
                .h(px(42.))
                .justify_center()
                .cursor_pointer()
                .when(active, |s| {
                    s.child(
                        div()
                            .absolute()
                            .left_0()
                            .top(px(11.))
                            .w(px(3.))
                            .h(px(20.))
                            .rounded(px(2.))
                            .bg(rgb(colors.blue)),
                    )
                })
                .child(
                    div()
                        .relative()
                        .group("project")
                        .size(px(34.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .map(|s| match (&p.path, &p.icon_drawn) {
                            // Its own picture, filling the tile; the tint only shows
                            // through a transparent one.
                            (Some(_), Some(drawn)) => s
                                .rounded(px(9.))
                                .bg(Hsla::from(rgb(hue)).opacity(if active { 0.24 } else { 0.10 }))
                                .when(!active, |s| s.group_hover("project", move |s| s.bg(Hsla::from(rgb(hue)).opacity(0.2))))
                                .child(
                                    img(drawn.clone())
                                        .size_full()
                                        .rounded(px(9.))
                                        .object_fit(ObjectFit::Cover)
                                        // Stale projects fade to grey, as their initials do.
                                        .grayscale(stale)
                                        .when(stale, |i| i.opacity(0.6)),
                                ),
                            (Some(_), None) => s.child(face(
                                &p.name,
                                hue,
                                34.,
                                if active { 0.24 } else { 0.14 },
                                (!active).then_some(0.24),
                            )),
                            (None, _) => s.child(
                                icon_button("rail-chats", IconName::Plus, "Chats · not tied to a project")
                                    .debug_selector(|| "rail-chats".into())
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        cx.stop_propagation();
                                        s.select_project(i, cx);
                                    })),
                            ),
                        })
                        // One mark: finished threads you haven't looked at, counted on
                        // a pill, orange and breathing while an agent still works there;
                        // otherwise an orange breathing dot for one at work, or a blue
                        // one for one waiting on you.
                        .map(|s| {
                            let at = |d: Div| d.absolute().top(px(if p.path.is_some() { 0. } else { -3. })).right(px(-4.));
                            let count = |bg: u32| {
                                div()
                                    .min_w(px(14.))
                                    .h(px(14.))
                                    .px(px(3.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_full()
                                    .bg(rgb(bg))
                                    .text_color(rgb(colors.primary_text))
                                    .text_size(px(crate::theme::scaled_ui(9.)))
                                    .font_weight(FontWeight::BOLD)
                                    .child(if unread > 9 { "9+".to_string() } else { unread.to_string() })
                            };
                            let dot = |bg: u32| div().size(px(8.)).rounded_full().bg(rgb(bg)).mt(px(1.)).mr(px(1.));
                            match (unread > 0, running, review) {
                                (true, true, _) => s.child(at(pulse(self.pulse_phase(Duration::from_millis(2400)), colors.orange, count(colors.orange)))),
                                (true, false, _) => s.child(at(count(colors.blue))),
                                // A plain dot: the halo needs no ring to stand apart.
                                (false, true, _) => s.child(at(pulse(self.pulse_phase(Duration::from_millis(2400)), colors.orange, div().size(px(8.)).rounded_full().bg(rgb(colors.orange)))).mt(px(1.)).mr(px(1.))),
                                (false, false, true) => s.child(at(dot(colors.blue))),
                                _ => s,
                            }
                        }),
                )
                .map(|s| match dash {
                    Some(below) => s.child(
                        div()
                            .absolute()
                            .left(px((RAIL - 24.) / 2.))
                            .when(below, |s| s.bottom(px(-2.5)))
                            .when(!below, |s| s.top(px(-2.5)))
                            .w(px(24.))
                            .h(px(3.))
                            .rounded_full()
                            .bg(rgb(colors.blue)),
                    ),
                    None => s,
                })
                .child(canvas(move |at, _, _| painted.set(Some(at)), |_, _, _, _| {}).absolute().inset_0())
                .on_hover(cx.listener(move |s, hovered: &bool, _, cx| {
                    if *hovered {
                        if !cx.has_active_drag() && !s.prefs_open && s.popup.is_none() && !s.launcher.open
                            && let Some(at) = bounds.get()
                        {
                            s.rail_preview_leave = None;
                            s.rail_preview = Some((project_id, at));
                            cx.notify();
                        }
                    } else {
                        s.schedule_rail_preview_close(project_id, cx);
                    }
                }))
                .on_click(cx.listener(move |s, _, _, cx| s.select_project(i, cx)))
                .when(p.path.is_some(), |s| {
                    let dragged = DraggedProject { index: i, name: p.name.clone(), hue };
                    s.on_mouse_down(MouseButton::Right, cx.listener(move |s, e: &MouseDownEvent, window, cx| {
                        s.dismiss_rail_preview(cx);
                        s.project_menu(i, e.position, window, cx);
                    }))
                    // Drag a project onto another to take its place.
                    .on_drag(dragged, |d, _, _, cx| cx.new(|_| d.clone()))
                    // The gap the cursor is nearest: above this project, or below it.
                    .on_drag_move(cx.listener(move |s, e: &DragMoveEvent<DraggedProject>, _, cx| {
                        s.dismiss_rail_preview(cx);
                        if !e.bounds.contains(&e.event.position) {
                            return;
                        }
                        let below = e.event.position.y > e.bounds.center().y;
                        let slot = Some((e.drag(cx).index, i + below as usize));
                        if s.drop_slot != slot {
                            s.drop_slot = slot;
                            cx.notify();
                        }
                    }))
                });
            if folds[i] {
                folded.push(item);
                continue;
            }
            list = list.child(item);
            // Regular chat is its own thing: a rule sets it apart from projects.
            if p.path.is_none() {
                list = list.child(div().w(px(24.)).h(px(1.)).my(px(4.)).bg(rgb(colors.border)));
            }
        }
        if !folded.is_empty() {
            let open = self.fold_open;
            let count = folded.len();
            list = list.child(
                row().w(px(RAIL)).h(px(42.)).justify_center().child(
                    div()
                        .id("rail-fold")
                        .debug_selector(|| "rail-fold".into())
                        .relative()
                        .size(px(32.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(8.))
                        .bg(rgb(if open { colors.selected } else { colors.hover }))
                        .text_color(rgb(if open { colors.text } else { colors.muted }))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(colors.selected)).text_color(rgb(colors.text)))
                        .child(icon(Glyph::FolderTree).size(px(15.)))
                        // How many are folded, on a grey pill where a project's
                        // unread count would sit.
                        .child(
                            div()
                                .absolute()
                                .top(px(-4.))
                                .right(px(-5.))
                                .min_w(px(14.))
                                .h(px(14.))
                                .px(px(3.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_full()
                                .bg(rgb(colors.muted))
                                .text_color(rgb(colors.chrome))
                                .text_size(px(crate::theme::scaled_ui(9.)))
                                .font_weight(FontWeight::BOLD)
                                .child(if count > 9 { "9+".to_string() } else { count.to_string() }),
                        )
                        .tooltip(move |w, cx| {
                            let verb = if open { "Hide" } else { "Show" };
                            Tooltip::new(format!("{verb} {count} inactive projects")).build(w, cx)
                        })
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.fold_open = !s.fold_open;
                            s.fold_toggled = true;
                            cx.notify();
                        })),
                ),
            );
            // The folded projects slide down out of the tile, and back up into
            // it. Never toggled, a closed fold shows nothing rather than
            // playing its closing.
            if open || self.fold_toggled {
                let full = count as f32 * 42. + (count - 1) as f32 * 2.;
                list = list.child(
                    col()
                        .w(px(RAIL))
                        .items_center()
                        .gap(px(2.))
                        .overflow_hidden()
                        .children(folded)
                        .with_animation(
                            ("rail-fold-slide", open as usize),
                            Animation::new(Duration::from_millis(260)).with_easing(gpui::ease_out_quint()),
                            move |d, t| {
                                let t = if open { t } else { 1. - t };
                                d.h(px(full * t)).opacity(t)
                            },
                        ),
                );
            }
        }
        list = list.child(
            row().w(px(RAIL)).h(px(42.)).justify_center().child(self.anchor(
                super::new_project::ANCHOR,
                div()
                    .id("add-project")
                    .debug_selector(|| "add-project".into())
                    .size(px(34.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .border_1()
                    .border_dashed()
                    .border_color(rgb(colors.border))
                    .text_color(rgb(colors.muted))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                    .child(icon(IconName::Plus))
                    .tooltip(|w, cx| Tooltip::new(chat_core::text!("Add project · {}", keys("secondary-o"))).build(w, cx))
                    .when(self.new_project.is_some(), |s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                    .on_click(cx.listener(|s, _, w, cx| s.add_project(&AddProject, w, cx))),
            )),
        );
        col()
            .w(px(RAIL))
            .h_full()
            .flex_shrink_0()
            .bg(colors.shell_bg())
            .border_r_1()
            .border_color(rgb(colors.border))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("rail-list")
                            .size_full()
                            .overflow_y_scroll().map(own_axis)
                            // Dropped anywhere on the rail, even between two projects:
                            // it lands in the gap the dash showed.
                            .on_drop(cx.listener(|s, d: &DraggedProject, _, cx| {
                                if let Some((_, slot)) = s.drop_slot.take() {
                                    // Taking the project out shifts the gaps below it up by one.
                                    s.move_project(d.index, if slot > d.index { slot - 1 } else { slot }, cx);
                                }
                                cx.notify();
                            }))
                            .child(list.pb(px(RAIL_FADE))),
                    )
                    // The list fades into the rail's foot rather than being
                    // cut off by the pill below it.
                    .when(!colors.glass(), |s| s.child(
                        div().absolute().left_0().right_0().bottom_0().h(px(RAIL_FADE)).bg(linear_gradient(
                            180.,
                            linear_color_stop(rgba(colors.chrome << 8), 0.),
                            linear_color_stop(rgb(colors.chrome), 1.),
                        )),
                    )),
            )
            .child(
                col().flex_shrink_0().items_center().pb(px(8.)).child(
                    // Install-and-restart (in Chat's own repository), remote
                    // devices and Settings: one pill split by hairlines.
                    col()
                        .w(px(28.))
                        .rounded_full()
                        .bg(rgb(colors.hover))
                        .when_some(self.install_button(cx), |pill, install| {
                            pill.child(install).child(div().mx(px(6.)).h(px(1.)).bg(rgb(colors.border)))
                        })
                        .child(self.remote_button(cx))
                        .child(div().mx(px(6.)).h(px(1.)).bg(rgb(colors.border)))
                        .child(
                            rail_button(
                                colors, "rail-toggle-theme",
                                if colors.dark { IconName::Sun } else { IconName::Moon },
                                false, 0, Some(if colors.dark { "Switch to Light mode" } else { "Switch to Dark mode" }),
                                Cap::Middle,
                            ).on_click(cx.listener(|s, _, window, cx| s.toggle_light_dark(window, cx))),
                        )
                        .child(div().mx(px(6.)).h(px(1.)).bg(rgb(colors.border)))
                        .child(
                            rail_button(colors, "open-prefs", Glyph::Settings, false, 0, Some(chat_core::text!("Settings · {}", keys("secondary-,"))), Cap::Bottom)
                                .on_click(cx.listener(|s, _, w, cx| s.open_prefs(&OpenPreferences, w, cx))),
                        ),
                ),
            )
            .into_any_element()
    }

    pub(super) fn dismiss_rail_preview(&mut self, cx: &mut Context<Self>) {
        self.rail_preview_leave = None;
        if self.rail_preview.take().is_some() {
            cx.notify();
        }
    }

    fn schedule_rail_preview_close(&mut self, project: crate::model::ProjectId, cx: &mut Context<Self>) {
        if !self.rail_preview.is_some_and(|(id, _)| id == project) {
            return;
        }
        self.rail_preview_leave = Some(cx.spawn(async move |this, cx| {
            // Leave time to cross the small gap between the tile and card.
            cx.background_executor().timer(Duration::from_millis(140)).await;
            let _ = this.update(cx, |s, cx| {
                if s.rail_preview.is_some_and(|(id, _)| id == project) {
                    s.dismiss_rail_preview(cx);
                }
            });
        }));
    }

    pub(super) fn rail_preview_view(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.prefs_open || self.launcher.open || self.popup.is_some() || cx.has_active_drag() {
            return None;
        }
        let (project_id, at) = self.rail_preview?;
        let (project_index, project) = self.projects.iter().enumerate().find(|(_, p)| p.id == project_id)?;
        let colors = palette(cx);
        let mut rows = col().py_1();
        let threads = thread_order(&project.threads, self.settings.thread_sort, chrono::Local::now());
        if threads.is_empty() {
            rows = rows.child(label(colors, "No threads yet").px_3().py_2());
        }
        let mut section = None;
        for (day, index) in threads {
            if section != Some(day) {
                rows = rows.child(div().px_3().pt_2().pb_1().text_size(px(crate::theme::scaled_ui(10.)))
                    .text_color(rgb(colors.quiet)).child(day.title()));
                section = Some(day);
            }
            let thread = &project.threads[index];
            let thread_id = thread.id;
            let active = self.project == project_index && self.thread == index;
            rows = rows.child(
                row().id(("rail-preview-thread", thread_id)).debug_selector(move || format!("rail-preview-thread:{thread_id}"))
                    .h(px(30.)).mx_1().px_2().gap_2().rounded(px(6.)).cursor_pointer()
                    .when(active, |s| s.bg(rgb(colors.selected)))
                    .when(!active, |s| s.hover(|s| s.bg(rgb(colors.popover_hover))))
                    .child(div().flex().items_center().justify_center().w(px(16.)).flex_shrink_0()
                        .child(state_mark(colors, thread.state, thread.unread)))
                    .child(one_line(thread.title.clone(), 18.).flex_1().min_w_0())
                    .on_click(cx.listener(move |s, _, _, cx| {
                        let Some(project) = s.projects.iter().position(|p| p.id == project_id) else { return };
                        let Some(thread) = s.projects[project].threads.iter().position(|t| t.id == thread_id) else { return };
                        s.select_project(project, cx);
                        s.select_thread(thread, cx);
                    })),
            );
        }
        let card = col().id("rail-project-preview").debug_selector(|| "rail-project-preview".into())
            .w(px(268.)).max_h(px(380.)).rounded(px(10.)).overflow_hidden().occlude()
            .bg(rgb(colors.popover)).border_1().border_color(rgb(colors.popover_border)).shadow_lg()
            .on_hover(cx.listener(move |s, hovered: &bool, _, cx| {
                if *hovered {
                    s.rail_preview_leave = None;
                } else {
                    s.schedule_rail_preview_close(project_id, cx);
                }
            }))
            .on_mouse_down_out(cx.listener(|s, _, _, cx| s.dismiss_rail_preview(cx)))
            .child(col().px_3().py_2().flex_shrink_0().border_b_1().border_color(rgb(colors.row_border))
                .child(one_line(project.name.clone(), 18.).font_weight(FontWeight::SEMIBOLD))
                .when_some(project.path.as_deref(), |s, path| s.child(label(colors, tilde(path)).truncate())))
            .child(div().id("rail-preview-threads").min_h_0().overflow_y_scroll().map(own_axis).child(rows));
        Some(deferred(anchored().anchor(Anchor::TopLeft).position(point(at.right() + px(6.), at.top()))
            .snap_to_window_with_margin(px(8.)).child(card)).with_priority(1).into_any_element())
    }

    /// The thread at the top of the list as it's sorted.
    pub(super) fn first_listed(&self) -> usize {
        thread_order(&self.current_project().threads, self.settings.thread_sort, chrono::Local::now()).first().map_or(0, |(_, i)| *i)
    }

    /// The button that picks what orders the thread list.
    fn thread_sort_menu(&self, colors: Palette, cx: &mut Context<Self>) -> Div {
        let tip = match self.settings.thread_sort {
            ThreadSort::LastActive => "Sorted by last active",
            ThreadSort::Created => "Sorted by created",
        };
        let trigger = row()
            .id("thread-sort-button")
            .size(px(24.))
            .justify_center()
            .rounded(px(5.))
            .cursor_pointer()
            .text_color(rgb(colors.muted))
            .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
            .child(icon(IconName::SortDescending))
            .when(!self.popover_open("thread-sort"), |s| s.tooltip(move |w, cx| Tooltip::new(tip).build(w, cx)));
        self.popover_trigger("thread-sort", trigger, Anchor::TopLeft, 180., None, |s, weak, _| {
            let item = |label: &'static str, sort: ThreadSort| {
                let weak = weak.clone();
                crate::menu::Entry::Item(crate::menu::Item::new(label).checked(s.settings.thread_sort == sort).on_click(move |_, cx| {
                    let _ = weak.update(cx, |s, cx| {
                        s.settings.thread_sort = sort;
                        let _ = s.settings.save();
                        cx.notify();
                    });
                }))
            };
            vec![
                crate::menu::Entry::Label("Sort threads by".into()),
                item("Last active", ThreadSort::LastActive),
                item("Created", ThreadSort::Created),
            ]
        }, cx)
    }

    pub(super) fn toggle_threads(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.threads_open = !self.threads_open;
        let duration = if self.threads_open { 210 } else { 170 };
        self.threads_motion = self.threads_motion.toward(self.threads_open, duration);
        if !self.threads_open && self.thread_search.read(cx).focus_handle(cx).is_focused(window) {
            self.focus.focus(window, cx);
        }
        cx.notify();
    }

    pub(super) fn threads_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let project = self.current_project();
        let query = self.thread_search.read(cx).value().trim().to_string();
        let q = query.to_lowercase();
        // Content hits for this query, once the background search is back.
        let hits = self.thread_hits.as_ref().filter(|r| r.project == self.current_project().id && r.query == query);
        let searching = !q.is_empty() && hits.is_none();
        let mut list = col().py_1();
        let mut shown = 0;
        let mut section = None;
        for (day, i) in thread_order(&project.threads, self.settings.thread_sort, chrono::Local::now()) {
            let t = &project.threads[i];
            let hit = hits.and_then(|h| h.get(t.id));
            if !q.is_empty() && hit.is_none() && search::find(&t.title, &q).is_empty() {
                continue;
            }
            shown += 1;
            if section != Some(day) {
                section = Some(day);
                list = list.child(
                    div()
                        .px_3()
                        .pt(px(if shown == 1 { 6. } else { 14. }))
                        .pb(px(4.))
                        .text_size(px(crate::theme::scaled_ui(11.)))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(colors.quiet))
                        .child(day.title()),
                );
            }
            let id = t.id;
            let active = self.thread == i;
            // Threads left alone for a while fade back, unless showing or asking
            // for attention. One with no times to go on stays as it is.
            let stale = !active
                && !t.unread
                && !t.state.busy()
                && t.last_active().is_some_and(|at| crate::model::now_ms() - at > STALE_THREAD_MS);
            // The row is just state and title; the rest waits in the tooltip.
            let tip = format!(
                "{} · {}",
                self.agent_name(t),
                match t.state {
                    ThreadState::Running => "Working",
                    ThreadState::Waiting => "Waiting for your answer",
                    ThreadState::Done => "Finished",
                    ThreadState::Failed => "Failed",
                    ThreadState::Idle => "Idle",
                }
            );
            list = list.child(
                row()
                    .id(("thread", id))
                    .debug_selector(move || format!("thread:{id}"))
                    .h(px(30.))
                    .mx_1()
                    .px_2()
                    .gap_2()
                    .rounded(px(5.))
                    .cursor_pointer()
                    .when(active, |s| s.bg(rgb(colors.selected)))
                    .when(!active, |s| s.hover(|s| s.bg(rgb(colors.hover))))
                    .when(stale, |s| s.opacity(0.5))
                    .child(row().w(px(14.)).flex_shrink_0().justify_center().child(state_mark(colors, t.state, t.unread)))
                    .child(one_line(t.title.clone(), 18.).flex_1().min_w_0())
                    .when_some(self.children_running(t).filter(|n| *n > 0), |s, n| {
                        s.child(
                            div()
                                .debug_selector(move || format!("children-running-{n}"))
                                .flex_shrink_0()
                                .text_size(px(crate::theme::scaled_ui(11.)))
                                .text_color(rgb(colors.quiet))
                                .child(format!("{n} running")),
                        )
                    })
                    .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                    .on_mouse_down(MouseButton::Right, cx.listener(move |s, e: &MouseDownEvent, window, cx| s.thread_menu(id, e.position, window, cx)))
                    .on_click(cx.listener(move |s, _, _, cx| s.select_thread(i, cx))),
            );
            let Some(hit) = hit else { continue };
            // The paragraphs that matched, under the thread they're from.
            let mut group = col().mx_1().mb_1().pl(px(30.)).pr_2().gap(px(2.));
            for (n, snippet) in hit.snippets.iter().enumerate() {
                let marks = snippet
                    .marks
                    .iter()
                    .map(|m| (m.clone(), HighlightStyle { color: Some(rgb(colors.text).into()), font_weight: Some(FontWeight::SEMIBOLD), ..Default::default() }))
                    .collect::<Vec<_>>();
                group = group.child(
                    div()
                        .id(SharedString::from(format!("hit-{}-{n}", t.id)))
                        .px_1()
                        .py(px(2.))
                        .rounded(px(4.))
                        .text_size(px(12.))
                        .line_height(px(16.))
                        .text_color(rgb(colors.muted))
                        .line_clamp(3)
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(colors.hover)))
                        .child(StyledText::new(snippet.text.clone()).with_highlights(marks))
                        .on_click(cx.listener({
                            let (block, nth) = (snippet.block, snippet.nth);
                            move |s, _, _, cx| s.reveal_hit(i, block, nth, cx)
                        })),
                );
            }
            if hit.more > 0 {
                group = group.child(
                    div()
                        .px_1()
                        .text_size(px(11.))
                        .text_color(rgb(colors.quiet))
                        .child(format!("{} more match{}", hit.more, if hit.more == 1 { "" } else { "es" })),
                );
            }
            list = list.child(group);
        }
        if searching {
            list = list.child(
                row().h(px(30.)).mx_1().px_2().gap_2().text_color(rgb(colors.muted)).child(row().w(px(14.)).justify_center().child(spinner(colors))).child("Searching…"),
            );
        } else if shown == 0 {
            list = list.child(div().p_3().text_color(rgb(colors.muted)).child(if q.is_empty() { "No threads yet" } else { "No matches" }));
        }
        col()
            .size_full()
            .bg(colors.shell_bg())
            .border_r_1()
            .border_color(rgb(colors.border))
            .child(
                row()
                    .h(px(BAR))
                    .flex_shrink_0()
                    .pl(px(6.))
                    .pr_1()
                    .gap(px(2.))
                    .border_b_1()
                    .border_color(rgb(colors.border))
                    .child(
                        Input::new(&self.thread_search)
                            .flex_1()
                            .small()
                            .appearance(false)
                            .prefix(icon(IconName::Search).text_color(rgb(colors.muted)))
                            .cleanable(true),
                    )
                    .child(self.thread_sort_menu(colors, cx))
                    .child(
                        icon_button("new-thread", IconName::Plus, chat_core::text!("New thread · {}", keys("secondary-n")))
                            .on_click(cx.listener(|s, _, w, cx| s.new_thread(&NewThread, w, cx))),
                    ),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(div().id("thread-list").size_full().overflow_y_scroll().map(own_axis).track_scroll(&self.thread_scroll).child(list))
                    .vertical_scrollbar(&self.thread_scroll),
            )
            .into_any_element()
    }

    /// A tab's name and what tells it apart from others of its kind.
    pub(super) fn tab_name(&self, kind: &TabKind, cx: &App) -> (String, String) {
        match kind {
            TabKind::Chat => ("Chat".to_string(), String::new()),
            TabKind::File(path) | TabKind::Diff(path) | TabKind::GitDiff(path, _) => {
                let relative = self.current_project().relative(path);
                // Outside the project (a library's source), from home.
                let relative = if relative.is_absolute() { crate::model::tilde(&relative) } else { relative.to_string_lossy().into_owned() };
                let (name, dir) = split_path(&relative);
                let detail = match kind {
                    TabKind::GitDiff(_, staged) => {
                        let section = if *staged { "Staged" } else { "Unstaged" };
                        if dir.is_empty() { section.to_string() } else { format!("{section} · {dir}") }
                    }
                    _ => dir.to_string(),
                };
                (name.to_string(), detail)
            }
            TabKind::Terminal(cwd) => {
                // With several folders, which one it's in tells the terminals apart.
                let many = self.current_project().roots().len() > 1;
                ("Terminal".to_string(), if many { crate::model::folder_name(cwd) } else { String::new() })
            }
            TabKind::ServerLog(name, root) => {
                let folder = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                (format!("{name} logs"), folder)
            }
            TabKind::GitOutput(root) => {
                let many = self.current_project().roots().len() > 1;
                ("Git output".to_string(), if many { crate::model::folder_name(root) } else { String::new() })
            }
            TabKind::Browser(id) => self.browser_label(*id, cx),
            TabKind::Commits(root) => {
                let many = self.current_project().roots().len() > 1;
                ("Commits".to_string(), if many { crate::model::folder_name(root) } else { String::new() })
            }
            TabKind::CommitDiff(_, sha, path) => {
                let shown = path.to_string_lossy();
                let (name, dir) = split_path(&shown);
                let sha = super::history::short(sha);
                (name.to_string(), if dir.is_empty() { sha } else { format!("{sha} · {dir}") })
            }
            TabKind::Thread(row) => match self.thread_by_row_anywhere(*row) {
                Some((p, i)) => (self.projects[p].threads[i].title.to_string(), "Hand-off".into()),
                None => ("Thread".into(), String::new()),
            },
            TabKind::Search => self.search_tab_name(cx),
            TabKind::Subagent(id) => {
                let tool = self.current_thread().and_then(|t| crate::model::find_subagent(&t.blocks, id));
                let kind = tool.and_then(|t| t.subagent.as_ref()?.kind.clone());
                let title = tool.map(|t| t.title.trim().to_string()).filter(|t| !t.is_empty());
                match (title, kind) {
                    (Some(title), kind) => (title, kind.unwrap_or_default()),
                    (None, kind) => (kind.unwrap_or_else(|| "Subagent".into()), String::new()),
                }
            }
        }
    }

    pub(super) fn tabs_view(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        // The chat stays put at the start; the other tabs scroll behind it.
        let mut fixed_tabs = Vec::new();
        // Fixed heights, not `h_full`: percentages through the scroll strip can
        // resolve against an indefinite height and collapse the tabs to their content.
        let strip_height = px(BAR - 1.);
        let mut tabs = row().id("tabs-scroll").h(strip_height).gap_1().overflow_x_scroll().track_scroll(&self.tabs_scroll);
        // Bring the active tab into view when it changes. Children of the strip
        // are the unpinned tabs, so count those that come before it.
        if let Some(active) = self.tabs.get(self.active) {
            if self.tab_in_view.replace(Some(active.id)) != Some(active.id) && !active.fixed() {
                let index = self.tabs[..self.active].iter().filter(|t| !t.fixed()).count();
                self.tabs_scroll.scroll_to_item(index);
            }
        }
        for (i, t) in self.tabs.iter().enumerate() {
            let active = self.active == i;
            let pinned = t.fixed();
            let stale = self.stale(&t.kind).is_some();
            let group = SharedString::from(format!("tab-{}", t.id));
            let (name, detail) = self.tab_name(&t.kind, cx);
            // What the tab holds in full: the label is cut short, the tooltip isn't.
            let tip = {
                let full = |path: &Path| crate::model::tilde(path);
                let what = match &t.kind {
                    TabKind::Chat => self.current_thread().map_or_else(|| "Chat".to_string(), |thread| thread.title.to_string()),
                    TabKind::File(path) => full(path),
                    TabKind::Diff(path) => format!("This thread's changes · {}", full(path)),
                    TabKind::GitDiff(path, staged) => format!("{} changes · {}", if *staged { "Staged" } else { "Unstaged" }, full(path)),
                    TabKind::Terminal(cwd) => format!("Terminal · {}", full(cwd)),
                    TabKind::ServerLog(name, root) => format!("{name} logs · {}", full(root)),
                    TabKind::GitOutput(root) => format!("Git output · {}", full(root)),
                    TabKind::Commits(root) => format!("Commits · {}", full(root)),
                    TabKind::CommitDiff(root, sha, path) => format!("Commit {} · {}", super::history::short(sha), full(&root.join(path))),
                    TabKind::Thread(_) => format!("Hand-off · {}", self.tab_name(&t.kind, cx).0),
                    TabKind::Search => {
                        let (_, query) = self.search_tab_name(cx);
                        if query.is_empty() { "Search the project".to_string() } else { format!("Search · {query}") }
                    }
                    TabKind::Subagent(_) => {
                        let (name, kind) = self.tab_name(&t.kind, cx);
                        if kind.is_empty() { format!("Subagent · {name}") } else { format!("{kind} subagent · {name}") }
                    }
                    TabKind::Browser(id) => match self.browsers.get(id) {
                        Some(Ok(b)) => b.read(cx).url.clone(),
                        _ => "Browser".to_string(),
                    },
                };
                SharedString::from(if stale { format!("{what}\nOut of date — open it to see why") } else { what })
            };
            let tab = row()
                    .id(("tab", t.id))
                    .group(group.clone())
                    .h(px(26.))
                    .pl_3()
                    .pr_1()
                    .gap(px(6.))
                    .flex_shrink_0()
                    .rounded(px(7.))
                    .cursor_pointer()
                    .map(|s| {
                        if active {
                            s.bg(rgb(colors.selected)).text_color(rgb(colors.text))
                        } else {
                            s.text_color(rgb(colors.muted))
                                .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                        }
                    })
                    .child(icon(match (&t.kind, self.current_thread()) {
                        // The chat wears its agent's mark.
                        (TabKind::Chat, Some(thread)) => self.agent_glyph(thread.agent),
                        (TabKind::Browser(id), _) => self.browser_glyph(*id, cx).into(),
                        (kind, _) => tab_glyph(kind),
                    }).size(px(13.)).text_color(rgb(match (&t.kind, active) {
                        (TabKind::Diff(_) | TabKind::GitDiff(..) | TabKind::CommitDiff(..), _) => colors.amber,
                        (_, true) => colors.blue,
                        _ => colors.muted,
                    })))
                    .child({
                        // Sized to the label, up to a cap past which it ends in an ellipsis.
                        let shown = if detail.is_empty() { name.clone() } else { format!("{name}  {detail}") };
                        let width = (text_width(window, &shown, 13.) + px(2.)).min(px(TAB_LABEL));
                        let detail = (!detail.is_empty()).then(|| (SharedString::from(detail), Hsla::from(rgb(colors.quiet))));
                        // A stale tab's name is struck through (its text style reaches the label's runs).
                        line_with_detail(name, detail, 18.).w(width).flex_shrink_0().when(t.preview, |s| s.italic()).when(stale, |s| s.line_through())
                    })
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .child(if pinned {
                        // The chat (or a pinned tab) can't be closed: a pin sits where the close button would.
                        row()
                            .size(px(22.))
                            .justify_center()
                            .child(icon(Glyph::Pin).size(px(11.)).text_color(rgb(colors.quiet)))
                    } else {
                        row().when(!active, |s| s.opacity(0.).group_hover(group, |s| s.opacity(1.))).child(
                            row().id(("close", t.id))
                                .size(px(22.))
                                .justify_center()
                                .rounded(px(5.))
                                .hover(|s| s.bg(rgb(colors.hover)))
                                .child(icon(IconName::Close).size(px(12.)).text_color(rgb(colors.muted)))
                                .tooltip(|window, cx| Tooltip::new(chat_core::text!("Close tab · {}", keys("secondary-w"))).build(window, cx))
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    cx.stop_propagation();
                                    s.close(i, cx);
                                })),
                        )
                    })
                    // A file's tab drags as the file: to another window, Finder, or any app.
                    .when_some(match &t.kind {
                        TabKind::File(path) => Some(path.clone()),
                        _ => None,
                    }, |s, path| {
                        let weak = cx.weak_entity();
                        s.on_drag(super::detached::Dragged, move |_, _, window, cx| {
                            let tab = super::detached::PopTab::File(path.clone());
                            let _ = weak.update(cx, |s, cx| s.start_native_drag(vec![path.clone()], Some((tab, None)), false, window, cx));
                            cx.new(|_| super::detached::Dragged)
                        })
                    })
                    .on_mouse_down(MouseButton::Middle, cx.listener(move |s, _, _, cx| s.close(i, cx)))
                    .on_mouse_down(MouseButton::Right, cx.listener({
                        let id = t.id;
                        move |s, e: &MouseDownEvent, window, cx| s.tab_menu(id, e.position, window, cx)
                    }))
                    .on_click(cx.listener(move |s, event: &ClickEvent, _, cx| {
                        s.active = i;
                        if event.click_count() == 2 {
                            s.tabs[i].preview = false;
                        }
                        s.focus_terminal(cx);
                        cx.notify();
                    }));
            if pinned {
                fixed_tabs.push(tab.flex_shrink_0());
            } else {
                tabs = tabs.child(tab);
            }
        }
        row()
            .id("tab-strip")
            .h(px(BAR))
            .flex_shrink_0()
            .px_2()
            .gap_1()
            .when(!colors.glass(), |s| s.bg(rgb(colors.background)))
            .border_b_1()
            .border_color(rgb(colors.border))
            // Files let go here open in tabs, out of any window of their own.
            .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(rgb(colors.blue_tint)))
            .on_drop(cx.listener(|s, paths: &ExternalPaths, _, cx| s.drop_on_strip(paths.paths(), cx)))
            .children(fixed_tabs)
            .child(div().min_w_0().h(strip_height).child(tabs))
            .child(div().flex_1())
            .child(
                row()
                    .h_full()
                    .flex_shrink_0()
                    .gap(px(2.))
                    .child(self.anchor(
                        TERMINAL_BUTTON,
                        icon_button(TERMINAL_BUTTON, Glyph::Terminal, chat_core::text!("Terminal · {}", keys("ctrl-`"))).on_click(cx.listener(|s, _, window, cx| {
                            // Mouse-down outside already closed the folder picker: the click only closes it.
                            if s.dismissed.take().is_some_and(|(a, at)| a == TERMINAL_BUTTON && at.elapsed() < Duration::from_millis(400)) {
                                return;
                            }
                            s.open_terminal(window, cx)
                        })),
                    ))
                    .child(icon_button("open-browser", Glyph::Globe, chat_core::text!("Browser · {}", keys("secondary-shift-b"))).on_click(cx.listener(|s, _, window, cx| {
                        s.open_browser(None, window, cx);
                    })))
                    .child(icon_button("new-tab", IconName::Plus, "Open a file").on_click(cx.listener(|s, _, _, cx| {
                        s.open_side(Side::Files, cx);
                    }))),
            )
            .into_any_element()
    }

    /// Why a tab no longer shows anything current — its file is gone, or the
    /// change it shows has been undone or committed — if it doesn't.
    pub(super) fn stale(&self, kind: &TabKind) -> Option<&'static str> {
        match kind {
            TabKind::File(path) => (!path.exists()).then_some("This file has been deleted. Showing it as it was when opened."),
            TabKind::Diff(path) => {
                let changed = self.current_thread().is_some_and(|t| t.changes().iter().any(|c| &c.path == path));
                (!changed).then_some("This thread hasn't changed this file.")
            }
            TabKind::GitDiff(path, staged) => {
                // Only once the file's repository has been read; until then it's unknown.
                let snapshot = self.git_snapshots.values().filter_map(|s| s.as_ref().ok()).find(|s| path.starts_with(&s.root))?;
                let relative = path.strip_prefix(&snapshot.root).ok()?;
                let current = snapshot
                    .entries
                    .iter()
                    .any(|e| e.path == relative && if *staged { e.staged() } else { e.unstaged() });
                (!current).then_some(if *staged {
                    "Nothing is staged in this file anymore. This diff is out of date."
                } else {
                    "Nothing is unstaged in this file anymore. This diff is out of date."
                })
            }
            TabKind::Chat | TabKind::Terminal(_) | TabKind::ServerLog(..) | TabKind::GitOutput(_) | TabKind::Browser(_) | TabKind::Commits(_) | TabKind::CommitDiff(..) | TabKind::Subagent(_) | TabKind::Thread(_) | TabKind::Search => None,
        }
    }

    pub(super) fn content(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let kind = &self.tabs[self.active].kind;
        let body = match kind {
            TabKind::Chat => self.chat_view(window, cx),
            TabKind::File(path) => self.file_view(path.clone(), window, cx),
            // With no change to show, the page itself already says why.
            TabKind::Diff(path) => return self.diff_view(path.clone(), window, cx),
            TabKind::GitDiff(path, staged) => self.git_diff_view(path, *staged, window, cx),
            TabKind::Terminal(cwd) => return self.terminal_view(cwd, cx),
            TabKind::ServerLog(name, root) => return self.server_log_view(name, root, window, cx),
            TabKind::GitOutput(root) => return self.git_output_view(root, cx),
            TabKind::Browser(id) => return self.browser_view(*id, cx),
            TabKind::Commits(root) => return self.history_view(root, window, cx),
            TabKind::CommitDiff(root, sha, path) => return self.commit_diff_view(root, sha, path, window, cx),
            TabKind::Subagent(id) => return self.subagent_view(id, window, cx),
            TabKind::Thread(row) => return self.child_view(*row, window, cx),
            TabKind::Search => return self.project_search_view(window, cx),
        };
        // A Git diff that failed to load already says why in its place.
        let explained = match kind {
            TabKind::GitDiff(path, staged) => matches!(self.git_diffs.get(&(path.clone(), *staged)), Some(Err(_))),
            _ => false,
        };
        let Some(reason) = self.stale(kind).filter(|_| !explained) else { return body };
        let colors = palette(cx);
        col()
            .size_full()
            .child(
                row()
                    .flex_shrink_0()
                    .px_3()
                    .py(px(6.))
                    .gap(px(6.))
                    .bg(rgb(colors.amber_tint))
                    .border_b_1()
                    .border_color(rgb(colors.row_border))
                    .text_size(px(crate::theme::scaled_ui(12.)))
                    .child(icon(IconName::TriangleAlert).size(px(13.)).text_color(rgb(colors.amber)))
                    .child(div().text_color(rgb(colors.text)).child(reason)),
            )
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    pub(super) fn status(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let working = self.projects.iter().flat_map(|p| &p.threads).filter(|t| t.state.busy()).count();
        row()
            .h(px(28.))
            .flex_shrink_0()
            .pl_1()
            .pr_2()
            .gap(px(6.))
            .bg(colors.shell_bg())
            .border_t_1()
            .border_color(rgb(colors.border))
            .text_size(px(crate::theme::scaled_ui(12.)))
            .text_color(rgb(colors.muted))
            .child(
                toggle(colors, "toggle-threads", IconName::PanelLeft, chat_core::text!("Toggle threads · {}", keys("secondary-b")), self.threads_open)
                    .on_click(cx.listener(|s, _, window, cx| s.toggle_threads(window, cx))),
            )
            .when_some(self.mission_button(cx), |s, button| s.child(button))
            .when_some(self.servers_button(cx), |s, button| s.child(button))
            .child(div().flex_1())
            .when(working > 0, |s| {
                s.child(
                    self.anchor(
                        working::ANCHOR,
                        row()
                            .id("working-threads")
                            .debug_selector(|| "working-threads".into())
                            .gap(px(6.))
                            .px(px(6.))
                            .mx(px(-6.))
                            .rounded(px(5.))
                            .hover(|s| s.bg(rgb(colors.hover)))
                            .when(self.working.open, |s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                            .child(spinner(colors))
                            .child(format!("{working} thread{} working", if working == 1 { "" } else { "s" }))
                            .on_hover(cx.listener(|s, hovered: &bool, _, cx| s.working_trigger_hovered(*hovered, cx))),
                    ),
                )
                .child(divider(colors))
            })
            .when_some(self.limit_item(cx), |s, item| s.child(item).child(divider(colors)))
            .when_some(self.current_thread(), |s, t| {
                s.child(match self.setting(Role::Model) {
                    Some(model) => format!("{} · {}", self.agent_name(t), model.current_name()),
                    None => self.agent_name(t).to_string(),
                })
            })
            .into_any_element()
    }

    /// The current agent's shortest usage limit window (Claude's five-hour one)
    /// in the status bar, or whichever has run out.
    fn limit_item(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        use crate::agent::LimitStatus;
        let colors = palette(cx);
        let thread = self.current_thread()?;
        let now = chrono::Utc::now().timestamp();
        // A window that has reset no longer says anything.
        let live = self.limits.get(&thread.agent)?.values().filter(|l| l.resets_at.is_none_or(|at| at > now));
        let limit = live
            .min_by_key(|l| (l.status != LimitStatus::Rejected, l.rank()))?
            .clone();
        let resets = limit.resets_at.and_then(|at| chrono::DateTime::from_timestamp(at, 0)).map(|at| {
            let at = at.with_timezone(&chrono::Local);
            if at.date_naive() == chrono::Local::now().date_naive() {
                at.format("%-I:%M %p").to_string()
            } else {
                at.format("%a %-I:%M %p").to_string()
            }
        });
        let used = limit.used.map(|u| format!("{}%", u.round() as u32));
        let (tint, mut text) = match limit.status {
            LimitStatus::Rejected => (colors.red, format!("{} limit reached", limit.short_name())),
            LimitStatus::Warning => (colors.amber, format!("{} {}", limit.short_name(), used.clone().unwrap_or_else(|| "near limit".into()))),
            LimitStatus::Allowed => (colors.muted, format!("{} {}", limit.short_name(), used.clone().unwrap_or_else(|| "OK".into()))),
        };
        if let Some(resets) = &resets {
            text.push_str(&format!(" · resets {resets}"));
        }
        let mut tip = limit.long_name();
        match (&used, limit.status) {
            (_, LimitStatus::Rejected) => tip.push_str(" reached"),
            (Some(used), _) => tip.push_str(&format!(" · {used} used")),
            (None, _) => {}
        }
        if let Some(resets) = &resets {
            tip.push_str(&format!(" · resets {resets}"));
        }
        let tip: SharedString = tip.into();
        let open = self.usage_open();
        Some(
            self.anchor(
                "usage",
                row()
                    .id("rate-limit")
                    .debug_selector(|| "rate-limit".into())
                    .gap(px(4.))
                    .px(px(6.))
                    .mx(px(-6.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .text_color(rgb(tint))
                    .hover(|s| s.bg(rgb(colors.hover)))
                    .when(open, |s| s.bg(rgb(colors.hover)))
                    .when(limit.status != LimitStatus::Allowed, |s| s.child(icon(IconName::TriangleAlert).size(px(12.)).text_color(rgb(tint))))
                    .child(text)
                    .when(!open, |s| s.tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx)))
                    .on_click(cx.listener(|s, _, _, cx| s.toggle_usage(cx))),
            )
            .into_any_element(),
        )
    }
}

/// The apps `path` can be opened in, then the file manager's Reveal.
pub(super) fn open_with_entries(editors: &crate::editors::Editors, path: &Path, dir: bool) -> Vec<crate::menu::Entry> {
    let mut entries = editor_entries(editors, path, dir);
    entries.push(crate::menu::Entry::Separator);
    entries.push(reveal_item(editors, path));
    entries
}

/// The apps `path` can be opened in, each with its icon. A folder is offered
/// only to editors that open folders.
fn editor_entries(editors: &crate::editors::Editors, path: &Path, dir: bool) -> Vec<crate::menu::Entry> {
    use crate::menu::{Entry, Item};
    let mut entries: Vec<Entry> = editors
        .list
        .iter()
        .filter(|e| !dir || e.folders)
        .map(|editor| {
            let (app, target) = (editor.app.clone(), path.to_path_buf());
            let item = Item::new(editor.name.clone()).on_click(move |_, _| crate::editors::open(&app, &target));
            Entry::Item(match &editor.icon {
                Some(png) => item.image(png.clone()),
                None => item.icon(IconName::ExternalLink),
            })
        })
        .collect();
    if entries.is_empty() {
        entries.push(Entry::Item(Item::new("No editors found").disabled(true)));
    }
    entries
}

/// "Open with", its apps in a submenu.
pub(super) fn open_with_item(editors: &Rc<crate::editors::Editors>, path: &Path, dir: bool) -> crate::menu::Entry {
    let (editors, path) = (editors.clone(), path.to_path_buf());
    let sub: crate::menu::Builder = Rc::new(move |_: &App| editor_entries(&editors, &path, dir));
    crate::menu::Entry::Item(crate::menu::Item::new("Open with").icon(IconName::ExternalLink).submenu(sub))
}

fn copy_path_entries(path: &Path, relative: Option<&Path>) -> [crate::menu::Entry; 2] {
    let item = |label, path: Option<&Path>| {
        let text = path.map(|path| path.to_string_lossy().into_owned());
        crate::menu::Entry::Item(crate::menu::Item::new(label).icon(IconName::Copy).disabled(text.is_none()).on_click(move |_, cx| {
            if let Some(text) = &text {
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            }
        }))
    };
    [item("Copy Path", Some(path)), item("Copy Relative Path", relative)]
}

/// "Copy link" (to the branch HEAD tracks) and "Copy permalink" (to HEAD's
/// commit), for a file in a Git repository; nothing otherwise.
fn link_entries(weak: &WeakEntity<Workspace>, path: &Path, lines: Option<(usize, usize)>, point: Point<Pixels>) -> Vec<crate::menu::Entry> {
    if !path.ancestors().skip(1).any(|dir| dir.join(".git").exists()) {
        return Vec::new();
    }
    let item = |label: &'static str, permalink: bool| {
        let (weak, path) = (weak.clone(), path.to_path_buf());
        let glyph = if permalink { crate::icons::Glyph::Commit } else { crate::icons::Glyph::Link };
        crate::menu::Entry::Item(crate::menu::Item::new(label).icon(glyph).on_click(move |_, cx| {
            let _ = weak.update(cx, |s, cx| s.copy_link(&path, lines, permalink, point, cx));
        }))
    };
    let (link, permalink) = match lines {
        Some((a, b)) if a == b => ("Copy link to line", "Copy permalink to line"),
        Some(_) => ("Copy link to lines", "Copy permalink to lines"),
        None => ("Copy link", "Copy permalink"),
    };
    vec![crate::menu::Entry::Separator, item(link, false), item(permalink, true)]
}

fn reveal_item(editors: &crate::editors::Editors, path: &Path) -> crate::menu::Entry {
    let target = path.to_path_buf();
    let item = crate::menu::Item::new(chat_core::platform::REVEAL).on_click(move |_, cx| cx.reveal_path(&target));
    crate::menu::Entry::Item(match &editors.finder {
        Some(png) => item.image(png.clone()),
        None => item.icon(IconName::FolderOpen),
    })
}

#[cfg(test)]
mod thread_order_tests {
    use super::{Day, thread_order};
    use crate::model::{Block, Message, Thread};
    use crate::settings::ThreadSort;
    use chrono::TimeZone;

    fn thread(id: usize, sent: &[i64]) -> Thread {
        let mut t = Thread::new(id, 0);
        for at in sent {
            t.blocks.push(Block::User(Message { text: "hi".into(), at: Some(*at), from: Default::default() }));
            t.mark_active(*at);
        }
        t
    }

    #[test]
    fn sorts_newest_first_and_sections_by_day() {
        let now = chrono::Local.with_ymd_and_hms(2026, 11, 21, 15, 0, 0).unwrap();
        let at = |d: u32, h: u32| chrono::Local.with_ymd_and_hms(2026, 11, d, h, 0, 0).unwrap().timestamp_millis();
        let threads = vec![
            thread(1, &[at(10, 9), at(21, 8)]), // began long ago, active this morning
            thread(2, &[at(20, 23)]),           // yesterday, late
            thread(3, &[at(21, 10)]),           // began this morning, after 1 was active
            Thread::new(4, 0),                  // empty: just made
            {
                // From before times were kept.
                let mut t = Thread::new(5, 0);
                t.blocks.push(Block::User(Message { text: "old".into(), at: None, from: Default::default() }));
                t
            },
        ];
        let ids = |sort| thread_order(&threads, sort, now).into_iter().map(|(d, i)| (d, threads[i].id)).collect::<Vec<_>>();
        assert_eq!(
            ids(ThreadSort::LastActive),
            [(Day::Today, 4), (Day::Today, 3), (Day::Today, 1), (Day::Yesterday, 2), (Day::Older, 5)]
        );
        assert_eq!(
            ids(ThreadSort::Created),
            [(Day::Today, 4), (Day::Today, 3), (Day::Yesterday, 2), (Day::Older, 1), (Day::Older, 5)]
        );
    }
}

#[cfg(test)]
mod initials_tests {
    use super::initials;

    #[test]
    fn initials_take_a_letter_per_word() {
        assert_eq!(initials("chat"), "CH");
        assert_eq!(initials("my project"), "MP");
        assert_eq!(initials("build-app"), "BA");
        assert_eq!(initials("snake_case_name"), "SC");
        assert_eq!(initials("-leading"), "LE");
        assert_eq!(initials("x"), "X");
        assert_eq!(initials(""), "");
    }
}
