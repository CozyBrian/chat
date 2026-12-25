//! Dictation into the composer, against the stand-in helper `scripts/mock-voice.py`.
use super::*;
use crate::workspace::{CancelVoice, ToggleVoice};
use crate::workspace::voice::{VoiceNotice, VoicePhase};
use std::os::unix::fs::PermissionsExt;

/// An argument the helper's process carries (the mock ignores it), to find it with `pgrep`.
fn marker(scenario: &str) -> String {
    format!("chat-e2e-voice-{scenario}-{}", std::process::id())
}

/// An executable wrapper that plays `scenario`, and answers `--probe` as available.
fn helper(scenario: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(marker(scenario));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("chat-voice");
    let mock = concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/mock-voice.py");
    let marker = marker(scenario);
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nif [ \"$1\" = --probe ]; then exec python3 '{mock}' --probe; fi\nexec python3 '{mock}' {scenario} {marker}\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script
}

/// The app, with `scenario` as its voice helper, once the probe says it can run.
fn ready<'a>(cx: &'a mut TestAppContext, scenario: &str) -> Driver<'a> {
    let (_project, config) = fixture();
    let mut d = boot(cx, &config);
    let path = helper(scenario);
    d.act(|s, _| s.voice_helper = Some(path));
    d.wait("the voice probe", 10, |d| available(d));
    d
}

fn available(d: &mut Driver<'_>) -> bool {
    let ws = d.ws.clone();
    d.cx.update(|_, cx| ws.update(cx, |s, cx| s.voice_available(cx)))
}

fn toggle(d: &mut Driver<'_>) {
    d.cx.dispatch_action(ToggleVoice);
    d.settle();
}

fn phase(d: &mut Driver<'_>) -> Option<VoicePhase> {
    d.read(|s| s.voice.as_ref().map(|v| v.phase))
}

fn heard(d: &mut Driver<'_>) -> bool {
    d.read(|s| s.voice.as_ref().is_some_and(|v| !v.dictation.is_empty()))
}

fn text(d: &mut Driver<'_>) -> String {
    d.cx.update(|_, cx| d.ws.read(cx).composer.read(cx).value().to_string())
}

fn set_text(d: &mut Driver<'_>, value: &str, cursor: usize) {
    let ws = d.ws.clone();
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| {
            s.composer.update(cx, |input, cx| {
                input.set_value(value, window, cx);
                input.move_caret(cursor, cx);
            });
        });
    });
    d.settle();
}

/// Type `text` as keys do, into whatever has focus.
fn type_in(d: &mut Driver<'_>, text: &str) {
    d.cx.simulate_input(text);
    d.settle();
}

/// Start a thread of its own: Chat reuses an untouched one, drafted or not,
/// so the one shown is given a message first.
fn start_another_thread(d: &mut Driver<'_>) {
    d.act(|s, cx| {
        let thread = s.current_thread_mut().unwrap();
        thread.blocks.push(crate::model::Block::User(crate::model::Message::now("earlier prompt")));
        s.start_thread(cx);
    });
}

fn notice(d: &mut Driver<'_>) -> Option<VoiceNotice> {
    d.read(|s| s.voice_notice.map(|(n, _, _)| n))
}

fn wait_done(d: &mut Driver<'_>, secs: u64) {
    d.wait("recording to end", secs, |d| phase(d).is_none());
}

const SENTENCE: &str = "Run the tests for the handoff module.";

#[gpui::test]
fn dictates_into_the_composer(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let mut d = ready(cx, "basic");
    // The real key, so the binding must win over the input's own typing.
    d.keys("ctrl-space");
    d.wait("listening", 10, |d| phase(d) == Some(VoicePhase::Listening));
    d.keys("ctrl-space");
    wait_done(&mut d, 10);
    assert_eq!(text(&mut d), SENTENCE);
    let cursor = d.cx.update(|_, cx| d.ws.read(cx).composer.read(cx).cursor());
    assert_eq!(cursor, SENTENCE.len());
    assert_eq!(notice(&mut d), None);
}

#[gpui::test]
fn keeps_existing_text_around_the_words(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let mut d = ready(cx, "basic");
    set_text(&mut d, "Please thanks", "Please ".len());
    toggle(&mut d);
    d.wait("listening", 10, |d| phase(d) == Some(VoicePhase::Listening));
    toggle(&mut d);
    wait_done(&mut d, 10);
    assert_eq!(text(&mut d), "Please Run the tests for the handoff module. thanks");
    // One edit: a single undo takes it all back.
    d.keys("cmd-z");
    assert_eq!(text(&mut d), "Please thanks");
}

