import GameController
import SwiftUI
import UIKit
import UniformTypeIdentifiers

/// What's typed in a composer. Each file sits in `text` as U+FFFC where it was
/// put, and `placed` names those files in order.
struct ComposerDraft: Equatable {
    var text = ""
    var placed: [UUID] = []

    /// Nothing typed, whatever files there are.
    var isBlank: Bool {
        text.filter { $0 != Store.placedMark }.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }
}

/// A message box that grows with its text, with the composer's files as chips
/// where they were put: at the cursor when attached, pasted or dropped. On a
/// hardware keyboard Return sends and Shift-Return (or Option-Return) starts a
/// new line. A SwiftUI text field can't tell those apart on iPad: the system
/// submits on both before SwiftUI sees the key, so this reads the key itself.
/// The on-screen keyboard sends no key presses, so there Return starts a line.
struct ComposerField: UIViewRepresentable {
    @Environment(Store.self) private var store
    /// The composer whose attachments these are (see `Store.composerKey`).
    let key: String
    let placeholder: String
    @Binding var draft: ComposerDraft
    var lines: ClosedRange<Int> = 1...6
    var focusOnAppear = ComposerField.focusOnOpen
    let send: () -> Void

    /// Take the cursor on opening where there's a keyboard to type on: always on
    /// iPad, and on iPhone only with a hardware one, so the on-screen keyboard
    /// doesn't cover a thread just opened to read.
    static var focusOnOpen: Bool {
        UIDevice.current.userInterfaceIdiom == .pad || GCKeyboard.coalesced != nil
    }

    func makeCoordinator() -> Coordinator { Coordinator(self) }

    func makeUIView(context: Context) -> ComposerTextView {
        let view = ComposerTextView()
        view.delegate = context.coordinator
        view.font = .preferredFont(forTextStyle: .body)
        view.adjustsFontForContentSizeCategory = true
        view.textColor = UIColor(Theme.text)
        view.typingAttributes = view.plain
        view.backgroundColor = .clear
        view.textContainerInset = .zero
        view.textContainer.lineFragmentPadding = 0
        view.isScrollEnabled = false
        view.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        view.placeholder.font = view.font
        view.placeholder.textColor = UIColor(Theme.quiet)
        view.focusWhenShown = focusOnAppear
        view.registerForTraitChanges([UITraitUserInterfaceStyle.self]) { (view: ComposerTextView, _: UITraitCollection) in
            view.redrawChips()
        }
        return view
    }

    func updateUIView(_ view: ComposerTextView, context: Context) {
        let coordinator = context.coordinator
        coordinator.parent = self
        view.placeholder.text = placeholder
        view.onReturn = send
        view.onPaste = { [store, key] in store.attachPasted(to: key) }

        // Set from outside (cleared once sent): the files' chips can't come back
        // from the text, so the ones still attached are put back below.
        if draft != coordinator.reported {
            view.attributedText = NSAttributedString(string: draft.text.filter { $0 != Store.placedMark }, attributes: view.plain)
            coordinator.known = []
        }
        let items = store.attachments[key, default: []]
        view.syncChips(with: items)
        coordinator.known.formUnion(items.map(\.id))
        view.placeholder.isHidden = view.textStorage.length > 0

        let now = view.draft
        coordinator.reported = now
        if now != draft {
            DispatchQueue.main.async { self.draft = now }
        }
        view.invalidateIntrinsicContentSize()
    }

    func sizeThatFits(_ proposal: ProposedViewSize, uiView view: ComposerTextView, context: Context) -> CGSize? {
        let width = proposal.width ?? 320
        let line = view.font?.lineHeight ?? 22
        let fitted = view.sizeThatFits(CGSize(width: width, height: .greatestFiniteMagnitude)).height
        let lo = line * CGFloat(lines.lowerBound)
        let hi = line * CGFloat(lines.upperBound)
        let scrolls = fitted > hi + 0.5
        if view.isScrollEnabled != scrolls {
            DispatchQueue.main.async { view.isScrollEnabled = scrolls }
        }
        return CGSize(width: width, height: min(max(fitted, lo), hi).rounded(.up))
    }

    final class Coordinator: NSObject, UITextViewDelegate {
        var parent: ComposerField
        /// The files that have had a chip here, so a chip deleted from the text
        /// takes its file with it (and one not yet shown doesn't).
        var known = Set<UUID>()
        /// What this view last said the draft is; anything else was set from outside.
        var reported = ComposerDraft()

        init(_ parent: ComposerField) { self.parent = parent }

        func textViewDidChange(_ view: UITextView) {
            guard let view = view as? ComposerTextView else { return }
            view.placeholder.isHidden = view.textStorage.length > 0
            let present = Set(view.chipIds)
            for id in known.subtracting(present) {
                parent.store.removeAttachment(id, from: parent.key)
            }
            known = present
            reported = view.draft
            parent.draft = reported
        }

