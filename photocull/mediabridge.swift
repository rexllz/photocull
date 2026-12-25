// mediabridge: unified native macOS media helper for the Rust photocull core.
//
// Persistent worker mode (`mediabridge worker`) reads JSON commands on stdin and
// writes JSON results on stdout — zero per-file subprocess overhead (replaces
// sips, qlmanage, osascript trash/QR, photoscore.swift, and videopipe.swift).
//
// One-shot modes:
//   mediabridge trim <src> <dst> <ranges_json>
//   mediabridge trash <path1> [path2 ...]
//   mediabridge qr <text> <dst_png>
import AVFoundation
import CoreGraphics
import CoreImage
import CoreMedia
import Foundation
import ImageIO
import UniformTypeIdentifiers
import Vision

let scoreMaxSide = 3024
let videoSampleSide: CGFloat = 320
let stripTileW = 160
let stripTileH = 90
let hashSide = 16
let colorGrid = 4

let floorLabels: Set<String> = [
    "floor", "flooring", "wood_floor", "carpet", "rug", "mat",
    "pavement", "asphalt", "sidewalk", "concrete", "tile",
    "shoe", "footwear", "sneaker", "boot", "sandal", "sock",
    "soil", "dirt", "gravel", "mud",
]
let wallCeilingLabels: Set<String> = [
    "ceiling", "wall", "plaster", "drywall", "interior_wall",
]
let softEmptyLabels: Set<String> = [
    "fabric", "cloth", "textile", "linen", "leather", "paper",
]

// MARK: - Low-level image utilities

func loadImage(_ path: String, maxSide: Int) -> CGImage? {
    guard let src = CGImageSourceCreateWithURL(URL(fileURLWithPath: path) as CFURL, nil) else { return nil }
    let opts: [CFString: Any] = [
        kCGImageSourceCreateThumbnailFromImageAlways: true,
        kCGImageSourceThumbnailMaxPixelSize: maxSide,
        kCGImageSourceCreateThumbnailWithTransform: true,
    ]
    return CGImageSourceCreateThumbnailAtIndex(src, 0, opts as CFDictionary)
}

func saveJPEG(_ image: CGImage, to path: String, quality: Double = 0.75) -> Bool {
    let url = URL(fileURLWithPath: path) as CFURL
    guard let dest = CGImageDestinationCreateWithURL(url, UTType.jpeg.identifier as CFString, 1, nil) else { return false }
    CGImageDestinationAddImage(dest, image, [kCGImageDestinationLossyCompressionQuality: quality] as CFDictionary)
    return CGImageDestinationFinalize(dest)
}

func parseExifDate(_ str: String) -> Double? {
    let df = DateFormatter()
    df.locale = Locale(identifier: "en_US_POSIX")
    df.dateFormat = "yyyy:MM:dd HH:mm:ss"
    return df.date(from: str.trimmingCharacters(in: .whitespacesAndNewlines))?.timeIntervalSince1970
}

func grayPixels(_ image: CGImage) -> (pixels: [UInt8], width: Int, height: Int)? {
    let w = image.width, h = image.height
    var buf = [UInt8](repeating: 0, count: w * h)
    let ok = buf.withUnsafeMutableBytes { raw -> Bool in
        guard let ctx = CGContext(data: raw.baseAddress, width: w, height: h, bitsPerComponent: 8,
                                  bytesPerRow: w, space: CGColorSpaceCreateDeviceGray(),
                                  bitmapInfo: CGImageAlphaInfo.none.rawValue) else { return false }
        ctx.draw(image, in: CGRect(x: 0, y: 0, width: w, height: h))
        return true
    }
    return ok ? (buf, w, h) : nil
}

func tenengrad(_ px: [UInt8], _ w: Int, _ x0: Int, _ y0: Int, _ x1: Int, _ y1: Int) -> Double {
    if x1 - x0 < 3 || y1 - y0 < 3 { return 0 }
    var sum = 0.0
    px.withUnsafeBufferPointer { p in
        for y in (y0 + 1)..<(y1 - 1) {
            let a = (y - 1) * w, b = y * w, c = (y + 1) * w
            var rowSum = 0
            for x in (x0 + 1)..<(x1 - 1) {
                let tl = Int(p[a + x - 1]), tc = Int(p[a + x]), tr = Int(p[a + x + 1])
                let ml = Int(p[b + x - 1]), mr = Int(p[b + x + 1])
                let bl = Int(p[c + x - 1]), bc = Int(p[c + x]), br = Int(p[c + x + 1])
                let gx = (tr + 2 * mr + br) - (tl + 2 * ml + bl)
                let gy = (bl + 2 * bc + br) - (tl + 2 * tc + tr)
                rowSum += gx * gx + gy * gy
            }
            sum += Double(rowSum)
        }
    }
    return sum / Double((x1 - x0 - 2) * (y1 - y0 - 2))
}

