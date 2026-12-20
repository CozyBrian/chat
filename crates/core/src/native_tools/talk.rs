//! Tools that are about the conversation rather than the project: asking the
//! person structured questions, and keeping a visible checklist of the work.
//! Neither changes a file, and neither is a permission: a question is the
//! model asking for a decision, not for leave to act.
use super::{Access, Action, Checked, Output, Stage, Status, permission::Request};
use crate::agent::{Kind, Pick, Question, QuestionKind, Reply, Step};
use serde::Deserialize;
use serde_json::json;

/// How many questions one call may put, and how many choices one may offer.
const QUESTIONS: usize = 4;
const OPTIONS: usize = 12;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AskArgs {
    questions: Vec<AskOne>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AskOne {
    question: String,
    header: Option<String>,
    options: Vec<AskOption>,
    multiple: bool,
    custom: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AskOption {
    label: String,
    description: Option<String>,
}

/// Questions ready to be put: as the form draws them, and as the model wrote them.
pub struct Asked {
    pub message: String,
    pub questions: Vec<Question>,
    asked: Vec<String>,
}

pub(super) fn ask(args: AskArgs) -> Result<Checked, Output> {
    if args.questions.is_empty() || args.questions.len() > QUESTIONS {
        return Err(Output::error(format!("Ask between 1 and {QUESTIONS} questions at a time.")));
    }
    let mut questions = Vec::new();
    let mut asked = Vec::new();
    for (i, one) in args.questions.into_iter().enumerate() {
        let prompt = one.question.trim().to_string();
        if prompt.is_empty() {
            return Err(Output::error("A question is empty."));
        }
        if one.options.len() > OPTIONS {
            return Err(Output::error(format!("Offer at most {OPTIONS} options per question.")));
        }
        let picks: Vec<Pick> = one
            .options
            .into_iter()
            .map(|o| Pick { value: o.label.trim().to_string(), label: o.label.trim().to_string(), description: o.description.filter(|d| !d.trim().is_empty()) })
            .filter(|p| !p.value.is_empty())
            .collect();
        let field = format!("q{}", i + 1);
        let title = one.header.map(|h| h.trim().to_string()).filter(|h| !h.is_empty());
        let kind = match (picks.is_empty(), one.multiple) {
            (true, _) => QuestionKind::Text,
            (false, true) => QuestionKind::Multi(picks.clone()),
            (false, false) => QuestionKind::Single(picks.clone()),
        };
        let open = picks.is_empty();
        questions.push(Question { field: field.clone(), title, prompt: Some(prompt.clone()), kind, required: open || !one.custom });
        // A choice that may be answered in the person's own words gets a field for them.
        if one.custom && !open {
            questions.push(Question {
                field: format!("{field}_other"),
                title: Some("Other".into()),
                prompt: Some("Or answer in your own words".into()),
                kind: QuestionKind::Text,
                required: false,
            });
        }
        asked.push(prompt);
    }
    let count = asked.len();
    let title = if count == 1 { format!("Ask: {}", super::clip(&asked[0], 80)) } else { format!("Ask {count} questions") };
    let message = if count == 1 { String::new() } else { "The agent has some questions.".into() };
    let action = Action::Ask(Asked { message, questions, asked });
    Ok(Checked::new(title, Kind::Other, Access::Read, Vec::new(), vec![Request::new("question", vec!["*".into()])], Stage::Ready { diffs: Vec::new(), action }))
}

impl Asked {
    /// What the model is told of the person's answers, or that there were none.
    pub fn answered(&self, replies: Option<Vec<(String, Reply)>>) -> Output {
        let Some(replies) = replies else {
            return Output::failed(
                Status::Cancelled,
                "The user dismissed the questions without answering. Don't ask again straight away; go on with what you know, or say what you need.",
            );
        };
        let text = |reply: &Reply| match reply {
            Reply::Text(text) => json!(text),
            Reply::Picks(picks) => json!(picks),
            Reply::Yes(yes) => json!(yes),
            Reply::Integer(n) => json!(n),
            Reply::Number(n) => json!(n),
        };
        let mut answers = Vec::new();
        let mut shown = Vec::new();
        for (i, question) in self.asked.iter().enumerate() {
            let field = format!("q{}", i + 1);
            let picked = replies.iter().find(|(f, _)| *f == field).map(|(_, r)| text(r));
            let other = replies.iter().find(|(f, _)| *f == format!("{field}_other")).map(|(_, r)| text(r)).filter(|v| v.as_str().is_none_or(|s| !s.trim().is_empty()));
            let answer = match (picked, other) {
                (Some(picked), Some(other)) => json!({ "picked": picked, "own_words": other }),
                (Some(picked), None) => picked,
                (None, Some(other)) => other,
                (None, None) => serde_json::Value::Null,
            };
            shown.push(format!("{question} → {}", if answer.is_null() { "(no answer)".into() } else { answer.to_string() }));
            answers.push(json!({ "question": question, "answer": answer }));
        }
        Output::ok(json!({ "answers": answers })).shown(shown.join("\n"))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SubagentArgs {
    prompt: String,
    role: String,
}

/// The roles a subagent can be started in. Only one, and it only looks.
pub const ROLES: [&str; 1] = ["explore"];

pub(super) fn subagent(args: SubagentArgs) -> Result<Checked, Output> {
    let prompt = args.prompt.trim().to_string();
    if prompt.is_empty() {
        return Err(Output::error("Say what the subagent is to find out."));
    }
    if !ROLES.contains(&args.role.as_str()) {
        return Err(Output::error(format!("There is no subagent role `{}`. Use one of: {}.", args.role, ROLES.join(", "))));
    }
    let title = format!("Explore: {}", super::clip(&prompt, 80));
    let action = Action::Subagent { prompt, role: args.role.clone() };
    Ok(Checked::new(title, Kind::Other, Access::Read, Vec::new(), vec![Request::new("subagent", vec![args.role])], Stage::Ready { diffs: Vec::new(), action }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TodoArgs {
    todos: Vec<TodoItem>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TodoItem {
    content: String,
    status: TodoStatus,
}

#[derive(Deserialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "snake_case")]
enum TodoStatus {
    Pending,
    InProgress,
    Completed,
    Cancelled,
}

pub(super) fn todo(args: TodoArgs) -> Result<Checked, Output> {
    if args.todos.len() > 50 {
        return Err(Output::error("Keep the list to at most 50 items."));
    }
    let steps: Vec<(Step, String)> = args
        .todos
        .iter()
        .filter(|t| !t.content.trim().is_empty())
        .map(|t| match t.status {
            TodoStatus::Pending => (Step::Todo, t.content.trim().to_string()),
            TodoStatus::InProgress => (Step::Doing, t.content.trim().to_string()),
            TodoStatus::Completed => (Step::Done, t.content.trim().to_string()),
            TodoStatus::Cancelled => (Step::Done, format!("{} (cancelled)", t.content.trim())),
        })
        .collect();
    let done = args.todos.iter().filter(|t| matches!(t.status, TodoStatus::Completed | TodoStatus::Cancelled)).count();
    let title = format!("Plan · {done}/{} done", steps.len());
    let action = Action::Todo(steps);
    Ok(Checked::new(title, Kind::Think, Access::Read, Vec::new(), vec![Request::new("todo", vec!["*".into()])], Stage::Ready { diffs: Vec::new(), action }))
}

/// The list as the model is told it was kept.
pub(super) fn listed(steps: &[(Step, String)]) -> Output {
    let open = steps.iter().filter(|(s, _)| *s != Step::Done).count();
    Output::ok(json!({ "items": steps.len(), "open": open, "message": "The list is shown to the user. Send the whole list again when it changes." }))
        .shown(steps.iter().map(|(s, t)| format!("{} {t}", match s { Step::Todo => "☐", Step::Doing => "◐", Step::Done => "☑" })).collect::<Vec<_>>().join("\n"))
}

#[cfg(test)]
mod tests {
    use super::super::{Mode, check, permission::Decision, testing::*};
    use super::*;

    #[tokio::test]
    async fn questions_become_a_form_and_its_answers_come_back_by_question() {
        let project = Project::new("ask");
        let workspace = project.workspace();
        let arguments = json!({"questions": [
            {"question": "Which database?", "header": "Storage", "options": [{"label": "SQLite", "description": "One file"}, {"label": "Postgres", "description": null}], "multiple": false, "custom": true},
            {"question": "Which platforms?", "header": null, "options": [{"label": "macOS", "description": null}, {"label": "Linux", "description": null}], "multiple": true, "custom": false},
            {"question": "Anything else?", "header": null, "options": [], "multiple": false, "custom": false},
        ]});
        for mode in Mode::ALL {
            let checked = check(&workspace, mode, "question", &arguments.to_string()).await.unwrap();
            assert!(!checked.mutates() && checked.decision() == Decision::Allow, "a question is not a permission, in {mode:?}");
        }
        let prepared = ready(&workspace, Mode::Plan, "question", arguments).await;
        let asked = prepared.asking().expect("a question to put");
        let fields: Vec<(&str, bool)> = asked.questions.iter().map(|q| (q.field.as_str(), q.required)).collect();
        assert_eq!(fields, [("q1", false), ("q1_other", false), ("q2", true), ("q3", true)]);
        assert!(matches!(&asked.questions[0].kind, QuestionKind::Single(picks) if picks.len() == 2 && picks[0].description.as_deref() == Some("One file")));
        assert!(matches!(&asked.questions[2].kind, QuestionKind::Multi(_)) && asked.questions[3].kind == QuestionKind::Text);
        let answered = asked.answered(Some(vec![
            ("q1_other".into(), Reply::Text("DuckDB".into())),
            ("q2".into(), Reply::Picks(vec!["macOS".into(), "Linux".into()])),
            ("q3".into(), Reply::Text("No".into())),
        ]));
        let told = body(&answered);
        assert_eq!(told["answers"], json!([
            {"question": "Which database?", "answer": "DuckDB"},
            {"question": "Which platforms?", "answer": ["macOS", "Linux"]},
            {"question": "Anything else?", "answer": "No"},
        ]));
        assert_eq!(asked.answered(None).status, Status::Cancelled);
        for bad in [json!({"questions": []}), json!({"questions": [{"question": " ", "header": null, "options": [], "multiple": false, "custom": false}]})] {
            assert_eq!(call(&workspace, Mode::Build, "question", bad).await.status, Status::Error);
        }
    }

    #[tokio::test]
    async fn a_todo_list_is_kept_as_the_threads_plan() {
        let project = Project::new("todo");
        let workspace = project.workspace();
        let arguments = json!({"todos": [
            {"content": "Read the parser", "status": "completed"},
            {"content": "Fix the sign", "status": "in_progress"},
            {"content": "Run the tests", "status": "pending"},
            {"content": "Rewrite it in Go", "status": "cancelled"},
        ]});
        let prepared = ready(&workspace, Mode::Plan, "todo", arguments).await;
        assert_eq!(prepared.title, "Plan · 2/4 done");
        assert_eq!(
            prepared.plan().unwrap(),
            [
                (Step::Done, "Read the parser".to_string()),
                (Step::Doing, "Fix the sign".to_string()),
                (Step::Todo, "Run the tests".to_string()),
                (Step::Done, "Rewrite it in Go (cancelled)".to_string()),
            ]
        );
        let done = prepared.run(&workspace, &super::super::Cancel::default(), &|_| {}).await;
        assert_eq!((body(&done)["items"].as_u64(), body(&done)["open"].as_u64()), (Some(4), Some(2)));
    }
}