        /// Tapping a chip that failed to send tries it again.
        func textView(_ view: UITextView, primaryActionFor item: UITextItem, defaultAction: UIAction) -> UIAction? {
            guard case .textAttachment(let attachment) = item.content, let chip = attachment as? ChipAttachment else { return defaultAction }
            guard chip.failed else { return nil }
            let (store, key, id) = (parent.store, parent.key, chip.id)
            return UIAction(title: "Try Again", image: UIImage(systemName: "arrow.clockwise")) { _ in store.upload(id, in: key) }
        }

        func textView(_ view: UITextView, menuConfigurationFor item: UITextItem, defaultMenu: UIMenu) -> UITextItem.MenuConfiguration? {
            guard case .textAttachment(let attachment) = item.content, attachment is ChipAttachment else {
                return .init(menu: defaultMenu)
            }
            return nil
        }
    }
}

/// A file in the text, drawn as a small rounded label with its picture or kind.
final class ChipAttachment: NSTextAttachment {
    let id: UUID
    let name: String
    let preview: UIImage?
    let sending: Bool
    let failed: Bool

    init(_ item: Attachment) {
        id = item.id
        name = item.name
        preview = item.preview
        if case .sending = item.state { sending = true } else { sending = false }
        if case .failed = item.state { failed = true } else { failed = false }
        super.init(data: nil, ofType: nil)
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) is not used") }

    func shows(_ item: Attachment) -> Bool {
        let other = ChipAttachment(item)
        return other.sending == sending && other.failed == failed && other.name == name
    }

    /// Draw it for text in `font`, in the light or dark of `traits`.
    func draw(font: UIFont, traits: UITraitCollection) {
        let label = UIFont.preferredFont(forTextStyle: .footnote, compatibleWith: traits)
        let height = (font.lineHeight + 2).rounded(.up)
        let side = height - 6
        let shown = name.count > 28 ? "\(name.prefix(12))…\(name.suffix(12))" : name
        let ink = UIColor(failed ? Theme.red : Theme.text).resolvedColor(with: traits)
        let text = NSAttributedString(string: shown, attributes: [.font: label, .foregroundColor: ink])
        let textWidth = ceil(text.size().width)
        let size = CGSize(width: 3 + side + 5 + textWidth + 8, height: height)
        let format = UIGraphicsImageRendererFormat(for: traits)
        image = UIGraphicsImageRenderer(size: size, format: format).image { context in
            let box = CGRect(origin: .zero, size: size).insetBy(dx: 0.5, dy: 0.5)
            let shape = UIBezierPath(roundedRect: box, cornerRadius: 7)
            UIColor(failed ? Theme.redTint : Theme.panel).resolvedColor(with: traits).setFill()
            shape.fill()
            UIColor(Theme.border).resolvedColor(with: traits).setStroke()
            shape.lineWidth = 1
            shape.stroke()
            let icon = CGRect(x: 3, y: 3, width: side, height: side)
            if let preview, !failed {
                context.cgContext.saveGState()
                UIBezierPath(roundedRect: icon, cornerRadius: 4).addClip()
                let scale = max(side / preview.size.width, side / preview.size.height)
                let drawn = CGSize(width: preview.size.width * scale, height: preview.size.height * scale)
                preview.draw(in: CGRect(x: icon.midX - drawn.width / 2, y: icon.midY - drawn.height / 2, width: drawn.width, height: drawn.height))
                context.cgContext.restoreGState()
            } else {
                let symbol = UIImage(systemName: failed ? "exclamationmark.triangle.fill" : Self.symbol(name),
                                     withConfiguration: UIImage.SymbolConfiguration(pointSize: side * 0.6, weight: .medium))?
                    .withTintColor(UIColor(failed ? Theme.red : Theme.blue).resolvedColor(with: traits), renderingMode: .alwaysOriginal)
                if let symbol {
                    let s = symbol.size
                    symbol.draw(in: CGRect(x: icon.midX - s.width / 2, y: icon.midY - s.height / 2, width: s.width, height: s.height))
                }
            }
            text.draw(at: CGPoint(x: icon.maxX + 5, y: (height - text.size().height) / 2))
            if sending {
                // Faded while it's still on its way to the Mac.
                UIColor(Theme.background).resolvedColor(with: traits).withAlphaComponent(0.5).setFill()
                shape.fill()
            }
        }
        bounds = CGRect(x: 0, y: ((font.capHeight - height) / 2).rounded(), width: size.width, height: height)
    }

    private static func symbol(_ name: String) -> String {
        guard let type = UTType(filenameExtension: (name as NSString).pathExtension) else { return "doc" }
        if type.conforms(to: .movie) { return "film" }
        if type.conforms(to: .image) { return "photo" }
        if type.conforms(to: .pdf) { return "doc.richtext" }
        if type.conforms(to: .sourceCode) || type.conforms(to: .text) { return "doc.text" }
        if type.conforms(to: .archive) { return "doc.zipper" }
        return "doc"
    }
}

final class ComposerTextView: UITextView {
    let placeholder = UILabel()
    var onReturn: (() -> Void)?
    var onPaste: (() -> Void)?
    /// Take the cursor once it's on screen.
    var focusWhenShown = false
    /// Presses this view took, so their release doesn't reach the system either.
    private var taken = Set<UIPress>()

