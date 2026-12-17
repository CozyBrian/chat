//! Short, layout-stable fades for transient surfaces.
use gpui::Window;
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
pub struct Motion {
    since: Instant,
    from: f32,
    to: f32,
    duration: Duration,
}

impl Motion {
    pub fn opening(ms: u64) -> Self {
        Self::new(0., 1., ms)
    }

    pub fn closing(self, ms: u64) -> Self {
        self.toward(false, ms)
    }

    pub fn toward(self, open: bool, ms: u64) -> Self {
        Self::new(self.progress(), if open { 1. } else { 0. }, ms)
    }

    fn new(from: f32, to: f32, ms: u64) -> Self {
        Self { since: Instant::now(), from, to, duration: Duration::from_millis(if ms == 0 || reduced() { 0 } else { ms }) }
    }

    pub fn finished(self) -> bool {
        self.since.elapsed() >= self.duration
    }

    pub fn duration(self) -> Duration {
        self.duration
    }

    fn progress(self) -> f32 {
        if self.finished() {
            return self.to;
        }
        let time = self.since.elapsed().as_secs_f32() / self.duration.as_secs_f32();
        let eased = if self.to > self.from { 1. - (1. - time).powi(4) } else { time * time };
        self.from + (self.to - self.from) * eased
    }

    pub fn frame(self, window: &mut Window) -> f32 {
        if !self.finished() {
            window.request_animation_frame();
        }
        self.progress()
    }
}

pub fn reduced() -> bool {
    std::env::var_os("CHAT_REDUCE_MOTION").is_some_and(|value| value != "0") || system_reduced()
}

#[cfg(target_os = "macos")]
#[allow(unexpected_cfgs)]
fn system_reduced() -> bool {
    use objc::{class, msg_send, sel, sel_impl};
    unsafe {
        let workspace: *mut objc::runtime::Object = msg_send![class!(NSWorkspace), sharedWorkspace];
        let reduced: objc::runtime::BOOL = msg_send![workspace, accessibilityDisplayShouldReduceMotion];
        reduced != objc::runtime::NO
    }
}

#[cfg(not(target_os = "macos"))]
fn system_reduced() -> bool {
    false
}
