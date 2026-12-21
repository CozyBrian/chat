//! Question cards: the agent's questions, answered from the keyboard or by
//! pointer, and the inputs for the typed answers.
use super::*;

impl Workspace {
    /// Pick or unpick one choice of a question the agent asked.
    pub(super) fn pick(&mut self, thread: usize, ask: u64, field: String, value: String, cx: &mut Context<Self>) {
        let Some((p, i)) = self.thread_at(thread) else { return };
        let thread = &mut self.projects[p].threads[i];
        let id = thread.id;
        for block in &mut thread.blocks {
            if let Block::Ask(a) = block
                && a.id == ask
                && a.outcome.is_none()
            {
                a.toggle(&field, &value);
            }
        }
        self.ask_errors.remove(&(id, ask));
        cx.notify();
    }
    /// Send the answers to a set of questions, or with `skip`, decline them.
    pub(super) fn reply(&mut self, thread: usize, ask: u64, skip: bool, cx: &mut Context<Self>) {
        let Some((p, i)) = self.thread_at(thread) else { return };
        let id = thread;
        let typed: HashMap<String, String> = self
            .ask_inputs
            .iter()
            .filter(|((t, a, _), _)| *t == id && *a == ask)
            .map(|((_, _, field), input)| (field.clone(), input.read(cx).value().to_string()))
            .collect();
        let thread = &mut self.projects[p].threads[i];
        let Some(a) = thread.blocks.iter_mut().find_map(|b| match b {
            Block::Ask(a) if a.id == ask && a.outcome.is_none() => Some(a),
            _ => None,
        }) else {
            return;
        };
        let replies = if skip {
            None
        } else {
            match a.replies(|field| typed.get(field).cloned().unwrap_or_default()) {
                Ok(replies) => Some(replies),
                Err(error) => {
                    self.ask_errors.insert((id, ask), error);
                    cx.notify();
                    return;
                }
            }
        };
        a.outcome = Some(match &replies {
            Some(replies) => crate::model::AskOutcome::Answered(a.shown(replies)),
            None => crate::model::AskOutcome::Skipped,
        });
        thread.send(Command::Reply { id: ask, replies });
        if !thread.awaiting_user() && thread.state == ThreadState::Waiting {
            thread.state = ThreadState::Running;
        }
        self.ask_errors.remove(&(id, ask));
        self.ask_inputs.retain(|(t, a, _), _| !(*t == id && *a == ask));
        self.save_soon(cx);
        cx.notify();
    }
    /// The showing thread's first unanswered set of questions, which takes keys.
    pub(super) fn waiting_ask(&self) -> Option<(usize, &crate::model::Ask)> {
        let thread = self.current_thread()?;
        thread.blocks.iter().find_map(|b| match b {
            Block::Ask(a) if a.outcome.is_none() => Some((thread.id, a)),
            _ => None,
        })
    }
    /// Where the keys are in the waiting card, made to fit it: question and choice.
    pub(super) fn ask_position(&self) -> Option<(usize, u64, usize, usize)> {
        let (thread, ask) = self.waiting_ask()?;
        let (question, choice) = match self.ask_cursor {
            Some((t, a, q, c)) if t == thread && a == ask.id && q < ask.questions.len() => (q, c),
            _ => (0, 0),
        };
        let choice = choice.min(choice_count(&ask.questions[question].kind).saturating_sub(1));
        Some((thread, ask.id, question, choice))
    }
    /// Put the cursor on the question it's at: its picked choice, or its first,
    /// or for a typed answer, its input.
    pub(super) fn ask_cursor_start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((thread, id, question, _)) = self.ask_position() else { return };
        let Some((_, ask)) = self.waiting_ask() else { return };
        let q = &ask.questions[question];
        let picked = ask.picks.get(&q.field).and_then(|p| p.first()).cloned();
        let values = choice_values(&q.kind);
        let choice = picked.and_then(|p| values.iter().position(|v| *v == p)).unwrap_or(0);
        let field = q.field.clone();
        self.ask_cursor = Some((thread, id, question, choice));
        self.focus_ask_cursor(&field, window, cx);
    }
    /// Give the keys to the cursor's question: its input when it's typed, else the card.
    fn focus_ask_cursor(&mut self, field: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some((thread, id, _, _)) = self.ask_cursor else { return };
        match self.ask_inputs.get(&(thread, id, field.to_string())) {
            Some(input) => input.update(cx, |i, cx| i.focus(window, cx)),
            None => self.ask_focus.focus(window, cx),
        }
        cx.notify();
    }
    /// The question whose input has the keys, if one does.
    fn ask_input_focused(&self, window: &Window, cx: &App) -> Option<usize> {
        let (thread, ask) = self.waiting_ask()?;
        ask.questions.iter().position(|q| {
            self.ask_inputs.get(&(thread, ask.id, q.field.clone())).is_some_and(|i| i.read(cx).focus_handle(cx).is_focused(window))
        })
    }
    /// Arrows: the next or previous choice, on into the questions around it.
    pub(super) fn ask_step(&mut self, down: bool, window: &mut Window, cx: &mut Context<Self>) {
        // Arrows inside a typed answer stay the input's.
        if !self.ask_focus.is_focused(window) {
            cx.propagate();
            return;
        }
        let Some((thread, id, question, choice)) = self.ask_position() else { return };
        let Some((_, ask)) = self.waiting_ask() else { return };
        // Every place the cursor can be, in order: each choice, and each input.
        let places: Vec<(usize, usize)> = ask
            .questions
            .iter()
            .enumerate()
            .flat_map(|(q, question)| (0..choice_count(&question.kind).max(1)).map(move |c| (q, c)))
            .collect();
        let at = places.iter().position(|p| *p == (question, choice)).unwrap_or(0);
        let to = if down { (at + 1).min(places.len() - 1) } else { at.saturating_sub(1) };
        let (question, choice) = places[to];
        let field = ask.questions[question].field.clone();
        self.ask_cursor = Some((thread, id, question, choice));
        self.focus_ask_cursor(&field, window, cx);
    }
    /// Tab: the next or previous question.
    pub(super) fn ask_jump(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((thread, id, question, _)) = self.ask_position() else { return };
        let count = self.waiting_ask().map_or(0, |(_, a)| a.questions.len());
        let question = self.ask_input_focused(window, cx).unwrap_or(question);
        let next = if forward { (question + 1) % count } else { (question + count - 1) % count };
        self.ask_cursor = Some((thread, id, next, 0));
        self.ask_cursor_start(window, cx);
    }
    /// Space or Enter: pick the choice under the cursor.
    pub(super) fn ask_pick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ask_focus.is_focused(window) {
            cx.propagate();
            return;
        }
        let Some((thread, id, question, choice)) = self.ask_position() else { return };
        let Some((_, ask)) = self.waiting_ask() else { return };
        let q = &ask.questions[question];
        let Some(value) = choice_values(&q.kind).get(choice).cloned() else { return };
        let field = q.field.clone();
        self.pick(thread, id, field, value, cx);
    }
    /// ⌘ Enter or Escape: send the answers, or skip; then back to the composer.
    pub(super) fn ask_finish(&mut self, skip: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((thread, id, _, _)) = self.ask_position() else { return };
        self.reply(thread, id, skip, cx);
        if self.waiting_ask().is_none_or(|(_, a)| a.id != id) {
            self.ask_cursor = None;
            match self.waiting_ask().map(|(t, a)| (t, a.id)) {
                Some((thread, next)) => {
                    self.ask_cursor = Some((thread, next, 0, 0));
                    self.ask_cursor_start(window, cx);
                }
                None => self.composer.update(cx, |c, cx| c.focus(window, cx)),
            }
        }
    }
    /// Give each text field of the showing thread's waiting questions an input,
    /// and let go of those whose questions are settled.
    pub(super) fn prepare_ask_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The thread in the chat, and those open in tabs beside it.
        let mut shown: Vec<usize> = self.current_thread().map(|t| t.id).into_iter().collect();
        let rows: Vec<i64> = self.child_inputs.keys().copied().chain(self.popout_threads().map(|(row, _)| row)).collect();
        shown.extend(rows.into_iter().filter_map(|row| self.thread_by_row_anywhere(row)).map(|(p, i)| self.projects[p].threads[i].id));
        for id in shown {
            self.prepare_ask_inputs_for(id, window, cx);
        }
    }
    fn prepare_ask_inputs_for(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some((p, i)) = self.thread_at(id) else { return };
        let thread = &self.projects[p].threads[i];
        let mut wanted = Vec::new();
        for block in &thread.blocks {
            if let Block::Ask(a) = block
                && a.outcome.is_none()
            {
                for q in &a.questions {
                    if matches!(q.kind, agent::QuestionKind::Text | agent::QuestionKind::Number { .. }) {
                        wanted.push((a.id, q.field.clone(), q.prompt.clone()));
                    }
                }
            }
        }
        self.ask_inputs.retain(|(t, a, f), _| *t != id || wanted.iter().any(|(w, g, _)| w == a && g == f));
        for (ask, field, prompt) in wanted {
            let key = (id, ask, field);
            if self.ask_inputs.contains_key(&key) {
                continue;
            }
            let placeholder = prompt.unwrap_or_else(|| "Type an answer…".into());
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
            cx.subscribe_in(&input, window, move |s, _, e: &gpui_component::input::InputEvent, window, cx| {
                if let gpui_component::input::InputEvent::PressEnter { .. } = e {
                    s.reply(id, ask, false, cx);
                    if s.waiting_ask().is_none_or(|(_, a)| a.id != ask) {
                        s.ask_cursor = None;
                        s.composer.update(cx, |c, cx| c.focus(window, cx));
                    }
                }
            })
            .detach();
            self.ask_inputs.insert(key, input);
        }
    }
}

/// How many choices a question offers the cursor; none for a typed answer.
fn choice_count(kind: &agent::QuestionKind) -> usize {
    choice_values(kind).len()
}

/// The values of a question's choices, in the order they're drawn.
fn choice_values(kind: &agent::QuestionKind) -> Vec<String> {
    match kind {
        agent::QuestionKind::Single(c) | agent::QuestionKind::Multi(c) => c.iter().map(|c| c.value.clone()).collect(),
        agent::QuestionKind::Yes => vec!["true".into(), "false".into()],
        _ => Vec::new(),
    }
}