    override init(frame: CGRect, textContainer: NSTextContainer?) {
        super.init(frame: frame, textContainer: textContainer)
        placeholder.numberOfLines = 1
        placeholder.translatesAutoresizingMaskIntoConstraints = false
        addSubview(placeholder)
        NSLayoutConstraint.activate([
            placeholder.leadingAnchor.constraint(equalTo: leadingAnchor),
            placeholder.topAnchor.constraint(equalTo: topAnchor),
            placeholder.widthAnchor.constraint(lessThanOrEqualTo: widthAnchor),
        ])
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) is not used") }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        guard focusWhenShown, window != nil else { return }
        focusWhenShown = false
        DispatchQueue.main.async { self.becomeFirstResponder() }
    }

    /// How typed text looks.
    var plain: [NSAttributedString.Key: Any] {
        [.font: font ?? .preferredFont(forTextStyle: .body), .foregroundColor: textColor ?? .label]
    }

    var chipIds: [UUID] { chips.map(\.chip.id) }

    var draft: ComposerDraft { ComposerDraft(text: textStorage.string, placed: chipIds) }

    private var chips: [(chip: ChipAttachment, range: NSRange)] {
        var found: [(ChipAttachment, NSRange)] = []
        textStorage.enumerateAttribute(.attachment, in: NSRange(location: 0, length: textStorage.length)) { value, range, _ in
            if let chip = value as? ChipAttachment { found.append((chip, range)) }
        }
        return found
    }

    private func chipString(_ chip: ChipAttachment) -> NSAttributedString {
        chip.draw(font: font ?? .preferredFont(forTextStyle: .body), traits: traitCollection)
        let string = NSMutableAttributedString(attachment: chip)
        string.addAttributes(plain, range: NSRange(location: 0, length: string.length))
        return string
    }

    /// Make the chips match the composer's files: drop ones for files gone,
    /// redraw ones whose file changed, and put new files at the cursor.
    func syncChips(with items: [Attachment]) {
        let selection = selectedRange
        for (chip, range) in chips.reversed() {
            if let item = items.first(where: { $0.id == chip.id }) {
                if !chip.shows(item) { textStorage.replaceCharacters(in: range, with: chipString(ChipAttachment(item))) }
            } else {
                textStorage.replaceCharacters(in: range, with: "")
            }
        }
        let have = Set(chipIds)
        let new = items.filter { !have.contains($0.id) }
        guard !new.isEmpty else {
            selectedRange = NSRange(location: min(selection.location, textStorage.length), length: 0)
            return
        }
        let at = isFirstResponder ? min(selection.location, textStorage.length) : textStorage.length
        let insert = NSMutableAttributedString()
        let before = at > 0 ? (textStorage.string as NSString).substring(with: NSRange(location: at - 1, length: 1)) : "\n"
        if !before.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            insert.append(NSAttributedString(string: " ", attributes: plain))
        }
        for item in new {
            insert.append(chipString(ChipAttachment(item)))
            insert.append(NSAttributedString(string: " ", attributes: plain))
        }
        textStorage.replaceCharacters(in: NSRange(location: at, length: 0), with: insert)
        selectedRange = NSRange(location: at + insert.length, length: 0)
        typingAttributes = plain
    }

    /// Redraw every chip, for a change between light and dark.
    func redrawChips() {
        for (chip, range) in chips.reversed() {
            let copy = chipString(chip)
            textStorage.replaceCharacters(in: range, with: copy)
        }
    }

    // MARK: Paste

    override func canPerformAction(_ action: Selector, withSender sender: Any?) -> Bool {
        if action == #selector(paste(_:)), Store.canPasteFiles { return true }
        return super.canPerformAction(action, withSender: sender)
    }

    /// A copied picture or file is attached where the cursor is; text pastes as text.
    override func paste(_ sender: Any?) {
        if Store.canPasteFiles { onPaste?() } else { super.paste(sender) }
    }

    // MARK: Return

    override func pressesBegan(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        var rest = presses
        for press in presses {
            guard let key = press.key,
                  key.keyCode == .keyboardReturnOrEnter || key.keyCode == .keypadEnter,
                  markedTextRange == nil  // Return commits a composition first
            else { continue }
            let mods = key.modifierFlags.intersection([.shift, .alternate, .command, .control])
            if mods.isEmpty {
                onReturn?()
            } else if mods == .shift || mods == .alternate {
                insertText("\n")
                delegate?.textViewDidChange?(self)
            } else {
                continue  // ⌘-Return and the like go to keyboard shortcuts
            }
            taken.insert(press)
            rest.remove(press)
        }
        if !rest.isEmpty { super.pressesBegan(rest, with: event) }
    }

    override func pressesEnded(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        let rest = presses.subtracting(taken)
        taken.subtract(presses)
        if !rest.isEmpty { super.pressesEnded(rest, with: event) }
    }

    override func pressesCancelled(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        let rest = presses.subtracting(taken)
        taken.subtract(presses)
        if !rest.isEmpty { super.pressesCancelled(rest, with: event) }
    }
}
