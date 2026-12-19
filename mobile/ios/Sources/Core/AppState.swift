import Foundation
import SwiftUI
import UIKit
import UulanAppleCore

// MARK: - Mobile Control Preferences

enum TouchInputMode: String, CaseIterable, Codable, Identifiable {
    case trackpad
    case directTouch

    var id: String { rawValue }

    var label: String {
        switch self {
        case .trackpad: return "触控板模式"
        case .directTouch: return "直触模式"
        }
    }

    var shortLabel: String {
        switch self {
        case .trackpad: return "触控板"
        case .directTouch: return "直触"
        }
    }

    var description: String {
        switch self {
        case .trackpad: return "单指移动光标、轻点左键、长按后拖动、双指轻点右键、双指滚轮、三指中键"
        case .directTouch: return "手指点击位置直接作为鼠标左键位置，适合快速点击按钮与表单"
        }
    }
}

enum AppAppearance: String, CaseIterable, Codable, Identifiable {
    case system = "System"
    case light = "Light"
    case dark = "Dark"

    var id: String { rawValue }

    var label: String {
        switch self {
        case .system: return "跟随系统"
        case .light: return "浅色"
        case .dark: return "深色"
        }
    }

    var colorScheme: ColorScheme? {
        switch self {
        case .system: return nil
        case .light: return .light
        case .dark: return .dark
        }
    }
}

struct MobileControlPrefs: Equatable, Codable {
    var defaultInputMode: TouchInputMode = .trackpad
    var pointerSensitivity: Double = 1.0
    var naturalScroll: Bool = true
    var hapticFeedback: Bool = true
    var keepScreenAwake: Bool = true
    var showTouchCursor: Bool = true

    private static let storageKey = "uulan.mobile.controlPrefs"

    static func load() -> MobileControlPrefs {
        guard let data = UserDefaults.standard.data(forKey: storageKey),
              let prefs = try? JSONDecoder().decode(MobileControlPrefs.self, from: data)
        else { return MobileControlPrefs() }
        return prefs
    }

    func save() {
        if let data = try? JSONEncoder().encode(self) {
            UserDefaults.standard.set(data, forKey: Self.storageKey)
        }
    }
}

// MARK: - Connection Preset

enum ConnectionPreset: String, CaseIterable, Identifiable {
    case officeSmooth
    case balanced120
    case gaming144
    case crispText444

    var id: String { rawValue }

    var title: String {
        switch self {
        case .officeSmooth: return "省流"
        case .balanced120: return "高帧日常"
        case .gaming144: return "最高帧率"
        case .crispText444: return hevc444Supported() ? "4:4:4 清晰文字" : "原画 90fps"
        }
    }

    var subtitle: String {
        switch self {
        case .officeSmooth: return "60 fps · 流畅 · 自动编码"
        case .balanced120: return "120 fps · 超清 · 自动编码"
        case .gaming144: return "144 fps · 原画 · 自动编码"
        case .crispText444: return hevc444Supported() ? "90 fps · 原画 · HEVC 4:4:4" : "90 fps · 原画 · 自动编码"
        }
    }

    func apply(to settings: inout UulanConnectionSettings) {
        switch self {
        case .officeSmooth:
            settings.fps = 60
            settings.quality = .smooth
            settings.codec = .auto
            settings.chroma444 = false
        case .balanced120:
            settings.fps = 120
            settings.quality = .ultra
            settings.codec = .auto
            settings.chroma444 = false
        case .gaming144:
            settings.fps = 144
            settings.quality = .original
            settings.codec = .auto
            settings.chroma444 = false
        case .crispText444:
            settings.fps = 90
            settings.quality = .original
            settings.codec = .auto
            settings.chroma444 = hevc444Supported()
        }
    }
}

// MARK: - App State

@MainActor
final class AppState: ObservableObject {
    @Published var config: UulanMobileConfig
    @Published var mobilePrefs: MobileControlPrefs {
        didSet { mobilePrefs.save() }
    }
    @Published var discoveredHosts: [DiscoveredHost] = []
    @Published var isDiscovering = false
    @Published var isConnecting = false
    @Published var connectError: String?
    @Published var activeSession: SessionViewModel?
    /// 检查更新（自己是 ObservableObject：看它的界面直接观察它）。
    let updates = UpdateChecker()