#[gpui::test]
fn cancel_leaves_text_untouched(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let mut d = ready(cx, "basic");
    type_in(&mut d, "draft");
    toggle(&mut d);
    d.wait("a final", 10, |d| heard(d));
    d.cx.dispatch_action(CancelVoice);
    d.settle();
    assert_eq!(phase(&mut d), None);
    // Nothing late from the killed helper writes either.
    std::thread::sleep(Duration::from_millis(300));
    d.settle();
    assert_eq!(text(&mut d), "draft");
    assert_eq!(notice(&mut d), None);
}

#[gpui::test]
fn escape_cancels_while_recording(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let mut d = ready(cx, "basic");
    type_in(&mut d, "draft");
    toggle(&mut d);
    d.wait("a final", 10, |d| heard(d));
    d.keys("escape");
    assert_eq!(phase(&mut d), None);
    assert_eq!(text(&mut d), "draft");
}

#[gpui::test]
fn enter_finishes_without_sending(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let mut d = ready(cx, "basic");
    toggle(&mut d);
    d.wait("listening", 10, |d| phase(d) == Some(VoicePhase::Listening));
    d.keys("enter");
    wait_done(&mut d, 10);
    assert_eq!(text(&mut d), SENTENCE);
    assert!(d.read(|s| s.current_thread().unwrap().is_blank()), "nothing was sent");
}

#[gpui::test]
fn nothing_heard_shows_notice(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let mut d = ready(cx, "silent");
    toggle(&mut d);
    d.wait("listening", 10, |d| phase(d) == Some(VoicePhase::Listening));
    toggle(&mut d);
    wait_done(&mut d, 10);
    assert_eq!(notice(&mut d), Some(VoiceNotice::NothingHeard));
    assert_eq!(text(&mut d), "");
}

#[gpui::test]
fn mic_denied_shows_notice(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let mut d = ready(cx, "mic_denied");
    toggle(&mut d);
    d.wait("the denial", 10, |d| notice(d).is_some());
    assert_eq!(notice(&mut d), Some(VoiceNotice::MicDenied));
    assert_eq!(phase(&mut d), None);
    // It stays until an edit.
    type_in(&mut d, "x");
    assert_eq!(notice(&mut d), None);
}

#[gpui::test]
fn thread_switch_keeps_words(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let mut d = ready(cx, "basic");
    // Typed first: the words follow it in this thread's draft.
    type_in(&mut d, "Note:");
    let first = d.read(|s| s.current_thread().unwrap().id);
    toggle(&mut d);
    d.wait("a final", 10, |d| heard(d));
    start_another_thread(&mut d);
    assert_ne!(d.read(|s| s.current_thread().unwrap().id), first);
    wait_done(&mut d, 10);
    let kept = text_of(&mut d, first);
    assert!(kept.contains("Run the tests"), "{kept:?}");
}

#[gpui::test]
fn deleting_the_thread_stops_the_microphone(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let mut d = ready(cx, "basic");
    assert_eq!(d.read(|s| s.current_project().threads.len()), 1, "the project's only thread");
    let id = d.read(|s| s.current_thread().unwrap().id);
    toggle(&mut d);
    d.wait("listening", 10, |d| phase(d) == Some(VoicePhase::Listening));
    let running = || {
        std::process::Command::new("pgrep")
            .args(["-f", &marker("basic")])
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap()
            .success()
    };
    assert!(running(), "the helper runs while recording");
    d.act(|s, cx| s.delete_thread(id, cx));
    assert!(d.read(|s| !s.current_project().threads.iter().any(|t| t.id == id)), "the thread is gone");
    wait_done(&mut d, 4);
    let start = Instant::now();
    while running() && start.elapsed() < Duration::from_secs(1) {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(!running(), "no helper process is left");
}

#[gpui::test]
fn hung_helper_still_finishes(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let mut d = ready(cx, "hang");
    toggle(&mut d);
    d.wait("a final", 10, |d| heard(d));
    toggle(&mut d);
    wait_done(&mut d, 3);
    assert_eq!(text(&mut d), "Hello");
}

#[gpui::test]
fn double_toggle_runs_one_helper(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let mut d = ready(cx, "basic");
    let before = d.read(|s| s.voice_sessions);
    let ws = d.ws.clone();
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| {
            for _ in 0..3 {
                s.toggle_voice(&ToggleVoice, window, cx);
            }
        })
    });
    assert_eq!(d.read(|s| s.voice_sessions), before + 1);
    assert_eq!(phase(&mut d), Some(VoicePhase::Finishing));
    wait_done(&mut d, 10);
    assert_eq!(d.read(|s| s.voice_sessions), before + 1);
}

