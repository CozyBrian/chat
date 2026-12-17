#!/usr/bin/env python3
"""A stand-in ACP agent for working on the UI without spending tokens.

Speaks just enough of the Agent Client Protocol (v1, JSON-RPC over stdio) to
drive every part of a thread: streamed text, thoughts, tool calls, an edit that
asks permission first, a plan, usage, switchable model / effort / mode, and
reloading an earlier session (which replays it, as real agents do).
A prompt containing "long" answers with some 900 blocks, for a very long
transcript. A prompt containing "sign in" is refused the way a signed-out agent refuses one.
"hand off: <task>" hands the task to a child thread through Chat's own tool
server (delegate_task), and a hand-off's result Chat sends back gets a reply.

Add it to settings.json under "agents":
    {"name": "Mock", "command": "python3", "args": ["scripts/mock-agent.py"]}
"""
import json
import os
import subprocess
import sys
import threading
import time

lock = threading.Lock()
turn_lock = threading.Lock()
active_turns = {}
cancelled = threading.Event()
replies = {}  # request id -> (event, result holder), for requests we send
next_id = [1000]
state = {"model": "large", "effort": "high", "mode": "ask"}
turns = [0]
client = {"forms": False}  # what the client said it can do
servers = {}  # session -> the MCP servers the client offered it


def send(message):
    with lock:
        sys.stdout.write(json.dumps({"jsonrpc": "2.0", **message}) + "\n")
        sys.stdout.flush()


def update(session, body):
    send({"method": "session/update", "params": {"sessionId": session, "update": body}})


def ask(method, params):
    with lock:
        next_id[0] += 1
        rid = next_id[0]
    done, holder = threading.Event(), {}
    replies[rid] = (done, holder)
    send({"id": rid, "method": method, "params": params})
    while not done.wait(0.05):
        if cancelled.is_set():
            return None
    return holder.get("result")


def select(option_id, name, category, current, values):
    return {
        "id": option_id,
        "name": name,
        "category": category,
        "type": "select",
        "currentValue": current,
        "options": [{"value": v, "name": n, "description": d} for v, n, d in values],
    }


def options():
    return [
        select("mode", "Mode", "mode", state["mode"], [
            ("ask", "Ask first", "Confirms each edit"),
            ("auto", "Auto review", "Edits freely, you review after"),
        ]),
        select("model", "Model", "model", state["model"], [
            ("large", "Mock Large", "Slow and thorough"),
            ("small", "Mock Small", "Quick"),
        ]),
        select("effort", "Reasoning effort", "thought_level", state["effort"], [
            ("low", "Low", "Fast responses with lighter reasoning"),
            ("medium", "Medium", "Balances speed and reasoning depth for everyday tasks"),
            ("high", "High", "Greater reasoning depth for complex problems"),
        ]),
    ]


def say(session, kind, text):
    for word in text.split(" "):
        if cancelled.is_set():
            return
        update(session, {"sessionUpdate": kind, "content": {"type": "text", "text": word + " "}})
        time.sleep(0.03)


def tool(session, call, title, kind, pause=0.4, **extra):
    update(session, {"sessionUpdate": "tool_call", "toolCallId": call, "title": title, "kind": kind, "status": "in_progress"})
    time.sleep(pause)
    if not cancelled.is_set():
        update(session, {"sessionUpdate": "tool_call_update", "toolCallId": call, "status": "completed", **extra})


