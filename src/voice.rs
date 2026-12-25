//! Voice input: runs the bundled `chat-voice` helper and parses its JSON lines.

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use serde_json::Value;
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};

pub mod dictation;
pub mod handy;

#[derive(Debug, Clone, PartialEq)]
pub enum VoiceError {
    MicDenied,
    SpeechDenied,
    Unavailable,
    LocaleUnsupported,
    EngineFailed,
    Other(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum VoiceEvent {
    Ready,
    Preparing(Option<f32>),
    Level(f32),
    Volatile(String),
    Final(String),
    /// Cumulative replacement emitted by streaming engines (e.g. Handy Parakeet).
    Replace {
        settled: String,
        volatile: String,
    },
    Error {
        code: VoiceError,
        message: String,
    },
    Done,
    /// The helper ended without sending `Done` or an error.
    Exited,
}

pub fn parse_line(line: &str) -> Option<VoiceEvent> {
    let value: Value = serde_json::from_str(line).ok()?;
    let text = |key: &str| value.get(key)?.as_str().map(str::to_owned);
    let number = |key: &str| value.get(key)?.as_f64().map(|n| n as f32);
    Some(match value.get("type")?.as_str()? {
        "ready" => VoiceEvent::Ready,
        "preparing" => VoiceEvent::Preparing(number("progress")),
        "level" => VoiceEvent::Level(number("value")?),
        "volatile" => VoiceEvent::Volatile(text("text")?),
        "final" => VoiceEvent::Final(text("text")?),
        "error" => VoiceEvent::Error {
            code: match text("code")?.as_str() {
                "mic_denied" => VoiceError::MicDenied,
                "speech_denied" => VoiceError::SpeechDenied,
                "unavailable" => VoiceError::Unavailable,
                "locale_unsupported" => VoiceError::LocaleUnsupported,
                "engine_failed" => VoiceError::EngineFailed,
                other => VoiceError::Other(other.to_owned()),
            },
            message: text("message").unwrap_or_default(),
        },
        "done" => VoiceEvent::Done,
        _ => return None,
    })
}

#[derive(Debug, PartialEq)]
pub enum Probe {
    Available,
    Unavailable(String),
}

/// Runs `helper --probe`, giving it five seconds.
pub fn probe(helper: &Path) -> Probe {
    let unavailable = |reason: &str| Probe::Unavailable(reason.to_owned());
    let Ok(mut child) = Command::new(helper)
        .arg("--probe")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return unavailable("the voice helper could not start");
    };
    let mut stdout = child.stdout.take().expect("stdout is piped");
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut output = String::new();
        let _ = stdout.read_to_string(&mut output);
        let _ = tx.send(output);
    });
    let output = rx.recv_timeout(Duration::from_secs(5));
    let _ = child.kill();
    let _ = child.wait();
    let Ok(output) = output else {
        return unavailable("the voice helper did not answer");
    };
    let Some(answer) = output
        .lines()
        .find_map(|line| serde_json::from_str::<Value>(line).ok())
    else {
        return unavailable("the voice helper gave no answer");
    };
    match answer.get("available").and_then(Value::as_bool) {
        Some(true) => Probe::Available,
        Some(false) => Probe::Unavailable(
            answer
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("voice input is unavailable")
                .to_owned(),
        ),
        None => unavailable("the voice helper gave a bad answer"),
    }
}

/// `chat-voice` next to this executable, if it is there and can run.
/// Play a dictation chime. Silent in tests, which record for real against the
/// stand-in helper: `chat-core`'s player is built without `cfg(test)` for them.
pub fn chime(wav: &'static [u8]) {
    #[cfg(not(test))]
    crate::notify::play_wav(wav);
    #[cfg(test)]
    let _ = wav;
}

pub fn helper_path() -> Option<PathBuf> {
    // The helper is Swift on Apple's SpeechAnalyzer: there is none elsewhere.
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = std::env::current_exe().ok()?.with_file_name("chat-voice");
        let meta = std::fs::metadata(&path).ok()?;
        (meta.is_file() && meta.permissions().mode() & 0o111 != 0).then_some(path)
    }
    #[cfg(not(target_os = "macos"))]
    None
}

pub struct VoiceSession {
    child: Arc<Mutex<Child>>,
    stdin: Option<ChildStdin>,
    cancelled: Option<Arc<std::sync::atomic::AtomicBool>>,
}

