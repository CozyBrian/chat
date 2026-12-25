//! Local Metal-accelerated STT backend powered by Handy's `--transcribe-worker`.
//!
//! Spawns `/Applications/Handy.app/Contents/MacOS/handy --transcribe-worker`
//! (a headless child process that skips Tauri and single-instance locks) and
//! streams 16 kHz mono f32 PCM captured by `chat-voice --pcm`. Keeps the loaded
//! model warm between recordings via `StreamReset` and auto-unloads after idle.
use super::{VoiceError, VoiceEvent};
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    io::{self, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;
/// Unload the warm worker after this much idle time to return unified memory to macOS.
const IDLE_UNLOAD: Duration = Duration::from_secs(180);
/// Minimum PCM chunk size fed to the streaming worker (~200 ms at 16 kHz f32).
const STREAM_CHUNK_BYTES: usize = 16_000 * 4 / 5;
/// Maximum PCM buffered for the second-stage batch refiner (~5 min at 16 kHz f32 ≈ 19.2 MB).
const MAX_REFINE_PCM_BYTES: usize = 16_000 * 4 * 300;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandyModel {
    pub filename: String,
    pub path: PathBuf,
    pub streaming_hint: bool,
}

impl HandyModel {
    pub fn display_name(&self) -> String {
        let stem = self
            .filename
            .strip_suffix(".gguf")
            .unwrap_or(&self.filename);
        let stem = stem
            .strip_suffix("-Q8_0")
            .or_else(|| stem.strip_suffix("-q8_0"))
            .unwrap_or(stem);
        stem.replace('-', " ")
    }
}

/// Locate the Handy executable on macOS.
pub fn find_handy_binary() -> Option<PathBuf> {
    if let Some(env_bin) = std::env::var_os("CHAT_HANDY_BIN") {
        let path = PathBuf::from(env_bin);
        if path.is_file() {
            return Some(path);
        }
    }
    let system = PathBuf::from("/Applications/Handy.app/Contents/MacOS/handy");
    if system.is_file() {
        return Some(system);
    }
    if let Some(home) = std::env::var_os("HOME") {
        let user = PathBuf::from(home).join("Applications/Handy.app/Contents/MacOS/handy");
        if user.is_file() {
            return Some(user);
        }
    }
    None
}

fn model_priority(filename: &str) -> (u8, String) {
    let lower = filename.to_ascii_lowercase();
    let rank = if lower.contains("parakeet") {
        0
    } else if lower.contains("nemotron") || lower.contains("moonshine-streaming") {
        1
    } else if lower.contains("whisper") || lower.contains("qwen3-asr") || lower.contains("canary") {
        2
    } else if lower.contains("fluid-speech") {
        // Requires opt-in Fluid build in Handy; try after standard models unless explicitly chosen.
        4
    } else {
        3
    };
    (rank, lower)
}

fn is_streaming_hint(filename: &str) -> bool {
    let lower = filename.to_ascii_lowercase();
    lower.contains("parakeet") || lower.contains("nemotron") || lower.contains("streaming")
}

/// Discover downloaded GGUF speech models from Handy's App Support dir and HF cache.
pub fn discover_models() -> Vec<HandyModel> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    let mut seen = HashSet::new();

    // 1. HuggingFace hub cache (`~/.cache/huggingface/hub/models--*/snapshots/*/*.gguf`)
    let hf_hub = home.join(".cache/huggingface/hub");
    if let Ok(entries) = std::fs::read_dir(&hf_hub) {
        for repo in entries.flatten() {
            let snapshots = repo.path().join("snapshots");
            let Ok(revs) = std::fs::read_dir(&snapshots) else {
                continue;
            };
            for rev in revs.flatten() {
                let Ok(files) = std::fs::read_dir(rev.path()) else {
                    continue;
                };
                for file in files.flatten() {
                    let path = file.path();
                    if path.extension().and_then(|e| e.to_str()) == Some("gguf")
                        && let Some(name) = path.file_name().and_then(|n| n.to_str())
                        && seen.insert(name.to_string())
                    {
                        found.push(HandyModel {
                            streaming_hint: is_streaming_hint(name),
                            filename: name.to_string(),
                            path,
                        });
                    }
                }
            }
        }
    }

    // 2. Handy's App Support models directory (`~/Library/Application Support/com.pais.handy/models/*.gguf`)
    let app_models = home.join("Library/Application Support/com.pais.handy/models");
    if let Ok(files) = std::fs::read_dir(&app_models) {
        for file in files.flatten() {
            let path = file.path();
            if path.extension().and_then(|e| e.to_str()) == Some("gguf")
                && let Some(name) = path.file_name().and_then(|n| n.to_str())
                && seen.insert(name.to_string())
            {
                found.push(HandyModel {
                    streaming_hint: is_streaming_hint(name),
                    filename: name.to_string(),
                    path,
                });
            }
        }
    }

    found.sort_by_key(|m| model_priority(&m.filename));
    found
}

