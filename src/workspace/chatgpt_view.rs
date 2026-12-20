//! OpenAI as an account: its page in Settings, the card a signed-out thread
//! shows, and what the composer shows while the account needs attention.
//!
//! The provider is OpenAI; the sign-in is "Continue with ChatGPT", because
//! that is what the person does and whose plan is used. A connected account
//! that is working shows nothing by the composer at all.
//!
//! Everything drawn here comes from the provider's snapshot, which holds no
//! token. Signing in happens in the person's own browser; this only opens it.
use super::ui::*;
use super::*;
use crate::{
    chatgpt::{Account, AccountStatus, Catalog, SignInKind, Stage},
    icons::Glyph,
};
use gpui_component::{
    Disableable, IconName, Sizable,
    button::{Button, ButtonVariants},
    tooltip::Tooltip,
};

/// The files a message points at that an OpenAI session in a project still
/// can't read: ones outside the project's folders, and pictures, which
/// aren't sent. By the names they go by in the message.
pub(super) fn beyond_reach(draft: &super::composer::Draft, roots: &[PathBuf]) -> Vec<String> {
    let mut out = Vec::new();
    draft.render(|mention| {
        // A file is sent as `@path`: relative inside the main folder, whole otherwise.
        let outside = mention.sent.strip_prefix("@/").is_some_and(|rest| {
            let path = Path::new("/").join(rest);
            !roots.iter().any(|root| path.starts_with(root))
        });
        if (outside || mention.image.is_some()) && !out.contains(&mention.label) {
            out.push(mention.label.clone());
        }
        String::new()
    });
    out
}

/// What a sign-in is waiting on, for the person waiting with it.
fn stage_text(stage: Stage) -> &'static str {
    match stage {
        Stage::Authorizing => "Waiting for you to finish signing in in your browser…",
        Stage::Exchanging => "Finishing sign-in with OpenAI…",
        Stage::Verifying => "Checking who signed in…",
        Stage::Saving => "Saving your sign-in to the Keychain…",
    }
}

/// The sign-in an account in this state needs, and what to call it.
fn sign_in_for(account: Option<&Account>) -> Option<(&'static str, SignInKind)> {
    match account {
        None => Some(("Continue with ChatGPT", SignInKind::New)),
        Some(account) => match account.status {
            AccountStatus::Connected => None,
            AccountStatus::PlanDisabled => Some(("Enable ChatGPT plan usage", SignInKind::EnablePlan(account.id.clone()))),
            AccountStatus::NeedsReconnect => Some(("Reconnect", SignInKind::Reconnect(account.id.clone()))),
            AccountStatus::SignedOut => Some(("Continue with ChatGPT", SignInKind::Reconnect(account.id.clone()))),
        },
    }
}

fn status_text(account: &Account) -> String {
    match account.status {
        AccountStatus::Connected => match &account.catalog {
            Catalog::Ready(_) | Catalog::Idle => "Connected".into(),
            Catalog::Loading => "Connected · loading models…".into(),
            Catalog::Empty => "Connected, but this account has no models available to Chat.".into(),
            Catalog::Failed(why) => format!("Connected, but its models couldn't be loaded. {why}"),
        },
        AccountStatus::PlanDisabled => "Signed in, but ChatGPT plan usage is off, so Chat can't send requests with it.".into(),
        AccountStatus::NeedsReconnect => "This sign-in expired or was revoked. Reconnect to use it again.".into(),
        AccountStatus::SignedOut => "Signed out.".into(),
    }
}

