#!/usr/bin/env swift
//
// make-shadow.swift — traces the mascot's alpha channel into the monochrome
// silhouette SVG the app tints in-app (the editor watermark and the settings
// footer mark).
//
//   swift make-shadow.swift tentakit.png tentakit-shadow.svg
//
// The mascot is rendered onto a coarse grid, thresholded, and its boundary
// (holes included — the wrench mouth, the cup handle) walked into closed
// loops, which are then corner-cut smooth and decimated. The output is a
// single `currentColor` path with a tight viewBox, so callers size and tint
// it freely. Rerun after replacing assets/brand/tentakit.png.

import CoreGraphics
import Foundation
import ImageIO

guard CommandLine.arguments.count >= 3 else {
    FileHandle.standardError.write(
        "usage: swift make-shadow.swift in.png out.svg\n".data(using: .utf8)!)
    exit(2)
}
let inPath = CommandLine.arguments[1]
let outPath = CommandLine.arguments[2]

guard let source = CGImageSourceCreateWithURL(URL(fileURLWithPath: inPath) as CFURL, nil),
    let image = CGImageSourceCreateImageAtIndex(source, 0, nil)
else {
    FileHandle.standardError.write("failed to read \(inPath)\n".data(using: .utf8)!)
    exit(1)
}

// --- alpha grid ---------------------------------------------------------------

// Fine enough that the staircase disappears under smoothing at watermark size,
// coarse enough that antialiased edge fuzz thresholds away cleanly.
let grid = 512

var alpha = [UInt8](repeating: 0, count: grid * grid)
let ctx = CGContext(
    data: &alpha, width: grid, height: grid, bitsPerComponent: 8, bytesPerRow: grid,
    space: CGColorSpace?.none,
    bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.alphaOnly.rawValue)
)!
ctx.interpolationQuality = .high
ctx.draw(image, in: CGRect(x: 0, y: 0, width: grid, height: grid))

// Buffer rows are top-down, which is already SVG's orientation.
func filled(_ x: Int, _ y: Int) -> Bool {
    x >= 0 && y >= 0 && x < grid && y < grid && alpha[y * grid + x] >= 128
}

// --- boundary loops -----------------------------------------------------------

// Directed lattice edges around every filled pixel with an empty neighbour,
// oriented so consecutive edges share endpoints; chaining them yields closed
// loops, with holes emerging as their own loops (evenodd fill sorts them out).
struct P: Hashable { var x: Int; var y: Int }
var edges: [P: [P]] = [:]  // start -> ends

for y in 0..<grid {
    for x in 0..<grid where filled(x, y) {
        if !filled(x, y - 1) { edges[P(x: x, y: y), default: []].append(P(x: x + 1, y: y)) }
        if !filled(x + 1, y) { edges[P(x: x + 1, y: y), default: []].append(P(x: x + 1, y: y + 1)) }
        if !filled(x, y + 1) { edges[P(x: x + 1, y: y + 1), default: []].append(P(x: x, y: y + 1)) }
        if !filled(x - 1, y) { edges[P(x: x, y: y + 1), default: []].append(P(x: x, y: y)) }
    }
}

var loops: [[CGPoint]] = []
while let start = edges.keys.first {
    var loop: [P] = [start]
    var at = start
    while let next = edges[at]?.popLast() {
        if edges[at]?.isEmpty == true { edges.removeValue(forKey: at) }
        if next == start { break }
        loop.append(next)
        at = next
    }
    if loop.count >= 8 {
        loops.append(loop.map { CGPoint(x: CGFloat($0.x), y: CGFloat($0.y)) })
    }
}

// --- smooth + decimate ----------------------------------------------------------

// Drop midpoints of straight runs.
func collinear(_ pts: [CGPoint]) -> [CGPoint] {
    pts.indices.filter { i in
        let a = pts[(i + pts.count - 1) % pts.count]
        let b = pts[i]
        let c = pts[(i + 1) % pts.count]
        return (b.x - a.x) * (c.y - a.y) != (b.y - a.y) * (c.x - a.x)
    }.map { pts[$0] }
}

// One pass of Chaikin corner cutting on a closed loop.
func chaikin(_ pts: [CGPoint]) -> [CGPoint] {
    var out: [CGPoint] = []
    out.reserveCapacity(pts.count * 2)
    for i in pts.indices {
        let a = pts[i]
        let b = pts[(i + 1) % pts.count]
        out.append(CGPoint(x: a.x * 0.75 + b.x * 0.25, y: a.y * 0.75 + b.y * 0.25))
        out.append(CGPoint(x: a.x * 0.25 + b.x * 0.75, y: a.y * 0.25 + b.y * 0.75))
    }
    return out
}

// Douglas–Peucker, run on the loop opened at its first point.
func decimate(_ pts: [CGPoint], epsilon: CGFloat) -> [CGPoint] {
    func distance(_ p: CGPoint, toSegment a: CGPoint, _ b: CGPoint) -> CGFloat {
        let (dx, dy) = (b.x - a.x, b.y - a.y)
        let len2 = dx * dx + dy * dy
        if len2 == 0 { return hypot(p.x - a.x, p.y - a.y) }
        let t = max(0, min(1, ((p.x - a.x) * dx + (p.y - a.y) * dy) / len2))
        return hypot(p.x - (a.x + t * dx), p.y - (a.y + t * dy))
    }
    func dp(_ pts: ArraySlice<CGPoint>) -> [CGPoint] {
        guard pts.count > 2, let first = pts.first, let last = pts.last else { return Array(pts) }
        var (worst, at) = (CGFloat(0), pts.startIndex)
        for i in (pts.startIndex + 1)..<(pts.endIndex - 1) {
            let d = distance(pts[i], toSegment: first, last)
            if d > worst { (worst, at) = (d, i) }
        }
        if worst <= epsilon { return [first, last] }
        return dp(pts[pts.startIndex...at]) + dp(pts[at...]).dropFirst()
    }
    return dp((pts + [pts[0]])[...]).dropLast()
}

let traced = loops.map { decimate(chaikin(chaikin(collinear($0))), epsilon: 0.5) }

// --- emit -----------------------------------------------------------------------

let all = traced.flatMap { $0 }
let minX = all.map(\.x).min()! - 2
let minY = all.map(\.y).min()! - 2
let maxX = all.map(\.x).max()! + 2
let maxY = all.map(\.y).max()! + 2

func fmt(_ v: CGFloat) -> String { String(format: "%.1f", v) }

let d = traced.map { loop in
    "M" + loop.map { "\(fmt($0.x)) \(fmt($0.y))" }.joined(separator: " L") + " Z"
}.joined(separator: " ")

let svg = """
<svg xmlns="http://www.w3.org/2000/svg" viewBox="\(fmt(minX)) \(fmt(minY)) \(fmt(maxX - minX)) \(fmt(maxY - minY))"><path fill="currentColor" fill-rule="evenodd" d="\(d)"/></svg>
"""

try svg.write(toFile: outPath, atomically: true, encoding: .utf8)
print("wrote \(outPath) (\(traced.count) loops, \(all.count) points)")
