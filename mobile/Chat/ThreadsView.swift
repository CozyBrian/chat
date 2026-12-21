import SwiftUI

/// A project's threads, grouped by day as on the Mac.
struct ThreadsView: View {
    @Environment(Store.self) private var store
    let project: ProjectInfo
    @State private var search = ""
    @State private var composing = false
    @Environment(\.dynamicTypeSize) private var typeSize
    /// On iPad: the open thread, shown beside the list rather than pushed.
    var selection: Binding<Int?>?

    var body: some View {
        let threads = (store.threads[project.key] ?? []).filter {
            search.isEmpty || $0.title.localizedCaseInsensitiveContains(search)
        }
        List {
            if let selection {
                // One plain run of rows, newest first. Each row chooses its thread
                // itself rather than through the list's selection, which on iPad
                // turns the row accent-blue with white text once the list has focus;
                // here a grey tile alone marks the open thread, as in Mail.
                ForEach(threads) { t in
                    Button { selection.wrappedValue = t.id } label: {
                        wideRow(t).frame(maxWidth: .infinity, alignment: .leading).contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .contextMenu { menu(t) }
                    .listRowBackground(
                        RoundedRectangle(cornerRadius: 16, style: .continuous)
                            .fill(selection.wrappedValue == t.id ? Theme.selection : .clear)
                            .padding(.horizontal, 8)
                    )
                    .accessibilityAddTraits(selection.wrappedValue == t.id ? .isSelected : [])
                }
            } else {
                ForEach(groups(threads), id: \.0) { day, items in
                    Section(day) {
                        ForEach(items) { t in
                            NavigationLink(value: t.id) { row(t) }.contextMenu { menu(t) }
                                .listRowBackground(Theme.card)
                        }
                    }
                }
            }
        }
        .modifier(ListLook(plain: selection != nil))
        .wellBackground()
        .overlay {
            if store.threads[project.key] == nil {
                ProgressView()
            } else if threads.isEmpty && search.isEmpty {
                ContentUnavailableView("No threads yet", systemImage: "bubble.left", description: Text("Start one with the pencil."))
            }
        }
        .searchable(text: $search, prompt: "Search threads")
        .navigationTitle(project.name)
        .modifier(Subtitle(text: selection == nil ? nil : summary))
        .navigationDestination(for: Int.self) { ThreadView(threadId: $0, projectKey: project.key) }
        .toolbar {
            ToolbarItem(placement: .topBarTrailing) {
                Button { composing = true } label: { Image(systemName: "square.and.pencil") }
                    .keyboardShortcut("n", modifiers: .command)
                    .accessibilityLabel("New thread")
                    .modifier(BarTint(on: selection != nil))
            }
        }
        .sheet(isPresented: $composing) {
            NewThreadSheet(project: project)
        }
        .onAppear { store.watch(project: project.key) }
    }

    /// Under the title on iPad, as Mail's "377 Unread".
    private var summary: String {
        let all = store.threads[project.key] ?? []
        let waiting = all.filter(\.waiting).count
        let running = all.filter { $0.state == "running" }.count
        let unread = all.filter(\.unread).count
        if waiting > 0 { return waiting == 1 ? "1 needs you" : "\(waiting) need you" }
        if running > 0 { return "\(running) working" }
        if unread > 0 { return "\(unread) unread" }
        return all.count == 1 ? "1 thread" : "\(all.count) threads"
    }

    /// iPad: the title, and under it what the thread is doing when that's worth saying.
    private func wideRow(_ t: ThreadInfo) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 10) {
            StateMark(state: t.state, unread: t.unread)
                .frame(width: 12)
                .alignmentGuide(.firstTextBaseline) { $0[VerticalAlignment.center] + 5 }
            VStack(alignment: .leading, spacing: 3) {
                Text(t.title).font(.headline).fontWeight(t.unread || t.waiting ? .semibold : .regular)
                    .lineLimit(typeSize.isAccessibilitySize ? 4 : 2)
                status(t).font(.subheadline).lineLimit(typeSize.isAccessibilitySize ? 2 : 1)
            }
        }
        .padding(.vertical, 4)
    }

    /// What a row offers on a long press or a secondary click; stopping is in
    /// the thread itself too.
    @ViewBuilder
    private func menu(_ t: ThreadInfo) -> some View {
        Button { UIPasteboard.general.string = t.title } label: { Label("Copy Title", systemImage: "doc.on.doc") }
        if t.state == "running" || t.state == "waiting" {
            Button(role: .destructive) { store.stop(t.id) } label: { Label("Stop", systemImage: "stop.fill") }
        }
    }

    @ViewBuilder
    private func status(_ t: ThreadInfo) -> some View {
        if t.waiting {
            Text("Needs you").foregroundStyle(Theme.amber)
        } else if t.state == "failed" {
            Text(t.problem.map { "Failed · \($0)" } ?? "Failed").foregroundStyle(Theme.red)
        }
        // Working and unread already show in the mark beside the title.
    }

    private func row(_ t: ThreadInfo) -> some View {
        HStack(spacing: 12) {
            StateMark(state: t.state, unread: t.unread).frame(width: 14)
            VStack(alignment: .leading, spacing: 1) {
                Text(t.title).lineLimit(1)
                if t.state == "failed" {
                    Text(t.problem.map { "Failed · \($0)" } ?? "Failed")
                        .font(.caption).foregroundStyle(Theme.red).lineLimit(1)
                }
            }
            Spacer()
            if t.waiting {
                Pill(text: "Needs you", fg: Theme.amber, bg: Theme.amberTint)
            }
        }
    }

    private func groups(_ threads: [ThreadInfo]) -> [(String, [ThreadInfo])] {
        let calendar = Calendar.current
        var out: [(String, [ThreadInfo])] = []
        for t in threads {
            let date = t.activeAt.map { Date(timeIntervalSince1970: TimeInterval($0) / 1000) }
            let day: String
            if let date, calendar.isDateInToday(date) { day = "Today" }
            else if let date, calendar.isDateInYesterday(date) { day = "Yesterday" }
            else { day = "Older" }
            if out.last?.0 == day { out[out.count - 1].1.append(t) } else { out.append((day, [t])) }
        }
        return out
    }
}

