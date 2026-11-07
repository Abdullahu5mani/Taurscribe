// Renders Taurscribe's tray (menu-bar / notification-area) icons and the app
// icon from the nib mark, so the status icon is recognisably Taurscribe's
// instead of a generic microphone. Run on a Mac:
//
//   swift scripts/make_tray_icons.swift
//
// Every state is the nib; anything other than "ready" adds a small badge in
// the bottom-right corner.
//
// macOS  mac-<state>.png, 44 px (22 pt @2x). Monochrome icons are black and
//        set as template images, so macOS tints them for light/dark menu bars.
//        Coloured ones draw the nib grey (readable on both bars) with a
//        coloured badge.
// Windows/Linux  win-<state>-dark.png (white, dark taskbars) and
//        -light.png (black, light taskbars), or win-<state>.png when coloured;
//        32 px.
// App icon  src-tauri/icons/app-icon.png (1024 px) and app-icon.svg: a paper
//        nib on an ink tile. `bunx tauri icon src-tauri/icons/app-icon.png`
//        then makes every platform's sizes from it.

import AppKit

let root = URL(fileURLWithPath: CommandLine.arguments.count > 1 ? CommandLine.arguments[1] : "src-tauri/icons")
let tray = root.appendingPathComponent("tray")
try? FileManager.default.createDirectory(at: tray, withIntermediateDirectories: true)

func rgb(_ hex: UInt32) -> NSColor {
    NSColor(srgbRed: CGFloat((hex >> 16) & 0xff) / 255, green: CGFloat((hex >> 8) & 0xff) / 255,
            blue: CGFloat(hex & 0xff) / 255, alpha: 1)
}
let ink = rgb(0x1C1B19), paper = rgb(0xF4F1EA), vermilion = rgb(0xD9472B)
let red = rgb(0xE5372B), orange = rgb(0xF08A24), green = rgb(0x2FA866), grey = rgb(0x8E8E93)

// The nib from the logo, in a 64-unit box, y down (as in the SVG).
func nibPath() -> NSBezierPath {
    let p = NSBezierPath()
    p.move(to: NSPoint(x: 21, y: 6)); p.line(to: NSPoint(x: 43, y: 6))
    p.curve(to: NSPoint(x: 47, y: 10), controlPoint1: NSPoint(x: 45.2, y: 6), controlPoint2: NSPoint(x: 47, y: 7.8))
    p.line(to: NSPoint(x: 47, y: 25.5))
    p.curve(to: NSPoint(x: 40.6, y: 38.6), controlPoint1: NSPoint(x: 47, y: 30.5), controlPoint2: NSPoint(x: 44.2, y: 34.2))
    p.line(to: NSPoint(x: 32.9, y: 57.6))
    p.curve(to: NSPoint(x: 31.1, y: 57.6), controlPoint1: NSPoint(x: 32.6, y: 58.4), controlPoint2: NSPoint(x: 31.4, y: 58.4))
    p.line(to: NSPoint(x: 23.4, y: 38.6))
    p.curve(to: NSPoint(x: 17, y: 25.5), controlPoint1: NSPoint(x: 19.8, y: 34.2), controlPoint2: NSPoint(x: 17, y: 30.5))
    p.line(to: NSPoint(x: 17, y: 10))
    p.curve(to: NSPoint(x: 21, y: 6), controlPoint1: NSPoint(x: 17, y: 7.8), controlPoint2: NSPoint(x: 18.8, y: 6))
    p.close()
    return p
}

/// Maps the 64-unit, y-down nib box onto `rect` (y up).
func place(_ rect: NSRect) -> AffineTransform {
    var t = AffineTransform()
    t.translate(x: rect.minX, y: rect.maxY)
    t.scale(x: rect.width / 64, y: -rect.height / 64)
    return t
}