ESSAY = """## How the tab strip works

The chat tab is **pinned**: it always sits first and has no close button. Everything else opens *beside* it.

It has three kinds of tab:

- **Files**, opened from the tree, read once when the tab opens.
- **Diffs**, built from the edits a thread's agent has finished.
- A `Terminal` placeholder, which does nothing yet.

Opening something that is already open focuses its tab instead of adding another. The whole rule is one function:

```rust
fn open(&mut self, kind: TabKind, cx: &mut Context<Self>) {
    self.active = match self.tabs.iter().position(|t| t.kind == kind) {
        Some(i) => i,
        None => {
            self.tabs.push(Tab { id: self.next_tab, kind });
            self.tabs.len() - 1
        }
    };
    cx.notify();
}
```

### Shortcuts

| Keys | Action |
| --- | --- |
| `⌘ W` | Close the tab, unless it is the chat |
| `⌃ Tab` | Next tab |
| `⌘ 1` to `⌘ 3` | Context, Changes, Files |

1. Tabs belong to the project that is showing.
2. Switching project closes them, because their paths would no longer make sense.
3. Switching thread keeps them and returns to the chat.

> Diffs come from what the agent reports, not from git, so edits made by shell commands are not listed.

A long closing paragraph follows so that wrapping can be checked too: the strip scrolls sideways when there are more tabs than fit, the active tab shares the content's background so the two read as one surface, and inactive tabs keep a bottom border that the active one drops. See [the protocol site](https://agentclientprotocol.com) for how tool calls are described.

That is everything the strip does today.
"""


