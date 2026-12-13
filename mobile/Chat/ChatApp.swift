import SwiftUI

@main
struct ChatApp: App {
    @State private var store = Store()
    @Environment(\.scenePhase) private var scenePhase

    var body: some Scene {
        WindowGroup {
            RootView()
                .environment(store)
                .tint(Theme.blue)
                .onOpenURL { url in
                    // A pairing link, from the Camera app: the first Mac or another one.
                    if case .pairing = store.phase { return }
                    _ = store.pair(url.absoluteString)
                }
        }
        .onChange(of: scenePhase) { _, phase in
            if phase == .active { store.resume() }
        }
    }
}

struct RootView: View {
    @Environment(Store.self) private var store
    @Environment(\.horizontalSizeClass) private var sizeClass

    var body: some View {
        switch store.phase {
        case .unpaired:
            PairView()
        case .pairing(let mac, let code, let expected):
            PairingCodeView(mac: mac, code: code, expected: expected)
        case .rejected(let reason) where store.mac == nil:
            PairView(problem: reason)
        default:
            // iPad (and wide windows on it): projects, threads and the thread side by side.
            // Narrow (iPhone, Slide Over, a thin Split View): one screen at a time.
            // Each reopens what the other had open, so resizing a window keeps your place.
            if sizeClass == .regular {
                SplitRoot()
            } else {
                StackRoot()
            }
        }
    }
}

/// One screen at a time: projects, then a project's threads, then a thread.
private struct StackRoot: View {
    @Environment(Store.self) private var store
    @State private var path = NavigationPath()

    var body: some View {
        NavigationStack(path: $path) {
            ProjectsView()
        }
        .onAppear {
            reopen(store.viewingProject, store.viewingThread)
            debugOpen()
        }
        // Another Mac: start at its projects.
        .onChange(of: store.mac?.id) { path = NavigationPath() }
        .onChange(of: store.projects) { debugOpen() }
    }

    /// For checking screens without tapping: open a project, and a thread in it.
    private func debugOpen() {
        #if DEBUG
        if let (key, thread) = debugTarget(store.projects) { reopen(key, thread) }
        #endif
    }

    private func reopen(_ key: String?, _ thread: Int?) {
        guard path.isEmpty, let key, let project = store.projects.first(where: { $0.key == key }) else { return }
        path.append(project)
        if let thread { path.append(thread) }
    }
}

/// iPad: the projects in the sidebar, the chosen one's threads beside them, the thread filling the rest.
private struct SplitRoot: View {
    @Environment(Store.self) private var store
    // Kept with the window, so it reopens where it was left.
    @SceneStorage("split.mac") private var savedMac: String?
    @SceneStorage("split.project") private var projectKey: String?
    @SceneStorage("split.thread") private var threadId: Int?
    /// The lists show to begin with, and stay until the person puts them away
    /// (the sidebar button, the edge swipe, the thread's full-screen button):
    /// opening a thread never hides them by itself.
    @State private var columns = NavigationSplitViewVisibility.all

    private var project: ProjectInfo? { store.projects.first { $0.key == projectKey } }

    var body: some View {
        NavigationSplitView(columnVisibility: $columns) {
            ProjectsView(selection: $projectKey)
                .navigationSplitViewColumnWidth(min: 260, ideal: 300, max: 360)
        } content: {
            Group {
                if let project {
                    ThreadsView(project: project, selection: $threadId).id(project.key)
                } else {
                    ContentUnavailableView("No project", systemImage: "folder", description: Text("Choose one from the list."))
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                        .background(Theme.well)
                }
            }
            // A hairline where the list meets the thread, a shade lighter.
            .overlay(alignment: .trailing) {
                Rectangle().fill(Theme.border).frame(width: 1).ignoresSafeArea()
            }
            .navigationSplitViewColumnWidth(min: 280, ideal: 340, max: 420)
        } detail: {
            if let threadId, let projectKey {
                ThreadView(threadId: threadId, projectKey: projectKey, expanded: Binding(
                    get: { columns == .detailOnly },
                    set: { columns = $0 ? .detailOnly : .all }
                ))
                .id(threadId)
            } else {
                ContentUnavailableView("No thread", systemImage: "bubble.left.and.bubble.right",
                                       description: Text(project == nil ? "Choose a project, then a thread." : "Choose a thread, or start one with the pencil."))
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .background(Theme.background)
            }
        }
        .onAppear {
            if let open = store.viewingProject {
                // Coming from the narrow layout: what it had open.
                projectKey = open
                threadId = store.viewingThread
            } else if savedMac != store.mac?.id {
                // What was left open belonged to another Mac.
                projectKey = nil
                threadId = nil
            }
            savedMac = store.mac?.id
            debugOpen()
            if threadId == nil { store.watch(project: projectKey) }
        }
        .onChange(of: projectKey) { old, new in
            // Another project: its threads, none open yet.
            if old != nil { threadId = nil }
            store.watch(project: new)
        }
        .onChange(of: threadId) { _, new in
            if new == nil { store.watch(project: projectKey) }
        }
        // Another Mac: start at its projects.
        .onChange(of: store.mac?.id) { _, mac in
            projectKey = nil
            threadId = nil
            savedMac = mac
            columns = .all
        }
        .onChange(of: store.projects) { debugOpen() }
    }

    private func debugOpen() {
        #if DEBUG
        if projectKey == nil, let (key, thread) = debugTarget(store.projects) {
            projectKey = key
            threadId = thread
        }
        #endif
    }
}

#if DEBUG
/// `CHAT_OPEN_PROJECT` (key or name) and `CHAT_OPEN_THREAD`, once the project has arrived.
private func debugTarget(_ projects: [ProjectInfo]) -> (String, Int?)? {
    let env = ProcessInfo.processInfo.environment
    guard let key = env["CHAT_OPEN_PROJECT"],
          let project = projects.first(where: { $0.key == key || $0.name == key }) else { return nil }
    return (project.key, env["CHAT_OPEN_THREAD"].flatMap(Int.init))
}
#endif