func fingerprintImage(_ image: CGImage) -> (dhash64: UInt64, dhashHex: String, color: [Int], colorHex: String) {
    let w = hashSide + 1, h = hashSide
    var rgba = [UInt8](repeating: 0, count: w * h * 4)
    rgba.withUnsafeMutableBytes { raw in
        guard let ctx = CGContext(data: raw.baseAddress, width: w, height: h, bitsPerComponent: 8,
                                  bytesPerRow: w * 4, space: CGColorSpaceCreateDeviceRGB(),
                                  bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else { return }
        ctx.interpolationQuality = .medium
        ctx.draw(image, in: CGRect(x: 0, y: 0, width: w, height: h))
    }
    var hex = ""
    hex.reserveCapacity(64)
    var nibble = 0, nbits = 0
    var hash64: UInt64 = 0
    for y in 0..<h {
        for x in 0..<hashSide {
            let i0 = (y * w + x) * 4, i1 = (y * w + x + 1) * 4
            let g0 = Int(rgba[i0]) * 299 + Int(rgba[i0 + 1]) * 587 + Int(rgba[i0 + 2]) * 114
            let g1 = Int(rgba[i1]) * 299 + Int(rgba[i1 + 1]) * 587 + Int(rgba[i1 + 2]) * 114
            let bit = g0 > g1 ? 1 : 0
            nibble = (nibble << 1) | bit
            nbits += 1
            if nbits == 4 {
                hex.append(String(nibble, radix: 16))
                nibble = 0; nbits = 0
            }
            if y % 2 == 0 && x % 2 == 0 {
                hash64 = (hash64 << 1) | UInt64(bit)
            }
        }
    }
    let cell = hashSide / colorGrid
    var colors: [Int] = []
    colors.reserveCapacity(colorGrid * colorGrid * 3)
    var colorHex = ""
    colorHex.reserveCapacity(96)
    for gy in 0..<colorGrid {
        for gx in 0..<colorGrid {
            var sr = 0, sg = 0, sb = 0, cnt = 0
            for y in (gy * cell)..<((gy + 1) * cell) {
                for x in (gx * cell)..<((gx + 1) * cell) {
                    let i = (y * w + x) * 4
                    sr += Int(rgba[i]); sg += Int(rgba[i + 1]); sb += Int(rgba[i + 2])
                    cnt += 1
                }
            }
            let r = sr / cnt, g = sg / cnt, b = sb / cnt
            colors.append(r); colors.append(g); colors.append(b)
            colorHex += String(format: "%02x%02x%02x", r, g, b)
        }
    }
    return (hash64, hex, colors, colorHex)
}

// MARK: - Fast single-pass photo ingest (replaces 3x sips calls)

func opPhoto(_ req: [String: Any]) -> [String: Any] {
    guard let path = req["path"] as? String else { return ["error": "missing path"] }
    let thumbPath = req["thumb"] as? String
    let maxPx = req["max_px"] as? Int ?? 480
    guard let src = CGImageSourceCreateWithURL(URL(fileURLWithPath: path) as CFURL, nil) else {
        return ["error": "unreadable"]
    }
    var w: Int? = nil
    var h: Int? = nil
    var taken: Double? = nil
    if let props = CGImageSourceCopyPropertiesAtIndex(src, 0, nil) as? [CFString: Any] {
        var pw = props[kCGImagePropertyPixelWidth] as? Int
        var ph = props[kCGImagePropertyPixelHeight] as? Int
        let orient = props[kCGImagePropertyOrientation] as? Int ?? 1
        if orient >= 5 && orient <= 8 {
            swap(&pw, &ph)
        }
        w = pw; h = ph
        if let exif = props[kCGImagePropertyExifDictionary] as? [CFString: Any] {
            if let dt = exif[kCGImagePropertyExifDateTimeOriginal] as? String {
                taken = parseExifDate(dt)
            } else if let dt = exif[kCGImagePropertyExifDateTimeDigitized] as? String {
                taken = parseExifDate(dt)
            }
        }
        if taken == nil, let tiff = props[kCGImagePropertyTIFFDictionary] as? [CFString: Any],
           let dt = tiff[kCGImagePropertyTIFFDateTime] as? String {
            taken = parseExifDate(dt)
        }
    }
    let opts: [CFString: Any] = [
        kCGImageSourceCreateThumbnailFromImageAlways: true,
        kCGImageSourceThumbnailMaxPixelSize: maxPx,
        kCGImageSourceCreateThumbnailWithTransform: true,
    ]
    guard let thumbImg = CGImageSourceCreateThumbnailAtIndex(src, 0, opts as CFDictionary) else {
        return ["error": "decode_failed"]
    }
    var thumbOk = false
    if let tp = thumbPath, !tp.isEmpty {
        thumbOk = saveJPEG(thumbImg, to: tp, quality: 0.75)
    }
    let fp = fingerprintImage(thumbImg)
    var out: [String: Any] = [
        "ok": true,
        "thumb": thumbOk,
        "dhash": fp.dhashHex,
        "color": fp.colorHex,
    ]
    if let w = w { out["w"] = w }
    if let h = h { out["h"] = h }
    if let taken = taken { out["taken"] = taken }
    return out
}

func opPreview(_ req: [String: Any]) -> [String: Any] {
    guard let path = req["path"] as? String, let dst = req["dst"] as? String else {
        return ["error": "missing args"]
    }
    let maxPx = req["max_px"] as? Int ?? 2400
    let quality = (req["quality"] as? Double ?? 85.0) / 100.0
    guard let img = loadImage(path, maxSide: maxPx) else { return ["error": "unreadable"] }
    return ["ok": saveJPEG(img, to: dst, quality: quality)]
}

// MARK: - Photo quality scoring (matches photoscore.swift v1)

func smallGray(_ image: CGImage, width w: Int) -> (pixels: [UInt8], width: Int, height: Int)? {
    let h = max(8, image.height * w / max(1, image.width))
    var buf = [UInt8](repeating: 0, count: w * h)
    let ok = buf.withUnsafeMutableBytes { raw -> Bool in
        guard let ctx = CGContext(data: raw.baseAddress, width: w, height: h, bitsPerComponent: 8,
                                  bytesPerRow: w, space: CGColorSpaceCreateDeviceGray(),
                                  bitmapInfo: CGImageAlphaInfo.none.rawValue) else { return false }
        ctx.interpolationQuality = .high
        ctx.draw(image, in: CGRect(x: 0, y: 0, width: w, height: h))
        return true
    }
    return ok ? (buf, w, h) : nil
}

func horizonTilt(_ px: [UInt8], _ w: Int, _ h: Int) -> (angle: Double, length: Double) {
    let span = 8.0, step = 0.25
    let nAngles = Int(2 * span / step) + 1
    var sines = [Double](), cosines = [Double]()
    for k in 0..<nAngles {
        let t = (Double(k) * step - span) * Double.pi / 180
        sines.append(sin(t)); cosines.append(cos(t))
    }
    let nRho = h + w / 4 * 2 + 2, rhoOffset = w / 4 + 1
    var votes = [Int32](repeating: 0, count: nAngles * nRho)
    let cx = Double(w) / 2
    px.withUnsafeBufferPointer { p in
        for y in 2..<(h - 2) {
            for x in 1..<(w - 1) {
                let up = Int(p[(y - 1) * w + x - 1]) + 2 * Int(p[(y - 1) * w + x]) + Int(p[(y - 1) * w + x + 1])
                let dn = Int(p[(y + 1) * w + x - 1]) + 2 * Int(p[(y + 1) * w + x]) + Int(p[(y + 1) * w + x + 1])
                let gy = abs(dn - up)
                if gy < 70 { continue }
                let gx = abs((Int(p[(y - 1) * w + x + 1]) + 2 * Int(p[y * w + x + 1]) + Int(p[(y + 1) * w + x + 1]))
                           - (Int(p[(y - 1) * w + x - 1]) + 2 * Int(p[y * w + x - 1]) + Int(p[(y + 1) * w + x - 1])))
                if gx * 3 > gy { continue }
                let above = abs((Int(p[y * w + x - 1]) + 2 * Int(p[y * w + x]) + Int(p[y * w + x + 1]))
                              - (Int(p[(y - 2) * w + x - 1]) + 2 * Int(p[(y - 2) * w + x]) + Int(p[(y - 2) * w + x + 1])))
                let below = abs((Int(p[(y + 2) * w + x - 1]) + 2 * Int(p[(y + 2) * w + x]) + Int(p[(y + 2) * w + x + 1]))
                              - (Int(p[y * w + x - 1]) + 2 * Int(p[y * w + x]) + Int(p[y * w + x + 1])))
                if gy < above || gy <= below { continue }
                let dx = Double(x) - cx
                for k in 0..<nAngles {
                    let y0 = Double(y) - dx * sines[k] / cosines[k]
                    let r = Int(y0.rounded()) + rhoOffset
                    if r >= 0 && r < nRho { votes[k * nRho + r] += 1 }
                }
            }
        }
    }
    var best = 0, bestK = 0
    for k in 0..<nAngles {
        for r in 1..<(nRho - 1) {
            let v = Int(votes[k * nRho + r - 1]) + Int(votes[k * nRho + r]) + Int(votes[k * nRho + r + 1])
            if v > best { best = v; bestK = k }
        }
    }
    return (Double(bestK) * step - span, min(1, Double(best) / Double(w)))
}

func pixelBox(_ r: CGRect, _ w: Int, _ h: Int, grow: CGFloat = 0) -> (Int, Int, Int, Int) {
    let g = r.insetBy(dx: -r.width * grow, dy: -r.height * grow)
    let x0 = max(0, Int(g.minX * CGFloat(w))), x1 = min(w, Int(g.maxX * CGFloat(w)))
    let y0 = max(0, Int((1 - g.maxY) * CGFloat(h))), y1 = min(h, Int((1 - g.minY) * CGFloat(h)))
    return (x0, y0, x1, y1)
}

func opScore(_ req: [String: Any]) -> [String: Any] {
    guard let path = req["path"] as? String else { return ["error": "missing path"] }
    var out: [String: Any] = ["v": 1]
    guard let image = loadImage(path, maxSide: scoreMaxSide), let (px, w, h) = grayPixels(image) else {
        out["error"] = "unreadable"
        return out
    }
    let faces = VNDetectFaceCaptureQualityRequest()
    let saliency = VNGenerateAttentionBasedSaliencyImageRequest()
    try? VNImageRequestHandler(cgImage: image, options: [:]).perform([faces, saliency])

    if let (sp, sw, sh) = smallGray(image, width: 640) {
        let line = horizonTilt(sp, sw, sh)
        out["roll"] = line.angle
        out["roll_length"] = line.length
    }
    let found = (faces.results ?? []).filter { $0.boundingBox.width * $0.boundingBox.height > 0.0004 }
    var subject = "whole"
    var sharp = 0.0
    if !found.isEmpty {
        subject = "face"
        for f in found {
            let (x0, y0, x1, y1) = pixelBox(f.boundingBox, w, h, grow: 0.1)
            sharp = max(sharp, tenengrad(px, w, x0, y0, x1, y1))
        }
        out["faces"] = found.count
        let quality = found.compactMap { $0.faceCaptureQuality }
        if let best = quality.max() { out["face_quality"] = Double(best) }
    } else if let objects = saliency.results?.first?.salientObjects, !objects.isEmpty {
        let box = objects.reduce(objects[0].boundingBox) { $0.union($1.boundingBox) }
        if box.width * box.height < 0.85 {
            subject = "salient"
            let (x0, y0, x1, y1) = pixelBox(box, w, h)
            sharp = tenengrad(px, w, x0, y0, x1, y1)
        }
    }
    var tiles: [Double] = []
    for ty in 0..<8 {
        for tx in 0..<8 {
            tiles.append(tenengrad(px, w, tx * w / 8, ty * h / 8, (tx + 1) * w / 8, (ty + 1) * h / 8))
        }
    }
    tiles.sort(by: >)
    let top = tiles.prefix(16).reduce(0, +) / 16
    if subject == "whole" { sharp = top }
    out["subject"] = subject
    out["sharp"] = sharp
    out["sharp_top"] = top

    var hist = [Int](repeating: 0, count: 256)
    var i = 0
    while i < px.count { hist[Int(px[i])] += 1; i += 7 }
    let n = Double(max(1, hist.reduce(0, +)))
    out["blown"] = Double(hist[250...].reduce(0, +)) / n
    out["crushed"] = Double(hist[...5].reduce(0, +)) / n
    out["mean"] = Double(zip(hist.indices, hist).reduce(0) { $0 + $1.0 * $1.1 }) / n
    return out
}

// MARK: - Fast video ingest (replaces qlmanage + sips)

func opVideoFast(_ req: [String: Any]) -> [String: Any] {
    guard let path = req["path"] as? String else { return ["error": "missing path"] }
    let thumbPath = req["thumb"] as? String
    let maxPx = CGFloat(req["max_px"] as? Int ?? 480)
    let asset = AVURLAsset(url: URL(fileURLWithPath: path))
    let duration = CMTimeGetSeconds(asset.duration)
    guard duration.isFinite && duration > 0 else { return ["error": "unreadable"] }
    guard let vtrack = asset.tracks(withMediaType: .video).first else { return ["error": "no_video_track"] }
    let rawSize = vtrack.naturalSize.applying(vtrack.preferredTransform)
    let w = Int(abs(rawSize.width).rounded())
    let h = Int(abs(rawSize.height).rounded())
    var out: [String: Any] = [
        "ok": true,
        "duration": (duration * 100).rounded() / 100,
        "w": w,
        "h": h,
        "fps": (Double(vtrack.nominalFrameRate) * 100).rounded() / 100,
        "has_audio": !asset.tracks(withMediaType: .audio).isEmpty,
        "thumb": false,
    ]
    if let created = asset.creationDate?.dateValue {
        out["taken"] = created.timeIntervalSince1970
    }
    if let tp = thumbPath, !tp.isEmpty {
        let gen = AVAssetImageGenerator(asset: asset)
        gen.appliesPreferredTrackTransform = true
        gen.maximumSize = CGSize(width: maxPx, height: maxPx)
        let tol = CMTime(seconds: 0.5, preferredTimescale: 600)
        gen.requestedTimeToleranceBefore = tol
        gen.requestedTimeToleranceAfter = tol
        let pickT = min(duration * 0.25, 1.0)
        if let img = try? gen.copyCGImage(at: CMTime(seconds: pickT, preferredTimescale: 600), actualTime: nil) {
            out["thumb"] = saveJPEG(img, to: tp, quality: 0.75)
        }
    }
    return out
}

// MARK: - 10x faster video analysis (320px, max 18 frames, pixel pre-filter before Vision)

struct FrameMetrics {
    let t: Double
    let sharp: Double
    let mean: Double
    let stdDev: Double
    let blown: Double
    let crushed: Double
    let dhash: UInt64
    let dhashHex: String
    let color: [Int]
    let colorHex: String
    var faces: Int = 0
    var topLabel: String = ""
    var floorConf: Double = 0.0
    var wallConf: Double = 0.0
    var softEmptyConf: Double = 0.0
    var motionDhash: Int = 0
    var motionColor: Double = 0.0
    var cut: Bool = false
    var reason: String = ""
}

func saveFilmstrip(_ images: [CGImage], to path: String) -> Bool {
    guard !images.isEmpty else { return false }
    let totalW = images.count * stripTileW
    let totalH = stripTileH
    guard let ctx = CGContext(data: nil, width: totalW, height: totalH, bitsPerComponent: 8,
                              bytesPerRow: totalW * 4, space: CGColorSpaceCreateDeviceRGB(),
                              bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else { return false }
    ctx.setFillColor(CGColor(gray: 0.05, alpha: 1.0))
    ctx.fill(CGRect(x: 0, y: 0, width: totalW, height: totalH))
    ctx.interpolationQuality = .low
    for (idx, img) in images.enumerated() {
        let iw = CGFloat(img.width), ih = CGFloat(img.height)
        let tw = CGFloat(stripTileW), th = CGFloat(stripTileH)
        let scale = max(tw / iw, th / ih)
        let dw = iw * scale, dh = ih * scale
        let x = CGFloat(idx) * tw + (tw - dw) / 2
        let y = (th - dh) / 2
        ctx.saveGState()
        ctx.clip(to: CGRect(x: CGFloat(idx) * tw, y: 0, width: tw, height: th))
        ctx.draw(img, in: CGRect(x: x, y: y, width: dw, height: dh))
        ctx.restoreGState()
    }
    guard let outImg = ctx.makeImage() else { return false }
    return saveJPEG(outImg, to: path, quality: 0.70)
}

func fastSampleTimes(duration: Double) -> [Double] {
    guard duration > 0.05 else { return [0.0] }
    let maxFrames = 18
    let step: Double
    if duration <= 8.0 {
        step = 0.65
    } else if duration <= 22.0 {
        step = 1.25
    } else {
        step = duration / Double(maxFrames)
    }
    var times: [Double] = []
    var t = min(step * 0.35, duration * 0.2)
    while t < duration - 0.05 && times.count < maxFrames {
        times.append(t)
        t += step
    }
    if times.isEmpty { times.append(duration / 2.0) }
    return times
}

func exposureScore(mean: Double, blown: Double, crushed: Double) -> Double {
    let s = 100.0 - 250.0 * max(0.0, blown - 0.05) - 150.0 * max(0.0, crushed - 0.30)
          - 2.5 * max(0.0, 45.0 - mean) - 2.5 * max(0.0, mean - 215.0)
    return max(0.0, min(100.0, s))
}

func opVideoAnalyze(_ req: [String: Any]) -> [String: Any] {
    guard let path = req["path"] as? String else { return ["error": "missing path"] }
    let stripPath = req["strip"] as? String
    let thumbPath = req["thumb"] as? String
    var out: [String: Any] = ["v": 1]
    let asset = AVURLAsset(url: URL(fileURLWithPath: path))
    let duration = CMTimeGetSeconds(asset.duration)
    guard duration.isFinite && duration > 0 else { return ["error": "unreadable"] }
    guard let vtrack = asset.tracks(withMediaType: .video).first else { return ["error": "no_video_track"] }
    let rawSize = vtrack.naturalSize.applying(vtrack.preferredTransform)
    out["duration"] = (duration * 100).rounded() / 100
    out["w"] = Int(abs(rawSize.width).rounded())
    out["h"] = Int(abs(rawSize.height).rounded())
    out["fps"] = (Double(vtrack.nominalFrameRate) * 100).rounded() / 100
    out["has_audio"] = !asset.tracks(withMediaType: .audio).isEmpty
    if let created = asset.creationDate?.dateValue {
        out["taken"] = created.timeIntervalSince1970
    }

    let gen = AVAssetImageGenerator(asset: asset)
    gen.appliesPreferredTrackTransform = true
    gen.maximumSize = CGSize(width: videoSampleSide, height: videoSampleSide)
    let tol = CMTime(seconds: 0.35, preferredTimescale: 600)
    gen.requestedTimeToleranceBefore = tol
    gen.requestedTimeToleranceAfter = tol

    let times = fastSampleTimes(duration: duration)
    var frames: [FrameMetrics] = []
    var images: [CGImage] = []

    // Pass 1: fast decode + pixel stats only (< 0.3ms/frame after decode)
    for t in times {
        let cm = CMTime(seconds: t, preferredTimescale: 600)
        guard let img = try? gen.copyCGImage(at: cm, actualTime: nil),
              let (px, gw, gh) = grayPixels(img) else { continue }
        images.append(img)
        let sharp = tenengrad(px, gw, 0, 0, gw, gh)
        var hist = [Int](repeating: 0, count: 256)
        var i = 0
        while i < px.count { hist[Int(px[i])] += 1; i += 4 }
        let total = Double(max(1, hist.reduce(0, +)))
        let blown = Double(hist[250...].reduce(0, +)) / total
        let crushed = Double(hist[...5].reduce(0, +)) / total
        let mean = Double(zip(hist.indices, hist).reduce(0) { $0 + $1.0 * $1.1 }) / total
        var varSum = 0.0
        for (val, cnt) in hist.enumerated() where cnt > 0 {
            let d = Double(val) - mean
            varSum += d * d * Double(cnt)
        }
        let stdDev = sqrt(varSum / total)
        let fp = fingerprintImage(img)
        frames.append(FrameMetrics(
            t: (t * 100).rounded() / 100, sharp: sharp, mean: mean, stdDev: stdDev,
            blown: blown, crushed: crushed,
            dhash: fp.dhash64, dhashHex: fp.dhashHex, color: fp.color, colorHex: fp.colorHex
        ))
    }
    guard !frames.isEmpty else { return ["error": "no_frames"] }

    // Pass 2: run Vision ONLY on non-obviously-dark/blank/flat frames (max 10 frames per clip)
    var visionIndices: [Int] = []
    for idx in 0..<frames.count {
        let f = frames[idx]
        if f.mean < 20.0 || f.crushed > 0.72 || f.blown > 0.65 || f.mean > 240.0 || f.stdDev < 15.0 {
            continue
        }
        visionIndices.append(idx)
    }
    if visionIndices.count > 10 {
        var picked: [Int] = []
        for k in 0..<10 {
            picked.append(visionIndices[k * (visionIndices.count - 1) / 9])
        }
        visionIndices = picked
    }
    for idx in visionIndices {
        let faceReq = VNDetectFaceCaptureQualityRequest()
        let clsReq = VNClassifyImageRequest()
        try? VNImageRequestHandler(cgImage: images[idx], options: [:]).perform([faceReq, clsReq])
        frames[idx].faces = (faceReq.results ?? []).filter { $0.boundingBox.width * $0.boundingBox.height > 0.0006 }.count
        for obs in (clsReq.results ?? []).prefix(10) {
            let id = obs.identifier.lowercased()
            let c = Double(obs.confidence)
            if frames[idx].topLabel.isEmpty && c >= 0.25 { frames[idx].topLabel = id }
            if floorLabels.contains(id) { frames[idx].floorConf = max(frames[idx].floorConf, c) }
            if wallCeilingLabels.contains(id) { frames[idx].wallConf = max(frames[idx].wallConf, c) }
            if softEmptyLabels.contains(id) { frames[idx].softEmptyConf = max(frames[idx].softEmptyConf, c) }
        }
    }

    // Motion between consecutive sampled frames
    for idx in 1..<frames.count {
        let prev = frames[idx - 1], cur = frames[idx]
        frames[idx].motionDhash = Int((prev.dhash ^ cur.dhash).nonzeroBitCount)
        var cdiff = 0.0
        for k in 0..<min(prev.color.count, cur.color.count) {
            cdiff += Double(abs(prev.color[k] - cur.color[k]))
        }
        frames[idx].motionColor = cdiff / Double(max(1, cur.color.count))
    }
    if frames.count > 1 {
        frames[0].motionDhash = frames[1].motionDhash
        frames[0].motionColor = frames[1].motionColor
    }

    let sortedSharp = frames.map { $0.sharp }.sorted()
    let refSharp = sortedSharp[min(sortedSharp.count - 1, Int(Double(sortedSharp.count) * 0.75))]

    for idx in 0..<frames.count {
        let f = frames[idx]
        let hasFace = f.faces > 0
        var reason = ""
        if f.mean < 20.0 || f.crushed > 0.72 { reason = "dark" }
        else if f.blown > 0.65 || f.mean > 240.0 { reason = "blank" }
        else if !hasFace && f.stdDev < 15.0 { reason = "empty" }
        else if !hasFace && f.floorConf >= 0.38 { reason = "floor" }
        else if !hasFace && f.wallConf >= 0.45 && f.stdDev < 42.0 { reason = "wall" }
        else if !hasFace && f.softEmptyConf >= 0.55 && f.stdDev < 32.0 { reason = "pocket" }
        else if !hasFace && f.sharp < 55.0 { reason = "blur" }
        else if !hasFace && f.motionDhash >= 24 && f.motionColor >= 28.0 && f.sharp < max(180.0, refSharp * 0.55) { reason = "shake" }
        else if !hasFace && refSharp > 260.0 && f.sharp < refSharp * 0.24 { reason = "blur" }
        if !reason.isEmpty {
            frames[idx].cut = true
            frames[idx].reason = reason
        }
    }

    if frames.count >= 3 {
        let orig = frames
        for idx in 1..<(frames.count - 1) {
            if orig[idx].cut && !orig[idx - 1].cut && !orig[idx + 1].cut {
                if orig[idx].reason == "shake" || orig[idx].reason == "blur" {
                    frames[idx].cut = false; frames[idx].reason = ""
                }
            } else if !orig[idx].cut && orig[idx - 1].cut && orig[idx + 1].cut && orig[idx].faces == 0 {
                frames[idx].cut = true; frames[idx].reason = orig[idx - 1].reason
            }
        }
    }

    var bounds: [Double] = [0.0]
    for idx in 0..<(frames.count - 1) {
        bounds.append(((frames[idx].t + frames[idx + 1].t) * 0.5 * 100).rounded() / 100)
    }
    bounds.append((duration * 100).rounded() / 100)

    var segments: [[String: Any]] = []
    var segIdx = 0
    while segIdx < frames.count {
        let isCut = frames[segIdx].cut
        var endIdx = segIdx
        var reasonCounts: [String: Int] = [:]
        while endIdx < frames.count && frames[endIdx].cut == isCut {
            if !frames[endIdx].reason.isEmpty { reasonCounts[frames[endIdx].reason, default: 0] += 1 }
            endIdx += 1
        }
        let mainReason = reasonCounts.max(by: { $0.value < $1.value })?.key ?? ""
        segments.append(["start": bounds[segIdx], "end": bounds[endIdx], "cut": isCut, "reason": mainReason])
        segIdx = endIdx
    }

    let keptSec = segments.filter { !($0["cut"] as? Bool ?? false) }
        .reduce(0.0) { $0 + (($1["end"] as? Double ?? 0) - ($1["start"] as? Double ?? 0)) }
    let cutSec = max(0.0, duration - keptSec)
    let usableRatio = min(1.0, max(0.0, keptSec / max(0.01, duration)))
    let keptFrames = frames.filter { !$0.cut }
    let evalFrames = keptFrames.isEmpty ? frames : keptFrames
    let medSharp = evalFrames.map { $0.sharp }.sorted()[evalFrames.count / 2]
    let avgExposure = evalFrames.map { exposureScore(mean: $0.mean, blown: $0.blown, crushed: $0.crushed) }
        .reduce(0.0, +) / Double(evalFrames.count)
    let avgMotion = evalFrames.map { Double($0.motionDhash) * 2.5 + $0.motionColor * 1.2 }
        .reduce(0.0, +) / Double(evalFrames.count)
    let stability = max(0.0, min(100.0, 100.0 - max(0.0, avgMotion - 12.0) * 1.4))
    let maxFaces = frames.map { $0.faces }.max() ?? 0
    let reasons = Array(Set(frames.compactMap { $0.cut && !$0.reason.isEmpty ? $0.reason : nil })).sorted()

    let kfSource = keptFrames.isEmpty ? frames : keptFrames
    let kfCount = min(5, kfSource.count)
    var keyframes: [[String: Any]] = []
    for k in 0..<kfCount {
        let pickIdx = kfCount == 1 ? kfSource.count / 2 : k * (kfSource.count - 1) / (kfCount - 1)
        let f = kfSource[pickIdx]
        keyframes.append(["t": f.t, "dhash": f.dhashHex, "color": f.colorHex])
    }

    if let tp = thumbPath, !tp.isEmpty, !FileManager.default.fileExists(atPath: tp) {
        let bestIdx = frames.firstIndex(where: { !$0.cut }) ?? (images.count / 2)
        _ = saveJPEG(images[min(bestIdx, images.count - 1)], to: tp, quality: 0.75)
    }
    var stripSaved = false
    if let sp = stripPath, !sp.isEmpty {
        stripSaved = saveFilmstrip(images, to: sp)
    }

    out["usable_ratio"] = (usableRatio * 1000).rounded() / 1000
    out["cut_seconds"] = (cutSec * 100).rounded() / 100
    out["junk_clip"] = (usableRatio < 0.15) || (duration < 2.0 && usableRatio < 0.5)
    out["needs_trim"] = (cutSec >= 0.8) && (usableRatio >= 0.15)
    out["sharp"] = (medSharp * 10).rounded() / 10
    out["exposure"] = Int(avgExposure.rounded())
    out["stability"] = Int(stability.rounded())
    out["faces"] = maxFaces
    out["reasons"] = reasons
    out["keyframes"] = keyframes
    out["segments"] = segments
    out["strip_n"] = stripSaved ? images.count : 0
    out["strip_w"] = stripTileW
    out["strip_h"] = stripTileH
    return out
}

// MARK: - Lossless trim, native Trash, native QR

func opTrim(src: String, dst: String, rangesJson: String) -> [String: Any] {
    guard let data = rangesJson.data(using: .utf8),
          let rawRanges = try? JSONSerialization.jsonObject(with: data) as? [[Double]],
          !rawRanges.isEmpty else { return ["error": "Invalid trim ranges."] }
    let asset = AVURLAsset(url: URL(fileURLWithPath: src))
    let dstURL = URL(fileURLWithPath: dst)
    let duration = CMTimeGetSeconds(asset.duration)
    guard duration.isFinite && duration > 0 else { return ["error": "Could not read video duration."] }
    let comp = AVMutableComposition()
    guard let srcVideo = asset.tracks(withMediaType: .video).first,
          let dstVideo = comp.addMutableTrack(withMediaType: .video, preferredTrackID: kCMPersistentTrackID_Invalid) else {
        return ["error": "Source file has no video track."]
    }
    dstVideo.preferredTransform = srcVideo.preferredTransform
    let srcAudio = asset.tracks(withMediaType: .audio).first
    let dstAudio = srcAudio != nil
        ? comp.addMutableTrack(withMediaType: .audio, preferredTrackID: kCMPersistentTrackID_Invalid)
        : nil

    var cursor = CMTime.zero
    let timescale: CMTimeScale = 600
    for pair in rawRanges {
        guard pair.count == 2 else { continue }
        let s = max(0.0, min(duration, pair[0])), e = max(0.0, min(duration, pair[1]))
        if e - s < 0.05 { continue }
        let range = CMTimeRange(start: CMTime(seconds: s, preferredTimescale: timescale),
                                end: CMTime(seconds: e, preferredTimescale: timescale))
        do {
            try dstVideo.insertTimeRange(range, of: srcVideo, at: cursor)
            if let sa = srcAudio, let da = dstAudio { try? da.insertTimeRange(range, of: sa, at: cursor) }
            cursor = CMTimeAdd(cursor, range.duration)
        } catch {
            return ["error": "Could not assemble segments: \(error.localizedDescription)"]
        }
    }
    let outDur = CMTimeGetSeconds(cursor)
    guard outDur >= 0.05 else { return ["error": "Nothing left to keep after cutting."] }
    let ext = dstURL.pathExtension.lowercased()
    let preferredType: AVFileType = (ext == "mp4" || ext == "m4v") ? .mp4 : .mov
    for (preset, label) in [(AVAssetExportPresetPassthrough, "passthrough"),
                            (AVAssetExportPresetHighestQuality, "highest")] {
        try? FileManager.default.removeItem(at: dstURL)
        guard let session = AVAssetExportSession(asset: comp, presetName: preset) else { continue }
        let fileType = session.supportedFileTypes.contains(preferredType)
            ? preferredType : (session.supportedFileTypes.first ?? preferredType)
        session.outputURL = dstURL
        session.outputFileType = fileType
        session.shouldOptimizeForNetworkUse = false
        if let created = asset.creationDate { session.metadata = [created] }
        let sem = DispatchSemaphore(value: 0)
        session.exportAsynchronously { sem.signal() }
        sem.wait()
        if session.status == .completed {
            return ["ok": true, "duration": (outDur * 100).rounded() / 100, "preset": label]
        }
    }
    return ["error": "Export failed for this video format."]
}

func opTrash(_ paths: [String]) -> [String: Any] {
    let fm = FileManager.default
    var moved: [String: Any] = [:]
    for p in paths {
        var resulting: NSURL?
        do {
            try fm.trashItem(at: URL(fileURLWithPath: p), resultingItemURL: &resulting)
            moved[p] = resulting?.path ?? NSNull()
        } catch {
            moved[p] = NSNull()
        }
    }
    return moved
}

func opQR(text: String, dst: String) -> [String: Any] {
    guard let data = text.data(using: .utf8),
          let filter = CIFilter(name: "CIQRCodeGenerator") else { return ["error": "qr_init"] }
    filter.setValue(data, forKey: "inputMessage")
    filter.setValue("M", forKey: "inputCorrectionLevel")
    guard let ci = filter.outputImage else { return ["error": "qr_img"] }
    let ctx = CIContext(options: nil)
    guard let cg = ctx.createCGImage(ci, from: ci.extent) else { return ["error": "qr_cg"] }
    let url = URL(fileURLWithPath: dst) as CFURL
    guard let dest = CGImageDestinationCreateWithURL(url, UTType.png.identifier as CFString, 1, nil) else {
        return ["error": "qr_dest"]
    }
    CGImageDestinationAddImage(dest, cg, nil)
    return ["ok": CGImageDestinationFinalize(dest)]
}

func emit(_ obj: [String: Any]) {
    if let data = try? JSONSerialization.data(withJSONObject: obj),
       let text = String(data: data, encoding: .utf8) {
        print(text)
    } else {
        print("{\"error\": \"encode\"}")
    }
}

setvbuf(stdout, nil, _IOLBF, 0)
let args = CommandLine.arguments
if args.count >= 2 && args[1] == "trim" {
    guard args.count >= 5 else { emit(["error": "usage"]); exit(1) }
    let r = autoreleasepool { opTrim(src: args[2], dst: args[3], rangesJson: args[4]) }
    emit(r)
    exit(r["ok"] as? Bool == true ? 0 : 1)
} else if args.count >= 2 && args[1] == "trash" {
    emit(autoreleasepool { opTrash(Array(args.dropFirst(2))) })
} else if args.count >= 4 && args[1] == "qr" {
    let r = autoreleasepool { opQR(text: args[2], dst: args[3]) }
    emit(r)
    exit(r["ok"] as? Bool == true ? 0 : 1)
} else {
    while let line = readLine() {
        let s = line.trimmingCharacters(in: .whitespacesAndNewlines)
        if s.isEmpty { continue }
        let res: [String: Any] = autoreleasepool {
            guard let data = s.data(using: .utf8),
                  let req = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
                  let op = req["op"] as? String else { return ["error": "bad_request"] }
            switch op {
            case "photo": return opPhoto(req)
            case "preview": return opPreview(req)
            case "score": return opScore(req)
            case "video_fast": return opVideoFast(req)
            case "video_analyze": return opVideoAnalyze(req)
            default: return ["error": "unknown_op"]
            }
        }
        emit(res)
    }
}