impl VoiceSession {
    pub fn start(
        helper: &Path,
        args: &[&str],
    ) -> io::Result<(VoiceSession, UnboundedReceiver<VoiceEvent>)> {
        let mut child = Command::new(helper)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("stdout is piped");
        let (tx, rx) = unbounded();
        thread::spawn(move || read_events(stdout, tx));
        let session = VoiceSession {
            child: Arc::new(Mutex::new(child)),
            stdin,
            cancelled: None,
        };
        Ok((session, rx))
    }

    /// Start a voice session backed by Handy's local `--transcribe-worker` using
    /// `helper --pcm` for mic capture.
    pub fn start_handy(
        helper: &Path,
        handy_bin: &Path,
        preferred_model: Option<String>,
    ) -> io::Result<(VoiceSession, UnboundedReceiver<VoiceEvent>)> {
        let (handle, rx) = handy::start_session(helper, handy_bin, preferred_model)?;
        Ok((
            VoiceSession {
                child: handle.mic_child,
                stdin: handle.mic_stdin,
                cancelled: Some(handle.cancelled),
            },
            rx,
        ))
    }

    /// Asks the helper to finish: it sends the last results, then `Done`.
    pub fn stop(&mut self) {
        if let Some(mut stdin) = self.stdin.take() {
            let _ = stdin.write_all(b"stop\n");
        }
    }

    pub fn cancel(&mut self) {
        if let Some(flag) = &self.cancelled {
            flag.store(true, std::sync::atomic::Ordering::Release);
        }
        self.stdin = None;
        let _ = self.child.lock().map(|mut child| child.kill());
    }

    /// Kills the helper if it is still running after `wait`.
    pub fn kill_after(&mut self, wait: Duration) {
        let child = self.child.clone();
        thread::spawn(move || {
            thread::sleep(wait);
            if let Ok(mut child) = child.lock()
                && matches!(child.try_wait(), Ok(None))
            {
                let _ = child.kill();
                let _ = child.wait();
            }
        });
    }

    #[cfg(test)]
    fn pid(&self) -> u32 {
        self.child.lock().unwrap().id()
    }
}