/// The nib with its sound-wave slits and ink hole cut out (`bars` 3 or 4).
func drawNib(in rect: NSRect, color: NSColor, bars: Int, outline: Bool = false) {
    let t = place(rect)
    let nib = nibPath(); nib.transform(using: t)
    color.set()
    if outline {
        nib.lineWidth = rect.width * 3.6 / 64
        nib.lineJoinStyle = .round
        nib.stroke()
        return
    }
    nib.fill()
    let ctx = NSGraphicsContext.current!
    ctx.compositingOperation = .clear
    // The logo's even sound wave: three bars small, five large.
    let xs: [CGFloat] = bars == 5 ? [24, 28, 32, 36, 40] : [26, 32, 38]
    let half: [CGFloat] = bars == 5 ? [2, 6, 9, 6, 2] : [4, 8.5, 4]
    for (x, h) in zip(xs, half) {
        let slit = NSBezierPath()
        slit.move(to: NSPoint(x: x, y: 20 - h)); slit.line(to: NSPoint(x: x, y: 20 + h))
        slit.transform(using: t)
        slit.lineWidth = rect.width * (bars == 5 ? 2.6 : 3.8) / 64
        slit.lineCapStyle = .round
        slit.stroke()
    }
    let hole = NSBezierPath(ovalIn: NSRect(x: 29, y: 35, width: 6, height: 6)); hole.transform(using: t)
    hole.fill()
    // The nib's split, from the ink hole to the tip.
    let split = NSBezierPath(); split.move(to: NSPoint(x: 32, y: 40)); split.line(to: NSPoint(x: 32, y: 54))
    split.transform(using: t); split.lineWidth = rect.width * 2.2 / 64; split.lineCapStyle = .round
    split.stroke()
    ctx.compositingOperation = .sourceOver
}

enum Badge {
    case none, dot(NSColor), symbol(String, NSColor?)
    var isNone: Bool { if case .none = self { return true }; return false }
}

/// A badge in the bottom-right corner, with a transparent gap around it.
func drawBadge(_ badge: Badge, px: CGFloat, mono: NSColor) {
    let r = px * 0.23
    let c = NSPoint(x: px - r - px * 0.01, y: r + px * 0.01)
    let gap = px * 0.06
    let ctx = NSGraphicsContext.current!
    if case .none = badge { return }
    ctx.compositingOperation = .clear
    NSBezierPath(ovalIn: NSRect(x: c.x - r - gap, y: c.y - r - gap, width: 2 * (r + gap), height: 2 * (r + gap))).fill()
    ctx.compositingOperation = .sourceOver
    switch badge {
    case .none: break
    case .dot(let colour):
        colour.setFill()
        NSBezierPath(ovalIn: NSRect(x: c.x - r, y: c.y - r, width: 2 * r, height: 2 * r)).fill()
    case .symbol(let name, let colour):
        guard let img = NSImage(systemSymbolName: name, accessibilityDescription: nil) else { fatalError("no SF Symbol \(name)") }
        if let colour {
            // White glyph on a coloured disc.
            colour.setFill()
            NSBezierPath(ovalIn: NSRect(x: c.x - r, y: c.y - r, width: 2 * r, height: 2 * r)).fill()
            let cfg = NSImage.SymbolConfiguration(pointSize: r * 1.15, weight: .heavy).applying(.init(paletteColors: [.white]))
            let g = img.withSymbolConfiguration(cfg)!
            let s = g.size
            g.draw(in: NSRect(x: c.x - s.width / 2, y: c.y - s.height / 2, width: s.width, height: s.height))
        } else {
            let cfg = NSImage.SymbolConfiguration(pointSize: r * 1.7, weight: .bold).applying(.init(paletteColors: [mono]))
            let g = img.withSymbolConfiguration(cfg)!
            let s = g.size
            g.draw(in: NSRect(x: c.x - s.width / 2, y: c.y - s.height / 2, width: s.width, height: s.height))
        }
    }
}

func canvas(_ px: Int, _ draw: () -> Void) -> Data {
    let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: px, pixelsHigh: px, bitsPerSample: 8,
                               samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
                               colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
    NSGraphicsContext.saveGraphicsState()
    NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
    NSGraphicsContext.current!.imageInterpolation = .high
    draw()
    NSGraphicsContext.restoreGraphicsState()
    return rep.representation(using: .png, properties: [:])!
}

