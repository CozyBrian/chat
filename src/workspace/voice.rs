//! Dictation into the composer: one helper session at a time, for the thread
//! whose composer is shown. The words are written in one edit when it ends.

use super::*;
use crate::voice::{Probe, VoiceError, VoiceEvent, VoiceSession, dictation::Dictation, probe};
use std::collections::VecDeque;
use std::ops::Range;

/// Level readings kept for the waveform (wide enough to span full composer width).
const LEVELS: usize = 180;
/// How long `NothingHeard` and `Failed` stay up.
const NOTICE_FOR: Duration = Duration::from_secs(4);
/// How long a stopped Apple Speech helper gets to send its last words and `done`.
const DONE_WAIT: Duration = Duration::from_secs(2);
/// Batch local models and two-stage refine passes (e.g. Parakeet -> Qwen3-ASR)
/// can take several seconds after stop, especially on the first warm-up.
const HANDY_DONE_WAIT: Duration = Duration::from_secs(25);
/// At most one repaint per frame for level readings alone.
const REPAINT: Duration = Duration::from_millis(16);
/// A recording ends on its own after this, as a tick.
pub(crate) const VOICE_CAP: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VoicePhase {
    Preparing,
    Listening,
    Finishing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VoiceNotice {
    NothingHeard,
    MicDenied,
    SpeechDenied,
    Failed,
}

pub(crate) struct VoiceState {
    /// The thread's id: the composer shows its draft until another thread is picked.
    pub(crate) thread: usize,
    /// The composer's text when recording began; the saved range is into it.
    original: String,
    pub(crate) session: VoiceSession,
    pub(crate) dictation: Dictation,
    pub(crate) phase: VoicePhase,
    pub(crate) preparing_progress: Option<f32>,
    pub(crate) using_handy: bool,
    /// Reached Listening; stopped before it, silence is not news.
    listened: bool,
    pub(crate) started: Instant,
    pub(crate) levels: VecDeque<f32>,
    generation: u64,
    painted: Instant,
    _cap: Task<()>,
}

impl Workspace {
    /// Whether the helper can run here. The first call probes it in the
    /// background; until it answers, this is false.
    pub(crate) fn voice_available(&mut self, cx: &mut Context<Self>) -> bool {
        if let Some((helper, answer)) = &self.voice_probe
            && *helper == self.voice_helper
        {
            return answer.unwrap_or(false);
        }
        let Some(helper) = self.voice_helper.clone() else {
            self.voice_probe = Some((None, Some(false)));
            return false;
        };
        self.voice_probe = Some((Some(helper.clone()), None));
        cx.spawn(async move |this, cx| {
            let path = helper.clone();
            let ok = cx
                .background_executor()
                .spawn(async move { probe(&path) == Probe::Available })
                .await;
            let _ = this.update(cx, |s, cx| {
                if let Some((Some(probed), answer)) = &mut s.voice_probe
                    && *probed == helper
                {
                    *answer = Some(ok);
                    cx.notify();
                }
            });
        })
        .detach();
        false
    }

    /// ⌃Space or the mic: start, or finish what is recording. While the last
    /// words settle, it does nothing.
    pub(crate) fn toggle_voice(&mut self, _: &ToggleVoice, window: &mut Window, cx: &mut Context<Self>) {
        match self.voice.as_ref().map(|v| v.phase) {
            Some(VoicePhase::Finishing) => {}
            Some(_) => self.finish_voice(cx),
            None => self.start_voice(window, cx),
        }
    }

    /// Whether the thread shown has a recording; another thread's may still be finishing.
    pub(super) fn voice_shown(&self) -> bool {
        self.current_thread().and_then(|t| self.voice_on(t.id)).is_some()
    }

    /// Escape while recording drops the words; otherwise the key goes on.
    pub(crate) fn cancel_voice_action(&mut self, _: &CancelVoice, _: &mut Window, cx: &mut Context<Self>) {
        if self.voice_shown() {
            self.cancel_voice(cx);
        } else {
            cx.propagate();
        }
    }

    fn voice_project_vocab(&self) -> Vec<String> {
        let mut vocab = Vec::new();
        let proj_name = self.current_project().name.trim();
        if !proj_name.is_empty() && proj_name != "Chats" {
            vocab.push(proj_name.to_string());
        }
        if let Some(index) = &self.mention_index {
            for item in &index.items {
                let label = item.label.trim();
                let distinctive = label.contains(['.', '_', '-', '/'])
                    || label.chars().skip(1).any(char::is_uppercase);
                if label.len() >= 4 && label.len() <= 48 && distinctive {
                    vocab.push(label.to_string());
                    if vocab.len() >= 160 {
                        break;
                    }
                }
            }
        }
        vocab
    }

    fn start_voice(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.voice_notice = None;
        if !self.voice_available(cx) {
            return;
        }
        let (Some(helper), Some(thread)) = (self.voice_helper.clone(), self.current_thread().map(|t| t.id)) else {
            return;
        };
        let (original, selection) = {
            let input = self.composer.read(cx);
            (input.value().to_string(), input.selection())
        };

        let try_handy = !cfg!(test)
            && matches!(
                self.settings.voice_engine,
                crate::settings::VoiceEngine::Auto | crate::settings::VoiceEngine::Handy
            );
        let handy_started = if try_handy
            && crate::voice::handy::is_available()
            && let Some(handy_bin) = crate::voice::handy::find_handy_binary()
        {
            VoiceSession::start_handy(&helper, &handy_bin, self.settings.voice_handy_model.clone()).ok()
        } else {
            None
        };

        let (using_handy, session, mut rx) = match handy_started {
            Some((session, rx)) => (true, session, rx),
            None => match VoiceSession::start(&helper, &[]) {
                Ok((session, rx)) => (false, session, rx),
                Err(_) => return self.show_voice_notice(VoiceNotice::Failed, thread, cx),
            },
        };
        let vocab = self.voice_project_vocab();
        self.voice_sessions += 1;
        let generation = self.voice_sessions;
        let cap = self.voice_cap;
        let cap = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(cap).await;
            let _ = this.update(cx, |s, cx| s.finish_voice(cx));
        });
        cx.spawn_in(window, async move |this, cx| {
            while let Some(first) = rx.next().await {
                let mut batch = vec![first];
                while let Ok(event) = rx.try_recv() {
                    batch.push(event);
                }
                if this
                    .update_in(cx, |s, window, cx| s.voice_events(generation, batch, window, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        self.voice = Some(VoiceState {
            thread,
            dictation: Dictation::begin_with_vocab(&original, selection, vocab),
            original,
            session,
            phase: VoicePhase::Preparing,
            preparing_progress: None,
            using_handy,
            listened: false,
            started: Instant::now(),
            levels: VecDeque::with_capacity(LEVELS),
            generation,
            painted: Instant::now(),
            _cap: cap,
        });
        cx.notify();
    }

    /// Ask the helper for its last words; they are written when it is done,
    /// or after `DONE_WAIT`, when it is killed.
    pub(crate) fn finish_voice(&mut self, cx: &mut Context<Self>) {
        let Some(voice) = self.voice.as_mut().filter(|v| v.phase != VoicePhase::Finishing) else {
            return;
        };
        let wait = if voice.using_handy { HANDY_DONE_WAIT } else { DONE_WAIT };
        let play_stop = voice.listened;
        voice.phase = VoicePhase::Finishing;
        voice.session.stop();
        voice.session.kill_after(wait);
        if play_stop && let Some(wav) = self.settings.voice_sound.stop_wav() {
            crate::notify::play_wav(wav);
        }
        cx.notify();
    }

    /// Stop at once and write nothing.
    pub(crate) fn cancel_voice(&mut self, cx: &mut Context<Self>) {
        if let Some(mut voice) = self.voice.take() {
            voice.session.cancel();
            cx.notify();
        }
    }

    /// Finish when the shown thread changes away from the recording one.
    pub(super) fn voice_leaves_thread(&mut self, id: Option<usize>, cx: &mut Context<Self>) {
        if self.voice.as_ref().is_some_and(|v| Some(v.thread) != id) {
            self.finish_voice(cx);
        }
    }

    /// An edit takes a denied notice away; another thread's draft filling the composer doesn't.
    pub(super) fn voice_edited(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.voice_refilled) {
            return;
        }
        if matches!(self.voice_notice, Some((VoiceNotice::MicDenied | VoiceNotice::SpeechDenied, _, _))) {
            self.voice_notice = None;
            cx.notify();
        }
    }

    fn voice_events(&mut self, generation: u64, events: Vec<VoiceEvent>, window: &mut Window, cx: &mut Context<Self>) {
        let start_wav = self.settings.voice_sound.start_wav();
        let Some(voice) = self.voice.as_mut().filter(|v| v.generation == generation) else {
            return;
        };
        let levels_only = events.iter().all(|e| matches!(e, VoiceEvent::Level(_)));
        for event in events {
            let end = match &event {
                VoiceEvent::Ready => {
                    if voice.phase == VoicePhase::Preparing {
                        voice.phase = VoicePhase::Listening;
                        voice.preparing_progress = None;
                        voice.listened = true;
                        if let Some(wav) = start_wav {
                            crate::notify::play_wav(wav);
                        }
                    }
                    continue;
                }
                VoiceEvent::Preparing(progress) => {
                    voice.preparing_progress = *progress;
                    continue;
                }
                VoiceEvent::Level(level) => {
                    if voice.levels.len() == LEVELS {
                        voice.levels.pop_front();
                    }
                    voice.levels.push_back(*level);
                    continue;
                }
                VoiceEvent::Volatile(_) | VoiceEvent::Final(_) | VoiceEvent::Replace { .. } => {
                    voice.dictation.apply(&event);
                    continue;
                }
                VoiceEvent::Done => None,
                // A helper killed after a stop is a finish; otherwise it failed.
                VoiceEvent::Exited => (voice.phase != VoicePhase::Finishing).then_some(VoiceNotice::Failed),
                VoiceEvent::Error { code, .. } => Some(match code {
                    VoiceError::MicDenied => VoiceNotice::MicDenied,
                    VoiceError::SpeechDenied => VoiceNotice::SpeechDenied,
                    _ => VoiceNotice::Failed,
                }),
            };
            return self.end_voice(end, window, cx);
        }
        if !levels_only || voice.painted.elapsed() >= REPAINT {
            voice.painted = Instant::now();
            cx.notify();
        }
    }

    /// Write what was heard into the composer as one edit, then show `notice`,
    /// or `NothingHeard` when nothing was after listening began. When another
    /// thread has been picked meanwhile, the words go into this one's draft.
    fn end_voice(&mut self, notice: Option<VoiceNotice>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(voice) = self.voice.take() else { return };
        let thread = voice.thread;
        let listened = voice.listened;
        let original = voice.original;
        let shown = self.draft_owner == Some(thread);
        let wrote = voice.dictation.finish().map(|(text, range, cursor)| {
            if shown {
                self.composer.update(cx, |input, cx| {
                    if input.value() != original {
                        // Edited meanwhile: the saved range no longer fits.
                        input.insert_content(composer::Draft::plain(&text), cx);
                    } else {
                        input.replace(range, composer::Draft::plain(&text), cx);
                        input.move_caret(cursor, cx);
                    }
                    input.focus(window, cx);
                });
            } else {
                let draft = self.drafts.entry(thread).or_default();
                *draft = written(draft, &original, range, &text);
            }
        });
        if let Some(notice) = notice.or((listened && wrote.is_none()).then_some(VoiceNotice::NothingHeard)) {
            self.show_voice_notice(notice, thread, cx);
        }
        cx.notify();
    }

    fn show_voice_notice(&mut self, notice: VoiceNotice, thread: usize, cx: &mut Context<Self>) {
        let at = Instant::now();
        self.voice_notice = Some((notice, thread, at));
        cx.notify();
        if matches!(notice, VoiceNotice::NothingHeard | VoiceNotice::Failed) {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(NOTICE_FOR).await;
                let _ = this.update(cx, |s, cx| {
                    if s.voice_notice.is_some_and(|(_, _, shown)| shown == at) {
                        s.voice_notice = None;
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }
}

/// `draft` with dictated `text` in place of `range`, when it is still the
/// `original` the range was taken from; otherwise with `text` at its end.
fn written(draft: &composer::Draft, original: &str, range: Range<usize>, text: &str) -> composer::Draft {
    if draft.text == original {
        let mut out = draft.slice(0..range.start);
        out.push_text(text);
        let rest = draft.slice(range.end..draft.text.len());
        out.text.push_str(&rest.text);
        out.chips.extend(rest.chips);
        return out;
    }
    let mut out = draft.clone();
    if !out.text.is_empty() && !out.text.ends_with(char::is_whitespace) {
        out.push_text(" ");
    }
    out.push_text(text.trim_end());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn words_go_into_a_draft_not_on_show() {
        let draft = composer::Draft::plain("fix the bug");
        let into = written(&draft, "fix the bug", 8..8, "parser ");
        assert_eq!(into.text, "fix the parser bug");
        // Typed into meanwhile: the words go at the end.
        let edited = composer::Draft::plain("fix it");
        assert_eq!(written(&edited, "fix the bug", 4..4, "parser ").text, "fix it parser");
        // A chip keeps its place.
        let mut chipped = composer::Draft::plain("see ");
        chipped.push_chip(chat_widgets::mention::FileMention { label: "main.rs".into(), sent: "src/main.rs".into(), reference: "src/main.rs".into(), icon: "".into(), image: None });
        let original = chipped.text.clone();
        let end = original.len();
        let into = written(&chipped, &original, end..end, " now");
        assert_eq!(into.chips.len(), 1);
        assert!(into.text.ends_with(" now"));
    }
}