#[gpui::test]
fn no_mic_without_helper(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (_project, config) = fixture();
    let mut d = boot(cx, &config);
    d.act(|s, _| s.voice_helper = Some(PathBuf::from("/nonexistent")));
    let probed = |d: &mut Driver<'_>| d.read(|s| s.voice_probe.as_ref().and_then(|(_, answer)| *answer));
    available(&mut d);
    d.wait("the probe to answer", 10, |d| probed(d).is_some());
    assert_eq!(probed(&mut d), Some(false));
    assert!(!available(&mut d));
    toggle(&mut d);
    assert_eq!(phase(&mut d), None);
    assert_eq!(d.read(|s| s.voice_sessions), 0);
}

#[gpui::test]
fn cap_finishes_recording(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let mut d = ready(cx, "basic");
    d.act(|s, _| s.voice_cap = Duration::from_secs(1));
    toggle(&mut d);
    d.wait("a final", 10, |d| heard(d));
    // The cap is a timer on the app's clock.
    d.cx.executor().advance_clock(Duration::from_secs(1));
    wait_done(&mut d, 4);
    assert!(text(&mut d).contains("Run the tests"), "{}", text(&mut d));
}

/// Drawn at some point in this window: gpui never forgets a selector, so an
/// element going away is checked by what is now in its place.
fn drawn(d: &mut Driver<'_>, selector: &'static str) -> bool {
    d.cx.debug_bounds(selector).is_some()
}

fn click_at(d: &mut Driver<'_>, at: Point<Pixels>) {
    d.cx.simulate_mouse_move(at, None, Modifiers::none());
    d.cx.simulate_click(at, Modifiers::none());
    d.settle();
}

#[gpui::test]
fn mic_shows_when_available(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (_project, config) = fixture();
    let mut d = boot(cx, &config);
    d.act(|s, _| s.voice_helper = Some(PathBuf::from("/nonexistent")));
    // The helper is probed when the composer draws.
    let probed = |d: &mut Driver<'_>| d.read(|s| matches!(&s.voice_probe, Some((probed, Some(_))) if *probed == s.voice_helper));
    d.wait("the probe to answer", 10, probed);
    d.settle();
    assert!(!drawn(&mut d, "voice-mic"), "no mic without a helper");
    let path = helper("basic");
    d.act(|s, _| s.voice_helper = Some(path));
    d.wait("the mic", 10, |d| drawn(d, "voice-mic"));
}

#[gpui::test]
fn recording_row_replaces_chips(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let mut d = ready(cx, "basic");
    let send = d.cx.debug_bounds("send").expect("send is drawn");
    let model = d.cx.debug_bounds("model-button").expect("the controls are drawn");
    toggle(&mut d);
    d.wait("listening", 10, |d| phase(d) == Some(VoicePhase::Listening));
    assert!(drawn(&mut d, "voice-row"));
    click_at(&mut d, model.center());
    assert!(d.read(|s| s.popup.is_none()), "the controls are gone");
    // The tick is where send was: it finishes, and sends nothing.
    click_at(&mut d, send.center());
    wait_done(&mut d, 10);
    assert_eq!(text(&mut d), SENTENCE);
    assert!(d.read(|s| s.current_thread().unwrap().is_blank()), "nothing was sent");
}

#[gpui::test]
fn live_text_shows_words(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let mut d = ready(cx, "basic");
    type_in(&mut d, "Please");
    toggle(&mut d);
    d.wait("a final", 10, |d| heard(d));
    assert!(drawn(&mut d, "voice-live"));
    // What the live element draws: the text around the words, and the words.
    let shown = d.cx.update(|_, cx| {
        let s = d.ws.read(cx);
        super::super::voice_view::live_text(&s.voice.as_ref().unwrap().dictation, s.composer.read(cx).chips()).0
    });
    assert!(shown.starts_with("Please Run the tests"), "{shown:?}");
    // The input is out of the tree: typing goes nowhere, keys still reach the composer.
    type_in(&mut d, "zz");
    d.keys("escape");
    assert_eq!(phase(&mut d), None);
    assert_eq!(text(&mut d), "Please");
}

