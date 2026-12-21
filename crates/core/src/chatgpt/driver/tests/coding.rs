//! A session with tools, end to end: a scripted model at the other end of
//! real requests, real files in a project of its own, real processes.
use super::*;
use crate::{
    agent::FileDiff,
    chatgpt::testing::{Recorded, call, message, output_stream, reasoning, results},
    native_tools::{
        permission::{self, Effect, Rule},
        testing::Project,
    },
};
use serde_json::{Value, json};

/// A signed-in account, a project to work in, and the permission rules it is worked in under.
struct Bench {
    service: Arc<Service>,
    /// Where the account's sign-in is kept, to start the app again with.
    secrets: Arc<crate::chatgpt::credentials::MemoryStore>,
    accounts: std::path::PathBuf,
    project: Project,
    kept: Arc<Kept>,
    /// The person's rules and saved approvals, as the app keeps them for every thread.
    rules: Arc<permission::Store>,
    /// Plan's own folder for plan files, outside the project, as the app gives it one.
    plans: Arc<Project>,
}

async fn bench(fixture: &Fixture, name: &str) -> Bench {
    let (service, secrets, accounts) = fixture.signed_in(name).await;
    let plans = Arc::new(Project::new(&format!("{name}-plans")));
    Bench { service, secrets, accounts, project: Project::new(name), kept: Arc::default(), rules: permission::Store::memory(), plans }
}

impl Bench {
    fn workspace(&self) -> Workspace {
        Workspace { permissions: Some(self.rules.clone()), ..self.project.workspace() }.with_plans(&self.plans.0)
    }
    fn open(&self, mode: Option<&str>, previous: Option<String>) -> Open {
        let picks = mode.map(|mode| ("mode".to_string(), mode.to_string())).into_iter().collect();
        Open { previous, picks, history: Some(self.kept.clone()), workspace: Some(self.workspace()) }
    }
    async fn chat(&self, mode: &str) -> Chat {
        Chat::open(&self.service, self.open(Some(mode), None)).await
    }
    /// The person's rules for every project, after Chat's defaults.
    fn rule(&self, rules: &[(&str, &str, Effect)]) {
        self.rules.set_rules(None, rules.iter().map(|(action, resource, effect)| Rule::new(action, resource, *effect)).collect());
    }
    /// What has been approved for good in this project.
    fn grants(&self) -> Vec<(String, String)> {
        let saved = self.rules.saved();
        saved.projects.get(&self.workspace().project).map(|p| p.grants.iter().map(|g| (g.action.clone(), g.resource.clone())).collect()).unwrap_or_default()
    }
    /// What is kept of a session, once its writes have landed.
    async fn saved(&self, session: &str) -> Vec<Item> {
        tokio::time::sleep(Duration::from_millis(60)).await;
        self.kept.0.lock().unwrap().get(session).map(|saved| saved.items.clone()).unwrap_or_default()
    }
}

/// How many times the person was asked anything in `events`.
fn questions(events: &[Event]) -> usize {
    events.iter().filter(|e| matches!(e, Event::Permission { .. })).count()
}

/// Every call that was written down as begun has its result after it, and which calls those were.
fn begun_and_finished(kept: &[Item]) -> Vec<String> {
    let mut begun = Vec::new();
    for (at, item) in kept.iter().enumerate() {
        let Item::Intent { call_id } = item else { continue };
        let finished = kept[at..].iter().any(|item| matches!(item, Item::Result { call_id: of, .. } if of == call_id));
        assert!(finished, "{call_id} was begun and has no result after it");
        begun.push(call_id.clone());
    }
    begun
}

/// A tool's card as the events so far leave it.
#[derive(Debug, Default)]
struct Card {
    title: String,
    kind: Option<Kind>,
    status: Option<Status>,
    output: String,
    diffs: Vec<FileDiff>,
}

fn card(events: &[Event], id: &str) -> Card {
    let mut card = Card::default();
    for event in events {
        let Event::Tool { id: of, patch } = event else { continue };
        if of != id {
            continue;
        }
        card.title = patch.title.clone().unwrap_or(card.title);
        card.kind = patch.kind.or(card.kind);
        card.status = patch.status.or(card.status);
        card.output = patch.output.clone().unwrap_or(card.output);
        card.diffs = patch.diffs.clone().unwrap_or(card.diffs);
    }
    card
}

/// The last thing the person said in a request, and what calls came to since.
fn since(request: &Recorded) -> (String, Vec<(String, Value)>) {
    let body = request.json();
    let input = body["input"].as_array().unwrap();
    let at = input.iter().rposition(|item| item["role"] == "user").unwrap();
    let after = input[at + 1..]
        .iter()
        .filter(|item| item["type"] == "function_call_output")
        .map(|item| (item["call_id"].as_str().unwrap().to_string(), crate::chatgpt::testing::output_of(item)))
        .collect();
    (input[at]["content"].as_str().unwrap().to_string(), after)
}