    private var connectionEpoch: UInt64 = 0
    private var saveConfigWork: DispatchWorkItem?
    private var savePrefsWork: DispatchWorkItem?

    init() {
        MobileBridge.initialize()
        var loaded = MobileBridge.loadConfig()
        var changed = false
        if !hevcDecodeSupported() && loaded.settings.codec == UulanCodecPref.hevc.rawValue {
            loaded.settings.codec = UulanCodecPref.auto.rawValue
            changed = true
        }
        if (!hevc444Supported() || loaded.settings.codec == UulanCodecPref.h264.rawValue) && loaded.settings.chroma444 {
            loaded.settings.chroma444 = false
            changed = true
        }
        if changed {
            MobileBridge.saveConfig(loaded)
        }
        self.config = loaded
        self.mobilePrefs = MobileControlPrefs.load()
        // Landscape: sessions are watched sideways.
        let px = UIScreen.main.nativeBounds.size
        ViewerSession.localScreen = (
            Int(max(px.width, px.height)), Int(min(px.width, px.height)), Int(UIScreen.main.nativeScale * 100)
        )
    }

    var connectionSettings: UulanConnectionSettings {
        get { config.settings.connectionSettings }
        set {
            var sanitized = newValue
            if !hevcDecodeSupported() && sanitized.codec == .hevc {
                sanitized.codec = .auto
            }
            if !hevc444Supported() || sanitized.codec == .h264 {
                sanitized.chroma444 = false
            }
            config.settings.apply(sanitized)
            saveConfigDebounced()
        }
    }

    var appearance: AppAppearance {
        get { AppAppearance(rawValue: config.ui.appearance) ?? .system }
        set {
            config.ui.appearance = newValue.rawValue
            MobileBridge.saveConfig(config)
        }
    }

    var showStats: Bool {
        get { config.settings.showStats }
        set {
            config.settings.showStats = newValue
            MobileBridge.saveConfig(config)
        }
    }

    func saveConfig() {
        saveConfigWork?.cancel()
        let snapshot = config
        DispatchQueue.global(qos: .utility).async {
            MobileBridge.saveConfig(snapshot)
        }
    }

    func saveConfigDebounced() {
        saveConfigWork?.cancel()
        let snapshot = config
        let work = DispatchWorkItem {
            MobileBridge.saveConfig(snapshot)
        }
        saveConfigWork = work
        DispatchQueue.global(qos: .utility).asyncAfter(deadline: .now() + 0.15, execute: work)
    }

