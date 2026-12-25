import AppKit
import QuartzCore
import UulanAppleCore

// Native AppKit in-session chrome for the Mac viewer (UI_SPEC.md):
// - ViewerUIModel: shared in UulanAppleCore (parsed JSON from crates/core/src/session_ui.rs).
// - ViewerMenuBuilder: builds the native NSMenu of 控制中心 and of each category in it.
// - ViewerToolbarController: compact titlebar NSToolbar (.unifiedCompact) for windowed mode.
// - EdgeChromeView: fullscreen floating button near the top edge (draggable along it), opens the menu.
// - ToastView: centered click-through translucent status toast.

// MARK: - AppKit Icon Helpers

extension ViewerChromeStyle {
    static func symbolImage(_ name: String, pointSize: CGFloat = 12, weight: NSFont.Weight = .medium) -> NSImage? {
        let cfg = NSImage.SymbolConfiguration(pointSize: pointSize, weight: weight)
        let img = NSImage(systemSymbolName: name, accessibilityDescription: nil)?.withSymbolConfiguration(cfg)
        img?.isTemplate = true
        return img
    }

    static func menuImage(_ icon: String?) -> NSImage? {
        guard let icon, let name = menuSymbol(icon) else { return nil }
        let img = NSImage(systemSymbolName: name, accessibilityDescription: nil)
        if icon == "disconnect" {
            return img?.withSymbolConfiguration(.init(paletteColors: [.systemRed]))
        }
        img?.isTemplate = true
        return img
    }
}

// MARK: - Native NSMenu Builder

enum ViewerMenuBuilder {
    static func build(entries: [ViewerMenuEntry], target: AnyObject, action: Selector, delegate: NSMenuDelegate?, dark: Bool = false) -> NSMenu {
        let menu = NSMenu()
        menu.autoenablesItems = false
        menu.delegate = delegate
        if dark {
            menu.appearance = NSAppearance(named: .darkAqua)
        }
        populate(menu, entries: entries, target: target, action: action)
        return menu
    }

    private static func populate(_ menu: NSMenu, entries: [ViewerMenuEntry], target: AnyObject, action: Selector) {
        for entry in entries {
            switch entry {
            case .separator:
                menu.addItem(.separator())
            case let .header(title):
                menu.addItem(.sectionHeader(title: title))
            case let .sub(label, icon, items):
                let item = NSMenuItem(title: label, action: nil, keyEquivalent: "")
                item.image = ViewerChromeStyle.menuImage(icon)
                let sub = NSMenu(title: label)
                sub.autoenablesItems = false
                populate(sub, entries: items, target: target, action: action)
                item.submenu = sub
                menu.addItem(item)
            case let .item(label, id, checked, enabled, keys, hotkey, icon):
                guard let id else {
                    // Greyed read-only info row.
                    let info = NSMenuItem(title: label, action: nil, keyEquivalent: "")
                    info.isEnabled = false
                    menu.addItem(info)
                    continue
                }
                let item = NSMenuItem(title: label, action: action, keyEquivalent: "")
                item.image = ViewerChromeStyle.menuImage(icon)
                item.target = target
                item.tag = Int(id)
                item.state = checked ? .on : .off
                item.isEnabled = enabled
                if let hk = hotkey, !hk.isEmpty {
                    // Local viewer shortcut: let AppKit draw ⌃⌥⇧X via keyEquivalent without duplicating `keys`.
                    item.keyEquivalent = hk
                    item.keyEquivalentModifierMask = [.control, .option, .shift]
                } else if let k = keys, !k.isEmpty {
                    // Remote key combo: show right-aligned hint text without binding a local keyEquivalent.
                    let para = NSMutableParagraphStyle()
                    para.tabStops = [NSTextTab(textAlignment: .right, location: 220)]
                    let attr = NSMutableAttributedString(
                        string: "\(label)\t",
                        attributes: [
                            .font: NSFont.menuFont(ofSize: 0),
                            .paragraphStyle: para,
                        ]
                    )
                    attr.append(NSAttributedString(
                        string: k,
                        attributes: [
                            .font: NSFont.menuFont(ofSize: 12),
                            .foregroundColor: NSColor.secondaryLabelColor,
                            .paragraphStyle: para,
                        ]
                    ))
                    item.attributedTitle = attr
                }
                if icon == "disconnect" {
                    item.attributedTitle = NSAttributedString(
                        string: label, attributes: [.font: NSFont.menuFont(ofSize: 0), .foregroundColor: NSColor.systemRed])
                }
                menu.addItem(item)
            }
        }
    }
}