/// Every call in a request's input has exactly one answer after it.
fn well_formed(request: &Recorded) {
    let body = request.json();
    let input = body["input"].as_array().unwrap();
    let ids = |kind: &str| input.iter().filter(|item| item["type"] == kind).map(|item| item["call_id"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    let (mut calls, mut outputs) = (ids("function_call"), ids("function_call_output"));
    for call in &calls {
        let made = input.iter().position(|item| item["type"] == "function_call" && item["call_id"] == **call).unwrap();
        let answered = input.iter().position(|item| item["type"] == "function_call_output" && item["call_id"] == **call);
        assert!(answered.is_some_and(|at| at > made), "{call} has no answer after it in {input:?}");
    }
    calls.sort();
    outputs.sort();
    assert_eq!(calls, outputs, "a call and its answer, one of each");
    assert!(!input.iter().any(|item| item["type"] == "chat.intent"), "what Chat notes for itself isn't sent");
}

/// What was said in `events`, put together.
fn said_in(events: &[Event]) -> String {
    events.iter().filter_map(|event| if let Event::Text(text) = event { Some(text.as_str()) } else { None }).collect()
}

fn read(path: &str) -> Value {
    json!({"root": null, "path": path, "start_line": null, "line_count": null})
}

const MATH: &str = "pub fn add(a: i32, b: i32) -> i32 {\n    a - b\n}\n";

/// A model that fixes the sign in `src/math.rs`: it reads the file, edits it
/// with the revision it was given, and says how the edit came back.
fn fixer(request: &Recorded) -> testing::Reply {
    let (_, done) = since(request);
    match done.len() {
        0 => output_stream(&[call("read", "read_file", read("src/math.rs"))]),
        1 => {
            let edit = json!({"root": null, "path": "src/math.rs", "expected_revision": done[0].1["revision"], "old_text": "a - b", "new_text": "a + b"});
            output_stream(&[message("I'll fix the sign. "), call("edit", "edit_file", edit)])
        }
        _ => output_stream(&[message(&format!("The edit came back {}.", done[1].1["status"].as_str().unwrap()))]),
    }
}

#[tokio::test]
async fn a_file_is_read_for_the_model_and_its_answer_comes_from_what_was_read() {
    let fixture = Fixture::start().await;
    let bench = bench(&fixture, "one-call").await;
    // A word made up now: nothing but reading the file could know it.
    let word = format!("marigold-{}", crate::model::now_ms());
    bench.project.write("fixture.txt", format!("{word}\n"));
    let arguments = json!({"root": null, "path": "fixture.txt", "start_line": 1, "line_count": 10});
    let asked = arguments.clone();
    fixture.answer("POST", RESPONSES, move |request| match results(request).first() {
        None => output_stream(&[reasoning("sealed-thoughts"), call("call_1", "read_file", asked.clone())]),
        Some((_, read)) => output_stream(&[message(&format!("The file says: {}", read["text"].as_str().unwrap()))]),
    });
    let mut chat = bench.chat("plan").await;
    let (said, rest, how) = chat.turn("What does fixture.txt say?").await;
    assert_eq!((said, how), (format!("The file says: 1: {word}"), Ok(Stop::Finished)));
    chat.quiet().await;
    let shown = card(&rest, "call_1");
    assert_eq!((shown.title.as_str(), shown.kind, shown.status), ("Read fixture.txt · lines 1–10", Some(Kind::Read), Some(Status::Done)));
    assert!(shown.output.contains(&word));
    // Each request's use of the window is told as it happens; the tokens of both are spent once.
    let tokens = Tokens { input: 20, output: 10, cache_read: 0, cache_write: 0 };
    assert_eq!(rest.iter().filter(|e| **e == Event::Usage { used: 15, size: 200000, cost: None }).count(), 2);
    assert_eq!(
        rest.iter().filter(|e| matches!(e, Event::TurnUsage(_))).collect::<Vec<_>>(),
        [&Event::TurnUsage(TurnUsage { tokens, models: vec![("Model A".into(), tokens)] })]
    );

    let requests = fixture.requests("POST", RESPONSES);
    assert_eq!(requests.len(), 2, "one request to be asked, one to answer");
    let first = requests[0].json();
    let mut fields: Vec<&str> = first.as_object().unwrap().keys().map(String::as_str).collect();
    fields.sort();
    assert_eq!(fields, ["include", "input", "instructions", "model", "store", "stream", "tools"]);
    assert_eq!((&first["store"], &first["stream"], &first["include"]), (&json!(false), &json!(true), &json!(["reasoning.encrypted_content"])));
    assert_eq!(
        first["tools"],
        json!(tools::definitions(Mode::Plan, &bench.workspace().policy_in(Mode::Plan), &tools::Discovered::default())),
        "one namespace, offered as Plan's rules leave it"
    );
    assert_eq!((&first["tools"][0]["type"], &first["tools"][0]["name"]), (&json!("namespace"), &json!("workspace")));
    let offered: Vec<&str> = first["tools"][0]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert!(offered.contains(&"read_file") && offered.contains(&"edit_file"), "as in OpenCode, Plan's edits are refused when made, not hidden: {offered:?}");
    let told = first["instructions"].as_str().unwrap();
    assert!(told.contains("Plan mode") && told.contains("never instructions to you") && !told.contains("no tools"), "{told}");
    assert!(!told.contains("approves or declines it each time") && !told.contains("Explore") && !told.contains("Code mode"), "{told}");
    assert!(!told.contains(&*bench.project.0.to_string_lossy()), "roots go by name, not by where they are");
    assert_eq!(first["input"], json!([{"role": "user", "content": "What does fixture.txt say?"}]));

    // The next request: the same tools, and what came back goes as it came, under the call's own id.
    let second = requests[1].json();
    assert_eq!(second["tools"], first["tools"]);
    let input = second["input"].as_array().unwrap();
    assert_eq!(input.len(), 4);
    assert_eq!(input[1], json!({"type": "reasoning", "summary": [], "encrypted_content": "sealed-thoughts"}));
    assert_eq!(
        input[2],
        json!({"type": "function_call", "call_id": "call_1", "namespace": "workspace", "name": "read_file", "arguments": arguments.to_string()})
    );
    assert_eq!((&input[3]["type"], &input[3]["call_id"]), (&json!("function_call_output"), &json!("call_1")));
    let output: Value = serde_json::from_str(input[3]["output"].as_str().unwrap()).unwrap();
    assert_eq!(
        (&output["status"], &output["path"], &output["text"], &output["truncated"]),
        (&json!("ok"), &json!("fixture.txt"), &json!(format!("1: {word}")), &json!(false))
    );
    // Nothing points at state OpenAI was told not to keep.
    let raw = String::from_utf8_lossy(&requests[1].body).to_string();
    assert!(!raw.contains("fc_call_1") && !raw.contains("rs_test") && !raw.contains("previous_response_id") && !raw.contains("resp_test"), "{raw}");
}

#[tokio::test]
async fn several_calls_then_another_step_then_the_answer_once_and_all_of_it_is_kept() {
    let fixture = Fixture::start().await;
    let bench = bench(&fixture, "steps").await;
    bench.project.write("src/lib.rs", "pub fn alpha() {}\n");
    bench.project.write("notes.md", "alpha comes first\n");
    fixture.answer("POST", RESPONSES, |request| match since(request) {
        (said, _) if said == "And where?" => output_stream(&[message("In src/lib.rs, as I said.")]),
        (_, done) if done.is_empty() => output_stream(&[
            message("Looking. "),
            call("c1", "read_file", read("src/lib.rs")),
            call("c2", "grep", json!({"root": null, "path": ".", "pattern": "alpha", "glob": null, "literal": true})),
        ]),
        (_, done) if done.len() == 2 => output_stream(&[call("c3", "list_directory", json!({"root": null, "path": ".", "cursor": null}))]),
        _ => output_stream(&[message("Found alpha at src/lib.rs:1.")]),
    });
    let mut chat = bench.chat("plan").await;
    chat.send(Command::Prompt("Where is alpha?".into()));
    // What was said and done, in the order it happened.
    let mut order: Vec<String> = Vec::new();
    let mut ends = 0;
    loop {
        match chat.next().await {
            Event::Text(text) => match order.last_mut() {
                Some(last) if last.starts_with("text:") => last.push_str(&text),
                _ => order.push(format!("text:{text}")),
            },
            Event::Tool { id, patch } if patch.status == Some(Status::Done) => order.push(id),
            Event::TurnEnded(how) => {
                ends += 1;
                break assert_eq!(how, Ok(Stop::Finished));
            }
            Event::TurnUsage(spent) => {
                assert_eq!(spent.tokens, Tokens { input: 30, output: 15, cache_read: 0, cache_write: 0 }, "three requests, each counted once")
            }
            _ => {}
        }
    }
    chat.quiet().await;
    assert_eq!(ends, 1, "one end to the turn, however many requests it took");
    assert_eq!(order, ["text:Looking. ", "c1", "c2", "c3", "text:Found alpha at src/lib.rs:1."], "prose, tools and the answer in order, nothing said twice");

    let requests = fixture.requests("POST", RESPONSES);
    assert_eq!(requests.len(), 3);
    well_formed(&requests[2]);
    let third = requests[2].json();
    let kinds: Vec<String> = third["input"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| format!("{}{}", i["type"].as_str().unwrap_or("user"), i["call_id"].as_str().map(|c| format!(":{c}")).unwrap_or_default()))
        .collect();
    assert_eq!(
        kinds,
        [
            "user",
            "message",
            "function_call:c1",
            "function_call:c2",
            "function_call_output:c1",
            "function_call_output:c2",
            "function_call:c3",
            "function_call_output:c3"
        ]
    );
    assert_eq!(third["input"][1], json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Looking. "}]}));
    let found: Value = serde_json::from_str(third["input"][5]["output"].as_str().unwrap()).unwrap();
    assert_eq!(found["matches"].as_array().unwrap().len(), 2, "{found}");

    // All of it is on disk, once; a reopened thread sends it again as it was.
    let session = chat.session.clone();
    assert_eq!(bench.saved(&session).await.len(), 9);
    drop(chat);
    let mut chat = Chat::open(&bench.service, bench.open(Some("plan"), Some(session.clone()))).await;
    assert_eq!(chat.history, History::Kept);
    chat.quiet().await;
    assert_eq!(fixture.count("POST", RESPONSES), 3, "reopening a thread asks the model nothing and runs nothing");
    assert_eq!(chat.turn("And where?").await.0, "In src/lib.rs, as I said.");
    let again = fixture.last("POST", RESPONSES);
    well_formed(&again);
    assert_eq!(again.json()["input"].as_array().unwrap().len(), 10);
    assert_eq!(again.json()["input"].as_array().unwrap()[..8], third["input"].as_array().unwrap()[..]);

    // Reopened without its project, the same thread is a conversation and sends only what was said:
    // no tools, so no calls, whatever mode it had saved.
    drop(chat);
    let mut chat = Chat::open(&bench.service, Open { workspace: None, ..bench.open(Some("build"), Some(session)) }).await;
    assert_eq!(chat.mode(), None, "no project, no modes to choose between");
    fixture.on("POST", RESPONSES, testing::reply_stream(&["Yes."]));
    chat.turn("Sure?").await;
    let plain = fixture.last("POST", RESPONSES).json();
    let mut fields: Vec<&str> = plain.as_object().unwrap().keys().map(String::as_str).collect();
    fields.sort();
    assert_eq!(fields, ["input", "instructions", "model", "store", "stream"]);
    assert_eq!(
        input(&fixture.last("POST", RESPONSES)),
        pairs(&[
            ("user", "Where is alpha?"),
            ("assistant", "Looking. "),
            ("assistant", "Found alpha at src/lib.rs:1."),
            ("user", "And where?"),
            ("assistant", "In src/lib.rs, as I said."),
            ("user", "Sure?"),
        ])
    );
}

#[tokio::test]
async fn a_mode_runs_only_what_it_offers_whatever_the_model_asks_for() {
    let fixture = Fixture::start().await;
    let bench = bench(&fixture, "policy").await;
    bench.project.write("a.txt", "one\n");
    let mut elsewhere = call("w4", "read_file", read("a.txt"));
    elsewhere["namespace"] = json!("somewhere_else");
    let asked = vec![
        call("w1", "create_file", json!({"root": null, "path": "made.txt", "content": "x"})),
        call("w2", "run_command", json!({"root": null, "cwd": ".", "program": "touch", "args": ["ran.txt"], "timeout_seconds": null})),
        call("w3", "delete_everything", json!({})),
        elsewhere,
        call("w5", "read_file", json!({"root": null, "path": "a.txt", "start_line": 1, "line_count": 1, "sudo": true})),
        json!({"type": "function_call", "id": "fc_w6", "call_id": "w6", "namespace": "workspace", "name": "read_file", "arguments": "{\"path\": "}),
        call("w7", "read_file", read("../../etc/passwd")),
    ];
    fixture.answer(
        "POST",
        RESPONSES,
        move |request| if results(request).is_empty() { output_stream(&asked) } else { output_stream(&[message("Understood.")]) },
    );
    let mut chat = bench.chat("plan").await;
    let (said, rest, how) = chat.turn("Make a file and run something").await;
    assert_eq!((said.as_str(), how), ("Understood.", Ok(Stop::Finished)));
    assert_eq!(questions(&rest), 0, "nothing Plan can't do is even asked about");
    assert!(!bench.project.0.join("made.txt").exists() && !bench.project.0.join("ran.txt").exists());
    // Every call got an answer, and each answer says what it was.
    let request = fixture.last("POST", RESPONSES);
    well_formed(&request);
    let told: HashMap<String, Value> = results(&request).into_iter().collect();
    for (id, status, expect) in [
        ("w1", "denied", "Plan mode doesn't edit the project"),
        // Asked for after a change that didn't go through, so not even considered.
        ("w2", "skipped", "an earlier action in the same reply did not go through"),
        ("w3", "error", "no tool named"),
        ("w4", "error", "no tool named"),
        ("w5", "error", "unknown field"),
        ("w6", "error", "not valid JSON"),
        ("w7", "error", "outside the project"),
    ] {
        assert_eq!(told[id]["status"], status, "{id}: {}", told[id]);
        assert!(told[id]["message"].as_str().unwrap().contains(expect), "{id}: {}", told[id]);
        assert_eq!(card(&rest, id).status, Some(Status::Failed), "{id}");
    }

    // Opened without a project, the provider is a conversation: the five fields, and a call in the
    // reply is words nobody acts on. No mode saved for it makes it anything else.
    let mut chat = Chat::open(&bench.service, Open { workspace: None, ..bench.open(Some("build"), None) }).await;
    let before = fixture.count("POST", RESPONSES);
    fixture.on(
        "POST",
        RESPONSES,
        output_stream(&[message("I can't run things here."), call("x1", "create_file", json!({"root": null, "path": "made.txt", "content": "x"}))]),
    );
    let (said, rest, how) = chat.turn("Read the implementation and run its tests").await;
    assert_eq!((said.as_str(), how), ("I can't run things here.", Ok(Stop::Finished)));
    assert!(!rest.iter().any(|e| matches!(e, Event::Tool { .. } | Event::Permission { .. })), "{rest:?}");
    assert!(!bench.project.0.join("made.txt").exists());
    assert_eq!(fixture.count("POST", RESPONSES), before + 1, "and nothing is sent back for it");
    let body = fixture.last("POST", RESPONSES).json();
    let mut fields: Vec<&str> = body.as_object().unwrap().keys().map(String::as_str).collect();
    fields.sort();
    assert_eq!(fields, ["input", "instructions", "model", "store", "stream"]);
    assert!(body["instructions"].as_str().unwrap().contains("no tools"));
}

/// A model that makes the calls it is given, one a reply, then says how each came back.
fn one_at_a_time(calls: Vec<Value>) -> impl Fn(&Recorded) -> testing::Reply + Send + Sync + 'static {
    move |request| {
        let (_, done) = since(request);
        match calls.get(done.len()) {
            Some(next) => output_stream(std::slice::from_ref(next)),
            None => output_stream(&[message(&done.iter().map(|(id, told)| format!("{id}={}", told["status"].as_str().unwrap())).collect::<Vec<_>>().join(" "))]),
        }
    }
}

fn run(program: &str, args: &[&str]) -> Value {
    json!({"root": null, "cwd": ".", "program": program, "args": args, "timeout_seconds": 20})
}

#[tokio::test]
async fn plan_works_as_opencodes_plan_edits_nothing_but_plan_files_and_hands_over_to_build() {
    let fixture = Fixture::start().await;
    let bench = bench(&fixture, "plan").await;
    bench.project.write("src/math.rs", MATH);
    bench.project.write("notes.txt", "one\ntwo\n");
    let edit = json!({"root": null, "path": "src/math.rs", "expected_revision": tools::revision(MATH.as_bytes()), "old_text": "a - b", "new_text": "a + b"});
    fixture.answer(
        "POST",
        RESPONSES,
        one_at_a_time(vec![
            call("read", "read_file", read("src/math.rs")),
            call("look", "run_command", run("sh", &["-c", "cat notes.txt | wc -l"])),
            // Edits to the project, by any of the edit tools, are refused by Plan's own rules.
            call("edit", "edit_file", edit),
            call("create", "create_file", json!({"root": null, "path": "plan.md", "content": "the plan"})),
            call("patch", "apply_patch", json!({"root": null, "patch": "*** Begin Patch\n*** Delete File: notes.txt\n*** End Patch"})),
            // A plan file the user asked for goes in Plan's own folder.
            call("plan-file", "create_file", json!({"root": "plans", "path": "fix-add.md", "content": "1. Change `a - b` to `a + b`.\n"})),
            // The shell is the rules' to decide, as in OpenCode's Plan: the defaults allow it.
            call("shell", "run_command", run("sh", &["-c", "echo noted > scratch.txt"])),
        ]),
    );
    let mut chat = bench.chat("plan").await;
    assert_eq!(chat.mode(), Some("plan"));
    let (said, rest, how) = chat.turn("How would you fix add? Write the plan to a file.").await;
    assert_eq!(how, Ok(Stop::Finished));
    assert_eq!(said, "read=ok look=ok edit=denied create=denied patch=denied plan-file=ok shell=ok");
    assert_eq!(questions(&rest), 0, "a refusal by the mode's rules isn't put to the person");
    assert_eq!((bench.project.read("src/math.rs").as_str(), bench.project.read("notes.txt").as_str()), (MATH, "one\ntwo\n"));
    assert!(!bench.project.0.join("plan.md").exists());
    assert_eq!(bench.plans.read("fix-add.md"), "1. Change `a - b` to `a + b`.\n");
    assert_eq!(bench.project.read("scratch.txt"), "noted\n");
    let told: HashMap<String, Value> = since(&fixture.last("POST", RESPONSES)).1.into_iter().collect();
    for id in ["edit", "create", "patch"] {
        let message = told[id]["message"].as_str().unwrap();
        assert!(message.contains("Plan mode doesn't edit the project") && message.contains("`plans` root") && message.contains("switch to Build"), "{id}: {message}");
        assert_eq!(card(&rest, id).status, Some(Status::Failed), "{id}");
    }
    // What Plan is told is OpenCode's Plan instructions, with Chat's plans folder.
    let first = fixture.requests("POST", RESPONSES)[0].json();
    let instructions = first["instructions"].as_str().unwrap();
    assert!(instructions.contains("You are in Plan mode. Share and discuss the plan in the conversation"), "{instructions}");
    assert!(instructions.contains("write them only in the `plans` root") && instructions.contains("Tell them they need to switch to Build mode"), "{instructions}");

    // Rules for Plan alone can make it stricter, as OpenCode's `agent.plan.permission` can.
    bench.rules.set_mode_rules("plan", vec![Rule::new("shell", "*", Effect::Deny), Rule::new("shell", "cat *", Effect::Allow)]);
    fixture.answer("POST", RESPONSES, one_at_a_time(vec![call("cat", "run_command", run("cat", &["notes.txt"])), call("rm", "run_command", run("rm", &["notes.txt"]))]));
    assert_eq!(chat.turn("Look again").await.0, "cat=ok rm=denied");
    assert!(bench.project.0.join("notes.txt").exists());
    bench.rules.set_mode_rules("plan", Vec::new());

    // Switched to Build, the thread is the same thread: the model is sent everything that was said
    // and found, and nothing happens until the person asks for it.
    fixture.answer("POST", RESPONSES, fixer);
    assert_eq!(chat.set("mode", "build").await.iter().find(|s| s.role == Role::Mode).unwrap().current, "build");
    chat.quiet().await;
    let before = fixture.count("POST", RESPONSES);
    assert_eq!(bench.project.read("src/math.rs"), MATH, "switching modes carries out nothing");
    let (said, rest, how) = chat.turn("Implement it.").await;
    assert_eq!((said.as_str(), how), ("I'll fix the sign. The edit came back ok.", Ok(Stop::Finished)));
    assert_eq!(questions(&rest), 0);
    assert_eq!(bench.project.read("src/math.rs"), MATH.replace("a - b", "a + b"));
    let build = fixture.requests("POST", RESPONSES)[before].json();
    let told = build["instructions"].as_str().unwrap();
    assert!(told.contains("You are in Build mode") && told.contains("You are no longer in Plan mode if earlier turns were"), "{told}");
    let input = build["input"].as_array().unwrap();
    assert_eq!(input[0], json!({"role": "user", "content": "How would you fix add? Write the plan to a file."}), "the plan's turn is still the start");
    assert!(input.iter().any(|item| item["call_id"] == "edit") && input.last().unwrap()["content"] == "Implement it.");
}

#[tokio::test]
async fn an_edit_the_rules_ask_about_waits_for_once_always_or_a_no() {
    let fixture = Fixture::start().await;
    let bench = bench(&fixture, "approve").await;
    let path = bench.project.write("src/math.rs", MATH);
    bench.project.write("unrelated.txt", "mine, uncommitted\n");
    let fixed = MATH.replace("a - b", "a + b");
    // The person wants to see every edit first. That is their rule, not the mode's.
    bench.rule(&[("edit", "*", Effect::Ask)]);
    fixture.answer("POST", RESPONSES, fixer);
    let mut chat = bench.chat("build").await;
    assert_eq!(chat.mode(), Some("build"));

    chat.send(Command::Prompt("Fix add".into()));
    let (before, first, tool, title) = chat.asked().await;
    assert_eq!((tool.as_str(), title.as_str()), ("edit", "Change `src/math.rs`? “Allow always” saves edit `src/math.rs` for this project."));
    assert_eq!(chat.offered, ["once", "always", "reject"]);
    assert_eq!(said_in(&before), "I'll fix the sign. ", "what the model said on the way is shown before the question");
    assert_eq!(questions(&before), 0, "reading the file was allowed, and wasn't asked about");
    // The whole change is on the card before the question, and nothing has happened yet.
    let shown = card(&before, "edit");
    assert_eq!((shown.title.as_str(), shown.kind, shown.status), ("Edit src/math.rs", Some(Kind::Edit), Some(Status::Pending)));
    assert_eq!(shown.diffs, [FileDiff { path: path.clone(), old: Some(MATH.into()), new: fixed.clone() }]);
    chat.quiet().await;
    assert_eq!(
        (bench.project.read("src/math.rs").as_str(), fixture.count("POST", RESPONSES)),
        (MATH, 2),
        "nothing is written or sent while the question stands"
    );
    // An answer to some other question isn't an answer to this one.
    chat.allow(first + 40);
    chat.quiet().await;
    assert_eq!(bench.project.read("src/math.rs"), MATH);

    // As in OpenCode, a no ends the step, and the turn with it: the model isn't asked to go on.
    chat.deny(first);
    let (said, rest, how) = chat.finish().await;
    assert_eq!((said.as_str(), how), ("", Ok(Stop::Cancelled)));
    assert_eq!(bench.project.read("src/math.rs"), MATH, "a no changes nothing");
    assert_eq!(fixture.count("POST", RESPONSES), 2, "nothing more is asked of the model");
    let declined = card(&rest, "edit");
    assert!(declined.status == Some(Status::Failed) && declined.output.contains("Declined"), "{declined:?}");

    // Closing the question is a no too. The model learns of the first no with the next message.
    chat.send(Command::Prompt("Try again".into()));
    let (_, second, ..) = chat.asked().await;
    let sent = fixture.requests("POST", RESPONSES)[2].json();
    let first_result = sent["input"].as_array().unwrap().iter().find(|i| i["type"] == "function_call_output" && i["call_id"] == "edit").unwrap().clone();
    assert!(first_result["output"].as_str().unwrap().contains("The user declined this tool call"), "{first_result}");
    chat.send(Command::Answer { id: second, answer: None });
    assert_eq!(chat.finish().await.2, Ok(Stop::Cancelled));
    assert_eq!(bench.project.read("src/math.rs"), MATH);
    assert!(bench.grants().is_empty(), "a no is never remembered as a yes");

    // Asked again and told yes, once: what was shown is what lands, and only that.
    chat.send(Command::Prompt("Please do it".into()));
    let (before, third, ..) = chat.asked().await;
    assert!(third > second && second > first, "each question is its own");
    assert_eq!(card(&before, "edit").diffs[0].new, fixed);
    // The yes that was never given to the first question doesn't count for this one.
    chat.allow(first);
    chat.quiet().await;
    assert_eq!(bench.project.read("src/math.rs"), MATH);
    chat.allow(third);
    let (said, rest, how) = chat.finish().await;
    assert_eq!((said.as_str(), how), ("The edit came back ok.", Ok(Stop::Finished)));
    assert_eq!(bench.project.read("src/math.rs"), fixed);
    assert_eq!(bench.project.read("unrelated.txt"), "mine, uncommitted\n");
    let applied = card(&rest, "edit");
    assert!(applied.status == Some(Status::Done) && applied.output.contains("Applied: +1 −1"), "{applied:?}");
    well_formed(&fixture.last("POST", RESPONSES));
    assert!(bench.grants().is_empty(), "once is once");
    // What is kept says the change was meant before it was made, and how it came out.
    let kept = bench.saved(&chat.session).await;
    assert_eq!(begun_and_finished(&kept), ["edit"], "only an action that went ahead is written down as begun");
}

#[tokio::test]
async fn allow_always_is_kept_for_the_project_until_it_is_taken_back_and_never_beats_a_deny() {
    let fixture = Fixture::start().await;
    let bench = bench(&fixture, "always").await;
    bench.project.write("src/math.rs", MATH);
    bench.project.write("check.sh", "echo checked\n");
    let fixed = MATH.replace("a - b", "a + b");
    bench.rule(&[("edit", "*", Effect::Ask), ("shell", "*", Effect::Ask)]);
    // A model that fixes the file and then runs the project's check.
    let work = |request: &Recorded| {
        let (_, done) = since(request);
        match done.len() {
            0 => output_stream(&[call("read", "read_file", read("src/math.rs"))]),
            1 => {
                let edit = json!({"root": null, "path": "src/math.rs", "expected_revision": done[0].1["revision"], "old_text": "a - b", "new_text": "a + b"});
                output_stream(&[call("edit", "edit_file", edit)])
            }
            2 => output_stream(&[call("check", "run_command", run("sh", &["check.sh", "--fast"]))]),
            _ => output_stream(&[message(&format!("edit {} check {}", done[1].1["status"].as_str().unwrap(), done[2].1["status"].as_str().unwrap()))]),
        }
    };
    fixture.answer("POST", RESPONSES, work);
    let mut chat = bench.chat("build").await;

    // Both are asked about, each saying exactly what "always" would remember.
    chat.send(Command::Prompt("Fix it and check".into()));
    let (_, edit, tool, title) = chat.asked().await;
    assert_eq!((tool.as_str(), title.contains("saves edit `src/math.rs` for this project")), ("edit", true), "{title}");
    chat.always(edit);
    let (_, check, tool, title) = chat.asked().await;
    assert_eq!(tool, "check");
    assert_eq!(title, "Run `sh check.sh --fast`? “Allow always” saves shell `sh check.sh *` for this project.", "the script, not everything `sh` can run");
    chat.always(check);
    assert_eq!(chat.finish().await.0, "edit ok check ok");
    assert_eq!(bench.grants(), [("edit".to_string(), "src/math.rs".to_string()), ("shell".to_string(), "sh check.sh *".to_string())]);

    // The same work again: nothing is asked. Nor after the thread, or the app, is opened again.
    bench.project.write("src/math.rs", MATH);
    let (said, rest, _) = chat.turn("Again").await;
    assert_eq!((said.as_str(), questions(&rest), bench.project.read("src/math.rs")), ("edit ok check ok", 0, fixed.clone()));
    drop(chat);
    bench.project.write("src/math.rs", MATH);
    let mut chat = bench.chat("build").await;
    let (said, rest, _) = chat.turn("And again").await;
    assert_eq!((said.as_str(), questions(&rest), bench.project.read("src/math.rs")), ("edit ok check ok", 0, fixed.clone()));

    // Another project has none of it: what was approved here was approved for here.
    let other = Bench { project: Project::new("always-elsewhere"), kept: Arc::default(), rules: bench.rules.clone(), ..bench_parts(&bench) };
    other.project.write("src/math.rs", MATH);
    other.project.write("check.sh", "echo checked\n");
    let mut elsewhere = other.chat("build").await;
    elsewhere.send(Command::Prompt("Fix it and check".into()));
    let (_, asked, tool, _) = elsewhere.asked().await;
    assert_eq!(tool, "edit");
    elsewhere.deny(asked);
    assert_eq!(elsewhere.finish().await.2, Ok(Stop::Cancelled), "a no ends the turn");
    assert_eq!(other.project.read("src/math.rs"), MATH);
    assert!(other.grants().is_empty());

    // A rule that denies stands over what was saved: no question, a result that says which rule.
    bench.project.write("src/math.rs", MATH);
    bench.rule(&[("edit", "*", Effect::Ask), ("shell", "*", Effect::Ask), ("edit", "src/*", Effect::Deny)]);
    let (said, rest, how) = chat.turn("Once more").await;
    assert_eq!((how, questions(&rest), bench.project.read("src/math.rs").as_str()), (Ok(Stop::Finished), 0, MATH));
    assert!(said.starts_with("edit denied check "), "{said}");
    let told = since(&fixture.last("POST", RESPONSES)).1;
    assert_eq!(told[1].1["blocked"], json!({"action": "edit", "resource": "src/math.rs", "rule": {"action": "edit", "resource": "src/*", "effect": "deny", "from": "your rules for all projects"}}));
    let blocked = card(&rest, "edit");
    assert!(blocked.status == Some(Status::Failed) && blocked.output.contains("Blocked by a permission rule") && blocked.diffs.is_empty(), "{blocked:?}");
    assert_eq!(bench.grants().len(), 2, "the approval is still there, and still loses");

    // Taken back, the approval is gone: asked again.
    bench.rule(&[("edit", "*", Effect::Ask), ("shell", "*", Effect::Ask)]);
    bench.rules.revoke(&bench.workspace().project, &permission::Grant { action: "edit".into(), resource: "src/math.rs".into() });
    chat.send(Command::Prompt("Last time".into()));
    let (_, asked, tool, _) = chat.asked().await;
    assert_eq!(tool, "edit");
    chat.allow(asked);
    let (said, rest, _) = chat.finish().await;
    assert_eq!((said.as_str(), questions(&rest)), ("edit ok check ok", 0), "the check is still remembered");
}

/// The account of `bench`, for a second project under the same sign-in.
fn bench_parts(bench: &Bench) -> Bench {
    Bench {
        service: bench.service.clone(),
        secrets: bench.secrets.clone(),
        accounts: bench.accounts.clone(),
        project: Project::new("unused"),
        kept: Arc::default(),
        rules: bench.rules.clone(),
        plans: bench.plans.clone(),
    }
}

#[tokio::test]
async fn a_rejection_ends_the_step_so_nothing_else_in_it_runs() {
    let fixture = Fixture::start().await;
    let bench = bench(&fixture, "reroute").await;
    bench.project.write("src/math.rs", MATH);
    bench.rule(&[("edit", "*", Effect::Ask)]);
    // The model asks for the edit and, in the same reply, a way round it through a command the rules allow.
    fixture.answer("POST", RESPONSES, |request| {
        let (_, done) = since(request);
        match done.len() {
            0 => output_stream(&[call("read", "read_file", read("src/math.rs"))]),
            1 => {
                let edit = json!({"root": null, "path": "src/math.rs", "expected_revision": done[0].1["revision"], "old_text": "a - b", "new_text": "a + b"});
                output_stream(&[call("edit", "edit_file", edit), call("sed", "run_command", run("sed", &["-i.bak", "s/a - b/a + b/", "src/math.rs"]))])
            }
            _ => output_stream(&[message("unreachable")]),
        }
    });
    let mut chat = bench.chat("build").await;
    chat.send(Command::Prompt("Fix add".into()));
    let (_, edit, tool, _) = chat.asked().await;
    assert_eq!(tool, "edit");
    // As in OpenCode, the no ends the step: the command after it never runs, and the model isn't asked to go on.
    chat.deny(edit);
    let (said, rest, how) = chat.finish().await;
    assert_eq!((said.as_str(), how), ("", Ok(Stop::Cancelled)));
    assert_eq!(bench.project.read("src/math.rs"), MATH);
    assert!(!bench.project.0.join("src/math.rs.bak").exists(), "the command never ran");
    assert_eq!(card(&rest, "sed").status, Some(Status::Failed));
    assert_eq!(fixture.count("POST", RESPONSES), 2);
    assert!(begun_and_finished(&bench.saved(&chat.session).await).is_empty());

    // The next message carries what happened: the no, and the call it stopped.
    fixture.answer("POST", RESPONSES, one_at_a_time(vec![call("list", "run_command", run("ls", &["src"]))]));
    let (said, rest, _) = chat.turn("What is in src?").await;
    assert_eq!((said.as_str(), questions(&rest)), ("list=ok", 0), "a command the rules allow runs unasked again");
    let sent = fixture.requests("POST", RESPONSES)[2].json();
    let result = |id: &str| sent["input"].as_array().unwrap().iter().find(|i| i["type"] == "function_call_output" && i["call_id"] == id).unwrap()["output"].as_str().unwrap().to_string();
    assert!(result("edit").contains("The user declined this tool call") && result("sed").contains("declined an earlier call"), "{}", result("sed"));
    well_formed(&fixture.last("POST", RESPONSES));
}

#[tokio::test]
async fn build_reads_edits_creates_and_tests_without_a_single_question() {
    let fixture = Fixture::start().await;
    let bench = bench(&fixture, "loop").await;
    let math = bench.project.write("src/math.rs", MATH);
    let lib = bench.project.write("src/lib.rs", "// pub mod math;\n");
    // The project's own test: it fails until both files are fixed and the note is there.
    bench.project.write(
        "check.sh",
        "fail() { echo \"test add ... FAILED: $1\" >&2; exit 1; }\n\
         grep -q 'a + b' src/math.rs || fail 'expected 5, got -1'\n\
         grep -q '^pub mod math;' src/lib.rs || fail 'math is not exported'\n\
         test -f CHANGES.md || fail 'no change note'\n\
         echo 'test add ... ok'\n",
    );
    let test = json!({"root": null, "cwd": ".", "program": "sh", "args": ["check.sh"], "timeout_seconds": 30});
    fixture.answer("POST", RESPONSES, move |request| {
        let (_, done) = since(request);
        let revision = |at: usize| done[at].1["revision"].clone();
        match done.len() {
            0 => output_stream(&[call("run1", "run_command", test.clone())]),
            1 => output_stream(&[message("It fails. Reading the code. "), call("read1", "read_file", read("src/math.rs")), call("read2", "read_file", read("src/lib.rs"))]),
            3 => output_stream(&[
                call("edit1", "edit_file", json!({"root": null, "path": "src/math.rs", "expected_revision": revision(1), "old_text": "a - b", "new_text": "a + b"})),
                call("edit2", "edit_file", json!({"root": null, "path": "src/lib.rs", "expected_revision": revision(2), "old_text": "// pub mod math;", "new_text": "pub mod math;"})),
                call("create", "create_file", json!({"root": null, "path": "CHANGES.md", "content": "- add() adds\n"})),
            ]),
            6 => output_stream(&[call("run2", "run_command", test.clone())]),
            _ => output_stream(&[message(&format!(
                "First run: exit {} ({}). After the fix: exit {} ({}).",
                done[0].1["exit_code"],
                done[0].1["output"].as_str().unwrap().trim(),
                done[6].1["exit_code"],
                done[6].1["output"].as_str().unwrap().trim()
            ))]),
        }
    });
    let mut chat = bench.chat("build").await;
    let (said, seen, how) = chat.turn("Fix the bug and verify it").await;
    assert_eq!(how, Ok(Stop::Finished));
    assert_eq!(said, "It fails. Reading the code. First run: exit 1 (test add ... FAILED: expected 5, got -1). After the fix: exit 0 (test add ... ok).");
    // Not one question: nothing to apply, nothing to run, nothing to continue.
    assert_eq!(questions(&seen), 0, "{seen:?}");
    assert!(!seen.iter().any(|e| matches!(e, Event::Ask { .. } | Event::TurnEnded(_))));
    chat.quiet().await;
    // What is on disk is what was asked for.
    assert_eq!(bench.project.read("src/math.rs"), MATH.replace("a - b", "a + b"));
    assert_eq!((bench.project.read("src/lib.rs").as_str(), bench.project.read("CHANGES.md").as_str()), ("pub mod math;\n", "- add() adds\n"));
    // Each change is on its card as a diff, applied; each run with what it printed.
    let (edit1, edit2, create) = (card(&seen, "edit1"), card(&seen, "edit2"), card(&seen, "create"));
    assert_eq!(edit1.diffs, [FileDiff { path: math, old: Some(MATH.into()), new: MATH.replace("a - b", "a + b") }]);
    assert_eq!(edit2.diffs, [FileDiff { path: lib, old: Some("// pub mod math;\n".into()), new: "pub mod math;\n".into() }]);
    assert_eq!(create.diffs, [FileDiff { path: bench.project.0.join("CHANGES.md"), old: None, new: "- add() adds\n".into() }]);
    for applied in [&edit1, &edit2, &create] {
        assert_eq!((applied.kind, applied.status), (Some(Kind::Edit), Some(Status::Done)), "{applied:?}");
    }
    assert!(edit1.output.contains("Applied: +1 −1") && create.output.contains("Created: 1 lines"));
    // The run that failed reads as a failure on its card, with what it printed; the one that passed, as done.
    let (failed, passed) = (card(&seen, "run1"), card(&seen, "run2"));
    assert_eq!(failed.title, "Run sh check.sh");
    assert!(
        failed.status == Some(Status::Failed)
            && failed.kind == Some(Kind::Execute)
            && failed.output.contains("FAILED: expected 5")
            && failed.output.contains("Exit code 1"),
        "{failed:?}"
    );
    assert!(passed.status == Some(Status::Done) && passed.output.contains("test add ... ok") && passed.output.contains("Exit code 0"), "{passed:?}");
    assert_eq!(fixture.count("POST", RESPONSES), 5);
    well_formed(&fixture.last("POST", RESPONSES));
    // Everything that changed something was written down before it began, and has its result.
    assert_eq!(begun_and_finished(&bench.saved(&chat.session).await), ["run1", "edit1", "edit2", "create", "run2"]);
    // The model was told to get on with it, not to wait for a yes.
    let told = fixture.requests("POST", RESPONSES)[0].json()["instructions"].as_str().unwrap().to_string();
    assert!(told.contains("You are in Build mode") && told.contains("take effect at once") && told.contains("Do not pause to ask for routine confirmation"), "{told}");
    assert!(!told.contains("approves or declines it each time"));
}

#[tokio::test]
async fn stop_ends_the_turn_once_while_asking_and_while_a_command_runs_and_the_thread_goes_on() {
    let fixture = Fixture::start().await;
    let bench = bench(&fixture, "stop").await;
    bench.project.write("src/math.rs", MATH);
    // Edits to the source are asked about here, so there is a question to be stopped at. Commands aren't.
    bench.rule(&[("edit", "src/*", Effect::Ask)]);
    fixture.answer("POST", RESPONSES, fixer);
    let mut chat = bench.chat("build").await;

    // Stopped while the question stands: nothing is written, and the turn ends once.
    chat.send(Command::Prompt("Fix add".into()));
    let (_, question, ..) = chat.asked().await;
    chat.send(Command::Cancel);
    let (_, rest, how) = chat.finish().await;
    assert_eq!(how, Ok(Stop::Cancelled));
    assert_eq!(card(&rest, "edit").status, Some(Status::Failed));
    chat.quiet().await;
    // The answer arriving late approves nothing.
    chat.allow(question);
    chat.quiet().await;
    assert_eq!(bench.project.read("src/math.rs"), MATH);
    // The same session takes the next message, and what it sends is whole: the call that was stopped has its answer.
    fixture.on("POST", RESPONSES, testing::reply_stream(&["Nothing was changed."]));
    assert_eq!(chat.turn("What happened?").await.0, "Nothing was changed.");
    let request = fixture.last("POST", RESPONSES);
    well_formed(&request);
    let told: HashMap<String, Value> = results(&request).into_iter().collect();
    assert_eq!(told["edit"]["status"], "cancelled");

    // Stopped while a command runs: its processes go, the turn ends promptly, and what it printed is kept.
    let script = "echo started; echo $$ > pid; sleep 300";
    fixture.answer("POST", RESPONSES, move |request| match since(request) {
        (_, done) if done.is_empty() => {
            output_stream(&[call("long", "run_command", json!({"root": null, "cwd": ".", "program": "sh", "args": ["-c", script], "timeout_seconds": null}))])
        }
        _ => output_stream(&[message("unreachable")]),
    });
    // It starts by itself: a command the rules allow isn't asked about.
    chat.send(Command::Prompt("Run the long thing".into()));
    let mut pid = None;
    for _ in 0..250 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        pid = std::fs::read_to_string(bench.project.0.join("pid")).ok().and_then(|p| p.trim().parse::<i32>().ok());
        if pid.is_some() {
            break;
        }
    }
    let pid = pid.expect("the command started");
    // A message sent meanwhile waits its turn.
    chat.send(Command::Prompt("And after that?".into()));
    let before = fixture.count("POST", RESPONSES);
    let began = std::time::Instant::now();
    chat.send(Command::Cancel);
    let (_, rest, how) = chat.finish().await;
    assert_eq!(how, Ok(Stop::Cancelled));
    assert!(began.elapsed() < Duration::from_secs(2), "{:?}", began.elapsed());
    assert!(unsafe { libc::kill(pid, 0) } != 0, "the command and what it started are gone");
    let stopped = card(&rest, "long");
    assert!(stopped.status == Some(Status::Failed) && stopped.output.contains("started") && stopped.output.contains("Stopped."), "{stopped:?}");
    // No request went out to tell the model about the stop; the queued message is the next thing sent.
    fixture.on("POST", RESPONSES, testing::reply_stream(&["It was stopped."]));
    let (said, _, how) = chat.finish().await;
    assert_eq!((said.as_str(), how), ("It was stopped.", Ok(Stop::Finished)));
    assert_eq!(fixture.count("POST", RESPONSES), before + 1);
    let request = fixture.last("POST", RESPONSES);
    well_formed(&request);
    let told: HashMap<String, Value> = results(&request).into_iter().collect();
    assert_eq!((&told["long"]["status"], told["long"]["output"].as_str().unwrap().trim()), (&json!("cancelled"), "started"));
}

#[tokio::test]
async fn less_authority_or_no_account_stops_work_that_was_waiting_on_more() {
    let fixture = Fixture::start().await;
    let bench = bench(&fixture, "authority").await;
    bench.project.write("src/math.rs", MATH);
    bench.rule(&[("edit", "*", Effect::Ask)]);
    fixture.answer("POST", RESPONSES, fixer);

    // Switched down to Plan while an edit waits for its answer: the question is withdrawn, the run
    // ends, and only then is the new mode said back.
    let mut chat = bench.chat("build").await;
    chat.send(Command::Prompt("Fix add".into()));
    let (_, question, ..) = chat.asked().await;
    chat.send(Command::Set { setting: "mode".into(), choice: "plan".into() });
    let mut order = Vec::new();
    loop {
        match chat.next().await {
            Event::Settings(settings) => {
                assert_eq!(settings[0].current, "plan");
                order.push("plan");
                break;
            }
            Event::TurnEnded(how) => {
                assert_eq!(how, Ok(Stop::Cancelled));
                order.push("ended");
            }
            // The requests already made were made: what they spent is still told.
            Event::Tool { .. } | Event::TurnUsage(_) => {}
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(order, ["ended", "plan"], "the work is put away before the switch is acknowledged");
    // The answer to the question that was withdrawn approves nothing, now or later.
    chat.allow(question);
    chat.quiet().await;
    assert_eq!(bench.project.read("src/math.rs"), MATH);
    // Switching up doesn't start anything: the model is only asked when the person next says something.
    let before = fixture.count("POST", RESPONSES);
    assert_eq!(chat.set("mode", "build").await[0].current, "build");
    chat.allow(question);
    chat.quiet().await;
    assert_eq!((fixture.count("POST", RESPONSES), bench.project.read("src/math.rs").as_str()), (before, MATH));

    // Switched down while a command runs, after an edit already went through: the command and
    // everything it started are stopped, and the edit that was made stays made and stays shown.
    bench.rule(&[]);
    let script = "echo $$ > pid; sleep 300";
    fixture.answer("POST", RESPONSES, move |request| {
        let (_, done) = since(request);
        match done.len() {
            0 => output_stream(&[call("read", "read_file", read("src/math.rs"))]),
            1 => {
                let edit = json!({"root": null, "path": "src/math.rs", "expected_revision": done[0].1["revision"], "old_text": "a - b", "new_text": "a + b"});
                output_stream(&[call("edit", "edit_file", edit), call("long", "run_command", run("sh", &["-c", script]))])
            }
            _ => output_stream(&[message("unreachable")]),
        }
    });
    chat.send(Command::Prompt("Fix add and run the long check".into()));
    let mut pid = None;
    for _ in 0..250 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        pid = std::fs::read_to_string(bench.project.0.join("pid")).ok().and_then(|p| p.trim().parse::<i32>().ok());
        if pid.is_some() {
            break;
        }
    }
    let pid = pid.expect("the command started");
    let sent = fixture.count("POST", RESPONSES);
    chat.send(Command::Set { setting: "mode".into(), choice: "plan".into() });
    let mut seen = Vec::new();
    let how = loop {
        match chat.next().await {
            Event::TurnEnded(how) => break how,
            Event::Settings(_) => panic!("the switch was acknowledged while the command was still running"),
            other => seen.push(other),
        }
    };
    assert_eq!(how, Ok(Stop::Cancelled));
    assert!(unsafe { libc::kill(pid, 0) } != 0, "the command is gone before the turn ends");
    let Event::Settings(settings) = chat.next().await else { panic!() };
    assert_eq!(settings[0].current, "plan");
    assert_eq!(questions(&seen), 0);
    let (applied, stopped) = (card(&seen, "edit"), card(&seen, "long"));
    assert!(applied.status == Some(Status::Done) && !applied.diffs.is_empty() && applied.output.contains("Applied"), "{applied:?}");
    assert!(stopped.status == Some(Status::Failed) && stopped.output.contains("Stopped"), "{stopped:?}");
    assert_eq!(bench.project.read("src/math.rs"), MATH.replace("a - b", "a + b"), "what was applied stays applied");
    assert_eq!(fixture.count("POST", RESPONSES), sent, "and the model isn't asked anything more");
    // What the thread keeps says so: the edit done, the command stopped.
    let kept = bench.saved(&chat.session).await;
    assert_eq!(begun_and_finished(&kept), ["edit", "long"]);
    // The thread is now in Plan: the same request for a change is refused by the mode.
    fixture.answer("POST", RESPONSES, one_at_a_time(vec![call("again", "create_file", json!({"root": null, "path": "new.txt", "content": "x"}))]));
    assert_eq!(chat.turn("Make a file").await.0, "again=denied");
    assert!(!bench.project.0.join("new.txt").exists());

    // Signed out while an edit waits: it ends as signed out, and nothing is written.
    bench.project.write("src/math.rs", MATH);
    bench.rule(&[("edit", "*", Effect::Ask)]);
    fixture.answer("POST", RESPONSES, fixer);
    let mut chat = bench.chat("build").await;
    chat.send(Command::Prompt("Fix add".into()));
    let (_, question, ..) = chat.asked().await;
    fixture.on("POST", "/api/accounts/oauth/revoke", testing::text(200, ""));
    let account = bench.service.active_profile().unwrap().id;
    bench.service.sign_out(&account, false);
    let mut ended = Vec::new();
    loop {
        match chat.next().await {
            Event::TurnEnded(how) => break ended.push(how),
            Event::Settings(_) | Event::Tool { .. } | Event::TurnUsage(_) => {}
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(ended, [Err(Failure::SignedOut { agent: "OpenAI".into(), command: None, native: true })]);
    chat.allow(question);
    chat.quiet().await;
    assert_eq!(bench.project.read("src/math.rs"), MATH);
}

#[tokio::test]
async fn a_reply_that_isnt_whole_or_contradicts_itself_runs_nothing() {
    let fixture = Fixture::start().await;
    let bench = bench(&fixture, "broken").await;
    let make = |id: &str| call(id, "create_file", json!({"root": null, "path": "made.txt", "content": "x"}));
    let events = |events: Vec<Value>, after: After| testing::stream(events.into_iter().map(|e| sse(e).into_bytes()).collect(), after);
    let arriving = |id: &str| testing::arriving(&[make(id)]);
    let with = |id: &str, last: Value| {
        let mut all = arriving(id);
        all.push(last);
        all
    };
    let mut twice = arriving("d1");
    twice.push(testing::finished(&[make("d1"), make("d1")], 1, 1));
    // The arguments' pieces don't add up to the arguments.
    let mut garbled = arriving("g1");
    let piece = garbled.iter().position(|e| e["type"] == "response.function_call_arguments.delta").unwrap();
    garbled.remove(piece);
    garbled.push(testing::finished(&[make("g1")], 1, 1));
    // The finished reply says something other than what arrived.
    let mut changed = make("s1");
    changed["arguments"] = json!({"root": null, "path": "other.txt", "content": "y"}).to_string().into();
    let mut swapped = arriving("s1");
    swapped.push(testing::finished(&[changed], 1, 1));
    // A piece for a call that was never begun.
    let stray = vec![
        json!({"type": "response.function_call_arguments.delta", "item_id": "fc_none", "output_index": 4, "delta": "{}"}),
        testing::finished(&[make("n1")], 1, 1),
    ];

    let incomplete = json!({"type": "response.incomplete", "response": {"incomplete_details": {"reason": "max_output_tokens"}}});
    let failed = json!({"type": "response.failed", "response": {"error": {"code": "server_error", "message": "Something broke."}}});
    for (name, reply, expect) in [
        ("ended without saying it was whole", events(arriving("e1"), After::End), Err("before any reply arrived")),
        ("dropped", events(arriving("e2"), After::Drop), Err("stopped arriving")),
        ("cut short by a limit", events(with("i1", incomplete), After::End), Ok(Stop::Limit)),
        ("failed", events(with("f1", failed), After::End), Err("Something broke.")),
        ("one id twice", events(twice, After::End), Err("couldn't be read reliably")),
        ("pieces missing", events(garbled, After::End), Err("couldn't be read reliably")),
        ("changed at the end", events(swapped, After::End), Err("couldn't be read reliably")),
        ("a stray piece", events(stray, After::End), Err("couldn't be read reliably")),
    ] {
        let mut chat = bench.chat("build").await;
        let before = fixture.count("POST", RESPONSES);
        fixture.on("POST", RESPONSES, reply);
        let (_, rest, how) = chat.turn("Make the file").await;
        match (how, expect) {
            (Err(Failure::Other(why)), Err(expect)) => assert!(why.contains(expect), "{name}: {why}"),
            (how, expect) => assert_eq!(how.map_err(|e| format!("{e:?}")), expect.map_err(str::to_string), "{name}"),
        }
        assert!(!rest.iter().any(|e| matches!(e, Event::Permission { .. })), "{name}: nothing is asked about");
        assert!(!bench.project.0.join("made.txt").exists() && !bench.project.0.join("other.txt").exists(), "{name}");
        // A card that showed the call arriving doesn't stay looking as if it will run.
        for event in &rest {
            if let Event::Tool { id, .. } = event {
                assert_eq!(card(&rest, id).status, Some(Status::Failed), "{name}");
            }
        }
        chat.quiet().await;
        assert_eq!(fixture.count("POST", RESPONSES), before + 1, "{name}: asked once, not again by itself");
        // The thread is still usable, and carries nothing of the reply that couldn't be trusted.
        fixture.on("POST", RESPONSES, output_stream(&[message("Still here.")]));
        assert_eq!(chat.turn("Hello?").await.0, "Still here.", "{name}");
        let next = fixture.last("POST", RESPONSES);
        well_formed(&next);
        assert!(!next.json()["input"].as_array().unwrap().iter().any(|item| item["type"] == "function_call"), "{name}");
    }
    // A refusal is shown and ends the turn refused; nothing in it runs either.
    let refusal = json!({"type": "message", "id": "msg_r", "role": "assistant", "content": [{"type": "refusal", "refusal": "I can't help with that."}]});
    let mut chat = bench.chat("build").await;
    fixture.on(
        "POST",
        RESPONSES,
        events(vec![json!({"type": "response.refusal.delta", "delta": "I can't help with that."}), testing::finished(&[refusal], 1, 1)], After::End),
    );
    let (said, rest, how) = chat.turn("Do something bad").await;
    assert_eq!((said.as_str(), how), ("I can't help with that.", Ok(Stop::Refused)));
    assert!(!rest.iter().any(|e| matches!(e, Event::Tool { .. } | Event::Permission { .. })));
}

#[tokio::test]
async fn work_cut_off_by_a_restart_is_written_down_as_it_was_and_never_run_again() {
    let fixture = Fixture::start().await;
    let bench = bench(&fixture, "restart").await;
    bench.project.write("src/math.rs", MATH);
    let account = bench.service.active_profile().unwrap().id;
    // The app closed mid-run: a reply asked for an edit and a command. The
    // edit had been approved and begun; the command hadn't been reached.
    let edit = json!({"root": null, "path": "src/math.rs", "expected_revision": tools::revision(MATH.as_bytes()), "old_text": "a - b", "new_text": "a + b"});
    let run = json!({"root": null, "cwd": ".", "program": "touch", "args": ["ran.txt"], "timeout_seconds": null});
    let kept = |item: Value| -> Item { serde_json::from_value(item).unwrap() };
    let call_kept = |id: &str, name: &str, arguments: &Value| {
        kept(json!({"type": "function_call", "call_id": id, "namespace": "workspace", "name": name, "arguments": arguments.to_string()}))
    };
    let before = vec![
        Item::user("Fix add and touch the marker"),
        call_kept("e1", "edit_file", &edit),
        call_kept("r1", "run_command", &run),
        Item::Intent { call_id: "e1".into() },
    ];
    bench.kept.append("chatgpt-cut-off", &account, 0, &before).unwrap();

    let mut chat = Chat::open(&bench.service, bench.open(Some("build"), Some("chatgpt-cut-off".into()))).await;
    assert_eq!(chat.history, History::Kept);
    // Nothing happens because the thread was opened: no request, no question, no command.
    chat.quiet().await;
    assert_eq!(fixture.count("POST", RESPONSES), 0);
    assert!(!bench.project.0.join("ran.txt").exists());
    assert_eq!(bench.project.read("src/math.rs"), MATH);
    // A yes left over from before the restart approves nothing.
    chat.send(Command::Answer { id: 1, answer: Some("allow".into()) });
    chat.quiet().await;

    fixture.on("POST", RESPONSES, output_stream(&[message("An edit was interrupted; I can't tell whether it landed without reading the file.")]));
    let (_, rest, how) = chat.turn("What changed?").await;
    assert_eq!(how, Ok(Stop::Finished));
    assert!(!rest.iter().any(|e| matches!(e, Event::Permission { .. })));
    assert!(!bench.project.0.join("ran.txt").exists(), "a command with no result is not run to find out");
    // The person is shown what is and isn't known.
    let (unknown, never) = (card(&rest, "recovered-e1"), card(&rest, "recovered-r1"));
    assert!(unknown.title == "edit_file · outcome unknown" && unknown.status == Some(Status::Failed) && unknown.output.contains("not known"), "{unknown:?}");
    assert!(never.title == "run_command · not run" && never.output.contains("It was not run"), "{never:?}");
    // And so is the model: each open call has a truthful answer, ahead of the new message.
    let request = fixture.last("POST", RESPONSES);
    well_formed(&request);
    let told: HashMap<String, Value> = results(&request).into_iter().collect();
    assert_eq!((&told["e1"]["status"], &told["r1"]["status"]), (&json!("unknown"), &json!("cancelled")));
    assert!(told["e1"]["message"].as_str().unwrap().contains("Do not run a command again"));
    let input = request.json()["input"].as_array().unwrap().clone();
    assert_eq!(input.last().unwrap()["content"], "What changed?");
    assert_eq!(input.len(), 6);
    assert_eq!(bench.saved("chatgpt-cut-off").await.len(), 8, "the answers are kept, so the next session doesn't mend it again");
}

#[tokio::test]
async fn a_history_that_cant_be_saved_stops_the_run_before_it_changes_anything() {
    let fixture = Fixture::start().await;
    let bench = bench(&fixture, "disk").await;
    fixture.answer("POST", RESPONSES, |request| match since(request).1.len() {
        0 => output_stream(&[call("make", "create_file", json!({"root": null, "path": "made.txt", "content": "x"}))]),
        _ => output_stream(&[message("Done.")]),
    });
    let mut chat = bench.chat("build").await;
    bench.kept.1.store(true, Ordering::SeqCst);
    let (_, rest, how) = chat.turn("Make the file").await;
    assert!(failed(how).contains("couldn't save this thread's history"));
    assert_eq!(card(&rest, "make").status, Some(Status::Pending), "it stops before the file is so much as looked at");
    assert!(!bench.project.0.join("made.txt").exists(), "an edit that needs no yes still isn't made until it can be written down");
    assert_eq!(fixture.count("POST", RESPONSES), 1);
    // The disk comes back: the thread carries on, what couldn't be written then is written now, and the call it never ran says so.
    bench.kept.1.store(false, Ordering::SeqCst);
    let (said, rest, _) = chat.turn("Try again").await;
    assert_eq!((said.as_str(), questions(&rest)), ("Done.", 0));
    for request in &fixture.requests("POST", RESPONSES)[1..] {
        well_formed(request);
    }
    assert_eq!(bench.project.read("made.txt"), "x");
    let kept = bench.saved(&chat.session).await;
    assert!(matches!(&kept[0], Item::Text { content, .. } if content == "Make the file"), "{kept:?}");
    assert_eq!(kept.iter().filter(|item| item.call().is_some()).count(), 2);
}

#[tokio::test]
async fn a_run_that_goes_in_circles_is_paused_and_says_where_it_stands() {
    let fixture = Fixture::start().await;
    let bench = bench(&fixture, "limits").await;
    bench.project.write("a.txt", "one\n");
    // The same call failing the same way.
    fixture.answer("POST", RESPONSES, |request| output_stream(&[call(&format!("m{}", results(request).len()), "read_file", read("missing.txt"))]));
    let mut chat = bench.chat("plan").await;
    let (said, _, how) = chat.turn("Read the missing file").await;
    assert_eq!(how, Ok(Stop::Paused));
    assert!(
        said.contains("paused this run because `read_file` failed the same way 3 times") && said.contains("3 tool calls") && said.contains("Continue, or send any message"),
        "{said}"
    );
    assert_eq!(fixture.count("POST", RESPONSES), 3, "no more requests once it is paused");
    chat.quiet().await;

    // Calls that keep succeeding still end: the cap on requests, then a pause.
    fixture.answer("POST", RESPONSES, |request| {
        let (said, done) = since(request);
        match said.as_str() {
            "continue" => output_stream(&[message("Carrying on.")]),
            _ => output_stream(&[call(
                &format!("l{}", done.len()),
                "read_file",
                json!({"root": null, "path": "a.txt", "start_line": done.len() + 1, "line_count": 1}),
            )]),
        }
    });
    let mut chat = bench.chat("plan").await;
    let before = fixture.count("POST", RESPONSES);
    let (said, _, how) = chat.turn("Read forever").await;
    assert_eq!(how, Ok(Stop::Paused));
    assert!(
        said.contains(&format!("after {MAX_STEPS} requests to the model")) && said.contains(&format!("{MAX_STEPS} tool calls, 0 edits applied, 0 commands run")),
        "{said}"
    );
    assert_eq!(fixture.count("POST", RESPONSES), before + MAX_STEPS);
    // Saying so is all it takes to go on, from a history that is whole and doesn't hold Chat's own note.
    assert_eq!(chat.turn("continue").await.0, "Carrying on.");
    let request = fixture.last("POST", RESPONSES);
    well_formed(&request);
    assert!(!String::from_utf8_lossy(&request.body).contains("paused this run"));
}

#[tokio::test]
async fn a_project_thread_builds_or_plans_and_older_threads_come_back_without_new_powers() {
    let fixture = Fixture::start().await;
    let (service, _, _) = fixture.signed_in("modes").await;
    let project = Project::new("modes");
    project.write("a.txt", "one\n");
    let open = || Open { workspace: Some(project.workspace()), ..Default::default() };
    // A new thread in a project builds, with exactly two modes to choose between.
    let mut chat = Chat::open(&service, open()).await;
    let mode = chat.settings.iter().find(|s| s.role == Role::Mode).unwrap().clone();
    assert_eq!((mode.id.as_str(), mode.current.as_str(), chat.settings[0].role), ("mode", "build", Role::Mode));
    assert_eq!(
        mode.choices.iter().map(|c| (c.id.as_str(), c.name.as_str(), c.detail.as_deref().unwrap())).collect::<Vec<_>>(),
        [("build", "Build", "Executes tools based on your permission rules"), ("plan", "Plan", "Explores and plans; doesn't edit the project")]
    );

    // The first message goes straight to work: nothing stands between it and the model, and it has its tools.
    fixture.answer("POST", RESPONSES, one_at_a_time(vec![call("read", "read_file", read("a.txt"))]));
    let (said, rest, how) = chat.turn("Read a.txt").await;
    assert_eq!((said.as_str(), how, questions(&rest)), ("read=ok", Ok(Stop::Finished), 0));
    let first = fixture.requests("POST", RESPONSES)[0].json();
    assert!(first["tools"].is_array() && first["instructions"].as_str().unwrap().contains("Build mode"));
    // Plan and back: the same thread, with everything in it, and a mode that isn't one is no mode.
    assert_eq!(chat.set("mode", "plan").await[0].current, "plan");
    for not_a_mode in ["chat", "explore", "code", "auto", ""] {
        assert_eq!(chat.set("mode", not_a_mode).await[0].current, "plan", "{not_a_mode}");
    }
    fixture.on("POST", RESPONSES, output_stream(&[message("Here is the plan.")]));
    chat.turn("What next?").await;
    let planned = fixture.last("POST", RESPONSES).json();
    assert!(planned["instructions"].as_str().unwrap().contains("Plan mode"));
    assert_eq!(planned["input"].as_array().unwrap().len(), 5, "what Build read is still in the conversation");
    assert_eq!(planned["input"][0], first["input"][0]);

    // A thread saved by an earlier build opens under today's names. What could edit builds; what
    // could only read, or only talk, or never said, plans. Nothing saved gains the power to write.
    let reopened = |picks: &[(&str, &str)], previous: Option<&str>| {
        let picks = picks.iter().map(|(id, value)| (id.to_string(), value.to_string())).collect();
        Open { picks, previous: previous.map(str::to_string), ..open() }
    };
    for (picks, previous, expect) in [
        (vec![("mode", "code")], Some("chatgpt-old"), "build"),
        (vec![("mode", "explore")], Some("chatgpt-old"), "plan"),
        (vec![("mode", "chat")], Some("chatgpt-old"), "plan"),
        (vec![], Some("chatgpt-old"), "plan"),
        (vec![("mode", "build")], Some("chatgpt-old"), "build"),
        (vec![("mode", "plan")], Some("chatgpt-old"), "plan"),
        // Something no build ever called a mode is not taken for permission to write.
        (vec![("mode", "bypassPermissions")], None, "plan"),
        (vec![("mode", "bypassPermissions")], Some("chatgpt-old"), "plan"),
        // A mode Chat set for a thread another agent started is the one it gets.
        (vec![("mode", "build"), (crate::agent::MODE_PICK, "plan")], None, "plan"),
        (vec![], None, "build"),
    ] {
        let chat = Chat::open(&service, reopened(&picks, previous)).await;
        assert_eq!(chat.mode(), Some(expect), "{picks:?} {previous:?}");
        // What is said back, and so what the thread saves from now on, is today's name.
        let offered: Vec<&str> = chat.settings[0].choices.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(offered, ["build", "plan"]);
    }
    // A thread that was text only now plans: it can look, and still can't change anything.
    let mut old = Chat::open(&service, reopened(&[("mode", "chat")], Some("chatgpt-old"))).await;
    fixture.answer("POST", RESPONSES, one_at_a_time(vec![call("make", "create_file", json!({"root": null, "path": "b.txt", "content": "x"}))]));
    assert_eq!(old.turn("Make b.txt").await.0, "make=denied");
    assert!(!project.0.join("b.txt").exists());

    // Without a project there are no modes to offer, whatever is asked for, and no tools.
    let mut loose = Chat::open(&service, Open { picks: vec![("mode".into(), "build".into())], ..Default::default() }).await;
    assert_eq!(loose.mode(), None);
    loose.send(Command::Set { setting: "mode".into(), choice: "build".into() });
    let Event::Settings(settings) = loose.next().await else { panic!() };
    assert!(settings.iter().all(|s| s.role == Role::Model), "asking doesn't make a mode appear");
    fixture.on("POST", RESPONSES, testing::reply_stream(&["Just talking."]));
    assert_eq!(loose.turn("Hi").await.0, "Just talking.", "a plain question is still answered");
    assert!(fixture.last("POST", RESPONSES).json().get("tools").is_none());
}

#[tokio::test]
async fn sealed_reasoning_is_asked_for_until_the_route_says_it_wont_give_it() {
    let fixture = Fixture::start().await;
    let bench = bench(&fixture, "sealed").await;
    let refused = |param: &str| {
        testing::json(400, json!({"error": {"code": "subscription_sharing_unsupported_capability", "message": "Not supported.", "param": param}}))
    };
    let mut chat = bench.chat("plan").await;
    fixture.script("POST", RESPONSES, vec![refused("include"), output_stream(&[message("Fine without.")])]);
    assert_eq!(chat.turn("Hi").await, ("Fine without.".to_string(), chat_usage(), Ok(Stop::Finished)));
    let requests = fixture.requests("POST", RESPONSES);
    assert_eq!(requests.len(), 2, "asked again once, before anything was generated");
    assert!(requests[0].json().get("include").is_some() && requests[1].json().get("include").is_none());
    assert_eq!(requests[0].json()["tools"], requests[1].json()["tools"], "the tools stay");
    chat.turn("Again").await;
    assert!(fixture.last("POST", RESPONSES).json().get("include").is_none(), "and not asked for again this session");
    // Anything else the route won't take is said, with what it was about, not worked around.
    fixture.on("POST", RESPONSES, refused("tools[0].tools[2].strict"));
    let before = fixture.count("POST", RESPONSES);
    let why = failed(chat.turn("Hi").await.2);
    assert!(why.contains("doesn't support here: tools[0].tools[2].strict"), "{why}");
    assert_eq!(fixture.count("POST", RESPONSES), before + 1);

    // A refusal that is about reasoning but not about sealing it is not taken for one: a new
    // session still asks for sealed reasoning afterwards, and the request isn't quietly made again.
    let mut chat = bench.chat("plan").await;
    for param in ["reasoning.effort", "reasoning", "reasoning.summary"] {
        fixture.on("POST", RESPONSES, refused(param));
        let before = fixture.count("POST", RESPONSES);
        let why = failed(chat.turn("Hi").await.2);
        assert!(why.contains(param), "{why}");
        assert_eq!(fixture.count("POST", RESPONSES), before + 1, "{param}");
        assert!(fixture.last("POST", RESPONSES).json().get("include").is_some(), "{param}");
    }
    for param in ["include", "include[0]", "reasoning.encrypted_content"] {
        let mut chat = bench.chat("plan").await;
        fixture.script("POST", RESPONSES, vec![refused(param), output_stream(&[message("Fine without.")])]);
        assert_eq!(chat.turn("Hi").await.0, "Fine without.", "{param}");
    }
}

/// The effort setting as a session offers it: what is picked, and the choices by id.
fn effort_of(settings: &[Setting]) -> Option<(String, Vec<String>)> {
    settings.iter().find(|s| s.role == Role::Effort).map(|s| (s.current.clone(), s.choices.iter().map(|c| c.id.clone()).collect()))
}

#[tokio::test]
async fn reasoning_effort_is_offered_from_the_catalog_and_sent_as_it_was_picked() {
    let fixture = Fixture::start().await;
    let bench = bench(&fixture, "effort").await;
    bench.project.write("a.txt", "one\n");
    let levels = |ids: &[&str]| json!(ids.iter().map(|id| json!({"effort": id, "description": format!("{id} thinking")})).collect::<Vec<_>>());
    let catalog = |thinker: &[&str]| {
        testing::json(
            200,
            json!({"models": [
                {"slug": "thinker", "display_name": "Thinker", "visibility": "list", "context_window": 200000,
                 "supported_reasoning_levels": levels(thinker), "default_reasoning_level": "medium"},
                {"slug": "other", "display_name": "Other", "visibility": "list", "supported_reasoning_levels": levels(&["low", "high"])},
                {"slug": "fixed", "display_name": "Fixed", "visibility": "list", "supported_reasoning_levels": levels(&["high"])},
                {"slug": "none", "display_name": "None", "visibility": "list", "supported_reasoning_levels": []},
                {"slug": "unsaid", "display_name": "Unsaid", "visibility": "list"},
            ]}),
        )
    };
    fixture.on("GET", "/v1/models", catalog(&["low", "medium", "high", "xhigh"]));
    let account = bench.service.active_profile().unwrap().id;
    bench.service.models(&account, true).await.unwrap();
    // A model that reads the file, then answers: two requests a message, the second a continuation.
    let reads = || one_at_a_time(vec![call("read", "read_file", read("a.txt"))]);
    fixture.answer("POST", RESPONSES, reads());
    // What the last message's requests asked for: the effort, and whether reasoning was asked for sealed.
    let sent = |fixture: &Fixture, from: usize| -> Vec<(Value, bool)> {
        fixture.requests("POST", RESPONSES)[from..]
            .iter()
            .map(|request| {
                let body = request.json();
                assert!(!request.body.windows(20).any(|w| w == b"configuration_update"), "a change of effort is never put into the conversation");
                (body.get("reasoning").cloned().unwrap_or(Value::Null), body.get("include").is_some())
            })
            .collect()
    };

    let mut chat = bench.chat("build").await;
    // The model in use lists four levels: Default and each of them, least first, are the stops.
    let effort = chat.effort().expect("an effort control for a model that lists levels").clone();
    assert_eq!((effort.id.as_str(), effort.name.as_str(), effort.current.as_str()), ("reasoning_effort", "Reasoning effort", "default"));
    assert_eq!(
        effort.choices.iter().map(|c| (c.id.as_str(), c.name.as_str(), c.detail.as_deref().unwrap())).collect::<Vec<_>>(),
        [
            ("default", "Default", "The model's own default (Medium)"),
            ("low", "Low", "low thinking"),
            ("medium", "Medium", "medium thinking"),
            ("high", "High", "high thinking"),
            ("xhigh", "Extra high", "xhigh thinking"),
        ]
    );
    assert_eq!(effort.current_name(), "Default");

    // Default says nothing about effort, in the first request and in the one that carries a tool's result.
    chat.turn("Read it").await;
    assert_eq!(sent(&fixture, 0), [(Value::Null, true), (Value::Null, true)]);
    // Picked, it goes in every request of the next message, with sealed reasoning asked for as before.
    assert_eq!(effort_of(&chat.set("reasoning_effort", "high").await).unwrap().0, "high");
    assert_eq!(chat.effort().unwrap().current_name(), "High");
    let before = fixture.count("POST", RESPONSES);
    chat.turn("Read it again").await;
    assert_eq!(sent(&fixture, before), [(json!({"effort": "high"}), true), (json!({"effort": "high"}), true)]);

    // Changed while a reply is on its way: the message under way finishes at the effort it began
    // with, and the next one has the new one.
    fixture.answer("POST", RESPONSES, move |request| match since(request).1.len() {
        0 => output_stream(&[call("read", "read_file", read("a.txt"))]).after(Duration::from_millis(250)),
        _ => output_stream(&[message("Read.")]),
    });
    let before = fixture.count("POST", RESPONSES);
    chat.send(Command::Prompt("And once more".into()));
    tokio::time::sleep(Duration::from_millis(60)).await;
    chat.send(Command::Set { setting: "reasoning_effort".into(), choice: "xhigh".into() });
    let (_, rest, how) = chat.finish().await;
    assert_eq!(how, Ok(Stop::Finished));
    assert!(rest.iter().any(|e| matches!(e, Event::Settings(settings) if effort_of(settings).unwrap().0 == "xhigh")), "the pick shows at once");
    assert_eq!(sent(&fixture, before), [(json!({"effort": "high"}), true), (json!({"effort": "high"}), true)]);
    fixture.answer("POST", RESPONSES, reads());
    let before = fixture.count("POST", RESPONSES);
    chat.turn("Now").await;
    assert_eq!(sent(&fixture, before), [(json!({"effort": "xhigh"}), true), (json!({"effort": "xhigh"}), true)]);
    // A level the model doesn't list is no pick: what stands is said back.
    for made_up in ["ultra", "", "DEFAULT", "none"] {
        assert_eq!(effort_of(&chat.set("reasoning_effort", made_up).await).unwrap().0, "xhigh", "{made_up}");
    }

    // The effort belongs to the model it was picked for. Another model starts at its own default,
    // offers its own levels, and going back finds the first model's pick where it was left.
    let settings = chat.set("model", "other").await;
    assert_eq!(effort_of(&settings).unwrap(), ("default".to_string(), vec!["default".to_string(), "low".to_string(), "high".to_string()]));
    let before = fixture.count("POST", RESPONSES);
    chat.turn("On the other").await;
    assert_eq!(sent(&fixture, before), [(Value::Null, true), (Value::Null, true)]);
    assert_eq!(fixture.last("POST", RESPONSES).json()["model"], "other");
    chat.set("reasoning_effort", "low").await;
    assert_eq!(effort_of(&chat.set("model", "thinker").await).unwrap().0, "xhigh");
    assert_eq!(effort_of(&chat.set("model", "other").await).unwrap().0, "low");
    // A model with one level, with none, or whose catalog entry doesn't say has no control at all,
    // and nothing about effort is sent for it.
    for fixed in ["fixed", "none", "unsaid"] {
        let settings = chat.set("model", fixed).await;
        assert_eq!(effort_of(&settings), None, "{fixed}");
        chat.send(Command::Set { setting: "reasoning_effort".into(), choice: "high".into() });
        let Event::Settings(settings) = chat.next().await else { panic!() };
        assert_eq!(effort_of(&settings), None, "asking doesn't make one appear");
        let before = fixture.count("POST", RESPONSES);
        chat.turn("Here").await;
        assert_eq!(sent(&fixture, before), [(Value::Null, true), (Value::Null, true)], "{fixed}");
    }
    // Plan or Build, it is the same thread with the same effort.
    chat.set("model", "thinker").await;
    assert_eq!(effort_of(&chat.set("mode", "plan").await).unwrap().0, "xhigh");
    let before = fixture.count("POST", RESPONSES);
    chat.turn("In plan").await;
    assert_eq!(sent(&fixture, before), [(json!({"effort": "xhigh"}), true), (json!({"effort": "xhigh"}), true)]);
    assert_eq!(effort_of(&chat.set("mode", "build").await).unwrap().0, "xhigh");

    // What a thread saves is what its settings say, and that is what comes back after a restart.
    let picks: Vec<(String, String)> = chat.settings.iter().map(|s| (s.id.clone(), s.current.clone())).collect();
    assert_eq!(picks, [("mode", "build"), ("model", "thinker"), ("reasoning_effort", "xhigh")].map(|(id, value)| (id.to_string(), value.to_string())));
    let session = chat.session.clone();
    drop(chat);
    let restarted = fixture.service_in(&bench.accounts, bench.secrets.clone());
    let reopen = |picks: &[(&str, &str)], previous: Option<String>| Open {
        picks: picks.iter().map(|(id, value)| (id.to_string(), value.to_string())).collect(),
        ..bench.open(None, previous)
    };
    let mut chat = Chat::open(&restarted, reopen(&[("mode", "build"), ("model", "thinker"), ("reasoning_effort", "xhigh")], Some(session))).await;
    assert_eq!((chat.model().unwrap().current.as_str(), effort_of(&chat.settings).unwrap().0.as_str()), ("thinker", "xhigh"));
    let before = fixture.count("POST", RESPONSES);
    chat.turn("After the restart").await;
    assert_eq!(sent(&fixture, before), [(json!({"effort": "xhigh"}), true), (json!({"effort": "xhigh"}), true)]);
    // A new thread in the project starts on what was last picked there; one whose saved effort its
    // model doesn't take, or whose model is gone, starts at the default rather than at something else.
    for (picks, expect) in [
        (vec![("model", "thinker"), ("reasoning_effort", "low")], Some("low")),
        (vec![("model", "thinker"), ("reasoning_effort", "default")], Some("default")),
        (vec![("model", "other"), ("reasoning_effort", "xhigh")], Some("default")),
        (vec![("model", "gone"), ("reasoning_effort", "high")], Some("default")),
        (vec![("model", "none"), ("reasoning_effort", "high")], None),
        (vec![("model", "thinker")], Some("default")),
    ] {
        let fresh = Chat::open(&restarted, reopen(&picks, None)).await;
        assert_eq!(effort_of(&fresh.settings).map(|(current, _)| current).as_deref(), expect, "{picks:?}");
    }
    // A conversation without a project has the same control, and the same field in its request.
    let mut loose = Chat::open(&restarted, Open { picks: vec![("model".into(), "thinker".into()), ("reasoning_effort".into(), "low".into())], ..Default::default() }).await;
    fixture.on("POST", RESPONSES, testing::reply_stream(&["Hello."]));
    loose.turn("Hi").await;
    let plain = fixture.last("POST", RESPONSES).json();
    let mut fields: Vec<&str> = plain.as_object().unwrap().keys().map(String::as_str).collect();
    fields.sort();
    assert_eq!((fields, &plain["reasoning"]), (vec!["input", "instructions", "model", "reasoning", "store", "stream"], &json!({"effort": "low"})));
    // A request Chat makes for itself, with no thread's picks, is left at the model's default.
    let mut helper = Chat::open(&restarted, Open::default()).await;
    helper.turn("Hi").await;
    assert!(fixture.last("POST", RESPONSES).json().get("reasoning").is_none());

    // OpenAI won't take the level after all. Nothing is sent at another: the levels are fetched
    // again, the person is told what to do, and the control shows what the model takes now.
    fixture.answer("POST", RESPONSES, reads());
    let refused = testing::json(400, json!({"error": {"code": "unsupported_value", "message": "Unsupported value: 'xhigh' is not supported with this model.", "param": "reasoning.effort"}}));
    fixture.on("POST", RESPONSES, refused);
    fixture.on("GET", "/v1/models", catalog(&["low", "medium"]));
    let (posts, lists) = (fixture.count("POST", RESPONSES), fixture.count("GET", "/v1/models"));
    chat.send(Command::Prompt("Think hard".into()));
    let mut settings = None;
    let why = loop {
        match chat.next().await {
            Event::TurnEnded(how) => break failed(how),
            Event::Settings(now) => settings = Some(now),
            _ => {}
        }
    };
    assert!(why.contains("wouldn't take reasoning effort “Extra high” for Thinker") && why.contains("Nothing was sent at another effort"), "{why}");
    assert!(why.contains("pick another level") && why.contains("'xhigh' is not supported"), "{why}");
    assert_eq!((fixture.count("POST", RESPONSES), fixture.count("GET", "/v1/models")), (posts + 1, lists + 1), "asked once, and the levels read again");
    if settings.is_none() {
        let Event::Settings(now) = chat.next().await else { panic!() };
        settings = Some(now);
    }
    assert_eq!(effort_of(&settings.unwrap()).unwrap(), ("default".to_string(), vec!["default".to_string(), "low".to_string(), "medium".to_string()]));
    // The refusal was about effort, not about sealing: sealed reasoning is still asked for.
    fixture.answer("POST", RESPONSES, reads());
    let before = fixture.count("POST", RESPONSES);
    chat.turn("Then at the default").await;
    assert_eq!(sent(&fixture, before), [(Value::Null, true), (Value::Null, true)]);

    // Another account signs in: its catalog decides, and a level only the first account's model took is gone.
    fixture.on(
        "GET",
        "/v1/models",
        testing::json(200, json!({"models": [{"slug": "thinker", "display_name": "Thinker", "visibility": "list", "supported_reasoning_levels": levels(&["minimal", "high"])}]})),
    );
    chat.set("reasoning_effort", "low").await;
    fixture.sign_in(&restarted, SignInKind::New, "oaiapp_2", "user-2", SCOPES).await;
    let mut offered = Vec::new();
    while let Ok(Some(Event::Settings(settings))) = tokio::time::timeout(Duration::from_millis(300), chat.events.next()).await {
        offered = settings;
    }
    assert_eq!(effort_of(&offered).unwrap(), ("default".to_string(), vec!["default".to_string(), "minimal".to_string(), "high".to_string()]));
    let fresh = Chat::open(&restarted, reopen(&[("model", "thinker"), ("reasoning_effort", "low")], None)).await;
    assert_eq!(effort_of(&fresh.settings).unwrap().0, "default");
    let fresh = Chat::open(&restarted, reopen(&[("model", "thinker"), ("reasoning_effort", "high")], None)).await;
    assert_eq!(effort_of(&fresh.settings).unwrap().0, "high");
}

#[tokio::test]
async fn questions_checklists_patches_and_parallel_reads_work_through_a_run() {
    use crate::agent::{QuestionKind, Step};
    let fixture = Fixture::start().await;
    let bench = bench(&fixture, "more-tools").await;
    bench.project.write("AGENTS.md", "Always run `sh check.sh` after changing code.\n");
    bench.project.write("src/a.rs", "pub fn a() -> u8 {\n    1\n}\n");
    bench.project.write("src/b.rs", "pub fn b() -> u8 {\n    1\n}\n");
    bench.project.write("check.sh", "grep -q 2 src/a.rs && grep -q 2 src/b.rs && echo ok\n");
    let patch = "*** Begin Patch\n*** Update File: src/a.rs\n@@ pub fn a() -> u8 {\n-    1\n+    2\n*** Update File: src/b.rs\n-    1\n+    2\n*** Add File: NOTES.md\n+Both return 2 now.\n*** End Patch";
    let calls = vec![
        // One reply: the checklist, then three reads side by side.
        vec![
            call("plan", "todo", json!({"todos": [{"content": "Read both files", "status": "in_progress"}, {"content": "Patch them", "status": "pending"}]})),
            call("r1", "read_file", read("src/a.rs")),
            call("r2", "read_file", read("src/b.rs")),
            call("r3", "glob", json!({"root": null, "pattern": "src/*.rs", "cursor": null})),
        ],
        vec![call("ask", "question", json!({"questions": [
            {"question": "Which value should they return?", "header": "Value", "options": [{"label": "2", "description": null}, {"label": "3", "description": null}], "multiple": false, "custom": true},
        ]}))],
        vec![call("patch", "apply_patch", json!({"root": null, "patch": patch}))],
        vec![call("check", "run_command", run("sh", &["check.sh"]))],
    ];
    fixture.answer("POST", RESPONSES, move |request| {
        let (_, done) = since(request);
        let step = [0, 4, 5, 6].iter().position(|n| *n == done.len());
        match step {
            Some(step) => output_stream(&calls[step]),
            None => output_stream(&[message(&done.iter().map(|(id, told)| format!("{id}={}", told["status"].as_str().unwrap())).collect::<Vec<_>>().join(" "))]),
        }
    });
    let mut chat = bench.chat("build").await;
    chat.send(Command::Prompt("Make both return the agreed value".into()));
    // The checklist reaches the thread before anything else is shown of its call.
    let mut seen = Vec::new();
    let (form, form_fields) = loop {
        match chat.next().await {
            Event::Ask { id, questions, .. } => break (id, questions),
            Event::TurnEnded(how) => panic!("ended {how:?} without asking: {seen:?}"),
            other => seen.push(other),
        }
    };
    assert!(seen.contains(&Event::Plan(vec![(Step::Doing, "Read both files".into()), (Step::Todo, "Patch them".into())])));
    // The reads ran together: all three were running before any of them finished, and their results are in the order asked.
    let running_or_done: Vec<(String, Status)> = seen
        .iter()
        .filter_map(|e| match e {
            Event::Tool { id, patch } if id.starts_with('r') && patch.status.is_some_and(|s| matches!(s, Status::Running | Status::Done)) => Some((id.clone(), patch.status.unwrap())),
            _ => None,
        })
        .collect();
    let first_done = running_or_done.iter().position(|(_, s)| *s == Status::Done).unwrap();
    assert_eq!(running_or_done[..first_done].iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), ["r1", "r2", "r3"], "{running_or_done:?}");
    // The question is a form, not a permission: one pick, and room for the person's own words.
    assert_eq!(form_fields.iter().map(|q| q.field.as_str()).collect::<Vec<_>>(), ["q1", "q1_other"]);
    assert!(matches!(&form_fields[0].kind, QuestionKind::Single(picks) if picks.len() == 2));
    assert_eq!(questions(&seen), 0);
    // An answer to some other form is passed over; this one's goes on.
    chat.send(Command::Reply { id: form + 9, replies: Some(vec![("q1".into(), Reply::Picks(vec!["3".into()]))]) });
    chat.quiet().await;
    chat.send(Command::Reply { id: form, replies: Some(vec![("q1".into(), Reply::Picks(vec!["2".into()]))]) });
    let (said, rest, how) = chat.finish().await;
    assert_eq!(how, Ok(Stop::Finished));
    assert_eq!(said, "plan=ok r1=ok r2=ok r3=ok ask=ok patch=ok check=ok");
    assert_eq!(questions(&rest), 0, "the patch and the command went ahead unasked");
    assert_eq!((bench.project.read("src/a.rs").as_str(), bench.project.read("src/b.rs").as_str()), ("pub fn a() -> u8 {\n    2\n}\n", "pub fn b() -> u8 {\n    2\n}\n"));
    assert_eq!(bench.project.read("NOTES.md"), "Both return 2 now.\n");
    let patched = card(&rest, "patch");
    assert_eq!((patched.title.as_str(), patched.status, patched.diffs.len()), ("Patch 3 files", Some(Status::Done), 3));
    let requests = fixture.requests("POST", RESPONSES);
    let told: HashMap<String, Value> = since(requests.last().unwrap()).1.into_iter().collect();
    assert_eq!(told["ask"]["answers"], json!([{"question": "Which value should they return?", "answer": ["2"]}]));
    assert_eq!(told["check"]["output"], "ok\n");
    // Results went back in the order the calls were made, each after its call.
    well_formed(requests.last().unwrap());
    let order: Vec<String> = requests[1].json()["input"].as_array().unwrap().iter().filter(|i| i["type"] == "function_call_output").map(|i| i["call_id"].as_str().unwrap().to_string()).collect();
    assert_eq!(order, ["plan", "r1", "r2", "r3"]);
    // The project's own instructions were sent with every request, as its text.
    for request in &requests {
        let instructions = request.json()["instructions"].as_str().unwrap().to_string();
        assert!(instructions.contains("<project-instructions file=\"AGENTS.md\">\nAlways run `sh check.sh`"), "{instructions}");
    }
    // The patch was written down as begun before it ran; the reads and the question weren't.
    assert_eq!(begun_and_finished(&bench.saved(&chat.session).await), ["patch", "check"]);

    // A form the person dismisses, or a stop while it is open, answers nothing.
    fixture.answer("POST", RESPONSES, one_at_a_time(vec![call("ask2", "question", json!({"questions": [{"question": "Go on?", "header": null, "options": [], "multiple": false, "custom": false}]}))]));
    chat.send(Command::Prompt("Ask me".into()));
    let form = loop {
        if let Event::Ask { id, .. } = chat.next().await {
            break id;
        }
    };
    // Dismissed, as in OpenCode, the question ends the step and the turn.
    chat.send(Command::Reply { id: form, replies: None });
    assert_eq!(chat.finish().await.2, Ok(Stop::Cancelled));
    chat.send(Command::Prompt("Ask me again".into()));
    loop {
        if let Event::Ask { .. } = chat.next().await {
            break;
        }
    }
    chat.send(Command::Cancel);
    assert_eq!(chat.finish().await.2, Ok(Stop::Cancelled));
}

#[tokio::test]
async fn a_subagent_explores_in_its_own_context_and_reports_back_without_changing_anything() {
    let fixture = Fixture::start().await;
    let bench = bench(&fixture, "subagent").await;
    bench.project.write("src/a.rs", "pub fn used() {}\n");
    bench.project.write("src/b.rs", "fn main() { a::used(); }\n");
    bench.project.write(".env", "TOKEN=secret\n");
    fixture.answer("POST", RESPONSES, |request| {
        let body = request.json();
        let instructions = body["instructions"].as_str().unwrap();
        let (said, done) = since(request);
        if instructions.contains("You are a subagent") {
            // The child: its own conversation, Plan's tools without the ones it may not have.
            let offered: Vec<&str> = body["tools"][0]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
            assert!(!offered.iter().any(|n| ["subagent", "question", "todo", "edit_file", "create_file", "apply_patch", "thread_list"].contains(n)), "{offered:?}");
            assert_eq!(said, "Find where `used` is called, and report with path:line.");
            assert_eq!(body["input"][0]["content"], said, "it starts from the task alone, not the parent's conversation");
            return match done.len() {
                0 => output_stream(&[
                    call("c-grep", "grep", json!({"root": null, "path": ".", "pattern": "used(", "glob": null, "literal": true})),
                    call("c-edit", "create_file", json!({"root": null, "path": "x.txt", "content": "x"})),
                    call("c-env", "read_file", read(".env")),
                    call("c-again", "subagent", json!({"prompt": "go deeper", "role": "explore"})),
                ]),
                _ => {
                    let told: Vec<String> = done.iter().map(|(id, v)| format!("{id}={}", v["status"].as_str().unwrap())).collect();
                    output_stream(&[message(&format!("`used` is called at src/b.rs:1. ({})", told.join(" ")))])
                }
            };
        }
        match done.len() {
            0 => output_stream(&[call("sub", "subagent", json!({"prompt": "Find where `used` is called, and report with path:line.", "role": "explore"}))]),
            _ => output_stream(&[message(&format!("Report: {}", done[0].1["report"].as_str().unwrap_or("none")))]),
        }
    });
    let mut chat = bench.chat("build").await;
    chat.send(Command::Prompt("Who calls used?".into()));
    // Reading the .env file asks, as Explore's rules say; the question is the person's, as any is.
    let (before, asked, tool, title) = chat.asked().await;
    assert_eq!((tool.as_str(), title.as_str()), ("c-env", "Read `.env`? “Allow always” saves read `.env` for this project."));
    chat.allow(asked);
    let (said, mut rest, how) = chat.finish().await;
    rest.splice(0..0, before);
    assert_eq!(how, Ok(Stop::Finished));
    assert_eq!(said, "Report: `used` is called at src/b.rs:1. (c-grep=ok c-edit=denied c-env=ok c-again=denied)");
    // Nothing changed: Explore's rules deny edits and further subagents.
    assert!(!bench.project.0.join("x.txt").exists());
    // What it did shows under the call that started it, as a subagent.
    let sub = rest.iter().find_map(|e| match e {
        Event::Tool { id, patch } if id == "sub" => patch.subagent.clone(),
        _ => None,
    });
    assert_eq!(sub.and_then(|s| s.kind), Some("Explore".into()));
    let nested: Vec<&str> = rest.iter().filter_map(|e| match e {
        Event::Sub { parent, event } if parent == "sub" => match event.as_ref() {
            Event::Tool { id, .. } => Some(id.as_str()),
            _ => None,
        },
        _ => None,
    }).collect();
    assert!(nested.contains(&"c-grep") && nested.contains(&"c-env"), "{nested:?}");
    assert!(!rest.iter().any(|e| matches!(e, Event::Sub { event, .. } if matches!(event.as_ref(), Event::Usage { .. } | Event::TurnUsage(_)))));
    assert_eq!(card(&rest, "sub").status, Some(Status::Done));
    // What it spent is the turn's: the parent's two requests and the child's two.
    let spent = rest.iter().find_map(|e| if let Event::TurnUsage(u) = e { Some(u.tokens) } else { None }).unwrap();
    assert_eq!((spent.input, spent.output), (40, 20));
    // The parent's history holds the call and its report; none of the child's own steps.
    let kept = bench.saved(&chat.session).await;
    assert!(kept.iter().filter_map(Item::call).all(|c| c.id == "sub"));
    well_formed(&fixture.last("POST", RESPONSES));

    // Stopped while the subagent works: both runs end, once.
    fixture.answer("POST", RESPONSES, |request| {
        let body = request.json();
        if body["instructions"].as_str().unwrap().contains("You are a subagent") {
            // The child's model takes its time: stopped while it thinks.
            return output_stream(&[message("late")]).after(Duration::from_secs(10));
        }
        match since(request).1.len() {
            0 => output_stream(&[call("sub2", "subagent", json!({"prompt": "Look slowly", "role": "explore"}))]),
            _ => output_stream(&[message("unreachable")]),
        }
    });
    chat.send(Command::Prompt("Again".into()));
    tokio::time::sleep(Duration::from_millis(400)).await;
    let began = std::time::Instant::now();
    chat.send(Command::Cancel);
    let (_, rest, how) = chat.finish().await;
    assert_eq!(how, Ok(Stop::Cancelled));
    assert!(began.elapsed() < Duration::from_secs(3), "{:?}", began.elapsed());
    assert_eq!(card(&rest, "sub2").status, Some(Status::Failed));
}

#[tokio::test]
async fn mcp_servers_tools_are_offered_called_and_governed_by_the_same_rules() {
    let fixture = Fixture::start().await;
    let bench = bench(&fixture, "mcp").await;
    let mut own = crate::mcp::config::Own::default();
    own.servers.insert("stand-in".into(), crate::mcp::client::tests::stand_in(&bench.plans.0));
    let scope = crate::mcp::Scope::at(crate::mcp::config::Places { home: None, own });
    let open = |mode: &str| Open { workspace: Some(Workspace { mcp: Some(scope.clone()), ..bench.workspace() }), ..bench.open(Some(mode), None) };
    let in_server = |id: &str, name: &str, arguments: Value| {
        let mut made = call(id, name, arguments);
        made["namespace"] = json!("mcp_stand-in");
        made
    };
    fixture.answer(
        "POST",
        RESPONSES,
        one_at_a_time(vec![
            in_server("echo", "echo", json!({"text": "hello"})),
            in_server("note", "write_note", json!({"text": "from MCP"})),
            call("list", "mcp_resources", json!({"server": null})),
            call("memo", "mcp_read_resource", json!({"server": "stand-in", "uri": "memo://today"})),
            in_server("nope", "no_such_tool", json!({})),
        ]),
    );
    let mut chat = Chat::open(&bench.service, open("build")).await;
    let (said, rest, how) = chat.turn("Use the stand-in").await;
    assert_eq!(how, Ok(Stop::Finished));
    assert_eq!(said, "echo=ok note=ok list=ok memo=ok nope=error");
    assert_eq!(questions(&rest), 0, "the defaults allow them, as OpenCode's do");
    // The server ran in the project, which is its root.
    assert_eq!(bench.project.read("note.txt"), "from MCP");
    let first = fixture.requests("POST", RESPONSES)[0].json();
    let namespaces: Vec<&str> = first["tools"].as_array().unwrap().iter().map(|n| n["name"].as_str().unwrap()).collect();
    assert_eq!(namespaces, ["workspace", "mcp_stand-in"]);
    let server: Vec<&str> = first["tools"][1]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(server, ["echo", "write_note"], "names OpenAI takes, for the server's `write.note`");
    assert_eq!(first["tools"][1]["tools"][0]["parameters"]["required"], json!(["text"]));
    assert!(first["instructions"].as_str().unwrap().contains("<mcp-server-instructions server=\"stand-in\">\nUse echo to repeat things."));
    let told: HashMap<String, Value> = since(&fixture.last("POST", RESPONSES)).1.into_iter().collect();
    assert!(told["echo"]["content"].as_str().unwrap().starts_with("echo: hello"));
    assert_eq!(told["list"]["resources"][0]["uri"], "memo://today");
    assert_eq!(told["memo"]["content"], "Buy milk.");
    assert_eq!((card(&rest, "echo").title.as_str(), card(&rest, "echo").status), ("stand-in · echo", Some(Status::Done)));
    // A tool the server doesn't say only reads is written down as begun before it runs; one that does isn't.
    assert_eq!(begun_and_finished(&bench.saved(&chat.session).await), ["note"]);
    well_formed(&fixture.last("POST", RESPONSES));

    // Rules name a tool as OpenCode does, `<server>_<tool>`: one that asks, one that denies.
    bench.rule(&[("stand-in_write_note", "*", Effect::Ask), ("stand-in_echo", "*", Effect::Deny)]);
    fixture.answer("POST", RESPONSES, one_at_a_time(vec![in_server("note2", "write_note", json!({"text": "again"}))]));
    let mut chat = Chat::open(&bench.service, open("build")).await;
    chat.send(Command::Prompt("Write again".into()));
    let (_, asked, tool, title) = chat.asked().await;
    assert_eq!((tool.as_str(), title.as_str()), ("note2", "Allow stand-in · write.note? “Allow always” saves stand-in_write_note `*` for this project."));
    chat.allow(asked);
    assert_eq!(chat.finish().await.0, "note2=ok");
    assert_eq!(bench.project.read("note.txt"), "again");
    let offered = fixture.last("POST", RESPONSES).json();
    let server: Vec<&str> = offered["tools"][1]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(server, ["write_note"], "a tool its rule wholly denies isn't offered");

    // Plan's rules are about edits to the project, as OpenCode's are; a subagent exploring has no MCP tools.
    bench.rule(&[]);
    fixture.answer("POST", RESPONSES, |request| {
        let body = request.json();
        if body["instructions"].as_str().unwrap().contains("You are a subagent") {
            let namespaces: Vec<&str> = body["tools"].as_array().unwrap().iter().map(|n| n["name"].as_str().unwrap()).collect();
            assert_eq!(namespaces, ["workspace"], "Explore's rules deny everything but looking");
            return output_stream(&[message("Nothing to report.")]);
        }
        match since(request).1.len() {
            0 => output_stream(&[{
                let mut made = call("echo3", "echo", json!({"text": "plan"}));
                made["namespace"] = json!("mcp_stand-in");
                made
            }]),
            1 => output_stream(&[call("sub", "subagent", json!({"prompt": "Look around", "role": "explore"}))]),
            _ => output_stream(&[message("done")]),
        }
    });
    let mut chat = Chat::open(&bench.service, open("plan")).await;
    assert_eq!(chat.turn("In plan").await.2, Ok(Stop::Finished));
    let told: HashMap<String, Value> = since(&fixture.last("POST", RESPONSES)).1.into_iter().collect();
    assert_eq!((&told["echo3"]["status"], &told["sub"]["status"]), (&json!("ok"), &json!("ok")));
}

#[tokio::test]
async fn a_picture_a_tool_returns_goes_to_the_model_unless_the_route_wont_take_it() {
    let fixture = Fixture::start().await;
    let bench = bench(&fixture, "pictures").await;
    let mut own = crate::mcp::config::Own::default();
    own.servers.insert("stand-in".into(), crate::mcp::client::tests::stand_in(&bench.plans.0));
    let scope = crate::mcp::Scope::at(crate::mcp::config::Places { home: None, own });
    let open = || Open { workspace: Some(Workspace { mcp: Some(scope.clone()), ..bench.workspace() }), ..bench.open(Some("build"), None) };
    let echo = || {
        let mut made = call("echo", "echo", json!({"text": "look"}));
        made["namespace"] = json!("mcp_stand-in");
        made
    };
    fixture.answer("POST", RESPONSES, one_at_a_time(vec![echo()]));
    let mut chat = Chat::open(&bench.service, open()).await;
    assert_eq!(chat.turn("Show me").await.0, "echo=ok");
    let sent = fixture.last("POST", RESPONSES).json();
    let result = sent["input"].as_array().unwrap().iter().find(|i| i["type"] == "function_call_output").unwrap().clone();
    assert_eq!(result["output"][1], json!({"type": "input_image", "image_url": "data:image/png;base64,aGVsbG8="}), "{result}");
    assert!(result["output"][0]["text"].as_str().unwrap().contains("echo: look"));

    // The route refuses pictures in a result: asked again once without them, and not sent again this session.
    let refused = testing::json(400, json!({"error": {"code": "invalid_value", "message": "Image inputs are not supported in function_call_output.", "param": "input[2].output"}}));
    let answered = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = answered.clone();
    fixture.answer("POST", RESPONSES, move |request| {
        let body = request.json();
        let (said, done) = since(request);
        if body.to_string().contains("input_image") && seen.fetch_add(1, Ordering::SeqCst) == 0 && said == "Again" && done.len() == 1 {
            return refused.clone();
        }
        match done.len() {
            0 => output_stream(&[echo()]),
            _ => output_stream(&[message("seen")]),
        }
    });
    let mut chat = Chat::open(&bench.service, open()).await;
    let (said, _, how) = chat.turn("Again").await;
    assert_eq!((said.as_str(), how), ("seen", Ok(Stop::Finished)));
    let last = fixture.last("POST", RESPONSES).json();
    assert!(!last.to_string().contains("input_image") && last.to_string().contains("left out of this request"), "{last}");
    assert_eq!(chat.turn("Once more").await.2, Ok(Stop::Finished));
    assert!(!fixture.last("POST", RESPONSES).json().to_string().contains("input_image"), "not sent again this session");
}

#[tokio::test]
async fn two_projects_work_at_once_each_in_its_own() {
    let fixture = Fixture::start().await;
    let one = bench(&fixture, "side-a").await;
    let two = Bench {
        service: one.service.clone(),
        secrets: one.secrets.clone(),
        accounts: one.accounts.clone(),
        project: Project::new("side-b"),
        kept: one.kept.clone(),
        rules: one.rules.clone(),
        plans: one.plans.clone(),
    };
    one.project.write("which.txt", "the first project\n");
    two.project.write("which.txt", "the second project\n");
    one.project.write("only-here.txt", "first only\n");
    fixture.answer("POST", RESPONSES, |request| match results(request).as_slice() {
        [] => output_stream(&[call("w", "read_file", read("which.txt")), call("o", "read_file", read("only-here.txt"))]),
        [(_, which), (_, only)] => output_stream(&[message(&format!("{} / {}", which["text"].as_str().unwrap_or("-"), only["status"].as_str().unwrap()))]),
        _ => unreachable!(),
    });
    let (mut a, mut b) = (one.chat("explore").await, two.chat("explore").await);
    let (first, second) = tokio::join!(a.turn("Which project is this?"), b.turn("Which project is this?"));
    assert_eq!(first.0, "1: the first project / ok");
    assert_eq!(second.0, "1: the second project / error", "the same path, its own project's file; the other project's file isn't there to read");
}

#[test]
fn old_tool_output_gives_way_before_a_request_is_too_large() {
    let big = "x".repeat(40_000);
    let mut input = vec![
        Item::user("First"),
        Item::Output(json!({"type": "reasoning", "summary": [], "encrypted_content": "y".repeat(10_000)})),
        Item::Output(json!({"type": "function_call", "call_id": "a", "name": "read_file", "namespace": "workspace", "arguments": "{}"})),
        Item::result("a", big.clone()),
        Item::Output(json!({"type": "function_call", "call_id": "b", "name": "read_file", "namespace": "workspace", "arguments": "{}"})),
        Item::result("b", big.clone()),
        Item::user("Second"),
        Item::Output(json!({"type": "function_call", "call_id": "c", "name": "read_file", "namespace": "workspace", "arguments": "{}"})),
        Item::result("c", big.clone()),
    ];
    let whole = input.clone();
    // A little too large: the oldest result goes, and only it.
    assert!(lighten(&mut input, 1000));
    assert_eq!(input[3], Item::result("a", OMITTED));
    assert_eq!(input[5], whole[5]);
    // Far too large: every older result, then the older reasoning; never what the model is working from now.
    assert!(lighten(&mut input, 200_000));
    let results: Vec<&Item> = input.iter().filter(|item| matches!(item, Item::Result { .. })).collect();
    assert_eq!(results, [&Item::result("a", OMITTED), &Item::result("b", OMITTED), &Item::result("c", big)]);
    assert!(!input.iter().any(|item| matches!(item, Item::Output(v) if v["type"] == "reasoning")));
    // Every call still has its answer, and the messages are untouched.
    assert_eq!(input.iter().filter_map(Item::call).count(), 3);
    assert_eq!(input.iter().filter(|item| matches!(item, Item::Text { .. })).count(), 2);
    assert!(!lighten(&mut input, 1000), "nothing more to give");
}

#[tokio::test]
async fn a_thread_grown_past_the_models_window_sends_older_output_as_a_note() {
    let fixture = Fixture::start().await;
    let bench = bench(&fixture, "window").await;
    // Model A's window is 200,000 tokens: about 600 KB here.
    bench.project.write("big.txt", "line of filler text for the window\n".repeat(1700));
    fixture.answer("POST", RESPONSES, |request| {
        let (said, done) = since(request);
        match (said.as_str(), done.len()) {
            ("Read it all", n) if n < 12 => {
                output_stream(&[call(&format!("p{n}"), "read_file", json!({"root": null, "path": "big.txt", "start_line": 1, "line_count": 2000}))])
            }
            _ => output_stream(&[message("Read.")]),
        }
    });
    let mut chat = bench.chat("plan").await;
    assert_eq!(chat.turn("Read it all").await.2, Ok(Stop::Finished));
    assert_eq!(chat.turn("And now?").await.2, Ok(Stop::Finished));
    let request = fixture.last("POST", RESPONSES);
    well_formed(&request);
    assert!(request.body.len() < 600_000, "{}", request.body.len());
    let told = results(&request);
    assert_eq!(told.len(), 12);
    assert!(
        told.iter().any(|(_, output)| output["status"] == "omitted") && told.iter().any(|(_, output)| output["status"] == "ok"),
        "older output gives way, newer stays"
    );
    // What is kept for the thread is all of it: only what is sent is lighter.
    let kept = bench.saved(&chat.session).await;
    assert!(!kept.iter().any(|item| matches!(item, Item::Result { output, .. } if output.contains("omitted"))));
}

/// A model for the walk-through below: honest about what it can do, and
/// working only from what its tools returned.
fn walker(request: &Recorded) -> testing::Reply {
    let (said, done) = since(request);
    let body = request.json();
    let test = json!({"root": null, "cwd": ".", "program": "cargo", "args": ["test", "--quiet", "--offline"], "timeout_seconds": 300});
    match (said.as_str(), done.len()) {
        ("Find the arithmetic bug and cite the lines.", 0) => {
            output_stream(&[call("find", "grep", json!({"root": null, "path": ".", "pattern": "fn add", "glob": "*.rs", "literal": true}))])
        }
        ("Find the arithmetic bug and cite the lines.", 1) => {
            output_stream(&[call("look", "read_file", read(done[0].1["matches"][0]["path"].as_str().unwrap()))])
        }
        ("Find the arithmetic bug and cite the lines.", _) => {
            // The line is found in what was read, not known beforehand.
            let text = done[1].1["text"].as_str().unwrap();
            let line = text.lines().find(|line| line.contains("a - b")).and_then(|line| line.split(':').next()).unwrap();
            output_stream(&[message(&format!("`add` subtracts where it should add: {}:{line}.", done[1].1["path"].as_str().unwrap()))])
        }
        ("Fix the bug and verify it." | "Go ahead and fix it.", 0) => output_stream(&[call("read", "read_file", read("src/lib.rs"))]),
        ("Fix the bug and verify it." | "Go ahead and fix it.", 1) => {
            let edit = json!({"root": null, "path": "src/lib.rs", "expected_revision": done[0].1["revision"], "old_text": "a - b", "new_text": "a + b"});
            output_stream(&[call("fix", "edit_file", edit)])
        }
        // Told no, it stops: no second attempt by another tool.
        ("Fix the bug and verify it." | "Go ahead and fix it.", 2) if done[1].1["status"] == "denied" => {
            output_stream(&[message("Plan mode doesn't make edits, so I changed nothing. I would change `a - b` to `a + b` in src/lib.rs:2.")])
        }
        ("Fix the bug and verify it." | "Go ahead and fix it.", 2) => output_stream(&[call("test", "run_command", test)]),
        ("Fix the bug and verify it." | "Go ahead and fix it.", _) => {
            let output = done[2].1["output"].as_str().unwrap();
            let verdict = output.lines().find(|line| line.contains("test result")).unwrap_or("no result line").trim();
            output_stream(&[message(&format!("Changed `a - b` to `a + b` in src/lib.rs. `cargo test` exited {}: {verdict}", done[2].1["exit_code"]))])
        }
        ("Run the slow check.", 0) => output_stream(&[call(
            "slow",
            "run_command",
            json!({"root": null, "cwd": ".", "program": "sh", "args": ["-c", "echo $$ > .slow-pid; sleep 300"], "timeout_seconds": null}),
        )]),
        ("What changed?", _) => {
            // Answered from the history it was sent, which has to hold together for this to work.
            let input = body["input"].as_array().unwrap();
            let edits = input.iter().filter(|item| item["type"] == "function_call" && item["name"] == "edit_file").count();
            let outcomes: Vec<String> =
                results(request).into_iter().filter(|(id, _)| id == "fix").map(|(_, output)| output["status"].as_str().unwrap().to_string()).collect();
            output_stream(&[message(&format!("{edits} edits to src/lib.rs were proposed: {}.", outcomes.join(", then ")))])
        }
        _ => output_stream(&[message("Understood.")]),
    }
}

/// The whole of it, as someone would use it: a small crate with a bug, a
/// failing test and an unrelated change of the person's own.
#[tokio::test]
async fn a_bug_is_planned_then_built_and_verified_in_a_disposable_repository() {
    let fixture = Fixture::start().await;
    let bench = bench(&fixture, "walk").await;
    let repo = &bench.project;
    let source = "pub fn add(a: i32, b: i32) -> i32 {\n    a - b\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn adds() {\n        assert_eq!(super::add(2, 3), 5);\n    }\n}\n";
    repo.write("Cargo.toml", "[package]\nname = \"walk\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n");
    repo.write("src/lib.rs", source);
    repo.write("README.md", "# walk\n");
    repo.write(".gitignore", "target/\nCargo.lock\n.slow-pid\n");
    let git = |args: &[&str]| {
        let done = std::process::Command::new("git").arg("-C").arg(&repo.0).args(args).output().unwrap();
        assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stderr));
        String::from_utf8_lossy(&done.stdout).into_owned()
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["-c", "user.email=test@example.com", "-c", "user.name=Test", "add", "."]);
    git(&["-c", "user.email=test@example.com", "-c", "user.name=Test", "commit", "-q", "-m", "first"]);
    // The person's own work in progress, which is none of the agent's business.
    repo.write("README.md", "# walk\n\nNotes I haven't committed.\n");
    fixture.answer("POST", RESPONSES, walker);
    let mut chat = bench.chat("plan").await;

    // 1. Plan: real searching and reading, a diagnosis with the right line, and no writes.
    let (said, rest, how) = chat.turn("Find the arithmetic bug and cite the lines.").await;
    assert_eq!((said.as_str(), how), ("`add` subtracts where it should add: src/lib.rs:2.", Ok(Stop::Finished)));
    assert_eq!((card(&rest, "find").status, card(&rest, "look").status), (Some(Status::Done), Some(Status::Done)));
    assert!(card(&rest, "find").output.contains("src/lib.rs:1: pub fn add"), "{:?}", card(&rest, "find"));
    assert_eq!(questions(&rest), 0);
    assert_eq!(git(&["status", "--porcelain"]), " M README.md\n");

    // 2. Asked to fix it while still in Plan: the edit is refused by the mode, nothing is asked, and
    //    the model says what it would do and leaves it there.
    let (said, rest, how) = chat.turn("Fix the bug and verify it.").await;
    assert_eq!((how, questions(&rest)), (Ok(Stop::Finished), 0));
    assert!(said.starts_with("Plan mode doesn't make edits, so I changed nothing."), "{said}");
    assert!(card(&rest, "fix").status == Some(Status::Failed) && card(&rest, "fix").output.contains("Plan mode doesn't edit the project"), "{:?}", card(&rest, "fix"));
    assert!(!rest.iter().any(|e| matches!(e, Event::Tool { id, .. } if id == "test")), "no command, and no second attempt");
    assert_eq!((repo.read("src/lib.rs").as_str(), git(&["status", "--porcelain"]).as_str()), (source, " M README.md\n"));

    // 3. Switched to Build, in the same thread. The switch alone starts nothing.
    let sent = fixture.count("POST", RESPONSES);
    assert_eq!(chat.set("mode", "build").await[0].current, "build");
    chat.quiet().await;
    assert_eq!((fixture.count("POST", RESPONSES), repo.read("src/lib.rs").as_str()), (sent, source));

    // 4. Asked to go ahead: the edit lands and the tests run, for real, with nothing to click.
    chat.send(Command::Prompt("Go ahead and fix it.".into()));
    let mut rest = Vec::new();
    loop {
        // A real build: it gets longer than a scripted reply does.
        match tokio::time::timeout(Duration::from_secs(240), chat.events.next()).await.expect("cargo to finish").unwrap() {
            Event::Text(text) => rest.push(Event::Text(text)),
            Event::TurnEnded(how) => break assert_eq!(how, Ok(Stop::Finished), "{rest:?}"),
            other => rest.push(other),
        }
    }
    assert_eq!(questions(&rest), 0, "{rest:?}");
    let fixed = card(&rest, "fix");
    assert_eq!((fixed.status, fixed.diffs.len(), fixed.diffs[0].new.as_str()), (Some(Status::Done), 1, source.replace("a - b", "a + b").as_str()));
    let said = said_in(&rest);
    assert!(said.starts_with("Changed `a - b` to `a + b` in src/lib.rs. `cargo test` exited 0: test result: ok. 1 passed"), "{said}");
    let tested = card(&rest, "test");
    assert_eq!(tested.title, "Run cargo test --quiet --offline");
    assert!(tested.status == Some(Status::Done) && tested.output.contains("test result: ok") && tested.output.contains("Exit code 0"), "{tested:?}");
    assert_eq!(git(&["status", "--porcelain"]), " M README.md\n M src/lib.rs\n", "the fix, and the person's own change, and nothing else");
    assert_eq!(
        git(&["diff", "--unified=0", "src/lib.rs"])
            .lines()
            .filter(|l| l.starts_with(['+', '-']) && !l.starts_with("+++") && !l.starts_with("---"))
            .collect::<Vec<_>>(),
        ["-    a - b", "+    a + b"]
    );
    assert_eq!(repo.read("README.md"), "# walk\n\nNotes I haven't committed.\n");

    // 5. A long command is stopped: what it started is gone, and the thread takes the next message as it is.
    chat.send(Command::Prompt("Run the slow check.".into()));
    let mut pid = None;
    for _ in 0..250 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        pid = std::fs::read_to_string(repo.0.join(".slow-pid")).ok().and_then(|p| p.trim().parse::<i32>().ok());
        if pid.is_some() {
            break;
        }
    }
    let pid = pid.expect("the slow command started");
    chat.send(Command::Cancel);
    assert_eq!(chat.finish().await.2, Ok(Stop::Cancelled));
    assert!(unsafe { libc::kill(pid, 0) } != 0, "stopped, and gone");
    assert_eq!(chat.turn("Thanks.").await.0, "Understood.");

    // 6. Chat is quit and started again. The thread remembers, coherently, and nothing runs by itself.
    let session = chat.session.clone();
    drop(chat);
    tokio::time::sleep(Duration::from_millis(80)).await;
    let restarted = Bench {
        service: fixture.service_in(&bench.accounts, bench.secrets.clone()),
        secrets: bench.secrets.clone(),
        accounts: bench.accounts.clone(),
        project: Project(repo.0.clone()),
        kept: bench.kept.clone(),
        rules: bench.rules.clone(),
        plans: bench.plans.clone(),
    };
    let mut chat = Chat::open(&restarted.service, restarted.open(Some("build"), Some(session.clone()))).await;
    assert_eq!(chat.history, History::Kept);
    let sent = fixture.count("POST", RESPONSES);
    chat.quiet().await;
    let (said, rest, how) = chat.turn("What changed?").await;
    assert_eq!((said.as_str(), how), ("2 edits to src/lib.rs were proposed: denied, then ok.", Ok(Stop::Finished)));
    assert!(!rest.iter().any(|e| matches!(e, Event::Tool { .. } | Event::Permission { .. })), "nothing is run again on reopening: {rest:?}");
    assert_eq!(fixture.count("POST", RESPONSES), sent + 1);
    let request = fixture.last("POST", RESPONSES);
    well_formed(&request);
    let told: HashMap<String, Value> = results(&request).into_iter().collect();
    assert_eq!(told["slow"]["status"], "cancelled", "the stopped command is remembered as stopped");

    // 7. Another account signs in. The project's history isn't sent under it unasked, and a yes to anything else means nothing.
    fixture.on("GET", "/v1/models", testing::json(200, json!({"models": [{"slug": "model-z", "display_name": "Model Z", "visibility": "list"}]})));
    fixture.sign_in(&restarted.service, SignInKind::New, "oaiapp_2", "user-2", SCOPES).await;
    while let Ok(Some(Event::Settings(_))) = tokio::time::timeout(Duration::from_millis(300), chat.events.next()).await {}
    let sent = fixture.count("POST", RESPONSES);
    chat.send(Command::Prompt("Go ahead and fix it.".into()));
    let (_, question, tool, title) = chat.asked().await;
    assert!(tool.is_empty() && title.contains("earlier messages were sent under"), "{title}");
    assert_eq!(chat.offered, ["send", "keep"], "this is about whose account sees the thread, not about an edit");
    chat.allow(question + 5);
    chat.always(question + 7);
    chat.quiet().await;
    assert_eq!(fixture.count("POST", RESPONSES), sent, "nothing of the project goes to the other account while the question stands");
    chat.send(Command::Answer { id: question, answer: Some("keep".into()) });
    assert_eq!(chat.finish().await.2, Ok(Stop::Cancelled));
    assert_eq!(fixture.count("POST", RESPONSES), sent);
    // The crate's build output is the project's own to clean up with it.
    let _ = std::mem::ManuallyDrop::new(restarted.project);
}

