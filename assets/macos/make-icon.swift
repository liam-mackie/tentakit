#!/usr/bin/env swift
//
// make-icon.swift — draws the Tentakit app-icon master (1024x1024 PNG).
//
//   swift make-icon.swift out.png mascot.png
//
// Big Sur-style: a full-bleed rounded rectangle on Apple's 1024 grid (824pt
// content square, ~100px margin, ~22.4% corner radius), a vertical gradient
// from the app's deep navy background into a hint of the accent blue, with the
// Tentakit mascot (assets/brand/tentakit.png) centred on the tile by its
// visible (alpha) bounding box.
//
// After editing this, run scripts/make-icns.sh to refresh the committed
// Tentakit-1024.png master and Tentakit.icns.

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

// --- context ----------------------------------------------------------------

guard CommandLine.arguments.count >= 3 else {
    FileHandle.standardError.write(
        "usage: swift make-icon.swift out.png mascot.png\n".data(using: .utf8)!)
    exit(2)
}
let outPath = CommandLine.arguments[1]
let mascotPath = CommandLine.arguments[2]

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

// --- mascot -------------------------------------------------------------------

guard let mascotSource = CGImageSourceCreateWithURL(
    URL(fileURLWithPath: mascotPath) as CFURL, nil),
    let mascot = CGImageSourceCreateImageAtIndex(mascotSource, 0, nil)
else {
    FileHandle.standardError.write("failed to read mascot \(mascotPath)\n".data(using: .utf8)!)
    exit(1)
}

// The visible bounding box of the artwork in unit coordinates (y-up), found by
// scanning the alpha of a small render so the full-resolution source stays
// cheap. Centring on this — not the PNG canvas — keeps the mascot optically
// placed however the source file is padded.
func alphaBBox(of image: CGImage, scan: Int = 256) -> CGRect {
    var alpha = [UInt8](repeating: 0, count: scan * scan)
    let scanCtx = CGContext(
        data: &alpha, width: scan, height: scan, bitsPerComponent: 8, bytesPerRow: scan,
        space: CGColorSpace?.none,
        bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.alphaOnly.rawValue)
    )!
    scanCtx.interpolationQuality = .low
    scanCtx.draw(image, in: CGRect(x: 0, y: 0, width: scan, height: scan))

    var (minX, minY, maxX, maxY) = (scan, scan, -1, -1)
    for y in 0..<scan {
        for x in 0..<scan where alpha[y * scan + x] > 16 {
            minX = min(minX, x); maxX = max(maxX, x)
            minY = min(minY, y); maxY = max(maxY, y)
        }
    }
    guard maxX >= 0 else { return CGRect(x: 0, y: 0, width: 1, height: 1) }
    // Buffer rows are top-down; flip to the y-up space everything else uses.
    return CGRect(
        x: CGFloat(minX) / CGFloat(scan),
        y: CGFloat(scan - 1 - maxY) / CGFloat(scan),
        width: CGFloat(maxX - minX + 1) / CGFloat(scan),
        height: CGFloat(maxY - minY + 1) / CGFloat(scan)
    )
}

// Scale so the artwork's longer side spans ~72% of the tile — the Big Sur
// sweet spot for a full-colour subject on a tile — and centre its bounding
// box on the tile, nudged down a touch (the hard hat reads heavier than the
// tentacles, so true-centre looks high).
let bbox = alphaBBox(of: mascot)
let content = square * 0.72
let drawSize = content / max(bbox.width, bbox.height)
let dy: CGFloat = -10
let origin = CGPoint(
    x: cx - (bbox.midX * drawSize),
    y: cx + dy - (bbox.midY * drawSize)
)
ctx.draw(mascot, in: CGRect(x: origin.x, y: origin.y, width: drawSize, height: drawSize))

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
