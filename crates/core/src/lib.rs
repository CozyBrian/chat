//! The app's non-UI half: agents, threads and their storage, settings, git,
//! language servers. Its own crate so editing the interface doesn't recompile it.
pub mod agent;
pub mod canvas;
pub mod chatgpt;
pub mod console;
pub mod copy;
pub mod editors;
pub mod git;
pub mod git_watch;
pub mod graph;
pub mod icons;
pub mod local_socket;
pub mod lsp;
pub mod missions;
pub mod model;
pub mod mcp;
pub mod native_tools;
pub mod notify;
pub mod paths;
pub mod platform;
pub mod pasteboard;
pub mod project_icon;
pub mod project_search;
pub mod rank;
pub mod reap;
pub mod remote;
pub mod settings;
pub mod stats;
pub mod store;
pub mod task;
pub mod thread_tool;
pub mod trash;
pub mod worktree_tool;

/// Lifts the open-files limit from the 256 an app from the Dock starts with,
/// which a burst of git, language servers, terminals and agents runs past
/// ("Too many open files"). macOS refuses more than `OPEN_MAX` (10240) for one
/// process, whatever the hard limit says.
/// Windows has no such limit to lift.
#[cfg(not(unix))]
pub fn raise_open_files() {}

#[cfg(unix)]
pub fn raise_open_files() {
    const OPEN_MAX: libc::rlim_t = 10240;
    unsafe {
        let mut limit: libc::rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) != 0 {
            return;
        }
        let want = limit.rlim_max.min(OPEN_MAX);
        if limit.rlim_cur < want {
            limit.rlim_cur = want;
            libc::setrlimit(libc::RLIMIT_NOFILE, &limit);
        }
    }
}