#[gpui::test]
fn notice_has_open_settings(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let mut d = ready(cx, "mic_denied");
    // Typed first, as the denial waits for an edit.
    type_in(&mut d, "draft");
    toggle(&mut d);
    d.wait("the denial", 10, |d| notice(d).is_some());
    assert!(drawn(&mut d, "voice-notice"));
    assert!(drawn(&mut d, "voice-open-settings"));
    // The notice belongs to the thread it happened on.
    let shows = |d: &mut Driver<'_>, id: usize| {
        d.cx.update(|_, cx| d.ws.read(cx).voice_notice_line(id, crate::theme::palette(cx)).is_some())
    };
    let first = d.read(|s| s.current_thread().unwrap().id);
    start_another_thread(&mut d);
    let second = d.read(|s| s.current_thread().unwrap().id);
    assert_ne!(first, second);
    assert!(shows(&mut d, first));
    assert!(!shows(&mut d, second));
}

#[gpui::test]
fn keys_cannot_edit_while_recording(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let mut d = ready(cx, "basic");
    // Up on an empty composer would recall this.
    d.act(|s, _| {
        let thread = s.current_thread_mut().unwrap();
        thread.blocks.push(crate::model::Block::User(crate::model::Message::now("earlier prompt")));
    });
    toggle(&mut d);
    d.wait("listening", 10, |d| phase(d) == Some(VoicePhase::Listening));
    for keys in ["up", "down", "shift-enter", "tab", "shift-tab", "cmd-shift-7", "alt-shift-up", "backspace", "cmd-z"] {
        d.keys(keys);
    }
    type_in(&mut d, "zz");
    assert!(phase(&mut d).is_some(), "still recording");
    toggle(&mut d);
    wait_done(&mut d, 10);
    assert_eq!(text(&mut d), SENTENCE);
}

#[gpui::test]
fn enter_ticks_over_an_open_command_menu(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let mut d = ready(cx, "basic");
    // "/pro" opens the menu on `prototype`; Enter would fill it in.
    set_text(&mut d, "/pro", 4);
    toggle(&mut d);
    d.wait("listening", 10, |d| phase(d) == Some(VoicePhase::Listening));
    d.keys("enter");
    wait_done(&mut d, 10);
    assert_eq!(text(&mut d), format!("/pro {SENTENCE}"));
}

/// The text of `thread`'s composer, shown or kept as a draft.
fn text_of(d: &mut Driver<'_>, thread: usize) -> String {
    d.cx.update(|_, cx| {
        let s = d.ws.read(cx);
        if s.draft_owner == Some(thread) {
            s.composer.read(cx).value().to_string()
        } else {
            s.drafts.get(&thread).map(|draft| draft.text.clone()).unwrap_or_default()
        }
    })
}

#[gpui::test]
fn keys_in_another_thread_leave_a_finishing_recording(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let mut d = ready(cx, "hang");
    // Typed first: the words follow it in this thread's draft.
    type_in(&mut d, "Note:");
    let first = d.read(|s| s.current_thread().unwrap().id);
    toggle(&mut d);
    d.wait("a final", 10, |d| heard(d));
    start_another_thread(&mut d);
    assert_ne!(d.read(|s| s.current_thread().unwrap().id), first);
    // The hung helper keeps the old thread's recording finishing for 2 s.
    assert_eq!(phase(&mut d), Some(VoicePhase::Finishing));
    let sessions = d.read(|s| s.voice_sessions);
    d.keys("escape");
    assert_eq!(phase(&mut d), Some(VoicePhase::Finishing), "Escape here keeps the other thread's words");
    // No second helper while the first is still alive.
    d.keys("ctrl-space");
    assert_eq!(d.read(|s| s.voice_sessions), sessions);
    type_in(&mut d, "hi");
    d.keys("enter");
    assert!(!d.read(|s| s.current_thread().unwrap().is_blank()), "Enter sent this thread's text");
    assert_eq!(text(&mut d), "");
    wait_done(&mut d, 4);
    assert_eq!(text_of(&mut d, first), "Note: Hello");
}

#[gpui::test]
fn typing_into_the_workspace_does_not_reach_the_composer(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let mut d = ready(cx, "basic");
    toggle(&mut d);
    d.wait("a final", 10, |d| heard(d));
    // A click on the transcript takes focus from the composer to the workspace.
    let ws = d.ws.clone();
    d.cx.update(|window, cx| {
        let focus = ws.read(cx).focus.clone();
        focus.focus(window, cx);
    });
    d.settle();
    type_in(&mut d, "x");
    d.keys("cmd-v");
    toggle(&mut d);
    wait_done(&mut d, 10);
    assert_eq!(text(&mut d), SENTENCE);
}

