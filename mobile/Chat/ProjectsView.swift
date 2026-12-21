import SwiftUI

/// Home: the Mac's projects, anything waiting on you first.
struct ProjectsView: View {
    @Environment(Store.self) private var store
    @State private var confirmRemove = false
    @State private var adding = false
    /// In the iPad sidebar: the chosen project, shown beside the list rather than pushed.
    var selection: Binding<String?>?

    var body: some View {
        Group {
            switch store.phase {
            case .unreachable(let reason):
                Unreachable(reason: reason)
            case .rejected(let reason):
                Rejected(reason: reason)
            case .connecting where store.projects.isEmpty:
                ProgressView("Connecting…").frame(maxWidth: .infinity, maxHeight: .infinity)
            default:
                list
            }
        }
        // The list's own grouped background, behind the other states too.
        .background(selection == nil ? Theme.well : Theme.sidebar)
        // The sidebar says whose projects these are in its Mac menu; no title beside it.
        .navigationTitle(selection == nil ? "Projects" : "")
        .navigationDestination(for: ProjectInfo.self) { ThreadsView(project: $0) }
        .toolbar {
            ToolbarItem(placement: .topBarLeading) { macSwitcher }
            // The sidebar is narrow: there, removing sits in the Mac's own menu.
            if selection == nil {
                ToolbarItem(placement: .topBarTrailing) {
                    Menu {
                        Button("Remove this Mac…", role: .destructive) { confirmRemove = true }
                    } label: {
                        Image(systemName: "ellipsis.circle")
                    }
                }
            }
        }
        .navigationBarTitleDisplayMode(selection == nil ? .automatic : .inline)
        .confirmationDialog("Remove \(store.mac?.name ?? "this Mac")?", isPresented: $confirmRemove, titleVisibility: .visible) {
            Button("Remove", role: .destructive) { if let mac = store.mac { store.remove(mac) } }
        } message: {
            Text("To use it again you'll scan a new code. Remove this phone on the Mac too.")
        }
        .sheet(isPresented: $adding) { PairView(adding: true) }
        .alert("Couldn't add the Mac", isPresented: Binding(
            get: { store.pairingProblem != nil },
            set: { if !$0 { store.pairingProblem = nil } }
        )) {
            Button("OK", role: .cancel) {}
        } message: {
            Text(store.pairingProblem ?? "")
        }
        // In the sidebar the threads beside it are what's watched.
        .onAppear { if selection == nil { store.watch(project: nil) } }
    }

    /// The projects, chats aside, as the Mac's rail shows them: its order,
    /// the ones folded away at its foot last.
    private var railProjects: [ProjectInfo] {
        let projects = store.projects.filter { $0.key != "chats" }
        return projects.filter { $0.folded != true } + projects.filter { $0.folded == true }
    }

    /// Drag a project to a new place, on the Mac too.
    private func move(_ projects: [ProjectInfo], from source: IndexSet, to offset: Int) {
        guard let from = source.first, source.count == 1 else { return }
        store.moveProject(projects[from].key, before: offset < projects.count ? projects[offset].key : nil)
    }

    /// The current Mac; tap to switch to another or add one.
    private var macSwitcher: some View {
        Menu {
            ForEach(store.macs) { mac in
                Button { store.switchTo(mac) } label: {
                    if mac.id == store.mac?.id {
                        Label(mac.name, systemImage: "checkmark")
                    } else {
                        Text(mac.name)
                    }
                }
            }
            Divider()
            Button { adding = true } label: { Label("Add Mac…", systemImage: "plus") }
            if selection != nil {
                Button(role: .destructive) { confirmRemove = true } label: { Label("Remove this Mac…", systemImage: "trash") }
            }
        } label: {
            HStack(spacing: 4) {
                macLabel
                Image(systemName: "chevron.down").font(.caption2.weight(.semibold)).foregroundStyle(Theme.quiet)
            }
        }
    }

