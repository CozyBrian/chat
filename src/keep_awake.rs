//! Keeping the Mac awake while a thread runs. Each window says what it needs
//! kept awake; while any has a thread running, the Mac doesn't go to sleep on
//! its own, and with the screen kept on too, the display doesn't dim or sleep
//! either. Closing the lid still sleeps the Mac.
use std::{collections::BTreeMap, sync::Mutex};

/// What a window with a thread running keeps awake, the lesser first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Keep {
    /// The Mac, though the display may dim and sleep (`caffeinate -i`).
    System,
    /// The display too, which keeps the Mac awake with it (`caffeinate -d`).
    Display,
}

/// What each window needs, by key, and the assertion held for them all.
struct Awake {
    owners: BTreeMap<u64, Keep>,
    held: Option<(Keep, u32)>,
}

static AWAKE: Mutex<Awake> = Mutex::new(Awake::new());

/// What `owner` (a window) needs kept awake: nothing while it has no thread
/// running. Cheap to call again with the same answer: the Mac is only asked
/// when what's needed across the windows changes.
pub fn hold(owner: u64, keep: Option<Keep>) {
    AWAKE.lock().unwrap_or_else(|e| e.into_inner()).set(owner, keep);
}

impl Awake {
    const fn new() -> Self {
        Self { owners: BTreeMap::new(), held: None }
    }

    fn set(&mut self, owner: u64, keep: Option<Keep>) {
        match keep {
            Some(keep) => self.owners.insert(owner, keep),
            None => self.owners.remove(&owner),
        };
        // The most any window needs.
        let wanted = self.owners.values().max().copied();
        if wanted == self.held.map(|(kept, _)| kept) {
            return;
        }
        // The new hold is taken before the old one goes, so there's no gap to sleep in.
        let old = self.held.take();
        self.held = wanted.and_then(|keep| platform::hold(keep).map(|id| (keep, id)));
        if let Some((_, id)) = old {
            platform::release(id);
        }
    }
}

/// The app's tests run threads by the hundred; they leave the Mac's sleep alone.
#[cfg(all(target_os = "macos", not(test)))]
mod platform {
    use super::Keep;
    use objc2_core_foundation::CFString;

    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOPMAssertionCreateWithName(kind: &CFString, level: u32, name: &CFString, id: *mut u32) -> i32;
        fn IOPMAssertionRelease(id: u32) -> i32;
    }

    /// `kIOPMAssertionLevelOn`.
    const ON: u32 = 255;

    /// A power assertion, as `caffeinate` takes. It's listed by
    /// `pmset -g assertions` under the name below, and goes with the app if
    /// it quits or crashes.
    pub fn hold(keep: Keep) -> Option<u32> {
        let kind = CFString::from_static_str(match keep {
            Keep::System => "PreventUserIdleSystemSleep",
            Keep::Display => "PreventUserIdleDisplaySleep",
        });
        let name = CFString::from_static_str("Chat is running a thread");
        let mut id = 0;
        // SAFETY: both strings live through the call, and `id` is ours to write.
        let status = unsafe { IOPMAssertionCreateWithName(&kind, ON, &name, &mut id) };
        (status == 0).then_some(id)
    }

    pub fn release(id: u32) {
        // SAFETY: `id` came from a successful create and is released once.
        unsafe { IOPMAssertionRelease(id) };
    }
}

#[cfg(any(not(target_os = "macos"), test))]
mod platform {
    pub fn hold(_: super::Keep) -> Option<u32> {
        Some(0)
    }

    pub fn release(_: u32) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn holds_the_most_any_window_needs_while_one_has_a_thread_running() {
        let mut awake = Awake::new();
        let kept = |awake: &Awake| awake.held.map(|(kept, _)| kept);
        awake.set(1, Some(Keep::System));
        awake.set(1, Some(Keep::System));
        assert_eq!(kept(&awake), Some(Keep::System));
        awake.set(2, Some(Keep::Display));
        assert_eq!(kept(&awake), Some(Keep::Display));
        awake.set(2, None);
        assert_eq!(kept(&awake), Some(Keep::System));
        awake.set(1, None);
        awake.set(1, None);
        assert_eq!(kept(&awake), None);
        assert!(awake.owners.is_empty());
    }
}
