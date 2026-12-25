//! Stamps the build with the commit it was made from, as `CHAT_COMMIT`, so the
//! install button can tell when the repository has moved past it. Empty when
//! built outside a Git checkout. On Windows, also embeds the app icon
//! (assets/AppIcon.ico) in chat.exe.
use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string()).filter(|s| !s.is_empty())
}

fn main() {
    // The hot-patch linker aggregates dependency objects into one archive.
    // Name GPUI's IOSurface framework explicitly for that link on macOS.
    if std::env::var_os("CARGO_FEATURE_HOT_RELOAD").is_some()
        && std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos")
    {
        println!("cargo:rustc-link-lib=framework=IOSurface");
    }

    let commit = git(&["rev-parse", "HEAD"]).unwrap_or_default();
    println!("cargo:rustc-env=CHAT_COMMIT={commit}");

    // Build again when HEAD moves: a checkout changes HEAD, a commit the
    // branch's ref (loose, or packed away). A path that doesn't exist would
    // rebuild every time, so only existing ones are watched.
    let mut watched = vec![git(&["rev-parse", "--git-path", "HEAD"]), git(&["rev-parse", "--git-path", "packed-refs"])];
    if let Some(branch) = git(&["symbolic-ref", "-q", "HEAD"]) {
        watched.push(git(&["rev-parse", "--git-path", &branch]));
    }
    for path in watched.into_iter().flatten() {
        if std::path::Path::new(&path).exists() {
            println!("cargo:rerun-if-changed={path}");
        }
    }

    println!("cargo:rerun-if-changed=assets/windows.rc");
    println!("cargo:rerun-if-changed=assets/AppIcon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile("assets/windows.rc", embed_resource::NONE)
            .manifest_optional()
            .expect("the Windows icon resource to compile");
    }
}