// MARK: - Non-focus-stealing Pill Button

/// Compact button used in the titlebar NSToolbar.
final class ChromePillButton: NSButton {
    let toolName: String
    var cmdId: UInt32?
    var menuKind: String?
    var isActiveHighlight = false { didSet { updateAppearance() } }
    private let darkSurface: Bool
    private let dangerHover: Bool
    private var hovered = false { didSet { updateAppearance() } }
    private var trackingAreaRef: NSTrackingArea?

    init(toolName: String, label: String, darkSurface: Bool) {
        self.toolName = toolName
        self.darkSurface = darkSurface
        self.dangerHover = (toolName == "disconnect")
        super.init(frame: .zero)
        isBordered = false
        setButtonType(.momentaryChange)
        imagePosition = .imageLeading
        imageHugsTitle = true
        font = NSFont.systemFont(ofSize: 12, weight: .regular)
        refusesFirstResponder = true
        wantsLayer = true
        layer?.cornerRadius = 5
        title = label
        updateAppearance()
    }

    required init?(coder: NSCoder) { fatalError() }

    override var acceptsFirstResponder: Bool { false }

    override var intrinsicContentSize: NSSize {
        let base = super.intrinsicContentSize
        let padX: CGFloat = title.isEmpty ? 12 : 14
        return NSSize(width: ceil(base.width) + padX, height: darkSurface ? 28 : 24)
    }

    override func updateTrackingAreas() {
        if let t = trackingAreaRef { removeTrackingArea(t) }
        let t = NSTrackingArea(rect: .zero, options: [.mouseEnteredAndExited, .activeInKeyWindow, .inVisibleRect], owner: self, userInfo: nil)
        addTrackingArea(t)
        trackingAreaRef = t
        super.updateTrackingAreas()
    }

    override func mouseEntered(with event: NSEvent) { hovered = true }
    override func mouseExited(with event: NSEvent) { hovered = false }

    func configure(def: ViewerToolDef) {
        cmdId = def.id
        menuKind = ViewerChromeStyle.menuKind(for: def.tool)
        title = def.label
        image = ViewerChromeStyle.symbolImage(ViewerChromeStyle.symbolName(for: def.tool, active: def.active), pointSize: 12)
        isActiveHighlight = ViewerChromeStyle.isHighlightToggle(def.tool) && def.active
        toolTip = def.label
        invalidateIntrinsicContentSize()
        updateAppearance()
    }

    func updateAppearance() {
        let fg: NSColor
        let bg: NSColor
        if darkSurface {
            if dangerHover && hovered {
                fg = .white
                bg = NSColor(red: 0.77, green: 0.17, blue: 0.11, alpha: 0.95)
            } else if isActiveHighlight {
                fg = NSColor(red: 0.38, green: 0.80, blue: 1.0, alpha: 1.0)
                bg = NSColor(red: 0.15, green: 0.25, blue: 0.36, alpha: 0.95)
            } else if hovered {
                fg = NSColor(white: 0.96, alpha: 1.0)
                bg = NSColor(white: 1.0, alpha: 0.14)
            } else {
                fg = NSColor(white: 0.90, alpha: 1.0)
                bg = .clear
            }
        } else {
            if isActiveHighlight {
                fg = .controlAccentColor
                bg = NSColor.controlAccentColor.withAlphaComponent(0.16)
            } else if hovered {
                fg = .labelColor
                bg = NSColor.labelColor.withAlphaComponent(0.08)
            } else {
                fg = .labelColor
                bg = .clear
            }
        }
        contentTintColor = fg
        attributedTitle = NSAttributedString(
            string: title,
            attributes: [
                .font: font ?? NSFont.systemFont(ofSize: 12),
                .foregroundColor: fg,
            ]
        )
        layer?.backgroundColor = bg.cgColor
    }
}

// MARK: - Display Tabs (quick display switch)

