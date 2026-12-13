import PhotosUI
import SwiftUI
import UIKit
import UniformTypeIdentifiers

/// A picture or file going with the next message. It's sent to the Mac as soon
/// as it's chosen, so the message itself only names it.
struct Attachment: Identifiable {
    enum State: Equatable {
        case sending(Double?)
        /// On the Mac, known there by this token for as long as the connection lasts.
        case sent(String)
        case failed(String)
    }

    let id = UUID()
    let name: String
    /// The phone's own copy, in the temporary folder.
    let file: URL
    let preview: UIImage?
    var state: State = .sending(nil)
}

// MARK: Sending

extension Store {
    /// Where a composer's attachments are kept: a thread's reply, or a project's new thread.
    static func composerKey(thread: Int) -> String { "thread:\(thread)" }
    static func composerKey(newIn project: String) -> String { "new:\(project)" }

    /// Add a file (the phone's own copy) to a composer and start sending it.
    func attach(_ file: URL, name: String, to key: String) {
        let preview = UIImage(contentsOfFile: file.path)?.preparingThumbnail(of: CGSize(width: 160, height: 160))
        let item = Attachment(name: name, file: file, preview: preview)
        attachments[key, default: []].append(item)
        upload(item.id, in: key)
    }

    func removeAttachment(_ id: UUID, from key: String) {
        if let transfer = uploading.removeValue(forKey: id) { bridge.cancelFetch(transfer) }
        if let gone = attachments[key]?.first(where: { $0.id == id }) {
            try? FileManager.default.removeItem(at: gone.file.deletingLastPathComponent())
        }
        attachments[key]?.removeAll { $0.id == id }
    }

    /// Send it again: it failed, or the Mac forgot it with the old connection.
    func upload(_ id: UUID, in key: String) {
        guard let item = attachments[key]?.first(where: { $0.id == id }) else { return }
        if let transfer = uploading.removeValue(forKey: id) { bridge.cancelFetch(transfer) }
        let set: (Attachment.State) -> Void = { [weak self] state in
            guard let i = self?.attachments[key]?.firstIndex(where: { $0.id == id }) else { return }
            self?.attachments[key]?[i].state = state
        }
        set(.sending(nil))
        guard phase == .connected else {
            set(.failed("Not connected to the Mac."))
            return
        }
        uploading[id] = bridge.upload(file: item.file, name: item.name) { [weak self] event in
            switch event {
            case .progress(let sent, let total):
                set(.sending(total > 0 ? Double(sent) / Double(total) : nil))
            case .done(let reply):
                self?.uploading[id] = nil
                let token = (try? JSONSerialization.jsonObject(with: Data(reply.utf8)) as? [String: Any])?["ref"] as? String
                set(token.map { .sent($0) } ?? .failed("The Mac didn't take the file."))
            case .failed(let reason):
                self?.uploading[id] = nil
                set(.failed(reason))
            }
        }
    }

    /// The Mac knows uploads by connection: after reconnecting, send them again.
    func resendAttachments() {
        for (key, items) in attachments {
            for item in items { upload(item.id, in: key) }
        }
    }

    /// Whether a composer's attachments are still on their way.
    func attachmentsSending(_ key: String) -> Bool {
        attachments[key, default: []].contains { if case .sending = $0.state { true } else { false } }
    }

    func hasAttachments(_ key: String) -> Bool {
        attachments[key, default: []].contains { if case .sent = $0.state { true } else { false } }
    }

    /// What a message names of its composer's attachments, which are cleared:
    /// the ones the Mac has. Ones that failed stay, to try again or remove.
    func takeAttachments(_ key: String) -> [[String: String]] {
        var files: [[String: String]] = []
        for item in attachments[key, default: []] {
            guard case .sent(let token) = item.state else { continue }
            files.append(["ref": token, "name": item.name])
            removeAttachment(item.id, from: key)
        }
        return files
    }
}

// MARK: Getting files ready

/// Turning what's picked, dropped or pasted into a file to send.
enum AttachmentFiles {
    /// Pictures the agent takes as they are, at most this big; others are redrawn as JPEG.
    private static let keepUpTo = 3_500_000
    private static let longestSide: CGFloat = 2048

