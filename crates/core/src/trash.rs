//! Moving files to the Trash, so a discard that drops a file Git never kept
//! can still be taken back from Finder.
use std::path::Path;

#[cfg(all(target_os = "macos", not(test)))]
#[allow(unexpected_cfgs)] // objc's macros test cfgs of their own.
pub fn trash(file: &Path) -> Result<(), String> {
    use cocoa::base::{id, nil};
    use cocoa::foundation::{NSAutoreleasePool, NSString};
    use objc::runtime::{BOOL, NO};
    use objc::{class, msg_send, sel, sel_impl};

    let text = file.to_str().ok_or("The path isn't valid UTF-8.")?;
    // SAFETY: autoreleased objects, all used inside this pool; NSFileManager's
    // shared instance is safe to use off the main thread.
    unsafe {
        let pool = NSAutoreleasePool::new(nil);
        let path = NSString::alloc(nil).init_str(text).autorelease();
        let url: id = msg_send![class!(NSURL), fileURLWithPath: path];
        let manager: id = msg_send![class!(NSFileManager), defaultManager];
        let mut error: id = nil;
        let ok: BOOL = msg_send![manager, trashItemAtURL: url resultingItemURL: nil error: &mut error];
        let result = if ok == NO {
            let reason = if error == nil {
                "unknown error".to_owned()
            } else {
                let description: id = msg_send![error, localizedDescription];
                std::ffi::CStr::from_ptr(description.UTF8String()).to_string_lossy().into_owned()
            };
            Err(reason)
        } else {
            Ok(())
        };
        pool.drain();
        result
    }
}

/// Windows: to the Recycle Bin, where it can be restored from.
#[cfg(all(windows, not(test)))]
pub fn trash(file: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::{FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING, SHFILEOPSTRUCTW, SHFileOperationW};
    // The shell wants a full path, ended by two nulls (it takes a list).
    let full = std::path::absolute(file).map_err(|e| e.to_string())?;
    let mut from: Vec<u16> = full.as_os_str().encode_wide().collect();
    from.extend([0, 0]);
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: from.as_ptr(),
        // Without asking, a file the Recycle Bin can't take (too big, or on a
        // drive without one) is deleted for good. With the nuke warning the
        // shell asks first, and saying no cancels.
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT | FOF_WANTNUKEWARNING) as u16,
        ..Default::default()
    };
    // SAFETY: `from` outlives the call and is double-null-terminated; every
    // other field is zeroed or a flag.
    let code = unsafe { SHFileOperationW(&mut op) };
    if code != 0 {
        Err(format!("couldn't move it to the Recycle Bin (error {code:#x})"))
    } else if op.fAnyOperationsAborted != 0 {
        Err("moving it to the Recycle Bin was cancelled".into())
    } else {
        Ok(())
    }
}

/// Tests, and other platforms, delete outright.
#[cfg(any(all(not(target_os = "macos"), not(windows)), test))]
pub fn trash(file: &Path) -> Result<(), String> {
    let result = if file.is_dir() && !file.is_symlink() { std::fs::remove_dir_all(file) } else { std::fs::remove_file(file) };
    result.map_err(|e| e.to_string())
}