/// One display tab: the current one is raised, the others are plain text until hovered.
final class DisplayTabButton: NSButton {
    let cmdId: UInt32
    var isCurrent = false { didSet { updateAppearance() } }
    private let darkSurface: Bool
    private var hovered = false { didSet { updateAppearance() } }
    private var trackingAreaRef: NSTrackingArea?

    init(tab: ViewerDisplayTab, label: String, darkSurface: Bool) {
        self.cmdId = tab.id
        self.darkSurface = darkSurface
        super.init(frame: .zero)
        isBordered = false
        setButtonType(.momentaryChange)
        refusesFirstResponder = true
        font = NSFont.systemFont(ofSize: 12, weight: .regular)
        wantsLayer = true
        layer?.cornerRadius = 6
        title = label
        toolTip = tab.tip
        isCurrent = tab.current
        updateAppearance()
    }

    required init?(coder: NSCoder) { fatalError() }

    override var acceptsFirstResponder: Bool { false }

    override var intrinsicContentSize: NSSize {
        let base = super.intrinsicContentSize
        return NSSize(width: ceil(base.width) + 18, height: darkSurface ? 26 : 22)
    }

    override func updateTrackingAreas() {
        if let t = trackingAreaRef { removeTrackingArea(t) }
        let t = NSTrackingArea(rect: .zero, options: [.mouseEnteredAndExited, .activeInKeyWindow, .inVisibleRect], owner: self, userInfo: nil)
        addTrackingArea(t)
        trackingAreaRef = t
        super.updateTrackingAreas()
    }

    override func mouseEntered(with event: NSEvent) { hovered = true }
    override func mouseExited(with event: NSEvent) { hovered = false }

    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        updateAppearance()
    }

    func updateAppearance() {
        let dark = darkSurface || effectiveAppearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua
        let lit = isCurrent || hovered
        let fg: NSColor = darkSurface ? NSColor(white: lit ? 0.97 : 0.72, alpha: 1) : (lit ? .labelColor : .secondaryLabelColor)
        var bg = NSColor.clear
        var border = NSColor.clear
        if isCurrent {
            bg = dark ? NSColor(white: 1, alpha: darkSurface ? 0.16 : 0.13) : .white
            border = darkSurface ? .clear : (dark ? NSColor(white: 1, alpha: 0.10) : NSColor(white: 0, alpha: 0.13))
        } else if hovered {
            bg = dark ? NSColor(white: 1, alpha: 0.08) : NSColor(white: 0, alpha: 0.06)
        }
        attributedTitle = NSAttributedString(
            string: title,
            attributes: [.font: NSFont.systemFont(ofSize: 12, weight: isCurrent ? .medium : .regular), .foregroundColor: fg])
        layer?.backgroundColor = bg.cgColor
        layer?.borderColor = border.cgColor
        layer?.borderWidth = border == .clear ? 0 : 0.5
    }
}

/// The row of display tabs; empty (and hidden) when the host has one display.
final class DisplayTabsView: NSStackView {
    var onSelect: ((UInt32) -> Void)?
    private let darkSurface: Bool
    private var shown: [ViewerDisplayTab] = []
    private var useShort = false

    init(darkSurface: Bool) {
        self.darkSurface = darkSurface
        super.init(frame: .zero)
        orientation = .horizontal
        alignment = .centerY
        spacing = 3
        setHuggingPriority(.defaultHigh, for: .horizontal)
        isHidden = true
    }

    required init?(coder: NSCoder) { fatalError() }

    func update(_ tabs: [ViewerDisplayTab], short: Bool) {
        guard tabs != shown || short != useShort else { return }
        shown = tabs
        useShort = short
        for v in arrangedSubviews {
            removeArrangedSubview(v)
            v.removeFromSuperview()
        }
        for t in tabs {
            let b = DisplayTabButton(tab: t, label: short ? t.short : t.label, darkSurface: darkSurface)
            b.target = self
            b.action = #selector(clicked(_:))
            addArrangedSubview(b)
        }
        isHidden = tabs.isEmpty
        invalidateIntrinsicContentSize()
    }

    @objc private func clicked(_ sender: DisplayTabButton) {
        if !sender.isCurrent { onSelect?(sender.cmdId) }
    }
}

// MARK: - Windowed Titlebar NSToolbar (.unifiedCompact)