    /// A fresh folder of its own for one file, so names never clash.
    private static func folder() throws -> URL {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("attachments", isDirectory: true)
            .appendingPathComponent(UUID().uuidString, isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir
    }

    /// Copy `source` in as `name`, then make a picture one the agent can take.
    static func copy(_ source: URL, name: String) throws -> (URL, String) {
        let dest = try folder().appendingPathComponent(name)
        try FileManager.default.copyItem(at: source, to: dest)
        return prepared(dest)
    }

    /// Keep `data` as `name`, then make a picture one the agent can take.
    static func write(_ data: Data, name: String) throws -> (URL, String) {
        let dest = try folder().appendingPathComponent(name)
        try data.write(to: dest)
        return prepared(dest)
    }

    /// A picture in a kind the agent doesn't take (HEIC, say), or too big for
    /// it, redrawn as a JPEG of a sensible size. GIFs stay, for their motion.
    private static func prepared(_ file: URL) -> (URL, String) {
        let name = file.lastPathComponent
        let ext = file.pathExtension.lowercased()
        guard let type = UTType(filenameExtension: ext), type.conforms(to: .image), ext != "gif" else { return (file, name) }
        let size = (try? file.resourceValues(forKeys: [.fileSizeKey]).fileSize) ?? 0
        let image = UIImage(contentsOfFile: file.path)
        let small = image.map { max($0.size.width * $0.scale, $0.size.height * $0.scale) <= longestSide } ?? true
        if ["png", "jpg", "jpeg", "webp"].contains(ext), size <= keepUpTo, small { return (file, name) }
        guard let image, let jpeg = scaled(image).jpegData(compressionQuality: 0.85) else { return (file, name) }
        let renamed = (name as NSString).deletingPathExtension + ".jpg"
        let dest = file.deletingLastPathComponent().appendingPathComponent(renamed)
        do {
            try jpeg.write(to: dest)
            if dest != file { try? FileManager.default.removeItem(at: file) }
            return (dest, renamed)
        } catch {
            return (file, name)
        }
    }

    private static func scaled(_ image: UIImage) -> UIImage {
        let pixels = CGSize(width: image.size.width * image.scale, height: image.size.height * image.scale)
        let factor = min(1, longestSide / max(pixels.width, pixels.height))
        let target = CGSize(width: (pixels.width * factor).rounded(), height: (pixels.height * factor).rounded())
        let format = UIGraphicsImageRendererFormat()
        format.scale = 1
        format.opaque = true
        return UIGraphicsImageRenderer(size: target, format: format).image { _ in image.draw(in: CGRect(origin: .zero, size: target)) }
    }

    /// `base` with the extension `type` goes by, unless it already has one.
    static func name(_ base: String?, type: UTType?) -> String {
        let base = (base?.isEmpty == false ? base! : "Attachment")
        guard (base as NSString).pathExtension.isEmpty, let ext = type?.preferredFilenameExtension else { return base }
        return "\(base).\(ext)"
    }

    /// What to call a file that came without a name.
    static func kindName(_ type: UTType) -> String {
        if type.conforms(to: .image) { return "Image" }
        if type.conforms(to: .movie) { return "Video" }
        if type.conforms(to: .pdf) { return "Document" }
        return "Attachment"
    }

    /// The kind of file a dragged or pasted item is best kept as: its first
    /// that's file-like. Plain text and links aren't attachments.
    static func fileType(of provider: NSItemProvider) -> UTType? {
        provider.registeredContentTypes.first { type in
            (type.conforms(to: .data) || type.conforms(to: .package))
                && !type.conforms(to: .text) && !type.conforms(to: .url)
        }
    }

    /// Copy a dragged or pasted item to a file of its own.
    static func load(_ provider: NSItemProvider) async -> (URL, String)? {
        guard let type = fileType(of: provider) else { return nil }
        let suggested = provider.suggestedName
        return await withCheckedContinuation { done in
            _ = provider.loadFileRepresentation(for: type, openInPlace: false) { url, _, _ in
                // The file is only there for this call: copy it now.
                guard let url else { return done.resume(returning: nil) }
                // Without a name of its own (a photo dragged from Photos, say) the
                // file is a temporary one named by a hash: name it by its kind instead.
                let name = Self.name(suggested ?? Self.kindName(type), type: type)
                done.resume(returning: try? copy(url, name: name))
            }
        }
    }

    /// A picture or video from Photos.
    static func load(_ item: PhotosPickerItem, index: Int) async -> (URL, String)? {
        let type = item.supportedContentTypes.first
        if type?.conforms(to: .movie) == true, let movie = try? await item.loadTransferable(type: PickedMovie.self) {
            return movie.copied
        }
        guard let data = try? await item.loadTransferable(type: Data.self) else { return nil }
        let base = (type?.conforms(to: .movie) == true ? "Video" : "Photo") + (index > 0 ? " \(index + 1)" : "")
        return try? write(data, name: name(base, type: type))
    }
}

/// A video from Photos, copied as a file rather than read into memory.
private struct PickedMovie: Transferable {
    let copied: (URL, String)

