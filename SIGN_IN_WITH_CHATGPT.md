# Sign in with ChatGPT for Chat — implementation handoff

**Task for the implementing agent:** Add a native **ChatGPT** provider to this Rust/GPUI desktop IDE. Let a user click **Continue with ChatGPT**, authorize use of their ChatGPT plan in the system browser, pick an eligible model, and stream a conversation directly from OpenAI. Support cancel, follow-up messages, restart, reconnect, and sign-out. Preserve existing Claude Code and Codex ACP sessions. Implement and test the feature; report which checks ran and which require a real account.

This is **Sign in with ChatGPT with ChatGPT plan usage** (also called token sharing). Identity-only OAuth does not grant inference. The user authorizes eligible requests against their plan, not access to their ChatGPT conversations. No OpenAI API key, client secret, OpenCode installation, Codex CLI, or proxy is needed for this direct path.

**Check eligibility before shipping.** OpenAI documents this dynamic flow for open-source, locally hosted apps, including eligible self-hosted setups. A native binary alone does not establish eligibility. Confirm Chat’s distribution model with the owner; for paid or remotely hosted products use [OpenAI’s interest form](https://openai.com/form/sign-in-with-chatgpt-interest/) and follow the integration terms provided. Do not assume a website/mobile identity client has inference permission. This guide targets the local desktop host, not the iOS companion.

## 1. Read these first

The API is in preview. Recheck the official docs before implementing, especially consent parameters, callback restrictions, model schema, and supported tools. The `.md` versions are convenient for coding agents:

- [Overview and host identity](https://developers.openai.com/siwc/token-sharing-open-source.md) · [Registration and sign-in](https://developers.openai.com/siwc/token-sharing-open-source/sign-in.md)
- [Accounts, refresh, logout](https://developers.openai.com/siwc/token-sharing-open-source/profiles-and-sessions.md) · [Token reference](https://developers.openai.com/siwc/token-sharing-open-source/token-reference.md)
- [Models and inference](https://developers.openai.com/siwc/token-sharing-open-source/models-and-inference.md) · [Preview limitations](https://developers.openai.com/siwc/token-sharing-open-source/preview-limitations.md)
- [Errors and recovery](https://developers.openai.com/siwc/token-sharing-open-source/errors-and-recovery.md) · [UI guidelines](https://developers.openai.com/siwc/ui-ux-guidelines.md)
- [Optional Codex app-server integration](https://developers.openai.com/siwc/token-sharing-open-source/codex-app-server.md)

Local reference implementation in `/Users/brian/projects/opencode/`:

| Relative path | What to study |
| --- | --- |
| `packages/core/src/plugin/provider/chatgpt.ts` | Main reference. Search `authorizeURL`, `exchange`, `verifyIDToken`, `refresh`, `revoke`, `/models`, and `tokenSharingScope`. |
| `packages/core/src/oauth/loopback.ts` | Local callback, browser lifecycle, PKCE. |
| `packages/core/test/plugin/provider-chatgpt.test.ts` | OAuth, model catalog, account and error fixtures. |
| `packages/core/src/plugin/provider/openai.ts` | Distinguish shared model behavior from **legacy Codex** login. Do not copy its fixed client ID, browser/device flow, account headers or `chatgpt.com/backend-api` route. |

Use the protocol, not OpenCode’s credentials or runtime. Use Chat’s own name, registration, host ID and credential storage. OpenAI’s current docs take precedence over compatibility workarounds in that repo.

## 2. Fit the feature into this repository

Start by reading `Cargo.toml`, `crates/core/Cargo.toml`, `crates/core/src/agent.rs`, `crates/core/src/remote.rs`, and the connection and event handlers in `src/workspace.rs`. Follow the live code if it moved:

```sh
rg -n 'AgentSpec|connect_with|Event::Ready|TurnEnded|saves_picks' src crates/core/src
rg -n 'security_framework|KEYCHAIN_SERVICE|open_url|tokio::runtime' src crates/core/src
```

Chat currently launches external agents via the Agent Client Protocol (ACP). A Responses HTTP endpoint is **not** an ACP executable. Adding an `AgentSpec` pointing at a URL will not work. Reuse the UI's command/event boundary and implement a native driver behind it.

1. Add a stable persisted backend discriminator for native ChatGPT. Preserve deserialization of old agent settings and threads as ACP. Do not dispatch on a user-editable display name. Check existing saved agent lists as well as `AgentSpec::defaults()` so existing users can discover it.
2. In `src/workspace.rs`, trace the call to `agent::connect_with` and any work before it (ACP installation checks, CLI discovery, tool-server creation). Branch before ACP-only setup. Reuse the existing sender, receiver and `Send` driver future contract. A branch inside one `async move` block avoids mismatched opaque future types. Leave Claude import/reopen logic on ACP.
3. Put protocol and session code in `crates/core/src/chatgpt/` and export it from `crates/core/src/lib.rs`. Suggested responsibilities: `auth.rs` (browser/loopback/OIDC), `credentials.rs` (Keychain, rotation), `api.rs` (catalog and SSE), `driver.rs` (Chat commands, history, events). Use existing conventions rather than forcing a new crate.
4. Keep GPUI rendering on the UI thread. Run networking on an I/O-enabled runtime; verify the executor driving the existing future supports Tokio networking and timers before using `reqwest`. Use background work for blocking Keychain calls. Return UI-safe state, not token-bearing records, to GPUI.
5. Use the existing preference/account UI and model `Setting`/`Choice` controls. Provide **Continue with ChatGPT**, **Cancel**, **Reconnect**, **Sign out**, and a clear account/plan status. Explain before consent that requests use the selected ChatGPT plan. Show the model picker only for a usable grant. Never silently switch to API billing or another account.
6. Start with native **text chat**. Label it accurately: direct inference does not automatically give the model file, terminal, MCP, or editing access. See §10 for the separate coding-agent milestone.

### Rust building blocks

Reuse workspace `serde`, `serde_json`, `futures`, `base64`, `sha2`, `rand`, `tokio`, and macOS `security-framework` where available. Declare used dependencies in `chat-core` as well as the workspace. Check the lockfile and Rust 1.88 compatibility before adding crates. Typical choices:

- `reqwest` with TLS, JSON, form support and streaming; `url` for callback and query encoding. Disable redirects for credential-bearing requests; keep API and auth origins fixed.
- An SSE parser such as `eventsource-stream` over `bytes_stream()`. Use an established OIDC/JWT library (e.g. `jsonwebtoken` with RSA verification and a supported crypto backend) for ID-token verification.
- Tokio `net` plus a small HTTP server implementation for loopback if needed. Use the app's existing system URL opener. Never collect passwords or use an embedded browser to scrape cookies.
- `security_framework::passwords` as used in `crates/core/src/remote.rs`, with a **different service name** and per-profile account key. For other platforms provide a real OS credential store or show the feature as unavailable; no plaintext fallback.

## 3. Protocol contract

| Purpose | Value |
| --- | --- |
| Issuer | `https://auth.openai.com` |
| Authorization (system browser GET) | `https://auth.openai.com/api/accounts/authorize` |
| Exchange and refresh (POST form) | `https://auth.openai.com/api/accounts/oauth/token` |
| OIDC discovery | `https://auth.openai.com/.well-known/openid-configuration` |
| Signing keys | `https://auth.openai.com/.well-known/jwks.json` |
| Revocation | Use discovery `revocation_endpoint`; OpenCode uses `https://auth.openai.com/api/accounts/oauth/revoke` |
| Resource, exact, no trailing slash | `https://api.openai.com/v1` |
| Catalog | `GET https://api.openai.com/v1/models` |
| Inference | `POST https://api.openai.com/v1/responses` |
| Initial registration only | `client_id=dynamic_agent_client` |
| Requested scope, space separated | `openid profile email offline_access resource.invoke chatgpt.tokens.use.direct` |
| Required plan permission | `chatgpt.tokens.use.direct` |
| Callback example | `http://127.0.0.1:54321/auth/callback` |

There are three different identifiers:

- **Host ID** (`ext_agent_host_id`): generate a random opaque ID once per installation/host, persist locally before sign-in, reuse after restarts and sign-outs. No email, hardware serial, project path, or rotating session ID. Do not sync this value to another machine.
- **Issued client ID**: returned during initial authorization, bound to the user and selected workspace. Persist per registration. `dynamic_agent_client` is only a bootstrap value, never the token-exchange client ID.
- **Local thread ID**: Chat owns conversation state. Do not treat a response ID, access token or client ID as the conversation.

Suggested state machine: `Disconnected → Authorizing → Exchanging → Verifying → Connected → LoadingModels → Ready`. Also represent `SignedInWithoutPlan`, `NeedsReconnect`, and recoverable service errors. Keep an in-progress login separate from the current account; cancellation or validation failure must not overwrite a working connection.

## 4. Browser authorization and callback

### 4.1 Prepare one attempt

Bind a listener to `127.0.0.1:0` **before** opening the browser. Read the OS-assigned port and construct `http://127.0.0.1:{port}/auth/callback`. Keep scheme, host and path stable for later logins; only the port may change. Use the exact same URI for authorization and exchange. Do not bind all interfaces or substitute `localhost`.

Generate independent fresh state, OIDC nonce, and PKCE verifier per attempt. Example with workspace crates:

```rust
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::{TryRngCore, rngs::OsRng};
use sha2::{Digest, Sha256};

fn random_token() -> anyhow::Result<String> {
    let mut bytes = [0_u8; 32];
    OsRng.try_fill_bytes(&mut bytes)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

// Inside the fallible sign-in function:
let state = random_token()?;
let nonce = random_token()?;
let verifier = random_token()?;
let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
```

Keep the verifier, state, nonce, redirect URI, selected registration and deadline in memory. The challenge is the SHA-256 of the **encoded verifier string**, not of the original random bytes. The verifier goes only to the token endpoint.

### 4.2 Build the browser URL

Use `url::Url::query_pairs_mut` or equivalent to encode exactly once. The following is a parameter list, not a literal multiline URL:

```text
client_id             dynamic_agent_client
agent_name_hint       Chat
ext_agent_host_id     <persistent host ID>
response_type         code
redirect_uri          <exact loopback URI>
scope                 openid profile email offline_access resource.invoke chatgpt.tokens.use.direct
resource              https://api.openai.com/v1
state                 <fresh state>
nonce                 <fresh nonce>
code_challenge_method S256
code_challenge        <challenge>
```

For **Reconnect**, use the saved issued client ID, omit `agent_name_hint`, and optionally supply a `login_hint` from the validated email. For **Add account/workspace**, begin a new registration. Do not force consent on routine reconnects.

### 4.3 Receive the result

- Accept a loopback GET on the exact callback path. Ignore unrelated browser requests such as `/favicon.ico`. Reject duplicate security-sensitive parameters. Validate `state` on **both success and error** before acting. Never exchange a code with missing/mismatched state.
- `error=access_denied` means stop and return to the UI. Otherwise require a nonempty `code`. First registration also requires `client_id` from the callback. On reconnect, reuse the saved ID if omitted; reject a different returned ID.
- Accept the valid callback once. Bound the wait (e.g. five minutes), support cancel, and tear down the listener on completion, timeout, browser launch failure or app shutdown. Cancelled attempts cannot commit credentials later.
- Return a short static success/failure page with no third-party resources, `Cache-Control: no-store` and `Referrer-Policy: no-referrer`. Say “Return to Chat to finish” if verification is still pending. Do not echo query parameters or log callback URLs.

## 5. Exchange, verify, persist

POST the following as `application/x-www-form-urlencoded` to the token endpoint using the HTTP client's form encoder. No client secret, Basic auth, or API key.

```text
grant_type     authorization_code
client_id      <issued client ID>
code           <one-time callback code>
code_verifier  <original verifier>
redirect_uri   <exact URI used above>
resource       https://api.openai.com/v1
```

Decode the success fields `access_token`, `refresh_token`, `id_token`, `expires_in` (seconds), `scope` (space-separated), and `token_type` if present. Treat credentials as opaque secrets, never `Debug`-print the struct. Handle non-2xx OAuth errors before decoding success.

**Validation order:**

1. On initial login require an ID token. Fetch trusted issuer JWKS over HTTPS, select the signing key by `kid`, and verify the signature with a pinned allowed algorithm (`RS256` in OpenCode). Cache keys and refresh once for unfamiliar key IDs. Never follow a key URL supplied by the token.
2. Require exact issuer `https://auth.openai.com`, audience containing the **issued** client ID, valid expiry, nonempty `sub`, and exact nonce match. Enforce OIDC audience/authorized-party rules for multiple audiences and time claims per the library. Decoding JWT payloads without verification is insufficient.
3. On reconnect match the verified issuer/subject and registration to the saved account. An email is a display hint, not the identity key. Allow separate workspace registrations for the same subject.
4. Split returned `scope` on whitespace and check exact membership of `chatgpt.tokens.use.direct`. A valid login without that permission is **signed in, plan usage disabled**. Do not call models or inference. Offer **Enable ChatGPT plan usage**. On this explicit action retry authorization with the saved ID, full scopes and `prompt=consent` per current docs; use `force_reconsent=true` only when OpenAI confirms deployment for the integration.
5. Require usable access and renewable credentials for a persistent plan connection. Record absolute expiry from receipt time plus `expires_in`; use the current token reference for omitted fields. Write the verified profile and credential set together, then publish the active profile and load its catalog. Do not persist the one-time code or PKCE material.

**Storage split:** Keep the access/refresh tokens and any retained ID token in one protected Keychain item per registration. Include enough verified metadata to match that item to `issuer`, `sub`, `client_id`, scopes and expiry. App settings may reference a local profile ID, active choice and host ID. Keep credentials out of SQLite transcripts, projects, synced/mobile state, child environments, crash reports and logs. Do not store tokens in `AgentSpec`, `Setting`, or ACP configuration. Treat locked/denied Keychain access differently from a missing account.

## 6. Refresh, switching accounts and sign-out

Implement one `valid_access_token(profile)` path used by both catalog and inference. Refresh shortly before expiry (e.g. 60 seconds). Serialize refresh per credential set across windows and any processes sharing it. Re-read after acquiring the lock so waiters see the latest token.

```text
POST token endpoint, application/x-www-form-urlencoded
grant_type     refresh_token
client_id      <saved issued ID>
refresh_token  <latest refresh token>
resource       https://api.openai.com/v1
```

Omit `scope` to retain the grant. Save the latest rotated refresh token and access token atomically before releasing waiters. Preserve prior scopes if omitted on refresh; if returned, recheck them. Do not require a fresh login nonce on refresh. Do not blindly retry a consumed refresh token. A transient network failure is not a logout.

- **Switch:** cancel or isolate in-flight requests, clear account-specific model choices, fetch the new catalog and reject stale async results. Associate threads with a local profile and ask before sending history under another account.
- **Reconnect:** on unusable refresh credentials, clear unusable secrets and keep registration metadata for reauthorization. Use the issued ID, not a new registration.
- **Sign out:** stop new work, cancel streams and prevent pending refreshes from restoring the session. POST form fields `token=<refresh token>`, `token_type_hint=refresh_token`, `client_id=<issued ID>` to the trusted revocation endpoint. Empty HTTP 200 is success. Clear local credentials, in-memory copies and account caches even if offline; if revocation failed tell the user remote revocation was not confirmed. Preserve other accounts and the installation host ID. Distinguish disconnect from explicitly forgetting a saved registration.

## 7. Model picker

Use the same selected profile’s **access token** for both requests. Never send an ID token or refresh token to inference.

```http
GET /v1/models HTTP/1.1
Host: api.openai.com
Authorization: Bearer <access_token>
Accept: application/json
```

This catalog uses `models`, not the API-key catalog’s usual `data`. Minimal illustrative response:

```json
{
  "models": [
    { "slug": "example-model", "display_name": "Example Model", "visibility": "list" }
  ]
}
```

Preserve server order, filter `visibility == "list"`, show `display_name`, and use `slug` as the selection ID and wire `model`. The example slug is a placeholder. Never infer entitlement from a hardcoded model list or another account’s cache. Restore the saved pick only if available. Handle an empty catalog explicitly and offer retry. Do not show fabricated prices, context sizes, or remaining plan allowance.

## 8. Direct streaming inference

Send an authenticated JSON POST with `Accept: text/event-stream` and `Content-Type: application/json` to `https://api.openai.com/v1/responses`. Minimal request (substitute a real selected slug):

```json
{
  "model": "<selected slug>",
  "instructions": "You are a helpful coding assistant in Chat.",
  "input": [
    { "role": "user", "content": "Reply with exactly: Hello, world!" }
  ],
  "store": false,
  "stream": true
}
```

Rust request sketch, after resolving the selected credential:

```rust
let response = http.post("https://api.openai.com/v1/responses")
    .bearer_auth(access_token)
    .header("Accept", "text/event-stream")
    .json(&serde_json::json!({
        "model": slug,
        "instructions": instructions,
        "input": history,
        "store": false,
        "stream": true
    }))
    .send().await?;
```

Inspect status, request ID and bounded error payload before starting the SSE parser. Use a connect/header timeout and reset an idle timeout on stream activity rather than killing an active long response with a short total timeout.

**Preview contract:** HTTP requires `store:false`, `stream:true`, and array `input`. Use `instructions` or developer messages, not explicit system messages. Omit `previous_response_id`, `conversation`, `temperature`, `top_p`, `max_output_tokens`, `metadata`, `background`, `prompt`, `truncation`, `user` and other fields listed in the [preview limitations](https://developers.openai.com/siwc/token-sharing-open-source/preview-limitations.md). Start with exactly the minimal payload; don't forward general OpenAI SDK defaults. Plain JSON is sufficient. No Codex headers or WebSocket transport required.

### SSE → Chat events

Decode complete SSE frames, then parse the JSON `data` field and dispatch by its `type`. HTTP chunks can split UTF-8, split one event, or contain multiple events. Handle CRLF, comments and multiline data. Do not split each network chunk independently on newlines.

| Wire event | Driver behavior |
| --- | --- |
| `response.created`, `response.in_progress` | Track lifecycle; no visible text. |
| `response.output_text.delta` | Emit `Event::Text(delta)` and accumulate the assistant message once. |
| `response.output_text.done` | Final text is not another delta. Avoid duplicated output. |
| `response.refusal.delta` | Render refusal text and track refusal for final `Stop::Refused`. |
| `response.completed` | Read `response.usage`, finalize outputs, persist completed history, emit usage then `Event::TurnEnded(Ok(Stop::Finished))` for a normal text answer. |
| `response.failed`, `error` | Parse `response.error` or event-level error, surface a sanitized `Failure` and end once. |
| `response.incomplete` | Inspect `incomplete_details`; show a limit or incomplete result, not normal success. |
| EOF without `response.completed` | Interrupted stream, even after HTTP 200 and visible text. Never silently mark it complete. |

Handle unknown nonterminal events without crashing. Never expose hidden reasoning. Preserve partial text as interrupted on failure/cancel. Do not automatically replay a streamed prompt. A `[DONE]` sentinel alone is not `response.completed`.

### Conversation history and command lifecycle

- `Event::Ready { agent, session, history, settings, supports_steering: false }`: use a stable Chat-owned session ID, the model setting, and the appropriate `History` variant after checking existing replay semantics. Keep the driver alive across prompts. Use `Event::Closed` for connection shutdown, not each answer.
- `Command::Set`: validate model selection against the active catalog, persist the pick per profile/thread and emit `Event::Settings`. Snapshot profile/model for each submitted prompt.
- `Command::Prompt`: build the required chronological context from the local store. Ensure the current user message appears once even if the UI already persisted it. `store:false` means **Chat owns history**. A second request should contain the previous user message, previous assistant answer, and new user message. Re-send instructions. Never send UI chrome, permission dialogs, unsent drafts, failures or another thread's messages.
- Inspect `crates/core/src/store/` and the existing transcript/reopen path. Reuse persisted turns where lossless. If display text is insufficient, persist structured input/output items keyed by thread and order using the existing migration conventions. Reopen must neither duplicate visible messages nor lose model context. Handle oversized histories explicitly; never silently discard essential instructions or unmatched tool outputs.
- `Command::Cancel`: keep the command loop responsive while awaiting headers and streaming (e.g. select on cancellation and the request future). Drop the HTTP body/future, preserve partial UI text, emit exactly one `TurnEnded(Ok(Stop::Cancelled))`, and ignore late deltas. A subsequent prompt must work. Resolve unsupported steering via the existing fallback, not a stuck pending action.
- Map `input_tokens`, `output_tokens` and cached/reasoning breakdowns to the actual `Tokens`/`TurnUsage` semantics in `agent.rs`; avoid counting subsets twice. Do not invent a dollar cost. Keep unsupported attachments/tools disabled with an explanation rather than silently losing user input.

## 9. Recovery rules

Parse errors before **and** after the stream starts. Keep HTTP status, structured error code, safe parameter name and request ID where available. Redact credentials, URLs with OAuth parameters, prompts and raw bodies from telemetry.

| Condition | Action |
| --- | --- |
| Browser denied, timed out or cancelled | End attempt; preserve any previously active connection. |
| `invalid_grant` exchanging a code | Discard code. Start a fresh PKCE attempt with the issued ID retained for this attempt. |
| `invalid_grant` refreshing, expired/reused/invalidated refresh token | Stop refreshing, clear unusable tokens and offer reconnect with that registration. |
| 401 before inference starts | Check selected account, token expiry and scopes. Refresh once only for a recoverable stale token; no retry loop. |
| `subscription_sharing_invalid_user` | Preserve request ID; verify selected credentials and offer reconnect. |
| `subscription_sharing_user_not_eligible`, policy 403 | Explain user/workspace restriction. Do not repeatedly reauthorize. |
| `chatpass_v2_scope_not_authorized`, `chatpass_v2_invalid_authorization_context` | Inspect registration, granted scopes and resource. |
| `subscription_sharing_route_not_supported` | Check exact method and public API path. |
| `subscription_sharing_unsupported_capability` | Inspect `error.param`; fix payload or disable unsupported capability. |
| `subscription_sharing_usage_limit_exceeded` | Pause plan requests, show [ChatGPT usage](https://chatgpt.com/settings/usage) and any supplied reset information. No silent paid fallback. |
| `subscription_sharing_usage_unavailable`, `subscription_sharing_user_unavailable`, temporary 503 | Preserve login. Use bounded backoff for safe reads, respect `Retry-After`, and offer manual retry for ambiguous generation outcomes. |

## 10. Optional second milestone: coding tools

For a complete coding assistant, choose a runtime deliberately. Existing ACP tools are not automatically available to direct Responses calls.

**Native execution:** follow the current plan-usage tool schema. Function/custom tools must be grouped in namespaces or supplied through supported `additional_tools` input items. Hosted MCP/connectors, Code Interpreter, file search, image generation, native computer use and Responses `tool_search` are not supported by this route in the documented preview. Do not assume generic API-key examples work.

1. Start with one read-only tool bound to the active project. Validate full arguments only after the tool call is complete. Never run partial JSON deltas or model text as shell commands.
2. Accumulate calls by item/call ID. After a successful model step, validate the requested tool against the registry and apply Chat's path and permission policy. Use `Event::Permission` and `Command::Answer` where required, `Event::Tool` for progress, and propagate cancellation.
3. Keep the structured model output items needed for continuation, including tool calls. Append corresponding `function_call_output` items using the original `call_id` and send the updated input array in the next request. Preserve required reasoning items per current Responses docs; do not reconstruct calls from display text.
4. Bound steps, output size and runtime. Never replay side effects on stream retry. Emit one terminal Chat event for the overall user prompt, not one per internal model step.

**Alternative if full coding behavior is the priority:** evaluate the official [Codex app-server plan-usage guide](https://developers.openai.com/siwc/token-sharing-open-source/codex-app-server.md). That is a separate stdio integration with its own protocol. Do not assume Chat’s existing Codex ACP adapter accepts these tokens. Keep OAuth ownership and refresh in the desktop host.

## 11. Verification and delivery checklist

Use local fixtures, a loopback test service and test-only signing keys; no real account needed for automated checks. Keep production endpoints pinned. Do not commit secrets, real callback traces or live model transcripts.

- [ ] PKCE matches [RFC 7636 Appendix B](https://www.rfc-editor.org/rfc/rfc7636#appendix-B). Fresh state/nonce each attempt; stable host ID after restart. Browser opens after bind; exact redirect URI reused.
- [ ] First registration exchanges with the returned ID. Reconnect accepts an omitted matching ID and rejects mismatches. Denied consent, wrong state, missing code, timeout, cancel and replay do not activate a new profile.
- [ ] Invalid signature, issuer, audience, subject, expiry, nonce and changed returning identity all fail. Missing plan scope allows identity-only state but blocks catalog/inference.
- [ ] Concurrent callers perform one refresh. Rotated credentials survive restart. Logout during refresh stays logged out. Locked Keychain does not trigger plaintext storage.
- [ ] Catalog filters and preserves order; account switching cannot reuse old models or silently transfer history. Empty/failed catalog has an actionable UI.
- [ ] Capture the synthetic HTTP request and verify endpoint, access-token auth, array history, `store:false`, `stream:true`, no unsupported fields. Test split UTF-8, multiple events per chunk, refusal, mid-stream quota error, incomplete response, early EOF and cancellation before headers and mid-stream.
- [ ] Second prompt and reopened thread retain context without duplicate messages. Each prompt ends once. Existing Claude Code and Codex ACP paths still work.
- [ ] From the Chat repo root run `cargo check -p chat-core`, `cargo test -p chat-core`, and `cargo check -p chat`. Check formatting of changed Rust files against repo conventions. Report unrelated baseline failures separately.
- [ ] Manual test with `cargo run`: choose ChatGPT, authorize in the browser, confirm the selected account and real model list, ask “Remember the word marigold,” then “What word did I give you?” Restart and repeat the follow-up. Cancel a long response, send another, sign out, confirm requests stop, and reconnect. Let the owner handle browser consent; never request pasted tokens.

**Definition of done:** A user can start Chat, authorize their own eligible ChatGPT plan, select a model, stream and cancel replies, resume a thread across restarts and disconnect without installing an agent CLI or configuring an API key. Report the exact files changed, checks run, any unverified live behavior, and whether coding tools are available.