final class ViewerToolbarController: NSObject, NSToolbarDelegate {
    private static let toolbarId = NSToolbar.Identifier("uulan.viewer.toolbar")
    private static let statsItemId = NSToolbarItem.Identifier("uulan.viewer.stats")
    private static let displaysItemId = NSToolbarItem.Identifier("uulan.viewer.displays")
    private static let defaultTools = ["quality", "security", "devices", "tools", "audio", "fullscreen", "center"]

    let toolbar: NSToolbar
    private let statsField: NSTextField
    private var buttons: [String: ChromePillButton] = [:]
    private var toolOrder: [String] = ViewerToolbarController.defaultTools
    /// Display tabs, after the title and before the status text.
    private let displayTabs = DisplayTabsView(darkSurface: false)
    private var hasDisplays = false

    var onCommand: ((UInt32) -> Void)?
    var onMenu: ((String, NSView) -> Void)?

    override init() {
        toolbar = NSToolbar(identifier: Self.toolbarId)
        statsField = NSTextField(labelWithString: "")
        super.init()
        statsField.font = NSFont.monospacedDigitSystemFont(ofSize: 11.5, weight: .regular)
        statsField.textColor = .secondaryLabelColor
        statsField.lineBreakMode = .byTruncatingTail
        statsField.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        statsField.setContentHuggingPriority(.defaultLow, for: .horizontal)

        displayTabs.onSelect = { [weak self] id in self?.onCommand?(id) }

        toolbar.delegate = self
        toolbar.displayMode = .iconOnly
        toolbar.allowsUserCustomization = false
        toolbar.autosavesConfiguration = false
        toolbar.showsBaselineSeparator = false

        // Pre-populate default toolbar buttons so the titlebar looks populated immediately.
        let placeholders: [(String, String)] = [
            ("quality", "画质"), ("security", "安全"), ("devices", "外设"), ("tools", "工具"),
            ("audio", "声音"), ("fullscreen", "全屏"), ("center", "控制中心"),
        ]
        for (name, label) in placeholders {
            let b = makeButton(name: name, label: label)
            b.configure(def: ViewerToolDef(tool: name, label: label, active: false, id: nil))
            buttons[name] = b
        }
    }

    private func makeButton(name: String, label: String) -> ChromePillButton {
        let b = ChromePillButton(toolName: name, label: label, darkSurface: false)
        b.target = self
        b.action = #selector(buttonClicked(_:))
        return b
    }

    @objc private func buttonClicked(_ sender: ChromePillButton) {
        if let kind = sender.menuKind {
            onMenu?(kind, sender)
        } else if let id = sender.cmdId {
            onCommand?(id)
        }
    }

    func update(model: ViewerUIModel) {
        displayTabs.update(model.displays, short: model.displays.count > 3)
        let withDisplays = !model.displays.isEmpty
        if withDisplays != hasDisplays {
            hasDisplays = withDisplays
            rebuildItems()
        }
        guard !model.toolbar.isEmpty else { return }
        let newOrder = model.toolbar.map { $0.tool }
        for def in model.toolbar {
            let btn = buttons[def.tool] ?? {
                let b = makeButton(name: def.tool, label: def.label)
                buttons[def.tool] = b
                return b
            }()
            btn.configure(def: def)
            btn.sizeToFit()
        }
        if newOrder != toolOrder {
            toolOrder = newOrder
            rebuildItems()
        }
    }

    func updateStats(_ text: String, showStats: Bool, gameMode: Bool) {
        var out = ""
        if gameMode { out += "游戏模式" }
        if showStats && !text.isEmpty {
            if !out.isEmpty { out += " · " }
            out += text
        }
        statsField.stringValue = out
        statsField.isHidden = out.isEmpty
    }

    func buttonView(for tool: String) -> NSView? {
        buttons[tool]
    }

    private func rebuildItems() {
        while !toolbar.items.isEmpty {
            toolbar.removeItem(at: 0)
        }
        for (idx, id) in toolbarDefaultItemIdentifiers(toolbar).enumerated() {
            toolbar.insertItem(withItemIdentifier: id, at: idx)
        }
    }

    private static func itemId(for tool: String) -> NSToolbarItem.Identifier {
        NSToolbarItem.Identifier("uulan.viewer.tool.\(tool)")
    }

    func toolbarAllowedItemIdentifiers(_ toolbar: NSToolbar) -> [NSToolbarItem.Identifier] {
        toolbarDefaultItemIdentifiers(toolbar)
    }

