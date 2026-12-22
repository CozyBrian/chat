//! Windows: a hidden console for the programs Chat starts.
//!
//! Release builds are GUI apps (`windows_subsystem = "windows"` in main.rs), so
//! no terminal window opens next to Chat. But a GUI process has no console, and
//! then every console program it starts (git, npx and the agents, language
//! servers, shells) opens a window of its own. Giving Chat one console that is
//! never shown fixes that in one place: children inherit it instead.

/// Attach a hidden console when the process has none. Does nothing elsewhere,
/// or when Chat was started from a terminal and already has one.
pub fn hide() {
    #[cfg(windows)]
    imp::hide();
}

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::System::Console::{AllocConsole, GetConsoleWindow};
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    use windows_sys::Win32::UI::WindowsAndMessaging::{SW_HIDE, ShowWindow};

    #[repr(C)]
    struct AllocConsoleOptions {
        mode: i32,
        use_show_window: i32,
        show_window: u16,
    }
    const ALLOC_CONSOLE_MODE_NO_WINDOW: i32 = 2;
    type AllocConsoleWithOptions = unsafe extern "system" fn(*const AllocConsoleOptions, *mut i32) -> i32;

    pub fn hide() {
        unsafe {
            if !GetConsoleWindow().is_null() {
                return;
            }
            // Windows 11 24H2 and later make a console with no window at all.
            let kernel32: Vec<u16> = "kernel32.dll\0".encode_utf16().collect();
            let module = GetModuleHandleW(kernel32.as_ptr());
            if !module.is_null()
                && let Some(f) = GetProcAddress(module, c"AllocConsoleWithOptions".as_ptr().cast())
            {
                let alloc: AllocConsoleWithOptions = std::mem::transmute(f);
                let options = AllocConsoleOptions { mode: ALLOC_CONSOLE_MODE_NO_WINDOW, use_show_window: 0, show_window: 0 };
                let mut result = 0;
                if alloc(&options, &mut result) >= 0 {
                    return;
                }
            }
            // Older Windows: make one and hide it straight away.
            if AllocConsole() != 0 {
                let window = GetConsoleWindow();
                if !window.is_null() {
                    ShowWindow(window, SW_HIDE);
                }
            }
        }
    }
}