    static var transferRepresentation: some TransferRepresentation {
        FileRepresentation(importedContentType: .movie) { received in
            PickedMovie(copied: try AttachmentFiles.copy(received.file, name: received.file.lastPathComponent))
        }
    }
}

// MARK: Views

/// What's attached to a composer, in a row above what's typed.
struct AttachmentStrip: View {
    @Environment(Store.self) private var store
    let key: String

    var body: some View {
        let items = store.attachments[key, default: []]
        if !items.isEmpty {
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 8) {
                    ForEach(items) { item in tile(item) }
                }
                .padding(.top, 6)
                .padding(.trailing, 6)
            }
        }
    }

    private func tile(_ item: Attachment) -> some View {
        HStack(spacing: 8) {
            Group {
                if let preview = item.preview {
                    Image(uiImage: preview).resizable().aspectRatio(contentMode: .fill)
                } else {
                    Image(systemName: symbol(item.name)).font(.system(size: 18)).foregroundStyle(Theme.blue)
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                        .background(Theme.panel)
                }
            }
            .frame(width: 40, height: 40)
            .clipShape(RoundedRectangle(cornerRadius: 8))
            .overlay {
                if case .sending(let fraction) = item.state {
                    ZStack {
                        RoundedRectangle(cornerRadius: 8).fill(.black.opacity(0.35))
                        if let fraction { ProgressView(value: fraction).progressViewStyle(.circular).tint(.white).controlSize(.small) }
                        else { ProgressView().tint(.white).controlSize(.small) }
                    }
                }
            }
            VStack(alignment: .leading, spacing: 1) {
                Text(item.name).font(.footnote.weight(.medium)).lineLimit(1).truncationMode(.middle)
                if case .failed(let reason) = item.state {
                    Button { store.upload(item.id, in: key) } label: {
                        Text("\(Image(systemName: "arrow.clockwise")) \(reason)").font(.caption2).foregroundStyle(Theme.red).lineLimit(1)
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel("Couldn't send: \(reason). Try again")
                }
            }
            .frame(maxWidth: 150, alignment: .leading)
        }
        .padding(4)
        .padding(.trailing, 6)
        .background(Theme.panel.opacity(0.6), in: RoundedRectangle(cornerRadius: 12))
        .overlay(alignment: .topTrailing) {
            Button { withAnimation { store.removeAttachment(item.id, from: key) } } label: {
                Image(systemName: "xmark.circle.fill").font(.system(size: 17)).symbolRenderingMode(.palette)
                    .foregroundStyle(.white, Theme.muted)
            }
            .buttonStyle(.plain)
            .offset(x: 6, y: -6)
            .accessibilityLabel("Remove \(item.name)")
        }
    }

    private func symbol(_ name: String) -> String {
        guard let type = UTType(filenameExtension: (name as NSString).pathExtension) else { return "doc" }
        if type.conforms(to: .movie) { return "film" }
        if type.conforms(to: .image) { return "photo" }
        if type.conforms(to: .pdf) { return "doc.richtext" }
        if type.conforms(to: .sourceCode) || type.conforms(to: .text) { return "doc.text" }
        if type.conforms(to: .archive) { return "doc.zipper" }
        return "doc"
    }
}

/// The paperclip: pictures from Photos, files from Files, or what's been copied.
struct AttachButton: View {
    @Environment(Store.self) private var store
    let key: String
    @State private var choosingPhotos = false
    @State private var choosingFiles = false
    @State private var photos: [PhotosPickerItem] = []

