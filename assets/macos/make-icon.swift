#!/usr/bin/env swift
//
// make-icon.swift — draws the Tentakit app-icon master (1024x1024 PNG).
//
//   swift make-icon.swift out.png
//
// Big Sur-style: a full-bleed rounded rectangle on Apple's 1024 grid (824pt
// content square, ~100px margin, ~22.4% corner radius), a vertical gradient
// from the app's deep navy background into a hint of the accent blue, and a
// centred white octopus/"T" monogram — a clean geometric T whose stem splits
// into three tentacle curls at its base.
//
// Pure CoreGraphics, no assets. After editing this, run scripts/make-icns.sh to
// refresh the committed Tentakit-1024.png master and Tentakit.icns.

import CoreGraphics
import Foundation
import ImageIO
import UniformTypeIdentifiers

// --- canvas / Apple icon grid ----------------------------------------------

let canvas: CGFloat = 1024
let margin: CGFloat = 100                       // Apple's transparent gutter
let square = canvas - margin * 2                // 824pt content square
let corner = square * 0.2237                     // Big Sur continuous-ish radius
let cx = canvas / 2

// --- colour -----------------------------------------------------------------

let space = CGColorSpace(name: CGColorSpace.sRGB)!

func comps(_ r: Int, _ g: Int, _ b: Int, _ a: CGFloat = 1) -> [CGFloat] {
    [CGFloat(r) / 255, CGFloat(g) / 255, CGFloat(b) / 255, a]
}

// Gradient: deep near-black navy at the top easing into a blue that leans on
// the accent (#3b82f6) without going bright — the icon should read dark.
let gradTop = comps(0x0b, 0x0d, 0x10)      // bg0
let gradMid = comps(0x14, 0x27, 0x45)
let gradBot = comps(0x1c, 0x3d, 0x74)      // navy with a hint of accent
let glyphColor = comps(0xf3, 0xf7, 0xfd)   // near-white, faintly cool

// --- context ----------------------------------------------------------------

guard CommandLine.arguments.count >= 2 else {
    FileHandle.standardError.write("usage: swift make-icon.swift out.png\n".data(using: .utf8)!)
    exit(2)
}
let outPath = CommandLine.arguments[1]

let px = Int(canvas)
guard let ctx = CGContext(
    data: nil, width: px, height: px, bitsPerComponent: 8, bytesPerRow: 0,
    space: space, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
) else {
    FileHandle.standardError.write("failed to create context\n".data(using: .utf8)!)
    exit(1)
}

ctx.setAllowsAntialiasing(true)
ctx.setShouldAntialias(true)
ctx.interpolationQuality = .high

// --- rounded-rect tile + gradient -------------------------------------------

let tileRect = CGRect(x: margin, y: margin, width: square, height: square)
let tile = CGPath(roundedRect: tileRect, cornerWidth: corner, cornerHeight: corner, transform: nil)

ctx.saveGState()
ctx.addPath(tile)
ctx.clip()

let gradient = CGGradient(
    colorSpace: space,
    colorComponents: gradTop + gradMid + gradBot,
    locations: [0.0, 0.55, 1.0],
    count: 3
)!
// y-up: draw from the top of the tile down to the bottom.
ctx.drawLinearGradient(
    gradient,
    start: CGPoint(x: cx, y: margin + square),
    end: CGPoint(x: cx, y: margin),
    options: []
)

// A soft accent glow rising from the lower third, kept subtle.
let glow = CGGradient(
    colorSpace: space,
    colorComponents: comps(0x3b, 0x82, 0xf6, 0.22) + comps(0x3b, 0x82, 0xf6, 0.0),
    locations: [0.0, 1.0],
    count: 2
)!
ctx.drawRadialGradient(
    glow,
    startCenter: CGPoint(x: cx, y: margin + square * 0.30), startRadius: 0,
    endCenter: CGPoint(x: cx, y: margin + square * 0.30), endRadius: square * 0.55,
    options: []
)
ctx.restoreGState()

// --- glyph: the octopus "T" -------------------------------------------------