#[gpui::test]
fn stopping_while_getting_ready_shows_no_notice(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let mut d = ready(cx, "preparing");
    toggle(&mut d);
    std::thread::sleep(Duration::from_millis(300));
    d.settle();
    assert_eq!(phase(&mut d), Some(VoicePhase::Preparing));
    toggle(&mut d);
    wait_done(&mut d, 4);
    assert_eq!(notice(&mut d), None);
    assert_eq!(text(&mut d), "");
}

#[gpui::test]
fn dictates_after_an_emoji_mid_text(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let mut d = ready(cx, "basic");
    set_text(&mut d, "héllo 🙂 end", "héllo 🙂 ".len());
    toggle(&mut d);
    d.wait("listening", 10, |d| phase(d) == Some(VoicePhase::Listening));
    toggle(&mut d);
    wait_done(&mut d, 10);
    assert_eq!(text(&mut d), format!("héllo 🙂 {SENTENCE} end"));
    let cursor = d.cx.update(|_, cx| d.ws.read(cx).composer.read(cx).cursor());
    assert_eq!(cursor, format!("héllo 🙂 {SENTENCE}").len());
}

#[gpui::test]
fn replaces_a_selection_after_an_emoji(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let mut d = ready(cx, "basic");
    set_text(&mut d, "héllo 🙂 DROP end", "héllo 🙂 DROP".len());
    for _ in 0.."DROP".len() {
        d.keys("shift-left");
    }
    toggle(&mut d);
    d.wait("listening", 10, |d| phase(d) == Some(VoicePhase::Listening));
    toggle(&mut d);
    wait_done(&mut d, 10);
    assert_eq!(text(&mut d), format!("héllo 🙂 {SENTENCE} end"));
    let cursor = d.cx.update(|_, cx| d.ws.read(cx).composer.read(cx).cursor());
    assert_eq!(cursor, format!("héllo 🙂 {SENTENCE}").len());
}

#[gpui::test]
fn multiline_dictation_keeps_voice_row_inside_composer_card(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let mut d = ready(cx, "basic");
    toggle(&mut d);
    d.wait("listening", 10, |d| phase(d) == Some(VoicePhase::Listening));
    let cases = [
        ("1line", "Short test sentence."),
        ("4lines", "This is a long dictated sentence that wraps across several lines inside the composer card so we can verify that the live transcript and control dock never clip each other. It has about four lines of text to inspect exact bounds."),
        ("15lines", "This is a long dictated sentence that wraps across several lines inside the composer card so we can verify that the live transcript and control dock never clip each other. "),
    ];
    for (name, sample) in cases {
        let text = if name == "15lines" { sample.repeat(6) } else { sample.to_string() };
        d.act(|s, _| {
            if let Some(voice) = s.voice.as_mut() {
                voice.dictation.apply(&crate::voice::VoiceEvent::Replace {
                    settled: text.clone(),
                    volatile: "still speaking".into(),
                });
            }
        });
        d.cx.update(|_, cx| cx.refresh_windows());
        d.settle();
        let card = d.cx.debug_bounds("composer").expect("composer bounds");
        let live = d.cx.debug_bounds("voice-live").expect("voice-live bounds");
        let row = d.cx.debug_bounds("voice-row").expect("voice-row bounds");
        assert!(row.size.height >= px(45.0), "{name}: voice-row shrank: {row:?}");
        assert!(row.top() >= live.bottom() - px(0.5), "{name}: voice-row overlaps voice-live");
        assert!(row.bottom() <= card.bottom() + px(0.5), "{name}: voice-row clipped by composer-card");
    }
    let card = d.cx.debug_bounds("composer").expect("composer bounds");
    let live = d.cx.debug_bounds("voice-live").expect("voice-live bounds");
    let row = d.cx.debug_bounds("voice-row").expect("voice-row bounds");
    assert!(
        row.size.height >= px(45.0),
        "voice-row shrank: card={card:?} live={live:?} row={row:?}"
    );
    assert!(
        row.top() >= live.bottom() - px(0.5),
        "voice-row overlaps voice-live: card={card:?} live={live:?} row={row:?}"
    );
    assert!(
        row.bottom() <= card.bottom() + px(0.5),
        "voice-row clipped by composer-card: card={card:?} live={live:?} row={row:?}"
    );
}