/// Returns true when Handy is installed and at least one GGUF model is on disk.
pub fn is_available() -> bool {
    find_handy_binary().is_some() && !discover_models().is_empty()
}

fn write_worker_frame(w: &mut impl Write, request: &Value, pcm_bytes: &[u8]) -> io::Result<()> {
    let json = serde_json::to_vec(request).map_err(io::Error::other)?;
    w.write_all(&(json.len() as u32).to_le_bytes())?;
    w.write_all(&json)?;
    w.write_all(&(pcm_bytes.len() as u32).to_le_bytes())?;
    if !pcm_bytes.is_empty() {
        w.write_all(pcm_bytes)?;
    }
    w.flush()
}

fn read_worker_frame(r: &mut impl Read) -> io::Result<Option<Value>> {
    let mut len_buf = [0u8; 4];
    let mut filled = 0;
    while filled < 4 {
        match r.read(&mut len_buf[filled..]) {
            Ok(0) if filled == 0 => return Ok(None),
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    let json_len = u32::from_le_bytes(len_buf) as usize;
    if json_len > MAX_FRAME_BYTES {
        return Err(io::Error::other("worker json frame too large"));
    }
    let mut json_buf = vec![0u8; json_len];
    r.read_exact(&mut json_buf)?;
    let mut pcm_len_buf = [0u8; 4];
    r.read_exact(&mut pcm_len_buf)?;
    let pcm_len = u32::from_le_bytes(pcm_len_buf) as usize;
    if pcm_len > MAX_FRAME_BYTES {
        return Err(io::Error::other("worker pcm frame too large"));
    }
    if pcm_len > 0 {
        let mut discard = vec![0u8; pcm_len];
        r.read_exact(&mut discard)?;
    }
    let value: Value = serde_json::from_slice(&json_buf).map_err(io::Error::other)?;
    Ok(Some(value))
}

struct WarmWorker {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    model_path: PathBuf,
    supports_streaming: bool,
    last_used: Instant,
}

impl WarmWorker {
    fn call(&mut self, request: &Value, pcm_bytes: &[u8]) -> io::Result<Value> {
        write_worker_frame(&mut self.stdin, request, pcm_bytes)?;
        self.last_used = Instant::now();
        read_worker_frame(&mut self.stdout)?
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "handy worker closed"))
    }

    fn spawn_and_load(binary: &Path, candidates: &[HandyModel]) -> io::Result<Self> {
        let mut child = Command::new(binary)
            .arg("--transcribe-worker")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("missing stdin"))?;
        let stdout = BufReader::new(
            child
                .stdout
                .take()
                .ok_or_else(|| io::Error::other("missing stdout"))?,
        );
        let mut worker = Self {
            child,
            stdin,
            stdout,
            model_path: PathBuf::new(),
            supports_streaming: false,
            last_used: Instant::now(),
        };

        let hello = worker.call(&json!({ "Hello": { "list_devices": false } }), &[])?;
        if let Some(err) = hello.get("Error").and_then(Value::as_str) {
            return Err(io::Error::other(format!(
                "handy worker hello failed: {err}"
            )));
        }

        let mut last_err = String::from("no compatible Handy model found");
        for candidate in candidates {
            let resp = worker.call(
                &json!({
                    "Load": {
                        "path": candidate.path,
                        "backend": "Auto",
                        "device": "Auto",
                    }
                }),
                &[],
            )?;
            if let Some(loaded) = resp.get("Loaded") {
                worker.model_path = candidate.path.clone();
                worker.supports_streaming = loaded
                    .get("capabilities")
                    .and_then(|c| c.get("supports_streaming"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                return Ok(worker);
            }
            if let Some(err) = resp.get("Error").and_then(Value::as_str) {
                last_err = err.to_string();
            }
        }
        Err(io::Error::other(last_err))
    }
}

impl Drop for WarmWorker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn refiner_priority(filename: &str) -> Option<(u8, String)> {
    let lower = filename.to_ascii_lowercase();
    if lower.contains("fluid-speech") {
        return None;
    }
    let rank = if lower.contains("qwen3-asr") {
        0
    } else if lower.contains("whisper-large") {
        1
    } else if lower.contains("canary") {
        2
    } else if lower.contains("whisper") {
        3
    } else {
        return None;
    };
    Some((rank, lower))
}

/// Pick the best batch refiner model to run on stop after a live streaming pass.
/// Excludes `primary_path` and models requiring opt-in engines (e.g. Fluid).
fn select_refiner_model(candidates: &[HandyModel], primary_path: &Path) -> Option<HandyModel> {
    candidates
        .iter()
        .filter(|m| m.path != primary_path)
        .filter_map(|m| refiner_priority(&m.filename).map(|prio| (prio, m)))
        .min_by(|(a, _), (b, _)| a.cmp(b))
        .map(|(_, m)| m.clone())
}

static WARM_WORKER: OnceLock<Mutex<Option<WarmWorker>>> = OnceLock::new();
static WARM_REFINER: OnceLock<Mutex<Option<WarmWorker>>> = OnceLock::new();

fn worker_slot() -> &'static Mutex<Option<WarmWorker>> {
    WARM_WORKER.get_or_init(|| Mutex::new(None))
}