impl Workspace {
    /// Redraw whenever the accounts change: a sign-in moving on, models arriving.
    pub(super) fn watch_chatgpt(&mut self, cx: &mut Context<Self>) {
        let mut changes = self.chatgpt.watch();
        cx.spawn(async move |this, cx| {
            while changes.next().await.is_some() {
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Start a sign-in and send the person's browser to it. The browser is
    /// opened only once the provider is listening for it to come back.
    pub(super) fn chatgpt_sign_in(&mut self, kind: SignInKind, cx: &mut Context<Self>) {
        let url = self.chatgpt.begin_sign_in(kind);
        cx.spawn(async move |_, cx| {
            if let Ok(Ok(url)) = url.await {
                let _ = cx.update(|cx| cx.open_url(&url));
            }
        })
        .detach();
    }

    /// Settings, on the OpenAI page.
    pub(super) fn open_chatgpt_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_prefs(&OpenPreferences, window, cx);
        self.prefs_section = preferences::Section::ChatGpt;
        self.chatgpt.ensure_models();
        cx.notify();
    }

    /// The page's main control: sign in, add an account, or call a sign-in off.
    pub(super) fn chatgpt_primary(&self, cx: &mut Context<Self>) -> AnyElement {
        let snapshot = self.chatgpt.snapshot();
        if !snapshot.available {
            return Button::new("chatgpt-unavailable").label("Unavailable here").outline().small().disabled(true).into_any_element();
        }
        if snapshot.signing_in.is_some() {
            return Button::new("chatgpt-cancel")
                .label("Cancel")
                .outline()
                .small()
                .disabled(snapshot.signing_in == Some(Stage::Saving))
                .on_click(cx.listener(|s, _, _, _| s.chatgpt.cancel_sign_in()))
                .into_any_element();
        }
        let first = snapshot.accounts.is_empty();
        let button = Button::new("chatgpt-continue").label(if first { "Continue with ChatGPT" } else { "Add account" }).small();
        if first { button.primary() } else { button.outline() }.on_click(cx.listener(|s, _, _, cx| s.chatgpt_sign_in(SignInKind::New, cx))).into_any_element()
    }

    /// Below the page's rows: what it is, what just happened, and the accounts.
    pub(super) fn chatgpt_page(&self, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let snapshot = self.chatgpt.snapshot();
        let small = px(crate::theme::scaled_ui(12.5));
        let card = |tint: u32, edge: u32| row().w_full().items_start().gap_2().mt_3().p_3().rounded(px(8.)).bg(rgb(tint)).border_1().border_color(rgb(edge));
        let mut page = col().w_full().text_size(small);

        if !snapshot.available {
            page = page.child(
                card(colors.panel, colors.row_border)
                    .child(row().h(px(19.)).child(icon(IconName::Info).size(px(13.)).text_color(rgb(colors.quiet))))
                    .child(div().flex_1().min_w_0().line_height(relative(1.5)).text_color(rgb(colors.muted)).child(
                        "Signing in with ChatGPT needs a secure place to keep the sign-in, and Chat only has one on macOS (the Keychain). Chat won't keep it in a plain file instead.",
                    )),
            );
        }
        if let Some(stage) = snapshot.signing_in {
            page = page.child(
                card(colors.blue_tint, colors.row_border)
                    .items_center()
                    .child(spinner(colors))
                    .child(div().flex_1().min_w_0().line_height(relative(1.5)).child(stage_text(stage)))
                    .when(stage != Stage::Saving, |s| {
                        s.child(
                            Button::new("chatgpt-cancel-card").label("Cancel").ghost().small().on_click(cx.listener(|s, _, _, _| s.chatgpt.cancel_sign_in())),
                        )
                    }),
            );
        }
        if let Some(notice) = &snapshot.notice {
            let (tint, mark, glyph) =
                if notice.error { (colors.red_tint, colors.red, IconName::TriangleAlert) } else { (colors.panel, colors.green, IconName::CircleCheck) };
            page = page.child(
                card(tint, colors.row_border)
                    .debug_selector(|| "chatgpt-notice".into())
                    .child(row().h(px(19.)).child(icon(glyph).size(px(13.)).text_color(rgb(mark))))
                    .child(div().flex_1().min_w_0().line_height(relative(1.5)).child(notice.text.clone()))
                    .child(icon_button("chatgpt-dismiss", IconName::Close, "Dismiss").on_click(cx.listener(|s, _, _, _| s.chatgpt.dismiss_notice()))),
            );
        }
        if !snapshot.accounts.is_empty() {
            page = page.child(
                div()
                    .pt_6()
                    .pb_1()
                    .mono_font()
                    .text_size(px(crate::theme::mono_size()))
                    .text_color(rgb(colors.muted))
                    .border_b_1()
                    .border_color(rgb(colors.row_border))
                    .child("Accounts"),
            );
        }
        let busy = snapshot.signing_in.is_some();
        for account in &snapshot.accounts {
            let id = account.id.clone();
            let key = |what: &str| SharedString::from(format!("chatgpt-{what}-{id}"));
            let mut actions = row().flex_shrink_0().gap_1();
            if let Some((label, kind)) = sign_in_for(Some(account)) {
                actions = actions.child(
                    Button::new(key("sign-in"))
                        .label(label)
                        .primary()
                        .small()
                        .disabled(busy || !snapshot.available)
                        .on_click(cx.listener(move |s, _, _, cx| s.chatgpt_sign_in(kind.clone(), cx))),
                );
            }
            if !account.active && account.status == AccountStatus::Connected {
                let id = id.clone();
                actions =
                    actions.child(Button::new(key("use")).label("Use").outline().small().on_click(cx.listener(move |s, _, _, _| s.chatgpt.use_account(&id))));
            }
            if matches!(account.catalog, Catalog::Empty | Catalog::Failed(_)) && account.status == AccountStatus::Connected {
                let id = id.clone();
                actions = actions.child(
                    Button::new(key("retry")).label("Retry").outline().small().on_click(cx.listener(move |s, _, _, _| s.chatgpt.load_models(&id, true))),
                );
            }
            let signed_in = matches!(account.status, AccountStatus::Connected | AccountStatus::PlanDisabled);
            let (id, forget) = (id.clone(), !signed_in);
            actions = actions.child(
                Button::new(key("sign-out"))
                    .label(if signed_in { "Sign out" } else { "Remove" })
                    .ghost()
                    .small()
                    .tooltip(if signed_in {
                        "Stop using this account here and end its sign-in with OpenAI. It stays listed to sign in to again."
                    } else {
                        "Take this account off the list."
                    })
                    .on_click(cx.listener(move |s, _, _, _| s.chatgpt.sign_out(&id, forget))),
            );
            let problem = matches!(account.status, AccountStatus::PlanDisabled | AccountStatus::NeedsReconnect)
                || account.status == AccountStatus::Connected && matches!(account.catalog, Catalog::Empty | Catalog::Failed(_));
            page = page.child(
                row()
                    .debug_selector({
                        let id = account.id.clone();
                        move || format!("chatgpt-account-{id}")
                    })
                    .w_full()
                    .items_start()
                    .gap_3()
                    .py(px(12.))
                    .border_b_1()
                    .border_color(rgb(colors.row_border))
                    .child(icon(Glyph::OpenAi).size(px(15.)).mt(px(2.)).text_color(rgb(if signed_in { colors.text } else { colors.quiet })))
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(3.))
                            .child(
                                row()
                                    .gap_2()
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(crate::theme::scaled_ui(13.)))
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(account.label.clone()),
                                    )
                                    .when(account.active, |s| {
                                        s.child(
                                            div()
                                                .flex_shrink_0()
                                                .px(px(6.))
                                                .rounded_full()
                                                .bg(rgb(colors.blue_tint))
                                                .text_color(rgb(colors.blue))
                                                .text_size(px(crate::theme::scaled_ui(11.)))
                                                .child("In use"),
                                        )
                                    }),
                            )
                            .child(
                                div().line_height(relative(1.45)).text_color(rgb(if problem { colors.red } else { colors.muted })).child(status_text(account)),
                            ),
                    )
                    .child(actions),
            );
        }
        page.child(
            col()
                .pt_5()
                .gap_2()
                .line_height(relative(1.5))
                .text_color(rgb(colors.muted))
                .child(
                    "An OpenAI thread in a project works in Build or Plan, chosen in the composer. Build edits files and runs commands as your \
                     permission rules allow (Settings → Permissions). Plan investigates and changes nothing. What the model reads, and what its \
                     commands print, is sent to the account in use. A command runs with your access to this Mac, not confined to the project.",
                )
                .child(
                    "Your sign-in is kept in the macOS Keychain and sent only to OpenAI. Chat doesn't see your password or your ChatGPT conversations, \
                     and what you send here isn't stored by OpenAI as a conversation: Chat keeps each thread's history on this Mac.",
                ),
        )
    }

    /// An OpenAI thread that couldn't send because nobody is signed in: what
    /// is wrong and the button that fixes it, in place of a command to run.
    pub(super) fn chatgpt_sign_in_block(&self, colors: Palette, thread: usize, index: usize, cx: &mut Context<Self>) -> Div {
        let snapshot = self.chatgpt.snapshot();
        let active = snapshot.active();
        let text = match (snapshot.signing_in, active.map(|a| a.status)) {
            (Some(stage), _) => stage_text(stage).to_string(),
            (None, Some(AccountStatus::Connected)) => "You're connected now. Send your message again.".to_string(),
            (None, Some(AccountStatus::PlanDisabled)) => {
                "You're signed in, but ChatGPT plan usage is off, so Chat can't send requests with this account.".to_string()
            }
            (None, Some(AccountStatus::NeedsReconnect)) => "Your ChatGPT sign-in expired or was revoked. Reconnect, then send your message again.".to_string(),
            (None, Some(AccountStatus::SignedOut)) => "You're signed out. Continue with ChatGPT, then send your message again.".to_string(),
            (None, None) => "OpenAI isn't connected yet. Continue with ChatGPT in your browser to use your ChatGPT plan here: \
                             messages you send count against your plan's limits. Then send your message again."
                .to_string(),
        };
        let action = match snapshot.signing_in {
            Some(Stage::Saving) => None,
            Some(_) => Some(
                Button::new(SharedString::from(format!("chatgpt-block-cancel-{thread}-{index}")))
                    .label("Cancel")
                    .outline()
                    .small()
                    .on_click(cx.listener(|s, _, _, _| s.chatgpt.cancel_sign_in())),
            ),
            None => sign_in_for(active).map(|(label, kind)| {
                Button::new(SharedString::from(format!("chatgpt-block-sign-in-{thread}-{index}")))
                    .label(label)
                    .primary()
                    .small()
                    .disabled(!snapshot.available)
                    .on_click(cx.listener(move |s, _, _, cx| s.chatgpt_sign_in(kind.clone(), cx)))
            }),
        };
        row()
            .items_start()
            .py(px(4.))
            .gap_2()
            .text_size(px(crate::theme::scaled_ui(12.5)))
            .text_color(rgb(colors.muted))
            .child(row().h(px(19.)).child(icon(Glyph::OpenAi).size(px(13.)).text_color(rgb(colors.quiet))))
            .child(
                col().flex_1().min_w_0().gap(px(8.)).child(div().line_height(relative(1.5)).child(text)).child(
                    row().gap_2().children(action).child(
                        Button::new(SharedString::from(format!("chatgpt-block-settings-{thread}-{index}")))
                            .label("OpenAI settings")
                            .ghost()
                            .small()
                            .on_click(cx.listener(|s, _, window, cx| s.open_chatgpt_settings(window, cx))),
                    ),
                ),
            )
    }

    /// Beside the model picker on an OpenAI thread, only while the account
    /// needs something: a sign-in to finish or to start, or a model list
    /// that didn't load. A connected account that is working shows nothing
    /// here: the picker beside it already says everything.
    pub(super) fn chatgpt_chip(&self, colors: Palette, thread: &Thread, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.settings.agents.get(thread.agent).is_some_and(|a| a.is_chatgpt()) {
            return None;
        }
        let snapshot = self.chatgpt.snapshot();
        let active = snapshot.active();
        let chip = || row().h(px(28.)).gap(px(5.)).flex_shrink_0().text_size(px(crate::theme::scaled_ui(11.5))).text_color(rgb(colors.quiet));
        let button = |id: &'static str, label: SharedString| {
            row()
                .id(id)
                .h(px(24.))
                .px(px(9.))
                .gap(px(5.))
                .rounded_full()
                .border_1()
                .border_color(rgb(colors.row_border))
                .text_size(px(crate::theme::scaled_ui(11.5)))
                .text_color(rgb(colors.text))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(colors.hover)))
                .child(icon(Glyph::OpenAi).size(px(12.)))
                .child(label)
        };
        if let Some(stage) = snapshot.signing_in {
            return Some(
                chip()
                    .child(spinner(colors))
                    .child(if stage == Stage::Authorizing { "Finish signing in in your browser…" } else { "Signing in…" })
                    .when(stage != Stage::Saving, |s| {
                        s.child(
                            div()
                                .id("chatgpt-chip-cancel")
                                .cursor_pointer()
                                .text_color(rgb(colors.muted))
                                .hover(|s| s.text_color(rgb(colors.text)))
                                .child("Cancel")
                                .on_click(cx.listener(|s, _, _, _| s.chatgpt.cancel_sign_in())),
                        )
                    })
                    .into_any_element(),
            );
        }
        if let Some((label, kind)) = sign_in_for(active) {
            if !snapshot.available {
                return Some(chip().child("Sign-in isn't available on this system").into_any_element());
            }
            return Some(
                row()
                    .h(px(28.))
                    .flex_shrink_0()
                    .child(
                        button("chatgpt-chip-sign-in", label.into())
                            .debug_selector(|| "chatgpt-chip-sign-in".into())
                            .tooltip(|w, cx| Tooltip::new("Sign in in your browser · messages here use your ChatGPT plan").build(w, cx))
                            .on_click(cx.listener(move |s, _, _, cx| s.chatgpt_sign_in(kind.clone(), cx))),
                    )
                    .into_any_element(),
            );
        }
        let account = active?;
        // Signed in but with nothing to pick from: say so where the picker would be.
        let trouble = match &account.catalog {
            Catalog::Empty => Some("No models available"),
            Catalog::Failed(_) => Some("Couldn't load models"),
            _ => None,
        };
        let trouble = trouble?;
        let id = account.id.clone();
        let why = match &account.catalog {
            Catalog::Failed(why) => why.clone(),
            _ => "This account's model list came back empty.".into(),
        };
        Some(
            chip()
                .text_color(rgb(colors.red))
                .debug_selector(|| "chatgpt-chip-trouble".into())
                .child(trouble)
                .child(
                    div()
                        .id("chatgpt-chip-retry")
                        .cursor_pointer()
                        .text_color(rgb(colors.blue))
                        .hover(|s| s.opacity(0.8))
                        .child("Retry")
                        .tooltip(move |w, cx| Tooltip::new(why.clone()).build(w, cx))
                        .on_click(cx.listener(move |s, _, _, _| s.chatgpt.load_models(&id, true))),
                )
                .into_any_element(),
        )
    }

    /// Take back the change a tool call made, from its card: every file put
    /// back as it was, or none if any has moved on since. The thread says
    /// what happened; the model learns of it from the next message.
    pub(super) fn undo_change(&mut self, thread: usize, tool: &str, cx: &mut Context<Self>) {
        let Some((project, at)) = self.thread_at(thread) else { return };
        let Some(t) = self.projects.get_mut(project).and_then(|p| p.threads.get_mut(at)) else { return };
        let Some(call) = crate::model::tools(&t.blocks).into_iter().rev().find(|c| c.id == tool).map(|c| (c.diffs.clone(), c.title.clone())) else { return };
        let (diffs, title) = call;
        match crate::native_tools::undo(&diffs, Some(crate::native_tools::unsaved())) {
            Ok(files) => {
                t.mark_tool(tool, crate::native_tools::UNDONE);
                t.notice(format!(
                    "Undid “{title}”: {files} {} put back. The agent isn't told until your next message, so mention it if it matters.",
                    if files == 1 { "file" } else { "files" }
                ));
            }
            Err(why) => t.notice(format!("Couldn't undo “{title}”: {why}")),
        }
        self.save_soon(cx);
        cx.notify();
    }

    /// Tell the tools which open files have edits that aren't on disk, so
    /// they neither read past them unsaid nor write over them. Cheap enough
    /// to do whenever the window is drawn: it only says anything on a change.
    pub(super) fn note_unsaved(&mut self, cx: &mut Context<Self>) {
        let mut dirty: Vec<PathBuf> = self.edits.iter().filter(|(_, edit)| edit.dirty).map(|(path, _)| path.clone()).collect();
        dirty.sort();
        if dirty != self.unsaved_told {
            crate::native_tools::unsaved().set(cx.entity_id().as_u64(), dirty.iter().cloned());
            self.unsaved_told = dirty;
        }
    }
}