impl Drop for VoiceSession {
    fn drop(&mut self) {
        if let Ok(mut child) = self.child.lock() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn read_events(stdout: impl Read, tx: UnboundedSender<VoiceEvent>) {
    let mut finished = false;
    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
        let Some(event) = parse_line(&line) else {
            continue;
        };
        finished |= matches!(event, VoiceEvent::Done | VoiceEvent::Error { .. });
        if tx.unbounded_send(event).is_err() {
            return;
        }
    }
    if !finished {
        let _ = tx.unbounded_send(VoiceEvent::Exited);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use futures::{StreamExt, executor::block_on};
    use std::os::unix::fs::PermissionsExt;
    use std::time::Instant;

    /// An executable `sh` wrapper that runs the mock helper, in a fresh temp dir.
    fn mock_helper(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("chat-voice-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("chat-voice");
        let mock = concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/mock-voice.py");
        std::fs::write(
            &script,
            format!("#!/bin/sh\nexec python3 '{mock}' \"$@\"\n"),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    fn collect(mut rx: UnboundedReceiver<VoiceEvent>) -> Vec<VoiceEvent> {
        block_on(async {
            let mut events = Vec::new();
            while let Some(event) = rx.next().await {
                events.push(event);
            }
            events
        })
    }

    #[test]
    fn parses_each_event() {
        let cases = [
            (r#"{"type":"ready"}"#, VoiceEvent::Ready),
            (r#"{"type":"preparing"}"#, VoiceEvent::Preparing(None)),
            (
                r#"{"type":"preparing","progress":0.5}"#,
                VoiceEvent::Preparing(Some(0.5)),
            ),
            (r#"{"type":"level","value":0.25}"#, VoiceEvent::Level(0.25)),
            (
                r#"{"type":"volatile","text":"a b"}"#,
                VoiceEvent::Volatile("a b".into()),
            ),
            (
                r#"{"type":"final","text":"A b."}"#,
                VoiceEvent::Final("A b.".into()),
            ),
            (
                r#"{"type":"error","code":"mic_denied","message":"m"}"#,
                VoiceEvent::Error {
                    code: VoiceError::MicDenied,
                    message: "m".into(),
                },
            ),
            (
                r#"{"type":"error","code":"odd","message":"m"}"#,
                VoiceEvent::Error {
                    code: VoiceError::Other("odd".into()),
                    message: "m".into(),
                },
            ),
            (r#"{"type":"done"}"#, VoiceEvent::Done),
        ];
        for (line, event) in cases {
            assert_eq!(parse_line(line), Some(event), "{line}");
        }
    }

    #[test]
    fn ignores_malformed_lines() {
        for line in ["nope", "{}", r#"{"type":"level"}"#, r#"{"type":"other"}"#] {
            assert_eq!(parse_line(line), None, "{line}");
        }
    }

    #[test]
    fn basic_session_streams_then_done() {
        let (mut session, rx) = VoiceSession::start(&mock_helper("basic"), &["basic"]).unwrap();
        session.stop();
        let events = collect(rx);
        assert!(events.contains(&VoiceEvent::Ready));
        assert!(events.contains(&VoiceEvent::Final("Run the tests".into())));
        assert!(events.contains(&VoiceEvent::Final("for the handoff module.".into())));
        assert_eq!(events.last(), Some(&VoiceEvent::Done));
        assert!(!events.contains(&VoiceEvent::Exited));
    }

    #[test]
    fn stop_times_out_and_kills() {
        let (mut session, rx) = VoiceSession::start(&mock_helper("hang"), &["hang"]).unwrap();
        session.stop();
        session.kill_after(Duration::from_secs(2));
        let started = Instant::now();
        let events = collect(rx);
        assert!(started.elapsed() < Duration::from_secs(3));
        assert_eq!(events.last(), Some(&VoiceEvent::Exited));
    }

    #[test]
    fn crash_reports_exited() {
        let (_session, rx) = VoiceSession::start(&mock_helper("crash"), &["crash"]).unwrap();
        assert_eq!(collect(rx).last(), Some(&VoiceEvent::Exited));
    }

    #[test]
    fn dropping_session_kills_helper() {
        let (session, mut rx) = VoiceSession::start(&mock_helper("drop"), &["hang"]).unwrap();
        assert_eq!(block_on(rx.next()), Some(VoiceEvent::Ready));
        let pid = session.pid().to_string();
        drop(session);
        let alive = || {
            Command::new("kill")
                .args(["-0", &pid])
                .stderr(Stdio::null())
                .status()
                .unwrap()
                .success()
        };
        let started = Instant::now();
        while alive() && started.elapsed() < Duration::from_secs(1) {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(!alive());
    }

    #[test]
    fn probe_missing_helper_is_unavailable() {
        assert!(matches!(
            probe(Path::new("/nonexistent")),
            Probe::Unavailable(_)
        ));
    }

    #[test]
    fn probe_mock_available() {
        assert_eq!(probe(&mock_helper("probe")), Probe::Available);
    }

    /// The real helper, if `scripts/build-voice.sh target/voice-test` has built it.
    fn real_helper() -> Option<PathBuf> {
        let path = PathBuf::from(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/target/voice-test/chat-voice"
        ));
        if !path.is_file() {
            println!("skipped: run scripts/build-voice.sh target/voice-test first");
            return None;
        }
        Some(path)
    }

    fn run(program: &str, args: &[&str]) {
        let status = Command::new(program).args(args).status().unwrap();
        assert!(status.success(), "{program} failed");
    }

    #[test]
    fn real_helper_probe_reports_available() {
        let Some(helper) = real_helper() else { return };
        assert_eq!(probe(&helper), Probe::Available);
    }

    #[test]
    fn real_helper_transcribes_a_spoken_file() {
        let Some(helper) = real_helper() else { return };
        let dir = std::env::temp_dir().join(format!("chat-voice-real-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let aiff = dir.join("s.aiff").to_string_lossy().into_owned();
        let wav = dir.join("s.wav").to_string_lossy().into_owned();
        run(
            "say",
            &["-o", &aiff, "Run the tests for the handoff module"],
        );
        run(
            "afconvert",
            &["-f", "WAVE", "-d", "LEI16@16000", &aiff, &wav],
        );
        let (_session, rx) = VoiceSession::start(&helper, &["--file", &wav]).unwrap();
        let events = collect(rx);
        let text = events
            .iter()
            .filter_map(|event| match event {
                VoiceEvent::Final(text) => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        assert!(
            text.contains("tests") && text.contains("handoff"),
            "{events:?}"
        );
        assert_eq!(events.last(), Some(&VoiceEvent::Done), "{events:?}");
    }
}
