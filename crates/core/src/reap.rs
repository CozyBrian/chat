//! Taking the app's processes down with it. Agents, the commands and servers
//! they start, language servers and terminal shells all hang off this process,
//! but none of them is told when it exits: most lead their own process group,
//! and anything an agent detached has been handed to launchd. So on the way out
//! the app stops everything it can trace back to itself.
#[cfg(unix)]
use std::process::{Command, Stdio};
use std::{
    collections::{HashMap, HashSet},
    sync::Mutex,
    time::{Duration, Instant},
};

/// How long a process gets to stop when asked, before it's killed.
const GRACE: Duration = Duration::from_millis(500);

/// Processes that are meant to outlive the app.
static SPARED: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// Leave `pid`, and whatever it starts, running when the app quits.
pub fn spare(pid: u32) {
    SPARED.lock().unwrap_or_else(|e| e.into_inner()).push(pid);
}

/// Stop everything this app started. Blocks until they're gone, for at most
/// [`GRACE`] and a moment.
pub fn all() {
    let spared = SPARED.lock().unwrap_or_else(|e| e.into_inner()).clone();
    sweep(std::process::id(), &spared);
}

/// Windows has no SIGHUP or SIGTERM to catch: closing the app runs [`all`]
/// through its quit handler, so there's nothing to set up.
#[cfg(not(unix))]
pub fn on_signals() {
}

/// Stop the same on a signal that would end the app, which otherwise dies
/// without a word to them, then let the signal do what it does.
#[cfg(unix)]
pub fn on_signals() {
    use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
    let Ok(mut signals) = signal_hook::iterator::Signals::new([SIGHUP, SIGINT, SIGTERM]) else { return };
    let _ = std::thread::Builder::new().name("reap".into()).spawn(move || {
        if let Some(signal) = signals.forever().next() {
            all();
            let _ = signal_hook::low_level::emulate_default_handler(signal);
        }
    });
}

/// Stop what `root` started, though not `root` itself: asked first, killed if
/// still there after [`GRACE`].
#[cfg(unix)]
fn sweep(root: u32, spared: &[u32]) {
    let Ok(out) = Command::new("ps").args(["-A", "-E", "-ww", "-o", "pid=,ppid=,command="]).stdin(Stdio::null()).stderr(Stdio::null()).output() else { return };
    let mut pids = started_by(&String::from_utf8_lossy(&out.stdout), root, spared);
    pids.retain(|p| *p != std::process::id());
    if pids.is_empty() {
        return;
    }
    for pid in &pids {
        signal(*pid, libc::SIGTERM);
    }
    let deadline = Instant::now() + GRACE;
    while Instant::now() < deadline {
        pids.retain(|p| running(*p));
        if pids.is_empty() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    for pid in &pids {
        signal(*pid, libc::SIGKILL);
    }
}

#[cfg(unix)]
fn signal(pid: u32, signal: libc::c_int) {
    // SAFETY: kill only takes numbers. Each pid was just read from the process
    // table, and is above 1, so this can't address a group or everything.
    unsafe {
        libc::kill(pid as libc::pid_t, signal);
    }
}

#[cfg(unix)]
fn running(pid: u32) -> bool {
    let mut status = 0;
    // SAFETY: both calls only take numbers and a pointer to a local.
    unsafe {
        // A child of ours that has exited stays in the table until it's
        // collected, and would look alive to kill. Collect it.
        match libc::waitpid(pid as libc::pid_t, &mut status, libc::WNOHANG) {
            0 => true,
            reaped if reaped > 0 => false,
            _ => libc::kill(pid as libc::pid_t, 0) == 0,
        }
    }
}

/// Every process as `pid ppid rss` lines, resident memory in kilobytes, as
/// `ps -A -o pid=,ppid=,rss=` prints it.
#[cfg(unix)]
pub fn memory_table() -> Option<String> {
    let out = Command::new("ps").args(["-A", "-o", "pid=,ppid=,rss="]).output().ok()?;
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Every process as `pid ppid rss` lines, as `ps` would print them: Windows'
/// working set stands for resident memory. Processes this user can't open
/// count as none.
#[cfg(windows)]
pub fn memory_table() -> Option<String> {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, INVALID_HANDLE_VALUE},
        System::{
            Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS},
            ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
            Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
        },
    };
    let resident = |pid: u32| -> u64 {
        // SAFETY: the handle is used only when OpenProcess returned one, and closed after.
        unsafe {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if process.is_null() {
                return 0;
            }
            let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
            let mut counters = PROCESS_MEMORY_COUNTERS { cb: size, ..Default::default() };
            let ok = K32GetProcessMemoryInfo(process, &mut counters, size) != 0;
            CloseHandle(process);
            if ok { counters.WorkingSetSize as u64 / 1024 } else { 0 }
        }
    };
    let mut table = String::new();
    // SAFETY: the snapshot is closed below; each entry is a local with its size set.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snapshot, &mut entry) != 0;
        while more {
            let (pid, parent) = (entry.th32ProcessID, entry.th32ParentProcessID);
            table.push_str(&format!("{pid} {parent} {}\n", resident(pid)));
            more = Process32NextW(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
    }
    Some(table)
}