fn refiner_slot() -> &'static Mutex<Option<WarmWorker>> {
    WARM_REFINER.get_or_init(|| Mutex::new(None))
}

fn acquire_refiner(binary: &Path, model: &HandyModel) -> io::Result<WarmWorker> {
    if let Ok(mut guard) = refiner_slot().lock()
        && let Some(mut existing) = guard.take()
    {
        let alive = matches!(existing.child.try_wait(), Ok(None));
        if alive && existing.model_path == model.path {
            return Ok(existing);
        }
    }
    WarmWorker::spawn_and_load(binary, std::slice::from_ref(model))
}

fn return_to_slot(slot: &'static Mutex<Option<WarmWorker>>, mut worker: WarmWorker) {
    worker.last_used = Instant::now();
    let stamp = worker.last_used;
    if let Ok(mut guard) = slot.lock() {
        *guard = Some(worker);
    }
    thread::spawn(move || {
        thread::sleep(IDLE_UNLOAD);
        if let Ok(mut guard) = slot.lock()
            && guard.as_ref().is_some_and(|w| w.last_used == stamp)
        {
            *guard = None;
        }
    });
}

fn acquire_worker(binary: &Path, preferred_model: Option<&str>) -> io::Result<WarmWorker> {
    let mut candidates = discover_models();
    if candidates.is_empty() {
        return Err(io::Error::other("no downloaded Handy models found"));
    }
    if let Some(pref) = preferred_model {
        if let Some(pos) = candidates.iter().position(|m| m.filename == pref) {
            let chosen = candidates.remove(pos);
            candidates.insert(0, chosen);
        }
    }

    let wanted_first = candidates[0].path.clone();
    if let Ok(mut guard) = worker_slot().lock()
        && let Some(mut existing) = guard.take()
    {
        let alive = matches!(existing.child.try_wait(), Ok(None));
        let matches_pref = preferred_model.is_none() || existing.model_path == wanted_first;
        if alive && matches_pref {
            return Ok(existing);
        }
    }

    WarmWorker::spawn_and_load(binary, &candidates)
}

fn return_worker(worker: WarmWorker) {
    return_to_slot(worker_slot(), worker);
}

fn return_refiner(worker: WarmWorker) {
    return_to_slot(refiner_slot(), worker);
}