/// One tray icon: the nib (filled or outline) plus its badge.
func trayIcon(px: Int, nib: NSColor, badge: Badge, outline: Bool) -> Data {
    canvas(px) {
        let s = CGFloat(px)
        // The nib box is 64 units with the nib spanning x 17–47, y 6–58.
        // The nib box is 64 units; the nib spans y 6–58, so 1.08 fills ~88% of the height.
        let box = s * 1.08
        let rect = NSRect(x: (s - box) / 2 - (badge.isNone ? 0 : s * 0.1), y: (s - box) / 2 + s * 0.005, width: box, height: box)
        drawNib(in: rect, color: nib, bars: 3, outline: outline)
        drawBadge(badge, px: s, mono: nib)
    }
}

// state id, badge, outline nib, coloured (keeps its colours; not a template)
let states: [(String, Badge, Bool)] = [
    ("ready", .none, false),
    ("model-unloaded", .symbol("moon.fill", nil), true),
    ("no-model", .symbol("arrow.down", nil), true),
    ("downloading", .symbol("arrow.down", nil), false),
    ("loading-model", .symbol("ellipsis", nil), false),
    ("dictating", .dot(red), false),
    ("paused", .symbol("pause.fill", orange), false),
    ("processing-speech", .symbol("ellipsis", nil), false),
    ("grammar", .symbol("textformat", nil), false),
    ("done", .symbol("checkmark", green), false),
    ("nothing-heard", .symbol("questionmark", orange), false),
    ("paste-failed", .symbol("exclamationmark", orange), false),
    ("error", .symbol("exclamationmark", red), false),
    ("mic-blocked", .symbol("mic.slash.fill", red), false),
    ("processing-meeting", .symbol("person.2.fill", nil), false),
    ("processing-file", .symbol("doc.fill", nil), false),
    ("cancelled", .symbol("xmark", nil), false),
    ("call", .none, false),
]

func coloured(_ b: Badge) -> Bool {
    switch b { case .dot: return true; case .symbol(_, let c): return c != nil; case .none: return false }
}

for (id, badge, outline) in states {
    if coloured(badge) {
        try! trayIcon(px: 44, nib: grey, badge: badge, outline: outline).write(to: tray.appendingPathComponent("mac-\(id).png"))
        try! trayIcon(px: 32, nib: grey, badge: badge, outline: outline).write(to: tray.appendingPathComponent("win-\(id).png"))
    } else {
        try! trayIcon(px: 44, nib: .black, badge: badge, outline: outline).write(to: tray.appendingPathComponent("mac-\(id).png"))
        try! trayIcon(px: 32, nib: .white, badge: badge, outline: outline).write(to: tray.appendingPathComponent("win-\(id)-dark.png"))
        try! trayIcon(px: 32, nib: .black, badge: badge, outline: outline).write(to: tray.appendingPathComponent("win-\(id)-light.png"))
    }
    print(id)
}

// App icon: a flat paper nib on an ink tile, the ink hole in vermilion.
let appIcon = canvas(1024) {
    let tile = NSBezierPath(roundedRect: NSRect(x: 100, y: 100, width: 824, height: 824), xRadius: 185, yRadius: 185)
    ink.setFill(); tile.fill()
    let rect = NSRect(x: 512 - 330, y: 512 - 330 - 8, width: 660, height: 660)
    let t = place(rect)
    let nib = nibPath(); nib.transform(using: t)
    paper.setFill(); nib.fill()
    // The sound wave, in the tile's ink.
    for (x, h) in zip([24, 28, 32, 36, 40] as [CGFloat], [2, 6, 9, 6, 2] as [CGFloat]) {
        let slit = NSBezierPath()
        slit.move(to: NSPoint(x: x, y: 20 - h)); slit.line(to: NSPoint(x: x, y: 20 + h))
        slit.transform(using: t)
        slit.lineWidth = 660 * 2.5 / 64; slit.lineCapStyle = .round
        ink.setStroke(); slit.stroke()
    }
    let hole = NSBezierPath(ovalIn: NSRect(x: 28.6, y: 35.6, width: 6.8, height: 6.8)); hole.transform(using: t)
    vermilion.setFill(); hole.fill()
    let split = NSBezierPath(); split.move(to: NSPoint(x: 32, y: 42.4)); split.line(to: NSPoint(x: 32, y: 54))
    split.transform(using: t); split.lineWidth = 660 * 1.6 / 64; split.lineCapStyle = .round
    ink.setStroke(); split.stroke()
}
try! appIcon.write(to: root.appendingPathComponent("app-icon.png"))
print("app-icon.png")