    private var macLabel: some View {
        HStack(spacing: 6) {
            Circle()
                .fill(store.phase == .connected ? Theme.green : Theme.quiet)
                .frame(width: 7, height: 7)
            Text(store.mac?.name ?? "Mac").font(.footnote).foregroundStyle(Theme.muted).lineLimit(1)
            if store.phase == .connected {
                Pill(text: store.direct ? "Direct" : "Relayed",
                     fg: store.direct ? Theme.green : Theme.amber,
                     bg: store.direct ? Theme.greenTint : Theme.amberTint)
            }
        }
        .fixedSize()
    }

    @ViewBuilder
    private var list: some View {
        if let selection { sidebar(selection) } else { cards }
    }

    /// iPad: a sidebar as Mail's, one line a project, its count at the end. What
    /// needs you isn't listed twice: its count stands out instead.
    private func sidebar(_ selection: Binding<String?>) -> some View {
        let chats = store.projects.first { $0.key == "chats" }
        let projects = railProjects
        // Rows choose their project themselves rather than through the list's
        // selection, which turns the row accent-blue once the sidebar has focus;
        // a grey tile alone marks the open project, as in the threads beside it.
        return List {
            if let chats {
                Section { sidebarRow(chats, selection) }
            }
            if !projects.isEmpty {
                Section("Projects") {
                    ForEach(projects) { sidebarRow($0, selection) }
                        .onMove { move(projects, from: $0, to: $1) }
                }
            }
        }
        .listStyle(.sidebar)
        .scrollContentBackground(.hidden)
        .refreshable { store.watch(project: selection.wrappedValue) }
    }

    private func sidebarRow(_ p: ProjectInfo, _ selection: Binding<String?>) -> some View {
        let chosen = selection.wrappedValue == p.key
        return Button { selection.wrappedValue = p.key } label: {
            sidebarLabel(p).frame(maxWidth: .infinity, alignment: .leading).contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .listRowBackground(
            RoundedRectangle(cornerRadius: 16, style: .continuous)
                .fill(chosen ? Theme.sidebarSelection : .clear)
                .padding(.horizontal, 8)
        )
        .accessibilityAddTraits(chosen ? .isSelected : [])
        .accessibilityHint(p.waiting > 0 ? "Needs you" : "")
    }

    private func sidebarLabel(_ p: ProjectInfo) -> some View {
        HStack(spacing: 10) {
            // The same tiles as the phone's list and the Mac's rail.
            if p.key == "chats" {
                ChatsTile()
            } else {
                ProjectTile(project: p)
            }
            Text(p.name).lineLimit(1)
            Spacer(minLength: 4)
            if p.waiting > 0 {
                badge(p.waiting, Theme.orange)
            } else if p.running > 0 {
                ProgressView().controlSize(.mini)
            } else if p.unread > 0 {
                Text("\(p.unread)").font(.subheadline).foregroundStyle(.secondary).monospacedDigit()
            }
        }
    }

    /// iPhone: grouped cards, anything waiting on you first.
    private var cards: some View {
        let chats = store.projects.first { $0.key == "chats" }
        let projects = railProjects
        let waiting = (chats.map { [$0] } ?? []).filter { $0.waiting > 0 } + projects.filter { $0.waiting > 0 }
        return List {
            if !waiting.isEmpty {
                Section("Needs you") {
                    ForEach(waiting) { row($0, needs: true) }
                }
            }
            // Chats aren't a project: they get their own place, above the folders.
            if let chats {
                Section {
                    row(chats, needs: false)
                }
            }
            if !projects.isEmpty {
                Section("Projects") {
                    ForEach(projects) { row($0, needs: false) }
                        .onMove { move(projects, from: $0, to: $1) }
                }
            }
        }
        .listStyle(.insetGrouped)
        .wellBackground()
        .refreshable { store.watch(project: nil) }
    }

    private func row(_ p: ProjectInfo, needs: Bool) -> some View {
        NavigationLink(value: p) {
            HStack(spacing: 12) {
                if p.key == "chats" {
                    ChatsTile()
                } else {
                    ProjectTile(project: p)
                }
                VStack(alignment: .leading, spacing: 1) {
                    Text(p.name).lineLimit(1)
                    Text(subtitle(p, needs: needs))
                        .font(.caption)
                        .foregroundStyle(needs ? Theme.amber : Theme.muted)
                        .lineLimit(1)
                }
                Spacer()
                if p.waiting > 0 {
                    badge(p.waiting, Theme.orange)
                } else if p.running > 0 {
                    ProgressView().controlSize(.mini).tint(Theme.orange)
                } else if p.unread > 0 {
                    badge(p.unread, Theme.blue)
                }
            }
        }
        .listRowBackground(Theme.card)
    }

    private func subtitle(_ p: ProjectInfo, needs: Bool) -> String {
        if needs { return p.waiting == 1 ? "A thread needs you" : "\(p.waiting) threads need you" }
        // The spinner says it's working; the line says on what.
        if p.running > 0, let latest = p.latest { return latest }
        if let at = p.activeAt { return relative(at).capitalized }
        return "No threads yet"
    }

    private func badge(_ n: Int, _ color: Color) -> some View {
        Text("\(n)")
            .font(.caption2.weight(.semibold))
            .foregroundStyle(.white)
            .frame(minWidth: 18, minHeight: 18)
            .padding(.horizontal, 3)
            .background(color, in: Capsule())
    }
}

/// The Mac can't be reached; retrying meanwhile.
struct Unreachable: View {
    @Environment(Store.self) private var store
    let reason: String