def turn(rid, session, prompt, cwd):
    cancelled.clear()
    turns[0] += 1
    n = f"turn-{turns[0]}"
    plan = ["Read the code", "Make the edit", "Check it builds"]

    def show_plan(done):
        update(session, {"sessionUpdate": "plan", "entries": [
            {"content": p, "priority": "medium", "status": "completed" if i < done else "in_progress" if i == done else "pending"}
            for i, p in enumerate(plan)
        ]})

    # What the person (or another thread) wrote, without the line Chat adds
    # to say which thread sent it.
    said = prompt.split("\n", 2)[-1] if prompt.startswith("[Chat:") else prompt
    if said.startswith("Delegated task"):
        # Chat waking this thread with what a hand-off came back with.
        say(session, "agent_message_chunk", "The hand-off came back: " + said.splitlines()[0])
        return finish(rid, session)
    if "hand off:" in said.lower():
        task = said[said.lower().index("hand off:") + len("hand off:"):].strip()
        call = n + "-delegate"
        arguments = {"task": task, "role": "review"}
        update(session, {"sessionUpdate": "tool_call", "toolCallId": call, "title": "delegate_task", "kind": "other",
                         "status": "in_progress", "rawInput": arguments})
        ok, text = chat_tool(session, "delegate_task", arguments)
        update(session, {"sessionUpdate": "tool_call_update", "toolCallId": call, "status": "completed" if ok else "failed",
                         "content": [{"type": "content", "content": {"type": "text", "text": text}}]})
        say(session, "agent_message_chunk", "Handed that to a review thread; it will wake me when it's done." if ok else "The hand-off failed: " + text)
        return finish(rid, session)

    if "question" in prompt.lower() and client["forms"]:
        # Asked the way the Claude adapter forwards AskUserQuestion: one pick-one
        # question and its free-text "Other" companion.
        answer = ask("elicitation/create", {"sessionId": session, "mode": "form", "message": "Which database?",
                                            "requestedSchema": {"type": "object", "properties": {
                                                "question_0": {"type": "string", "title": "Database", "oneOf": [
                                                    {"const": "Postgres", "title": "Postgres", "description": "Relational"},
                                                    {"const": "Redis", "title": "Redis"}]},
                                                "question_0_custom": {"type": "string", "title": "Other",
                                                                      "description": "Type your own answer (optional)."}}}})
        say(session, "agent_message_chunk", "Answer: " + json.dumps(answer, sort_keys=True))
        return finish(rid, session)

    if "long" in prompt.lower():
        # A turn of some 900 blocks, to exercise a very long transcript.
        for i in range(300):
            if cancelled.is_set():
                break
            update(session, {"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": f"Step {i}: what next?"}})
            tool(session, f"{n}-long-{i}", f"Read src/step_{i}.rs", "read", pause=0)
            text = f"Paragraph {i}: the lighthouse keeper counted the waves again.\n\n```rust\nfn step_{i}() -> u32 {{\n    {i}\n}}\n```\n"
            update(session, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}})
            time.sleep(0.005)
        return finish(rid, session)

    if "explain" in prompt.lower():
        # A long written answer, to exercise Markdown and scrolling.
        for line in ESSAY.split("\n"):
            if cancelled.is_set():
                break
            update(session, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": line + "\n"}})
            time.sleep(0.02)
        return finish(rid, session)

    show_plan(0)
    say(session, "agent_thought_chunk", "The user wants a change. I should look before I edit.")
    say(session, "agent_message_chunk", f"Running on `{state['model']}` at {state['effort']} effort. You said: {prompt.strip()[:600]}\n\nI'll read the code first.")
    tool(session, n + "-read", "src/main.rs", "read", locations=[{"path": cwd + "/src/main.rs"}])
    tool(session, n + "-search", "fn main", "search", locations=[{"path": cwd + "/Cargo.toml"}, {"path": cwd + "/src/main.rs"}])
    show_plan(1)

    path = cwd + "/src/main.rs"
    edit = {"toolCallId": n + "-edit", "title": "Edit src/main.rs", "kind": "edit", "content": [{
        "type": "diff", "path": path,
        "oldText": "fn main() {\n    println!(\"hello\");\n}\n",
        "newText": "fn main() {\n    // Greet whoever is running this.\n    let name = std::env::var(\"USER\").unwrap_or_default();\n    println!(\"hello, {name}\");\n}\n",
    }]}
    update(session, {"sessionUpdate": "tool_call", "status": "pending", **edit})
    if state["mode"] == "ask":
        answer = ask("session/request_permission", {"sessionId": session, "toolCall": edit, "options": [
            {"optionId": "yes", "name": "Allow", "kind": "allow_once"},
            {"optionId": "always", "name": "Always allow", "kind": "allow_always"},
            {"optionId": "no", "name": "Reject", "kind": "reject_once"},
        ]})
        chosen = (answer or {}).get("outcome", {}).get("optionId")
        if chosen not in ("yes", "always"):
            update(session, {"sessionUpdate": "tool_call_update", "toolCallId": n + "-edit", "status": "failed"})
            if not cancelled.is_set():
                say(session, "agent_message_chunk", "Understood, I left the file alone.")
            return finish(rid, session)
    update(session, {"sessionUpdate": "tool_call_update", "toolCallId": n + "-edit", "status": "completed"})
    show_plan(2)
    # A long command with several lines of output, like real agents run.
    tool(session, n + "-run", "cargo check --workspace --all-targets --message-format short 2>&1; cargo test --workspace --quiet -- --test-threads 4 2>&1 | tail -n 20", "execute", pause=0.8,
         content=[{"type": "content", "content": {"type": "text", "text": "    Checking demo v0.1.0 (" + cwd + ")\n    Finished `dev` profile [unoptimized + debuginfo] target(s) in 3.21s\n\nrunning 4 tests\n....\ntest result: ok. 4 passed; 0 failed; 0 ignored; finished in 0.01s"}}])
    show_plan(3)
    say(session, "agent_message_chunk", "Done. `main` now greets the current user, and the build passes.")
    finish(rid, session)


def chat_tool(session, name, arguments):
    """Call one of Chat's tools the way a real agent does: start the `chat`
    MCP server the client offered this session, and ask it over stdio."""
    server = next((s for s in servers.get(session, []) if s.get("name") == "chat"), None)
    if server is None:
        return False, "Chat offered no tool server."
    env = dict(os.environ)
    env.update({e["name"]: e["value"] for e in server.get("env", [])})
    proc = subprocess.Popen([server["command"], *server.get("args", [])], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                            text=True, env=env)

    def rpc(rid, method, params):
        proc.stdin.write(json.dumps({"jsonrpc": "2.0", "id": rid, "method": method, "params": params}) + "\n")
        proc.stdin.flush()
        return json.loads(proc.stdout.readline())

    try:
        rpc(1, "initialize", {"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "mock", "version": "0.1.0"}})
        proc.stdin.write(json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}) + "\n")
        reply = rpc(2, "tools/call", {"name": name, "arguments": arguments})
    finally:
        proc.stdin.close()
        proc.wait(timeout=10)
    result = reply.get("result") or {}
    text = "".join(c.get("text", "") for c in result.get("content", []))
    return "error" not in reply and not result.get("isError"), text or json.dumps(reply.get("error"))


def finish(rid, session):
    update(session, {"sessionUpdate": "usage_update", "used": 42000 + turns[0] * 3100, "size": 200000,
                      "cost": {"amount": 0.21 * turns[0], "currency": "USD"}})
    # Usage limits, as Claude's adapter reports them: a usage update carrying the windows in `_meta`.
    now = time.time()
    update(session, {"sessionUpdate": "usage_update", "used": 42000 + turns[0] * 3100, "size": 200000,
                      "_meta": {"_claude/rateLimit": {"status": "allowed", "rateLimitType": "five_hour",
                                                     "unifiedWindows": {
                                                         "five_hour": {"status": "allowed", "utilization": min(0.42 + 0.1 * turns[0], 1.0), "resetsAt": now + 2.6 * 3600},
                                                         "seven_day": {"status": "allowed", "utilization": min(0.23 + 0.05 * turns[0], 1.0), "resetsAt": now + 4.2 * 86400},
                                                     }}}})
    with turn_lock:
        del active_turns[rid]
        # What the turn spent, as Claude's adapter reports it: `usage`, and `_meta.quota` by model.
        count = {"inputTokens": 1200, "cachedInputTokens": 38000, "cachedWriteTokens": 2400, "outputTokens": 900}
        send({"id": rid, "result": {"stopReason": "cancelled" if cancelled.is_set() else "end_turn",
                                    "usage": {"inputTokens": 1200, "outputTokens": 900, "cachedReadTokens": 38000,
                                              "cachedWriteTokens": 2400, "totalTokens": 42500},
                                    "_meta": {"quota": {"token_count": count,
                                                        "model_usage": [{"model": "mock-large", "token_count": count}]}}}})


def main():
    cwds = {}
    saved_cwd = sys.argv[2] if len(sys.argv) == 3 and sys.argv[1] == "--saved-sessions" else None
    for line in sys.stdin:
        try:
            message = json.loads(line)
        except ValueError:
            continue
        method, rid, params = message.get("method"), message.get("id"), message.get("params") or {}
        if method is None:
            if rid in replies:
                done, holder = replies.pop(rid)
                holder["result"] = message.get("result")
                done.set()
        elif method == "initialize":
            client["forms"] = "form" in ((params.get("clientCapabilities") or {}).get("elicitation") or {})
            caps = {"loadSession": True}
            if saved_cwd:
                caps["sessionCapabilities"] = {"list": {}}
            send({"id": rid, "result": {"protocolVersion": 1, "agentCapabilities": caps, "authMethods": [],
                                        "_meta": {"steering": {"supported": True}},
                                        "agentInfo": {"name": "mock", "title": "Mock Agent", "version": "0.1.0"}}})
        elif method == "session/list" and saved_cwd:
            if params.get("cursor") == "next":
                send({"id": rid, "result": {"sessions": [
                    {"sessionId": "external-missing", "title": "Missing Claude session", "cwd": saved_cwd},
                ]}})
            else:
                send({"id": rid, "result": {"sessions": [
                    {"sessionId": "external", "title": "Existing Claude session", "cwd": saved_cwd},
                    {"sessionId": "external-nested", "title": "Nested Claude session", "cwd": os.path.join(saved_cwd, "src")},
                    {"sessionId": "external-unrelated", "title": "Unrelated Claude session", "cwd": saved_cwd + "-other"},
                ], "nextCursor": "next"}})
        elif method == "session/new":
            session = f"mock-{len(cwds) + 1}"
            cwds[session] = params.get("cwd", ".")
            servers[session] = params.get("mcpServers") or []
            send({"id": rid, "result": {"sessionId": session, "configOptions": options()}})
            update(session, {"sessionUpdate": "available_commands_update", "availableCommands": [
                {"name": "init", "description": "Write an AGENTS.md for this project"},
                {"name": "review", "description": "Review the current changes"},
                {"name": "compact", "description": "Summarise the conversation to free context"},
            ]})
        elif method == "session/load":
            session = params["sessionId"]
            if saved_cwd and session == "external-missing":
                send({"id": rid, "error": {"code": -32602, "message": "The saved session is gone."}})
                continue
            cwds[session] = params.get("cwd", ".")
            servers[session] = params.get("mcpServers") or []
            if saved_cwd and session == "external":
                for text in ["Earlier ", "question"]:
                    update(session, {"sessionUpdate": "user_message_chunk", "messageId": "old-user", "content": {"type": "text", "text": text}})
                update(session, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Earlier answer"}})
            else:
                # Chat already has the transcript when reconnecting.
                update(session, {"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": "REPLAYED"}})
                update(session, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "REPLAYED"}})
            send({"id": rid, "result": {"configOptions": options()}})
        elif method == "session/prompt":
            session = params["sessionId"]
            if saved_cwd:
                send({"method": "_claude/sdkMessage", "params": {"sessionId": session, "message": {
                    "type": "system", "subtype": "init",
                    "mcp_servers": [{"name": "docs", "status": "connected"}, {"name": "search", "status": "needs-auth"}],
                    "skills": ["review", "outline"],
                }}})
                update(session, {"sessionUpdate": "tool_call", "toolCallId": "skill-1",
                                 "title": "Load skill: review", "status": "completed"})
                update(session, {"sessionUpdate": "tool_call", "toolCallId": "skill-2",
                                 "title": "Load skill: outline", "status": "failed"})
                update(session, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": f"Resumed {session}"}})
                send({"id": rid, "result": {"stopReason": "end_turn"}})
                continue
            prompt = "".join(b.get("text", "") for b in params.get("prompt", []))
            # What a signed-out agent answers, to see how the thread explains it.
            if "sign in" in prompt.lower():
                send({"id": rid, "error": {"code": -32000, "message": "Authentication required"}})
                continue
            with turn_lock:
                active_turns[rid] = session
            threading.Thread(target=turn, args=(rid, session, prompt, cwds.get(session, ".")), daemon=True).start()
        elif method == "_session/steering":
            session = params["sessionId"]
            prompt = "".join(b["text"] for b in params["prompt"] if b["type"] == "text")
            if not prompt or params.get("_meta", {}).get("steering", {}).get("idleBehavior") != "promptRequired":
                send({"id": rid, "error": {"code": -32602, "message": "Expected text and promptRequired idle behavior"}})
                continue
            with turn_lock:
                if session in active_turns.values():
                    send({"id": rid, "result": {"outcome": "injected"}})
                    update(session, {"sessionUpdate": "agent_message_chunk",
                                     "content": {"type": "text", "text": "Steered: " + prompt + "\n"}})
                else:
                    send({"id": rid, "result": {"outcome": "promptRequired", "reason": "noRunningTurn"}})
        elif method == "session/cancel":
            cancelled.set()
        elif method == "session/set_config_option":
            if params.get("configId") in state:
                state[params["configId"]] = params.get("value")
            send({"id": rid, "result": {"configOptions": options()}})
        elif rid is not None:
            send({"id": rid, "error": {"code": -32601, "message": f"Method not found: {method}"}})


if __name__ == "__main__":
    main()