/// Read one binary frame `[u8 tag][u32 le len][payload]` emitted by `chat-voice --pcm`.
fn read_pcm_helper_frame(r: &mut impl Read) -> io::Result<Option<(u8, Vec<u8>)>> {
    let mut hdr = [0u8; 5];
    let mut filled = 0;
    while filled < 5 {
        match r.read(&mut hdr[filled..]) {
            Ok(0) if filled == 0 => return Ok(None),
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    let tag = hdr[0];
    let len = u32::from_le_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
    if len > MAX_FRAME_BYTES {
        return Err(io::Error::other("pcm helper frame too large"));
    }
    let mut payload = vec![0u8; len];
    if len > 0 {
        r.read_exact(&mut payload)?;
    }
    Ok(Some((tag, payload)))
}

fn extract_stream_text(resp: &Value, field: &str) -> Option<(String, String)> {
    let text = resp.get(field)?.get("text")?;
    if text.is_null() {
        return None;
    }
    let committed = text.get("committed").and_then(Value::as_str).unwrap_or("");
    let tentative = text.get("tentative").and_then(Value::as_str).unwrap_or("");
    let full = text.get("full").and_then(Value::as_str).unwrap_or("");
    if committed.is_empty() && tentative.is_empty() && !full.is_empty() {
        Some((full.to_string(), String::new()))
    } else {
        Some((committed.to_string(), tentative.to_string()))
    }
}

fn extract_batch_text(resp: &Value) -> String {
    let Some(tr) = resp.get("Transcript") else {
        return String::new();
    };
    if let Some(s) = tr.get("text").and_then(Value::as_str) {
        return s.to_string();
    }
    if let Some(segs) = tr.get("segments").and_then(Value::as_array) {
        return segs
            .iter()
            .filter_map(|s| s.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(" ");
    }
    String::new()
}

pub struct HandySessionHandle {
    pub mic_child: Arc<Mutex<Child>>,
    pub mic_stdin: Option<ChildStdin>,
    pub cancelled: Arc<AtomicBool>,
}

/// Start a Handy-backed voice dictation session using `chat-voice --pcm` for mic
/// capture and `/Applications/Handy.app/Contents/MacOS/handy --transcribe-worker`
/// for Metal GPU transcription.
pub fn start_session(
    pcm_helper: &Path,
    handy_bin: &Path,
    preferred_model: Option<String>,
) -> io::Result<(HandySessionHandle, UnboundedReceiver<VoiceEvent>)> {
    let mut mic_child = Command::new(pcm_helper)
        .arg("--pcm")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mic_stdin = mic_child.stdin.take();
    let mic_stdout = mic_child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("pcm helper missing stdout"))?;
    let mic_arc = Arc::new(Mutex::new(mic_child));
    let cancelled = Arc::new(AtomicBool::new(false));
    let (tx, rx) = unbounded();

    let handy_bin = handy_bin.to_path_buf();
    let cancelled_bg = cancelled.clone();
    thread::spawn(move || {
        run_handy_pipeline(
            BufReader::new(mic_stdout),
            &handy_bin,
            preferred_model.as_deref(),
            cancelled_bg,
            tx,
        );
    });

    Ok((
        HandySessionHandle {
            mic_child: mic_arc,
            mic_stdin,
            cancelled,
        },
        rx,
    ))
}

fn run_handy_pipeline(
    mut mic_out: BufReader<ChildStdout>,
    handy_bin: &Path,
    preferred_model: Option<&str>,
    cancelled: Arc<AtomicBool>,
    tx: UnboundedSender<VoiceEvent>,
) {
    let _ = tx.unbounded_send(VoiceEvent::Preparing(None));
    let mut worker = match acquire_worker(handy_bin, preferred_model) {
        Ok(w) => w,
        Err(err) => {
            let _ = tx.unbounded_send(VoiceEvent::Error {
                code: VoiceError::EngineFailed,
                message: format!("Handy engine failed to load: {err}"),
            });
            return;
        }
    };

    let streaming = worker.supports_streaming;
    // Two-stage mode: in Auto (no explicit model override), stream live with
    // the fast model (e.g. Parakeet) and refine on stop with a larger batch
    // model (e.g. Qwen3-ASR) when installed.
    let refiner_model = if streaming && preferred_model.is_none() {
        select_refiner_model(&discover_models(), &worker.model_path)
    } else {
        None
    };

    if streaming {
        match worker.call(&json!({ "StreamBegin": { "run": {}, "stream": {} } }), &[]) {
            Ok(resp) if resp == Value::String("Ok".into()) => {}
            Ok(resp) => {
                let _ = tx.unbounded_send(VoiceEvent::Error {
                    code: VoiceError::EngineFailed,
                    message: format!("Handy stream start failed: {resp}"),
                });
                return;
            }
            Err(err) => {
                let _ = tx.unbounded_send(VoiceEvent::Error {
                    code: VoiceError::EngineFailed,
                    message: format!("Handy stream start error: {err}"),
                });
                return;
            }
        }
    }

    let mut pcm_buf: Vec<u8> = Vec::with_capacity(STREAM_CHUNK_BYTES * 2);
    let mut full_pcm: Vec<u8> = if refiner_model.is_some() {
        Vec::with_capacity(16_000 * 4 * 10)
    } else {
        Vec::new()
    };
    let mut refine_overflowed = false;
    let mut mic_errored = false;

    while let Ok(Some((tag, payload))) = read_pcm_helper_frame(&mut mic_out) {
        if cancelled.load(Ordering::Acquire) {
            if streaming {
                let _ = worker.call(&json!("StreamReset"), &[]);
            }
            return_worker(worker);
            return;
        }
        match tag {
            1 => {
                let Ok(line) = std::str::from_utf8(&payload) else {
                    continue;
                };
                let Some(event) = super::parse_line(line) else {
                    continue;
                };
                match event {
                    VoiceEvent::Done => break,
                    VoiceEvent::Error { .. } => {
                        mic_errored = true;
                        let _ = tx.unbounded_send(event);
                        break;
                    }
                    other => {
                        if tx.unbounded_send(other).is_err() {
                            if streaming {
                                let _ = worker.call(&json!("StreamReset"), &[]);
                            }
                            return_worker(worker);
                            return;
                        }
                    }
                }
            }
            2 => {
                if refiner_model.is_some() && !refine_overflowed {
                    if full_pcm.len() + payload.len() <= MAX_REFINE_PCM_BYTES {
                        full_pcm.extend_from_slice(&payload);
                    } else {
                        refine_overflowed = true;
                        full_pcm.clear();
                    }
                }
                pcm_buf.extend_from_slice(&payload);
                if streaming && pcm_buf.len() >= STREAM_CHUNK_BYTES {
                    let chunk = std::mem::take(&mut pcm_buf);
                    match worker.call(&json!("Feed"), &chunk) {
                        Ok(resp) => {
                            if let Some((settled, volatile)) = extract_stream_text(&resp, "Fed") {
                                if tx
                                    .unbounded_send(VoiceEvent::Replace { settled, volatile })
                                    .is_err()
                                {
                                    let _ = worker.call(&json!("StreamReset"), &[]);
                                    return_worker(worker);
                                    return;
                                }
                            }
                        }
                        Err(_) => {
                            let _ = tx.unbounded_send(VoiceEvent::Error {
                                code: VoiceError::EngineFailed,
                                message: "Handy worker disconnected during dictation.".into(),
                            });
                            return;
                        }
                    }
                }
            }
            _ => {}
        }
    }

    if cancelled.load(Ordering::Acquire) {
        if streaming {
            let _ = worker.call(&json!("StreamReset"), &[]);
        }
        return_worker(worker);
        return;
    }

    if mic_errored {
        if streaming {
            let _ = worker.call(&json!("StreamReset"), &[]);
        }
        return_worker(worker);
        return;
    }

    if streaming {
        if !pcm_buf.is_empty() {
            let _ = worker.call(&json!("Feed"), &pcm_buf);
        }
        let mut emitted_preview = false;
        match worker.call(&json!({ "Finalize": { "want_language": false } }), &[]) {
            Ok(resp) => {
                if let Some((settled, volatile)) = extract_stream_text(&resp, "Finalized") {
                    let combined = if volatile.is_empty() {
                        settled
                    } else if settled.is_empty() {
                        volatile
                    } else {
                        format!("{settled} {volatile}")
                    };
                    if !combined.trim().is_empty() {
                        emitted_preview = true;
                    }
                    let _ = tx.unbounded_send(VoiceEvent::Replace {
                        settled: combined,
                        volatile: String::new(),
                    });
                }
                return_worker(worker);
            }
            Err(_) => {
                // Worker crashed during finalize; fall through to refiner if available.
            }
        }

        if let Some(refiner_model) = refiner_model
            && !cancelled.load(Ordering::Acquire)
            && !refine_overflowed
            && !full_pcm.is_empty()
            && let Ok(mut refiner) = acquire_refiner(handy_bin, &refiner_model)
        {
            if !cancelled.load(Ordering::Acquire) {
                match refiner.call(&json!({ "Run": { "options": {} } }), &full_pcm) {
                    Ok(resp) => {
                        let refined = extract_batch_text(&resp);
                        if !refined.trim().is_empty() {
                            let _ = tx.unbounded_send(VoiceEvent::Replace {
                                settled: refined,
                                volatile: String::new(),
                            });
                        }
                        return_refiner(refiner);
                    }
                    Err(_) if !emitted_preview => {
                        // Both streaming and refiner failed; still finish cleanly.
                    }
                    Err(_) => {}
                }
            } else {
                return_refiner(refiner);
            }
        }

        let _ = tx.unbounded_send(VoiceEvent::Done);
    } else {
        if !pcm_buf.is_empty() {
            match worker.call(&json!({ "Run": { "options": {} } }), &pcm_buf) {
                Ok(resp) => {
                    let text = extract_batch_text(&resp);
                    if !text.trim().is_empty() {
                        let _ = tx.unbounded_send(VoiceEvent::Final(text));
                    }
                    let _ = tx.unbounded_send(VoiceEvent::Done);
                    return_worker(worker);
                }
                Err(err) => {
                    let _ = tx.unbounded_send(VoiceEvent::Error {
                        code: VoiceError::EngineFailed,
                        message: format!("Handy transcription failed: {err}"),
                    });
                }
            }
        } else {
            let _ = tx.unbounded_send(VoiceEvent::Done);
            return_worker(worker);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_frame_round_trips_json_and_pcm() {
        let mut buf = Vec::new();
        let pcm = [0.25f32, -0.5f32];
        let pcm_bytes: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
        let req = json!({ "Hello": { "list_devices": false } });
        write_worker_frame(&mut buf, &req, &pcm_bytes).unwrap();
        let got = read_worker_frame(&mut buf.as_slice()).unwrap().unwrap();
        assert_eq!(got, req);
    }

    #[test]
    fn model_priority_prefers_parakeet_streaming_over_batch_and_fluid() {
        assert!(
            model_priority("parakeet-unified-en-0.6b-Q8_0.gguf")
                < model_priority("Qwen3-ASR-1.7B-Q8_0.gguf")
        );
        assert!(
            model_priority("Qwen3-ASR-1.7B-Q8_0.gguf")
                < model_priority("fluid-speech-pro-Q8_0.gguf")
        );
    }

    #[test]
    fn select_refiner_prefers_qwen3_and_excludes_primary_and_fluid() {
        let parakeet = HandyModel {
            filename: "parakeet-unified-en-0.6b-Q8_0.gguf".into(),
            path: PathBuf::from("/models/parakeet.gguf"),
            streaming_hint: true,
        };
        let qwen = HandyModel {
            filename: "Qwen3-ASR-1.7B-Q8_0.gguf".into(),
            path: PathBuf::from("/models/qwen.gguf"),
            streaming_hint: false,
        };
        let fluid = HandyModel {
            filename: "fluid-speech-pro-Q8_0.gguf".into(),
            path: PathBuf::from("/models/fluid.gguf"),
            streaming_hint: false,
        };
        let whisper = HandyModel {
            filename: "whisper-large-v3-Q8_0.gguf".into(),
            path: PathBuf::from("/models/whisper.gguf"),
            streaming_hint: false,
        };

        let picked = select_refiner_model(
            &[
                parakeet.clone(),
                fluid.clone(),
                whisper.clone(),
                qwen.clone(),
            ],
            &parakeet.path,
        );
        assert_eq!(
            picked.as_ref().map(|m| m.filename.as_str()),
            Some("Qwen3-ASR-1.7B-Q8_0.gguf")
        );

        // Never picks the primary model or fluid-speech.
        assert!(select_refiner_model(&[parakeet.clone(), fluid], &parakeet.path).is_none());
        assert!(select_refiner_model(&[qwen.clone()], &qwen.path).is_none());
    }

    #[test]
    fn extract_batch_text_reads_text_and_segments() {
        assert_eq!(
            extract_batch_text(&json!({ "Transcript": { "text": "What are we borrowing?" } })),
            "What are we borrowing?"
        );
        assert_eq!(
            extract_batch_text(&json!({
                "Transcript": {
                    "segments": [{ "text": "Run the" }, { "text": "tests." }]
                }
            })),
            "Run the tests."
        );
    }
}