/// Windows: everything descended from `root`, by the parent each process
/// names, ended at once. Windows has no polite stop to send a console
/// process, and an agent's environment can't be read from outside, so
/// what it detached from its own tree is out of reach here.
#[cfg(windows)]
fn sweep(root: u32, spared: &[u32]) {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE},
        System::{
            Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS},
            Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject},
        },
    };
    // When a process started, where Windows will say.
    let started = |pid: u32| -> Option<u64> {
        // SAFETY: the handle is used only when OpenProcess returned one, and closed after.
        unsafe {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if process.is_null() {
                return None;
            }
            let (mut created, mut exited, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
            let ok = GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) != 0;
            CloseHandle(process);
            ok.then(|| (created.dwHighDateTime as u64) << 32 | created.dwLowDateTime as u64)
        }
    };
    let mut entries = Vec::new();
    // SAFETY: the snapshot is closed below; each entry is a local with its size set.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return;
        }
        let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snapshot, &mut entry) != 0;
        while more {
            entries.push((entry.th32ProcessID, entry.th32ParentProcessID));
            more = Process32NextW(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
    }
    // A process keeps naming its parent after that parent exits, and Windows
    // soon gives the number to another process: perhaps this one, or one of
    // its children. A process older than the one it names isn't its child.
    let times: HashMap<u32, u64> = entries.iter().filter_map(|&(pid, _)| Some((pid, started(pid)?))).collect();
    let mut table = String::new();
    for (pid, parent) in entries {
        if let (Some(child), Some(parent_started)) = (times.get(&pid), times.get(&parent))
            && child < parent_started
        {
            continue;
        }
        table.push_str(&format!("{pid} {parent}\n"));
    }
    let mut pids = started_by(&table, root, spared);
    pids.retain(|p| *p != std::process::id());
    let mut ended = Vec::new();
    for pid in pids {
        // SAFETY: a handle is only used when OpenProcess returned one, and closed after.
        unsafe {
            let process = OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, 0, pid);
            if process.is_null() {
                continue;
            }
            if TerminateProcess(process, 1) != 0 {
                ended.push(process);
            } else {
                CloseHandle(process);
            }
        }
    }
    let deadline = Instant::now() + GRACE;
    for process in ended {
        let left = deadline.saturating_duration_since(Instant::now()).as_millis() as u32;
        // SAFETY: each handle was opened above and is closed once here.
        unsafe {
            WaitForSingleObject(process, left);
            CloseHandle(process);
        }
    }
}