    func refreshDiscovery() {
        guard !isDiscovering else { return }
        isDiscovering = true
        let saved = config.hosts
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let found = MobileBridge.discover(port: 47800, saved: saved, timeoutMs: 800)
            DispatchQueue.main.async {
                guard let self else { return }
                self.discoveredHosts = found
                self.isDiscovering = false
            }
        }
    }

    /// Parses "192.168.1.20" or "192.168.1.20:47800" into (host, port).
    static func parseAddress(_ raw: String, defaultPort: UInt16 = 47800) -> (host: String, port: UInt16)? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }
        // IPv6 [addr]:port
        if trimmed.hasPrefix("["), let closeIdx = trimmed.firstIndex(of: "]") {
            let host = String(trimmed[trimmed.index(after: trimmed.startIndex)..<closeIdx])
            let rest = trimmed[trimmed.index(after: closeIdx)...]
            if rest.hasPrefix(":"), let p = UInt16(rest.dropFirst()), p > 0 {
                return (host, p)
            }
            return host.isEmpty ? nil : (host, defaultPort)
        }
        let colons = trimmed.filter { $0 == ":" }.count
        if colons == 1, let idx = trimmed.lastIndex(of: ":") {
            let host = String(trimmed[..<idx]).trimmingCharacters(in: .whitespaces)
            let portStr = String(trimmed[trimmed.index(after: idx)...]).trimmingCharacters(in: .whitespaces)
            if let p = UInt16(portStr), p > 0, !host.isEmpty {
                return (host, p)
            }
            return nil
        }
        return (trimmed, defaultPort)
    }

    func savedHost(addr: String, port: UInt16) -> SavedHostEntry? {
        config.hosts.first { $0.addr == addr && $0.port == port }
    }

    func forgetHost(_ host: SavedHostEntry) {
        config.hosts.removeAll { $0.addr == host.addr && $0.port == host.port }
        saveConfig()
    }

    func connect(
        rawAddress: String,
        password: String,
        displayId: UInt32 = 0,
        nativeSize: (width: Int, height: Int)? = nil,
        rememberPassword: Bool = true,
        overrideSettings: UulanConnectionSettings? = nil
    ) {
        guard let parsed = Self.parseAddress(rawAddress) else {
            connectError = "请输入有效的 IP 地址或 IP:端口"
            return
        }
        guard !password.isEmpty else {
            connectError = "请输入连接密码"
            return
        }
        connectError = nil
        isConnecting = true
        connectionEpoch &+= 1
        let epoch = connectionEpoch

        var settings = overrideSettings ?? connectionSettings
        if !hevcDecodeSupported() && settings.codec == .hevc {
            settings.codec = .auto
        }
        if !hevc444Supported() || settings.codec == .h264 {
            settings.chroma444 = false
        }
        let resolvedNative: (width: Int, height: Int)? = nativeSize ?? {
            guard let host = discoveredHosts.first(where: { $0.addr == parsed.host && $0.port == parsed.port }) else {
                return nil
            }
            let disp = host.displays.first(where: { $0.id == displayId })
                ?? host.displays.first(where: { $0.main })
                ?? host.displays.first
            return disp.map { ($0.width, $0.height) }
        }()
        let params = settings.toViewerParams(
            host: parsed.host,
            port: parsed.port,
            password: password,
            displayId: displayId,
            nativeSize: resolvedNative
        )

        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            do {
                let session = try ViewerSession.connect(params)
                DispatchQueue.main.async {
                    guard let self, self.connectionEpoch == epoch else {
                        session.close()
                        return
                    }
                    self.isConnecting = false
                    let entry = SavedHostEntry(
                        addr: parsed.host,
                        port: parsed.port,
                        name: session.info.hostName.isEmpty ? parsed.host : session.info.hostName,
                        password: rememberPassword ? password : "",
                        displayId: session.info.displayId,
                        lastUsed: UInt64(Date().timeIntervalSince1970),
                        os: session.info.hostOS
                    )
                    self.rememberHost(entry)
                    let vm = SessionViewModel(
                        session: session,
                        initialSettings: settings,
                        mobilePrefs: self.mobilePrefs,
                        showStats: self.config.settings.showStats,
                        onSettingsChanged: { [weak self] updated, showStats in
                            guard let self else { return }
                            self.config.settings.apply(updated)
                            self.config.settings.showStats = showStats
                            self.saveConfig()
                        },
                        onMobilePrefsChanged: { [weak self] prefs in
                            self?.mobilePrefs = prefs
                        },
                        onClosed: { [weak self] reason in
                            guard let self else { return }
                            self.activeSession = nil
                            if let reason, !reason.isEmpty {
                                self.connectError = reason
                            }
                        }
                    )
                    self.activeSession = vm
                }
            } catch {
                DispatchQueue.main.async {
                    guard let self, self.connectionEpoch == epoch else { return }
                    self.isConnecting = false
                    self.connectError = "\(error)"
                }
            }
        }
    }

    func cancelConnecting() {
        connectionEpoch &+= 1
        isConnecting = false
    }

    private func rememberHost(_ host: SavedHostEntry) {
        config.hosts.removeAll { $0.addr == host.addr && $0.port == host.port }
        config.hosts.insert(host, at: 0)
        if config.hosts.count > 20 {
            config.hosts.removeLast(config.hosts.count - 20)
        }
        saveConfig()
    }
}