let stroke: CGFloat = 62
ctx.setLineCap(.round)
ctx.setLineJoin(.round)
ctx.setLineWidth(stroke)
ctx.setStrokeColor(red: glyphColor[0], green: glyphColor[1], blue: glyphColor[2], alpha: glyphColor[3])

// Mirror a point across the vertical centre line.
func mir(_ p: CGPoint) -> CGPoint { CGPoint(x: 2 * cx - p.x, y: p.y) }

// The whole glyph is nudged down a touch so it reads optically centred in the
// tile (the heavy crossbar sits up top, so true-centre looks high).
let dy: CGFloat = -18

// The T. Bar across the top, stem down the middle. y-up: larger y = higher.
let barY: CGFloat = 700 + dy
let barHalf: CGFloat = 150
let stemBaseY: CGFloat = 476 + dy

let tee = CGMutablePath()
tee.move(to: CGPoint(x: cx - barHalf, y: barY))
tee.addLine(to: CGPoint(x: cx + barHalf, y: barY))
tee.move(to: CGPoint(x: cx, y: barY))
tee.addLine(to: CGPoint(x: cx, y: stemBaseY))
ctx.addPath(tee)
ctx.strokePath()

// Tentacles: three arms fanning from the stem base. Each is its own subpath so
// its tip gets a round cap. The outer arms sweep wide, ease down, then their
// tips crook back up — an open curl (never closing into a loop, which would
// trap a background dot) that reads as an octopus arm. A short centre arm keeps
// the mark grounded. Left is drawn explicitly; right is its mirror.
func tentacleLeft() -> CGMutablePath {
    let p = CGMutablePath()
    p.move(to: CGPoint(x: cx, y: stemBaseY))
    // sweep out wide and down to the left
    p.addCurve(to: CGPoint(x: 342, y: 372 + dy),
               control1: CGPoint(x: 458, y: 448 + dy),
               control2: CGPoint(x: 392, y: 388 + dy))
    // round the low point of the arm
    p.addCurve(to: CGPoint(x: 286, y: 380 + dy),
               control1: CGPoint(x: 314, y: 362 + dy),
               control2: CGPoint(x: 296, y: 366 + dy))
    // tip crooks back up and outward — an open curl, kept clear of the arm
    p.addCurve(to: CGPoint(x: 306, y: 456 + dy),
               control1: CGPoint(x: 274, y: 398 + dy),
               control2: CGPoint(x: 284, y: 442 + dy))
    return p
}

func tentacleCenter() -> CGMutablePath {
    let p = CGMutablePath()
    p.move(to: CGPoint(x: cx, y: stemBaseY))
    // a short straight arm with a rounded tip
    p.addCurve(to: CGPoint(x: cx, y: 372 + dy),
               control1: CGPoint(x: cx, y: 440 + dy),
               control2: CGPoint(x: cx, y: 396 + dy))
    return p
}

let left = tentacleLeft()
ctx.addPath(left)
ctx.strokePath()

let right = CGMutablePath()
right.addPath(left, transform: CGAffineTransform(scaleX: -1, y: 1).translatedBy(x: -canvas, y: 0))
ctx.addPath(right)
ctx.strokePath()

ctx.addPath(tentacleCenter())
ctx.strokePath()

// --- write PNG --------------------------------------------------------------

guard let image = ctx.makeImage() else {
    FileHandle.standardError.write("failed to render image\n".data(using: .utf8)!)
    exit(1)
}
let url = URL(fileURLWithPath: outPath)
guard let dest = CGImageDestinationCreateWithURL(url as CFURL, UTType.png.identifier as CFString, 1, nil) else {
    FileHandle.standardError.write("failed to create PNG destination\n".data(using: .utf8)!)
    exit(1)
}
CGImageDestinationAddImage(dest, image, nil)
guard CGImageDestinationFinalize(dest) else {
    FileHandle.standardError.write("failed to write PNG\n".data(using: .utf8)!)
    exit(1)
}
print("wrote \(outPath) (\(px)x\(px))")