/// From `ps -E -ww -o pid=,ppid=,command=` output, where each line ends with
/// the process's environment: everything descended from `root`, and whatever
/// carries one of its thread tags (see [`crate::agent::THREAD_ENV`]) along
/// with its descendants, which is how what an agent detached is still found.
/// macOS keeps the environment of its own binaries (`/bin/sh`, `sleep`) to
/// itself, so a detached one of those is only found through what it runs.
/// `spared` and theirs are left out.
fn started_by(table: &str, root: u32, spared: &[u32]) -> Vec<u32> {
    let tag = format!("{}={root}-", crate::agent::THREAD_ENV);
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut queue = Vec::new();
    for line in table.lines() {
        let mut words = line.split_whitespace();
        let (Some(pid), Some(parent)) = (words.next().and_then(|w| w.parse::<u32>().ok()), words.next().and_then(|w| w.parse::<u32>().ok())) else { continue };
        if pid <= 1 || pid == root {
            continue;
        }
        children.entry(parent).or_default().push(pid);
        // Its own tag is the last one: the environment follows the arguments.
        let tagged = words.filter(|w| w.starts_with(crate::agent::THREAD_ENV) && w[crate::agent::THREAD_ENV.len()..].starts_with('=')).last().is_some_and(|w| w.starts_with(&tag));
        if tagged {
            queue.push(pid);
        }
    }
    let mut order = children.get(&root).cloned().unwrap_or_default();
    order.append(&mut queue);
    let mut seen: HashSet<u32> = spared.iter().copied().collect();
    let mut found = Vec::new();
    let mut next = 0;
    while next < order.len() {
        let pid = order[next];
        next += 1;
        if !seen.insert(pid) {
            continue;
        }
        found.push(pid);
        order.extend(children.get(&pid).into_iter().flatten().copied());
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_this_process_memory() {
        let table = memory_table().unwrap();
        let me = std::process::id();
        let row = table.lines().map(|l| l.split_whitespace().filter_map(|f| f.parse::<u64>().ok()).collect::<Vec<_>>()).find(|f| f.first() == Some(&u64::from(me)));
        assert!(row.is_some_and(|f| f.len() == 3 && f[2] > 0), "{me} in {table}");
    }

    #[test]
    fn finds_descendants_and_detached_by_tag() {
        let table = "\
    1     0 /sbin/launchd
  100     1 /Applications/Chat.app/Contents/MacOS/chat HOME=/u
  200   100 npm exec claude-agent-acp CHAT_THREAD=100-7 HOME=/u
  210   200 claude CHAT_THREAD=100-7
  220   210 /bin/zsh -c pnpm dev CHAT_THREAD=100-7
  300     1 node vite --port 5173 PATH=/bin CHAT_THREAD=100-7 HOME=/u
  310   300 esbuild --service CHAT_THREAD=100-7
  400   100 /bin/zsh -l TERM=xterm-256color
  410   400 node server.js
  500   100 sh -c while kill -0 100; do sleep 0.2; done; open Chat.app
  510   500 sleep 0.2
  600     1 node other.js CHAT_THREAD=1100-7
  610     1 node theirs.js CHAT_THREAD=99-1
  700     1 /Applications/Safari.app/Contents/MacOS/Safari
";
        let mut found = started_by(table, 100, &[500]);
        found.sort();
        assert_eq!(found, [200, 210, 220, 300, 310, 400, 410]);
    }

    /// A process started inside a thread of another Chat carries that one's
    /// tag in what it was given, and its own after: only its own counts.
    #[test]
    fn reads_the_last_tag() {
        let table = "  300     1 node x CHAT_THREAD=100-7 CHAT_THREAD=200-1\n  301     1 node y CHAT_THREAD=200-1 CHAT_THREAD=100-7\n";
        assert_eq!(started_by(table, 100, &[]), [301]);
    }

    #[cfg(unix)]
    #[test]
    fn stops_a_tree_and_what_it_detached() {
        use std::os::unix::process::CommandExt;
        // A stand-in for the app: a shell with a child that ignores being
        // asked, one below that, and one handed to launchd that only its tag
        // gives away.
        let marker = format!("reap-test-{}", std::process::id());
        let script = format!(
            "(trap '' TERM; sleep 301 & wait) & \
             ({tag}=$$-1 nohup python3 -c 'import time; time.sleep(302) # {marker}' >/dev/null 2>&1 &) ; \
             sh -c 'sleep 303; : {marker}-spared' & echo $! ; \
             sleep 304 & wait",
            tag = crate::agent::THREAD_ENV
        );
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", &script]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
        cmd.process_group(0);
        let mut root = cmd.spawn().unwrap();
        let spared: u32 = {
            use std::io::BufRead;
            let mut line = String::new();
            std::io::BufReader::new(root.stdout.take().unwrap()).read_line(&mut line).unwrap();
            line.trim().parse().unwrap()
        };
        std::thread::sleep(Duration::from_millis(300));
        let sleeping = || {
            let out = Command::new("ps").args(["-A", "-ww", "-o", "pid=,ppid=,command="]).output().unwrap();
            let table = String::from_utf8_lossy(&out.stdout).into_owned();
            let mut under = started_by(&table, root.id(), &[]);
            under.extend(table.lines().filter(|l| l.contains(&marker) && !l.contains("spared")).filter_map(|l| l.split_whitespace().next()?.parse::<u32>().ok()));
            under
        };
        // Without Python the detached one never starts, and the rest still counts.
        let detached = usize::from(Command::new("python3").arg("--version").output().is_ok());
        assert_eq!(sleeping().len(), 5 + detached, "{:?}", sleeping());
        let started = Instant::now();
        sweep(root.id(), &[spared]);
        assert!(started.elapsed() < GRACE + Duration::from_secs(1));
        std::thread::sleep(Duration::from_millis(200));
        let left = sleeping();
        // Only the spared one and its sleep remain.
        assert!(left.contains(&spared) && left.len() == 2, "{left:?}");
        assert!(running(root.id()), "the root itself is left alone");
        let _ = Command::new("/bin/kill").args(["-KILL", "--", &format!("-{}", root.id())]).status();
        let _ = root.wait();
    }
}