    func toolbarDefaultItemIdentifiers(_ toolbar: NSToolbar) -> [NSToolbarItem.Identifier] {
        var ids: [NSToolbarItem.Identifier] = hasDisplays ? [Self.displaysItemId] : []
        ids += [Self.statsItemId, .flexibleSpace]
        ids.append(contentsOf: toolOrder.map(Self.itemId(for:)))
        return ids
    }

    func toolbar(_ toolbar: NSToolbar, itemForItemIdentifier itemIdentifier: NSToolbarItem.Identifier, willBeInsertedIntoToolbar flag: Bool) -> NSToolbarItem? {
        if itemIdentifier == Self.displaysItemId {
            let item = NSToolbarItem(itemIdentifier: itemIdentifier)
            item.view = displayTabs
            item.isNavigational = true
            item.label = "显示屏"
            return item
        }
        if itemIdentifier == Self.statsItemId {
            let item = NSToolbarItem(itemIdentifier: itemIdentifier)
            item.view = statsField
            item.isNavigational = true
            // A narrow window: the statistics make room first, the way to everything else stays.
            item.visibilityPriority = .low
            return item
        }
        let prefix = "uulan.viewer.tool."
        guard itemIdentifier.rawValue.hasPrefix(prefix) else { return nil }
        let name = String(itemIdentifier.rawValue.dropFirst(prefix.count))
        guard let btn = buttons[name] else { return nil }
        let item = NSToolbarItem(itemIdentifier: itemIdentifier)
        item.view = btn
        item.label = btn.title
        item.toolTip = btn.title
        if name == "center" || name == "fullscreen" { item.visibilityPriority = .high }
        return item
    }
}

// MARK: - Fullscreen Floating Button

/// In-window subview hosted inside ViewerView so clicking it never steals keyboard focus.
/// Fullscreen: a small floating button near the top of the screen (draggable along it) that opens
/// the session menu, which ends with 退出全屏 and 断开连接 (UI_SPEC 全屏). With stats on, the stats
/// text sits in it, left of the icon.
final class EdgeChromeView: NSView {
    private static let size: CGFloat = 30
    private static let topGap: CGFloat = 6
    private static let accent = NSColor(red: 0.38, green: 0.80, blue: 1.0, alpha: 1.0)

    private(set) var edgePos: CGFloat = 0.5
    private var showStats = false
    private var statsText = ""
    private var menuOpen = false { didSet { updateLook() } }
    private var hovered = false { didSet { updateLook() } }
    private var pressed = false { didSet { updateLook() } }
    private var trackingAreaRef: NSTrackingArea?

    private let statsLabel = NSTextField(labelWithString: "")
    private let icon = NSImageView()
    private var dragStartScreenX: CGFloat = 0
    private var dragStartFrameX: CGFloat = 0
    private var didDrag = false

