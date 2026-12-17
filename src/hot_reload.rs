//! Keep GPUI's view entities alive while the development linker patches their render code.

pub(crate) use chat_widgets::hot_render as render;

#[cfg(all(debug_assertions, feature = "hot-reload", target_os = "macos"))]
mod macos;

#[cfg(all(debug_assertions, feature = "hot-reload"))]
pub(crate) fn connect(cx: &mut gpui::App) {
    use dioxus_devtools::{DevserverMsg, subsecond};
    use futures::{StreamExt, channel::mpsc};

    let Some(addr) = dioxus_cli_config::devserver_raw_addr().filter(|addr| addr.ip().is_loopback()) else {
        return;
    };
    #[cfg(target_os = "macos")]
    let arena = match macos::FrameArena::new() {
        Ok(arena) => arena,
        Err(error) => {
            eprintln!("Chat could not enable hot reload: {error:#}");
            return;
        }
    };
    let (send, mut receive) = mpsc::unbounded();
    dioxus_devtools::connect_at(format!("ws://{addr}/_dioxus"), move |message| {
        if let DevserverMsg::HotReload(patch) = message
            && patch.for_pid == Some(std::process::id())
            && patch.for_build_id == Some(dioxus_cli_config::build_id())
            && let Some(table) = patch.jump_table
        {
            let _ = send.unbounded_send(table);
        }
    });
    println!("Chat hot reload started (PID {}).", std::process::id());

    cx.spawn(async move |cx| {
        while let Some(table) = receive.next().await {
            #[cfg(target_os = "macos")]
            let _patch_image = match arena.prepare_patch(&table.lib) {
                Ok(image) => image,
                Err(error) => {
                    eprintln!("Chat skipped a hot patch: {error:#}");
                    continue;
                }
            };
            // Apply on GPUI's main thread between frames. The local dev server
            // supplies jump tables for this exact build and process.
            match unsafe { subsecond::apply_patch(table) } {
                Ok(()) => {
                    println!("Chat applied a hot patch (PID {}).", std::process::id());
                    let _ = cx.update(|cx| cx.refresh_windows());
                }
                Err(error) => eprintln!("Chat could not apply the hot patch: {error:?}"),
            }
        }
    })
    .detach();
}