    var body: some View {
        Menu {
            Button { choosingPhotos = true } label: { Label("Photo Library", systemImage: "photo.on.rectangle") }
            Button { choosingFiles = true } label: { Label("Choose File…", systemImage: "folder") }
            // Asking what kinds are copied doesn't read them (no paste prompt).
            if UIPasteboard.general.hasImages || UIPasteboard.general.contains(pasteboardTypes: Self.fileKinds) {
                Button { paste() } label: { Label("Paste", systemImage: "doc.on.clipboard") }
            }
        } label: {
            Image(systemName: "paperclip").font(.system(size: 17, weight: .medium))
                .foregroundStyle(Theme.muted)
                .frame(width: 32, height: 32)
                .contentShape(Rectangle())
        }
        .accessibilityLabel("Attach")
        .photosPicker(isPresented: $choosingPhotos, selection: $photos, maxSelectionCount: 10, matching: .any(of: [.images, .screenshots, .videos]))
        .onChange(of: photos) {
            let picked = photos
            photos = []
            guard !picked.isEmpty else { return }
            Task {
                for (i, item) in picked.enumerated() {
                    if let (file, name) = await AttachmentFiles.load(item, index: picked.count > 1 ? i : 0) {
                        store.attach(file, name: name, to: key)
                    }
                }
            }
        }
        .fileImporter(isPresented: $choosingFiles, allowedContentTypes: [.item], allowsMultipleSelection: true) { result in
            guard case .success(let urls) = result else { return }
            for url in urls {
                let scoped = url.startAccessingSecurityScopedResource()
                defer { if scoped { url.stopAccessingSecurityScopedResource() } }
                if let (file, name) = try? AttachmentFiles.copy(url, name: url.lastPathComponent) {
                    store.attach(file, name: name, to: key)
                }
            }
        }
    }

    private static let fileKinds = [UTType.pdf, .movie, .zip].map(\.identifier)

    private func paste() {
        let providers = UIPasteboard.general.itemProviders
        if providers.isEmpty, let image = UIPasteboard.general.image, let png = image.pngData() {
            if let (file, name) = try? AttachmentFiles.write(png, name: "Pasted image.png") { store.attach(file, name: name, to: key) }
            return
        }
        Task {
            for provider in providers {
                if let (file, name) = await AttachmentFiles.load(provider) { store.attach(file, name: name, to: key) }
            }
        }
    }
}

/// Files dropped anywhere on a view (from Files, Photos, or another app beside
/// it on iPad) go with the next message, with a tint while they're over it.
struct AttachmentDrop: ViewModifier {
    @Environment(Store.self) private var store
    let key: String
    @State private var over = false

    func body(content: Content) -> some View {
        content
            .onDrop(of: [.item], delegate: Delegate(over: $over) { providers in
                Task {
                    for provider in providers {
                        if let (file, name) = await AttachmentFiles.load(provider) { store.attach(file, name: name, to: key) }
                    }
                }
            })
            .overlay {
                if over {
                    RoundedRectangle(cornerRadius: 16)
                        .strokeBorder(Theme.blue, lineWidth: 2)
                        .background(Theme.blue.opacity(0.08), in: RoundedRectangle(cornerRadius: 16))
                        .overlay(Label("Drop to attach", systemImage: "paperclip").font(.headline).foregroundStyle(Theme.blue))
                        .padding(6)
                        .allowsHitTesting(false)
                }
            }
    }

    /// Takes only drops with a file in them: text dragged in is the text field's.
    private struct Delegate: DropDelegate {
        @Binding var over: Bool
        let take: ([NSItemProvider]) -> Void

        private func files(_ info: DropInfo) -> [NSItemProvider] {
            info.itemProviders(for: [.item]).filter { AttachmentFiles.fileType(of: $0) != nil }
        }
        func validateDrop(info: DropInfo) -> Bool { !files(info).isEmpty }
        func dropEntered(info: DropInfo) { over = validateDrop(info: info) }
        func dropExited(info: DropInfo) { over = false }
        func dropUpdated(info: DropInfo) -> DropProposal? { DropProposal(operation: .copy) }
        func performDrop(info: DropInfo) -> Bool {
            over = false
            let providers = files(info)
            guard !providers.isEmpty else { return false }
            take(providers)
            return true
        }
    }
}

extension View {
    func attachmentDrop(_ key: String) -> some View { modifier(AttachmentDrop(key: key)) }
}