    var onMenu: ((String, NSView) -> Void)?
    var onEdgePosChanged: ((CGFloat) -> Void)?

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        wantsLayer = true
        layer?.cornerRadius = 9
        layer?.borderWidth = 1
        statsLabel.font = NSFont.monospacedDigitSystemFont(ofSize: 11, weight: .medium)
        statsLabel.textColor = NSColor(white: 0.92, alpha: 1.0)
        statsLabel.lineBreakMode = .byTruncatingTail
        icon.image = ViewerChromeStyle.symbolImage("line.3.horizontal", pointSize: 13, weight: .semibold)
        icon.imageScaling = .scaleNone
        addSubview(statsLabel)
        addSubview(icon)
        toolTip = "菜单（⌃⌥⇧O）"
        updateLook()
    }

    required init?(coder: NSCoder) { fatalError() }

    override var acceptsFirstResponder: Bool { false }

    override func resetCursorRects() {
        addCursorRect(bounds, cursor: .arrow)
    }

    private func updateLook() {
        let bg: NSColor
        if pressed {
            bg = NSColor(white: 0.27, alpha: 0.95)
        } else if hovered || menuOpen {
            bg = NSColor(white: 0.21, alpha: 0.95)
        } else {
            bg = NSColor(white: 0.12, alpha: 0.90)
        }
        layer?.backgroundColor = bg.cgColor
        layer?.borderColor = (menuOpen ? Self.accent : NSColor(white: 1.0, alpha: 0.22)).cgColor
        icon.contentTintColor = menuOpen ? Self.accent : NSColor(white: 0.95, alpha: 1.0)
    }

    func update(model: ViewerUIModel, statsText: String) {
        showStats = model.showStats
        edgePos = max(0.0, min(1.0, model.edgePos))
        self.statsText = statsText
        layoutInSuperview()
    }

    func updateStats(_ text: String, showStats: Bool) {
        statsText = text
        self.showStats = showStats
        layoutInSuperview()
    }

    /// The menu opened from this button is up (drawn lit) or closed.
    func setMenuOpen(_ open: Bool) {
        menuOpen = open
        if open { hovered = false }
    }

    func layoutInSuperview() {
        guard let parent = superview else { return }
        let pw = parent.bounds.width
        let ph = parent.bounds.height
        guard pw > 0, ph > 0 else { return }
        let h = Self.size
        var x: CGFloat = 0
        if showStats && !statsText.isEmpty {
            statsLabel.stringValue = statsText
            statsLabel.sizeToFit()
            let tw = min(ceil(statsLabel.frame.width), max(0, pw - 120))
            let th = ceil(statsLabel.frame.height)
            statsLabel.frame = NSRect(x: 11, y: ((h - th) / 2).rounded(), width: tw, height: th)
            statsLabel.isHidden = false
            x = 11 + tw + 2
        } else {
            statsLabel.isHidden = true
        }
        icon.frame = NSRect(x: x, y: 0, width: h, height: h)
        let w = x + h
        let fx = Self.left(center: edgePos * pw, width: w, in: pw)
        frame = NSRect(x: fx.rounded(), y: ph - Self.topGap - h, width: w, height: h)
        window?.invalidateCursorRects(for: self)
    }

    /// `edge_pos` is where the button's center sits, as a fraction of the screen width (same as
    /// Windows); the button is kept on screen.
    private static func left(center: CGFloat, width w: CGFloat, in pw: CGFloat) -> CGFloat {
        min(max(0, pw - w), max(0, center - w / 2))
    }

    /// One control: the label and the icon don't take the click.
    override func hitTest(_ point: NSPoint) -> NSView? {
        if !isHidden, frame.contains(point) { return self }
        return super.hitTest(point)
    }

    override func updateTrackingAreas() {
        if let t = trackingAreaRef { removeTrackingArea(t) }
        let t = NSTrackingArea(rect: .zero, options: [.mouseEnteredAndExited, .activeInKeyWindow, .inVisibleRect], owner: self, userInfo: nil)
        addTrackingArea(t)
        trackingAreaRef = t
        super.updateTrackingAreas()
    }

    override func mouseEntered(with event: NSEvent) { hovered = true }
    override func mouseExited(with event: NSEvent) { hovered = false }

    // Absorb all mouse/scroll events over the button so nothing bubbles up to ViewerView -> remote host.
    override func mouseMoved(with event: NSEvent) {}
    override func rightMouseDown(with event: NSEvent) {}
    override func rightMouseUp(with event: NSEvent) {}
    override func rightMouseDragged(with event: NSEvent) {}
    override func otherMouseDown(with event: NSEvent) {}
    override func otherMouseUp(with event: NSEvent) {}
    override func otherMouseDragged(with event: NSEvent) {}
    override func scrollWheel(with event: NSEvent) {}

    override func mouseDown(with event: NSEvent) {
        dragStartScreenX = NSEvent.mouseLocation.x
        dragStartFrameX = frame.minX
        didDrag = false
        pressed = true
    }

    override func mouseDragged(with event: NSEvent) {
        guard let parent = superview else { return }
        let dx = NSEvent.mouseLocation.x - dragStartScreenX
        if abs(dx) > 4 { didDrag = true }
        guard didDrag else { return }
        pressed = false
        let pw = max(1, parent.bounds.width)
        let x = Self.left(center: dragStartFrameX + dx + frame.width / 2, width: frame.width, in: pw)
        edgePos = max(0.0, min(1.0, (x + frame.width / 2) / pw))
        layoutInSuperview()
    }

    override func mouseUp(with event: NSEvent) {
        let wasPressed = pressed
        pressed = false
        if didDrag {
            didDrag = false
            onEdgePosChanged?(edgePos)
            return
        }
        let p = convert(event.locationInWindow, from: nil)
        if wasPressed && bounds.contains(p) {
            onMenu?("full", self)
        }
    }
}

