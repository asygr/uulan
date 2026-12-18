import CoreGraphics
import Foundation
import UulanAppleCore

/// 超级屏 on a Mac: a virtual display of the viewer's choosing that every real display mirrors, so
/// it is the only one the desktop has and macOS gathers all windows on it. The session streams it
/// (HostSessionAdapter.startSuperScreen); the real displays, showing it too, are black meanwhile
/// (PrivacyScreen.setDark).
///
/// The arrangement is changed for this app only: should it crash, macOS puts the user's back (and
/// the virtual display goes with the process).
final class SuperScreen {
    private struct Real {
        let id: CGDirectDisplayID
        /// The display it mirrored before (none: kCGNullDirectDisplay).
        let master: CGDirectDisplayID
        let origin: CGPoint
        let mode: CGDisplayMode?
    }

    private var screen: VirtualScreen?
    private let reals: [Real]
    let id: CGDirectDisplayID

    /// Blocks until the windows' new home is the only display (about a second).
    init(_ spec: VirtualScreen.Spec) throws {
        reals = VirtualScreen.realOnlineDisplays().map {
            Real(id: $0, master: CGDisplayMirrorsDisplay($0), origin: CGDisplayBounds($0).origin, mode: CGDisplayCopyDisplayMode($0))
        }
        guard !reals.isEmpty else { throw HostError.capture("no real display to gather windows from") }
        guard let made = VirtualScreen.make(spec) else { throw HostError.capture("the virtual display could not be made") }
        screen = made
        id = made.id
        let (virt, all) = (made.id, reals)
        let st = Self.configure { cfg in
            CGConfigureDisplayOrigin(cfg, virt, 0, 0)
            for r in all { CGConfigureDisplayMirrorOfDisplay(cfg, r.id, virt) }
        }
        let gathered = st == .success && Self.wait {
            CGDisplayIsMain(virt) != 0 && all.allSatisfy { CGDisplayMirrorsDisplay($0.id) == virt }
        }
        guard gathered else {
            end()
            throw HostError.capture("the displays could not mirror the virtual one (\(st.rawValue))")
        }
        log("super screen: \(made.spec) on display \(virt), mirrored by \(reals.map { "\($0.id)" }.joined(separator: ", "))")
    }

    /// The real displays as they were, the virtual one gone (macOS moves its windows to them).
    func end() {
        guard let gone = screen?.id else { return }
        let all = reals.filter { CGDisplayIsOnline($0.id) != 0 }
        let st = Self.configure { cfg in
            for r in all {
                CGConfigureDisplayMirrorOfDisplay(cfg, r.id, r.master)
                if r.master == kCGNullDirectDisplay {
                    CGConfigureDisplayOrigin(cfg, r.id, Int32(r.origin.x), Int32(r.origin.y))
                }
            }
        }
        if st != .success { log("super screen: the displays' arrangement could not be put back (\(st.rawValue))") }
        screen = nil
        let back = Self.wait {
            !VirtualScreen.activeDisplays().contains(gone)
                && all.allSatisfy { $0.master != kCGNullDirectDisplay || CGDisplayIsActive($0.id) != 0 }
        }
        // Mirroring can leave a display in another mode.
        let changed = all.filter { r in
            guard r.master == kCGNullDirectDisplay, let was = r.mode, let now = CGDisplayCopyDisplayMode(r.id) else { return false }
            return (was.width, was.height, was.pixelWidth) != (now.width, now.height, now.pixelWidth) || was.refreshRate != now.refreshRate
        }
        if !changed.isEmpty {
            _ = Self.configure { cfg in
                for r in changed {
                    CGConfigureDisplayWithDisplayMode(cfg, r.id, r.mode, nil)
                    CGConfigureDisplayOrigin(cfg, r.id, Int32(r.origin.x), Int32(r.origin.y))
                }
            }
        }
        log("super screen: off, real displays \(back ? "back" : "not all back within 5 s")")
    }

    deinit { end() }

    private static func configure(_ change: (CGDisplayConfigRef?) -> Void) -> CGError {
        var cfg: CGDisplayConfigRef?
        let st = CGBeginDisplayConfiguration(&cfg)
        guard st == .success else { return st }
        change(cfg)
        return CGCompleteDisplayConfiguration(cfg, .forAppOnly)
    }

    /// Displays change asynchronously.
    private static func wait(_ cond: () -> Bool) -> Bool {
        let deadline = Date().addingTimeInterval(5)
        while !cond() {
            if Date() > deadline { return false }
            Thread.sleep(forTimeInterval: 0.05)
        }
        return true
    }
}