    var body: some View {
        VStack(spacing: 0) {
            Spacer()
            Image(systemName: "laptopcomputer.slash")
                .font(.system(size: 28))
                .foregroundStyle(Theme.muted)
                .frame(width: 64, height: 64)
                .background(Theme.panel, in: RoundedRectangle(cornerRadius: 18))
                .overlay(RoundedRectangle(cornerRadius: 18).stroke(Theme.border))
                .padding(.bottom, 18)
            Text("Can't reach your Mac").font(.title3.bold()).padding(.bottom, 6)
            Text("\(reason) Keep the Mac awake and Chat open, with remote access on.")
                .font(.subheadline)
                .foregroundStyle(Theme.muted)
                .multilineTextAlignment(.center)
                .padding(.bottom, 18)
            Button { store.resume() } label: {
                Text("Try again").frame(maxWidth: .infinity)
            }
            .buttonStyle(.borderedProminent)
            .controlSize(.large)
            if let last = store.lastConnected {
                Text("Last connected \(last.formatted(.relative(presentation: .named)))")
                    .font(.caption2)
                    .foregroundStyle(Theme.quiet)
                    .padding(.top, 12)
            }
            Spacer()
            Spacer()
        }
        .padding(.horizontal, 34)
        .frame(maxWidth: 440)
        .frame(maxWidth: .infinity)
    }
}

/// The Mac turned this phone away.
struct Rejected: View {
    @Environment(Store.self) private var store
    let reason: String

    var body: some View {
        VStack(spacing: 14) {
            Spacer()
            Image(systemName: "hand.raised").font(.system(size: 32)).foregroundStyle(Theme.red)
            Text("Not allowed in").font(.title3.bold())
            Text(reason).font(.subheadline).foregroundStyle(Theme.muted).multilineTextAlignment(.center)
            Text("Scan a new code from it to pair again, or remove it here.")
                .font(.footnote).foregroundStyle(Theme.quiet).multilineTextAlignment(.center)
            Button("Remove this Mac", role: .destructive) { if let mac = store.mac { store.remove(mac) } }
                .buttonStyle(.bordered)
            Spacer()
            Spacer()
        }
        .padding(.horizontal, 34)
        .frame(maxWidth: 440)
        .frame(maxWidth: .infinity)
    }
}