// MARK: - Centered Click-Through Toast

final class ToastView: NSView {
    private let label = NSTextField(labelWithString: "")
    private var hideTimer: Timer?

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        wantsLayer = true
        layer?.backgroundColor = NSColor(white: 0.08, alpha: 0.86).cgColor
        layer?.borderColor = NSColor(white: 1.0, alpha: 0.14).cgColor
        layer?.borderWidth = 0.5
        layer?.cornerRadius = 8
        isHidden = true
        alphaValue = 0

        label.font = NSFont.systemFont(ofSize: 13, weight: .medium)
        label.textColor = .white
        label.alignment = .center
        label.lineBreakMode = .byTruncatingTail
        addSubview(label)
    }

    required init?(coder: NSCoder) { fatalError() }

    override func hitTest(_ point: NSPoint) -> NSView? { nil }

    func show(_ text: String, duration: TimeInterval? = nil) {
        hideTimer?.invalidate()
        hideTimer = nil
        if text.isEmpty {
            isHidden = true
            alphaValue = 0
            return
        }
        label.stringValue = text
        layoutInSuperview()
        isHidden = false
        NSAnimationContext.runAnimationGroup { ctx in
            ctx.duration = 0.12
            animator().alphaValue = 1.0
        }
        let secs = duration ?? (text.hasSuffix("…") ? 8.0 : 2.2)
        hideTimer = Timer.scheduledTimer(withTimeInterval: secs, repeats: false) { [weak self] _ in
            guard let self else { return }
            NSAnimationContext.runAnimationGroup({ ctx in
                ctx.duration = 0.25
                self.animator().alphaValue = 0.0
            }, completionHandler: { [weak self] in
                guard let self, self.alphaValue <= 0.01 else { return }
                self.isHidden = true
            })
        }
    }

    func layoutInSuperview() {
        guard let parent = superview else { return }
        label.sizeToFit()
        let maxW = max(120, parent.bounds.width - 40)
        let w = min(maxW, ceil(label.frame.width) + 28)
        let h = ceil(label.frame.height) + 14
        let x = ((parent.bounds.width - w) / 2).rounded()
        // Below the fullscreen floating button so it never collides.
        let y = max(16, (parent.bounds.height - h - 56).rounded())
        frame = NSRect(x: x, y: y, width: w, height: h)
        label.frame = NSRect(x: 14, y: 7, width: w - 28, height: h - 14)
    }

    deinit {
        hideTimer?.invalidate()
    }
}

// MARK: - Transfer Bar

/// The file batches under way (UI_SPEC 文件互传): a dark panel at the bottom of the video, one row
/// per direction with its title and a 取消 button, a progress bar (indeterminate while the files
/// are listed) and the size / speed / time left. The rows come from Rust (files::Transfers).
/// It takes the mouse over itself only; nothing on it reaches the remote computer.
final class TransferBarView: NSView {
    typealias Row = TransferRowModel

    private static let maxWidth: CGFloat = 460
    private static let minWidth: CGFloat = 240
    private static let padX: CGFloat = 14
    private static let padY: CGFloat = 10
    fileprivate static let rowH: CGFloat = 54
    private static let rowGap: CGFloat = 8
    private static let bottomGap: CGFloat = 18