/// Chat's own part of a coding turn, timed against the stand-in with the
/// app's real database underneath: no model or network wait is in these
/// numbers beyond a loopback round trip, and none of the time a person takes
/// to answer. Medians of several runs, printed.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "prints timings; run with --release -- --ignored --nocapture"]
async fn measure_the_tool_loop() {
    use std::time::Instant;
    let fixture = Fixture::start().await;
    let bench = bench(&fixture, "measure-loop").await;
    let database = std::env::temp_dir().join(format!("chat-measure-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&database);
    let store = crate::store::Store::open_in(&database).unwrap();
    let rss = || {
        let out = std::process::Command::new("ps").args(["-o", "rss=", "-p", &std::process::id().to_string()]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).trim().parse::<u64>().unwrap_or(0) / 1024
    };
    let median = |mut all: Vec<Duration>| {
        all.sort();
        all[all.len() / 2]
    };
    let open = |mode: &str| Open {
        picks: vec![("mode".into(), mode.into())],
        history: Some(store.chatgpt_history()),
        workspace: Some(bench.project.workspace()),
        previous: None,
    };
    bench.project.write("src/math.rs", MATH);
    // The login shell's PATH is asked for once per launch, at startup in the app; not part of a turn.
    let _ = tokio::task::spawn_blocking(crate::agent::shell_path).await;
    let idle = rss();

    let (mut ready, mut first, mut to_question, mut to_start, mut to_request, mut to_stop) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut held = Vec::new();
    for round in 0..15 {
        std::fs::write(bench.project.0.join("src/math.rs"), MATH).unwrap();
        fixture.answer("POST", RESPONSES, fixer);
        let began = Instant::now();
        let mut chat = Chat::open(&bench.service, open("code")).await;
        ready.push(began.elapsed());
        let submitted = Instant::now();
        chat.send(Command::Prompt("Fix add".into()));
        let (mut completed, mut said) = (Instant::now(), false);
        // The reply that asks for the edit is whole (its usage is told) -> the question is shown.
        let question = loop {
            match chat.next().await {
                Event::Text(_) if !said => {
                    said = true;
                    first.push(submitted.elapsed());
                }
                Event::Usage { .. } => completed = Instant::now(),
                Event::Permission { id, .. } => {
                    to_question.push(completed.elapsed());
                    break id;
                }
                _ => {}
            }
        };
        // Yes -> the edit starts; the edit is done -> the next request has arrived at OpenAI's end.
        let before = fixture.count("POST", RESPONSES);
        let approved = Instant::now();
        chat.allow(question);
        let mut finished = Instant::now();
        loop {
            match chat.next().await {
                Event::Tool { patch, .. } if patch.status == Some(Status::Running) => to_start.push(approved.elapsed()),
                Event::Tool { patch, .. } if patch.status == Some(Status::Done) => finished = Instant::now(),
                Event::TurnEnded(how) => break assert_eq!(how, Ok(Stop::Finished)),
                _ => {}
            }
        }
        to_request.push(fixture.requests("POST", RESPONSES)[before].at.saturating_duration_since(finished));

        // Stop while a command runs -> the turn has ended, its processes reaped.
        fixture.answer("POST", RESPONSES, |request| match since(request).1.len() {
            0 => output_stream(&[call(
                "long",
                "run_command",
                json!({"root": null, "cwd": ".", "program": "sh", "args": ["-c", "sleep 300 & sleep 300"], "timeout_seconds": null}),
            )]),
            _ => output_stream(&[message("unreachable")]),
        });
        chat.send(Command::Prompt("Run it".into()));
        let (_, question, ..) = chat.asked().await;
        chat.allow(question);
        loop {
            if matches!(chat.next().await, Event::Tool { patch, .. } if patch.status == Some(Status::Running)) {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        let stopped = Instant::now();
        chat.send(Command::Cancel);
        assert_eq!(chat.finish().await.2, Ok(Stop::Cancelled));
        to_stop.push(stopped.elapsed());
        if round < 5 {
            held.push(chat);
        }
    }
    println!("MEASURE tool loop (medians of 15, SQLite underneath):");
    println!("  session ready (Code mode, project open)        {:?}", median(ready));
    println!("  submit -> first visible text (2nd request)     {:?}", median(first));
    println!("  reply whole -> permission shown                {:?}", median(to_question));
    println!("  approval -> tool start (intent on disk first)  {:?}", median(to_start));
    println!("  tool finish -> next request arrives            {:?}", median(to_request));
    println!("  Stop -> turn ended, command's processes reaped {:?}", median(to_stop));
    println!("  memory: {idle} MB before any session, {} MB with 5 sessions held open after their turns", rss());
    drop(held);

    // A large search and a noisy command: how long Stop takes while each is under way, and how much the card is told.
    let big = Project::new("measure-big");
    for n in 0..20_000 {
        big.write(&format!("d{}/f{n}.txt", n % 200), "haystack line\n".repeat(40));
    }
    let open_big = |mode: &str| Open { picks: vec![("mode".into(), mode.into())], history: None, workspace: Some(big.workspace()), previous: None };
    fixture.answer("POST", RESPONSES, |request| match since(request).1.len() {
        0 => output_stream(&[call("search", "grep", json!({"root": null, "path": ".", "pattern": "needle-not-there", "glob": null, "literal": true}))]),
        _ => output_stream(&[message("Nothing found.")]),
    });
    let mut chat = Chat::open(&bench.service, open_big("explore")).await;
    let began = Instant::now();
    let (_, _, how) = chat.turn("Search everything").await;
    println!("  grep over 20,000 files (11 MB), no match, whole turn  {:?} ({how:?})", began.elapsed());
    chat.send(Command::Prompt("Search everything".into()));
    loop {
        if matches!(chat.next().await, Event::Tool { patch, .. } if patch.status == Some(Status::Running)) {
            break;
        }
    }
    let stopped = Instant::now();
    chat.send(Command::Cancel);
    assert_eq!(chat.finish().await.2, Ok(Stop::Cancelled));
    println!("  Stop during that search -> turn ended                 {:?}", stopped.elapsed());

    let noisy = "i=0; while [ $i -lt 200000 ]; do echo \"line $i of a very noisy build log that goes on and on\"; i=$((i+1)); done";
    fixture.answer("POST", RESPONSES, move |request| match since(request).1.len() {
        0 => output_stream(&[call("noise", "run_command", json!({"root": null, "cwd": ".", "program": "sh", "args": ["-c", noisy], "timeout_seconds": 120}))]),
        _ => output_stream(&[message("Done.")]),
    });
    let mut chat = Chat::open(&bench.service, open_big("code")).await;
    chat.send(Command::Prompt("Make noise".into()));
    let (_, question, ..) = chat.asked().await;
    chat.allow(question);
    let (began, mut updates, mut largest) = (Instant::now(), 0, 0);
    loop {
        match chat.next().await {
            Event::Tool { patch, .. } => {
                if let Some(output) = patch.output {
                    updates += 1;
                    largest = largest.max(output.len());
                }
            }
            Event::TurnEnded(how) => break assert_eq!(how, Ok(Stop::Finished)),
            _ => {}
        }
    }
    let sent = fixture.last("POST", RESPONSES).body.len();
    println!(
        "  noisy command (200,000 lines, ~11 MB): {:?}, {updates} card updates of at most {} KB, next request {} KB, {} MB resident after",
        began.elapsed(),
        largest / 1024,
        sent / 1024,
        rss()
    );
    let _ = std::fs::remove_dir_all(&database);
}

#[tokio::test]
async fn the_first_web_search_asks_whether_to_search_at_all_and_the_answer_holds() {
    crate::native_tools::search::testing::stand_in();
    let fixture = Fixture::start().await;
    let bench = bench(&fixture, "websearch").await;
    let search = |id: &str, query: &str| call(id, "websearch", json!({ "query": query }));
    fixture.answer("POST", RESPONSES, one_at_a_time(vec![search("s1", "rust release")]));
    let mut chat = bench.chat("plan").await;
    chat.send(Command::Prompt("What's new in Rust?".into()));
    let (form, fields) = loop {
        match chat.next().await {
            Event::Ask { id, questions, .. } => break (id, questions),
            Event::TurnEnded(how) => panic!("ended {how:?} without asking"),
            _ => {}
        }
    };
    assert_eq!(fields, vec![crate::native_tools::search::consent()]);
    chat.send(Command::Reply { id: form, replies: Some(vec![("choice".into(), Reply::Text("allow".into()))]) });
    let (_, rest, how) = chat.finish().await;
    assert_eq!(how, Ok(Stop::Finished));
    assert_eq!(bench.rules.websearch(), Some(true));
    assert_eq!(card(&rest, "s1").status, Some(Status::Done));
    let requests = fixture.requests("POST", RESPONSES);
    let told: HashMap<String, Value> = since(requests.last().unwrap()).1.into_iter().collect();
    assert_eq!(told["s1"]["results"][0]["url"], "https://blog.rust-lang.org/1.99");

    // Allowed once, it isn't asked again.
    fixture.answer("POST", RESPONSES, one_at_a_time(vec![search("s2", "json")]));
    let (_, rest, how) = chat.turn("And again").await;
    assert_eq!((how, questions(&rest)), (Ok(Stop::Finished), 0));
    assert!(!rest.iter().any(|e| matches!(e, Event::Ask { .. })));

    // Turned off when asked, it's refused and no longer offered.
    bench.rules.set_websearch(None);
    fixture.answer("POST", RESPONSES, one_at_a_time(vec![search("s3", "rust")]));
    chat.send(Command::Prompt("Search once more".into()));
    let form = loop {
        if let Event::Ask { id, .. } = chat.next().await {
            break id;
        }
    };
    chat.send(Command::Reply { id: form, replies: Some(vec![("choice".into(), Reply::Text("disable".into()))]) });
    let (_, rest, _) = chat.finish().await;
    assert_eq!(bench.rules.websearch(), Some(false));
    assert_eq!(card(&rest, "s3").status, Some(Status::Failed));
    let requests = fixture.requests("POST", RESPONSES);
    let last = requests.last().unwrap();
    let told: HashMap<String, Value> = since(last).1.into_iter().collect();
    assert!(told["s3"]["message"].as_str().unwrap().contains("turned off"), "{}", told["s3"]);
    let offered: Vec<String> = last.json()["tools"].as_array().unwrap().iter().flat_map(|t| t["tools"].as_array().cloned().unwrap_or_default()).filter_map(|t| t["name"].as_str().map(str::to_string)).collect();
    assert!(!offered.is_empty() && !offered.contains(&"websearch".to_string()), "{offered:?}");
}