/// A new thread's first message.
struct NewThreadSheet: View {
    @Environment(Store.self) private var store
    @Environment(\.dismiss) private var dismiss
    let project: ProjectInfo
    @State private var draft = ComposerDraft()

    var body: some View {
        let key = Store.composerKey(newIn: project.key)
        let empty = draft.isBlank && !store.hasAttachments(key)
        let submit = {
            guard !empty && !store.attachmentsSending(key) else { return }
            store.newThread(in: project.key, text: draft.text, placed: draft.placed)
            dismiss()
        }
        NavigationStack {
            VStack(alignment: .leading, spacing: 8) {
                ComposerField(key: key, placeholder: "Ask for a change, or how something works…",
                              draft: $draft, lines: 4...12, focusOnAppear: true, send: submit)
                AttachButton(key: key).padding(.leading, -6)
            }
                .padding()
                .frame(maxHeight: .infinity, alignment: .top)
                .attachmentDrop(key)
                .navigationTitle("New thread in \(project.name)")
                .navigationBarTitleDisplayMode(.inline)
                .toolbar {
                    ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } }
                    ToolbarItem(placement: .confirmationAction) {
                        Button("Send", action: submit)
                        .disabled(empty || store.attachmentsSending(key))
                    }
                }
        }
        .presentationDetents([.medium, .large])
    }
}


/// Cards on iPhone; on iPad a plain list, as the middle column of Mail.
private struct ListLook: ViewModifier {
    let plain: Bool

    func body(content: Content) -> some View {
        if plain {
            content.listStyle(.plain).toolbarTitleDisplayMode(.inlineLarge)
        } else {
            content.listStyle(.insetGrouped)
        }
    }
}

/// A line under the navigation title, where the system has one.
struct Subtitle: ViewModifier {
    let text: String?

    func body(content: Content) -> some View {
        if #available(iOS 26.0, *), let text {
            content.navigationSubtitle(text)
        } else {
            content
        }
    }
}

/// `barTint`, only in the iPad's columns.
private struct BarTint: ViewModifier {
    let on: Bool

    func body(content: Content) -> some View {
        if on { content.barTint() } else { content }
    }
}