    /// The 取消 button of a row was pressed ("send" / "recv").
    var onCancel: ((String) -> Void)?
    private var rows: [TransferRowView] = []

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        wantsLayer = true
        appearance = NSAppearance(named: .darkAqua)
        layer?.backgroundColor = NSColor(white: 0.08, alpha: 0.9).cgColor
        layer?.borderColor = NSColor(white: 1.0, alpha: 0.16).cgColor
        layer?.borderWidth = 0.5
        layer?.cornerRadius = 12
        isHidden = true
    }

    required init?(coder: NSCoder) { fatalError() }

    func update(_ new: [Row]) {
        while rows.count < new.count {
            let v = TransferRowView()
            v.onCancel = { [weak self] dir in self?.onCancel?(dir) }
            addSubview(v)
            rows.append(v)
        }
        while rows.count > new.count {
            rows.removeLast().removeFromSuperview()
        }
        for (v, r) in zip(rows, new) { v.set(r) }
        isHidden = new.isEmpty
        layoutInSuperview()
    }

    /// Whether `p` (in the superview's coordinates) is on the bar.
    func covers(_ p: NSPoint) -> Bool { !isHidden && frame.contains(p) }

    func layoutInSuperview() {
        guard let parent = superview, !rows.isEmpty else { return }
        let n = CGFloat(rows.count)
        let w = max(Self.minWidth, min(Self.maxWidth, parent.bounds.width - 32))
        let h = Self.padY * 2 + n * Self.rowH + (n - 1) * Self.rowGap
        frame = NSRect(x: ((parent.bounds.width - w) / 2).rounded(), y: Self.bottomGap, width: w, height: h)
        for (k, v) in rows.enumerated() {
            let top = h - Self.padY - CGFloat(k) * (Self.rowH + Self.rowGap)
            v.frame = NSRect(x: Self.padX, y: top - Self.rowH, width: w - 2 * Self.padX, height: Self.rowH)
        }
    }

    override var acceptsFirstResponder: Bool { false }
    override func resetCursorRects() { addCursorRect(bounds, cursor: .arrow) }

    // Absorb the mouse over the bar so nothing bubbles up to ViewerView -> remote computer.
    override func mouseDown(with event: NSEvent) {}
    override func mouseUp(with event: NSEvent) {}
    override func mouseDragged(with event: NSEvent) {}
    override func mouseMoved(with event: NSEvent) {}
    override func rightMouseDown(with event: NSEvent) {}
    override func rightMouseUp(with event: NSEvent) {}
    override func rightMouseDragged(with event: NSEvent) {}
    override func otherMouseDown(with event: NSEvent) {}
    override func otherMouseUp(with event: NSEvent) {}
    override func otherMouseDragged(with event: NSEvent) {}
    override func scrollWheel(with event: NSEvent) {}
}

private final class TransferRowView: NSView {
    private let title = NSTextField(labelWithString: "")
    private let detail = NSTextField(labelWithString: "")
    private let bar = NSProgressIndicator()
    private let button = NSButton(title: "取消", target: nil, action: nil)
    private var dir = "send"
    var onCancel: ((String) -> Void)?

    init() {
        super.init(frame: .zero)
        title.font = NSFont.systemFont(ofSize: 13, weight: .medium)
        title.textColor = .white
        title.lineBreakMode = .byTruncatingMiddle
        detail.font = NSFont.monospacedDigitSystemFont(ofSize: 11, weight: .regular)
        detail.textColor = NSColor(white: 1.0, alpha: 0.62)
        detail.lineBreakMode = .byTruncatingTail
        bar.style = .bar
        bar.controlSize = .small
        bar.minValue = 0
        bar.maxValue = 1
        bar.isIndeterminate = false
        button.bezelStyle = .rounded
        button.controlSize = .small
        // Keys stay with the session view.
        button.refusesFirstResponder = true
        button.target = self
        button.action = #selector(cancelPressed)
        for v in [title, detail, bar, button] as [NSView] { addSubview(v) }
    }

    required init?(coder: NSCoder) { fatalError() }

    func set(_ r: TransferBarView.Row) {
        dir = r.dir
        title.stringValue = r.title
        detail.stringValue = r.detail
        if let f = r.fraction {
            if bar.isIndeterminate {
                bar.stopAnimation(nil)
                bar.isIndeterminate = false
            }
            bar.doubleValue = max(0, min(1, f))
        } else if !bar.isIndeterminate {
            bar.isIndeterminate = true
            bar.startAnimation(nil)
        }
        button.isEnabled = !r.cancelling
        needsLayout = true
    }

    override func layout() {
        super.layout()
        let w = bounds.width, h = bounds.height
        button.sizeToFit()
        let bw = max(56, button.frame.width)
        button.frame = NSRect(x: w - bw, y: h - 24, width: bw, height: 24)
        title.frame = NSRect(x: 0, y: h - 21, width: max(0, w - bw - 10), height: 18)
        bar.frame = NSRect(x: 0, y: 17, width: w, height: 12)
        detail.frame = NSRect(x: 0, y: 0, width: w, height: 16)
    }

    @objc private func cancelPressed() {
        button.isEnabled = false
        onCancel?(dir)
    }
}
