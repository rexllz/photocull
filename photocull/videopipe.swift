// videopipe: analyze videos for meaningless segments (floor, ceiling, dark,
// blank, blur, shake) + keyframes/filmstrips, and cut kept segments losslessly
// via AVFoundation.
//
// Usage:
//   videopipe analyze               # reads JSON lines {"path", "strip"} on stdin, writes JSON lines on stdout
//   videopipe trim <src> <dst> <json_ranges>   # exports kept [[start, end], ...] ranges to <dst>
import AVFoundation
import CoreGraphics
import CoreMedia
import Foundation
import ImageIO
import UniformTypeIdentifiers
import Vision

let sampleMaxSide: CGFloat = 640
let stripTileW = 160
let stripTileH = 90
let hashSide = 16
let colorGrid = 4

// Vision taxonomy identifiers that strongly indicate accidental / meaningless shots
// (pointing at the floor, ground, shoes, carpet, wall, ceiling) when no face is present.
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

struct FrameMetrics {
    let t: Double
    let sharp: Double
    let mean: Double
    let stdDev: Double
    let blown: Double
    let crushed: Double
    let dhash: UInt64   // 64-bit fast hash for motion delta
    let dhashHex: String
    let color: [Int]
    let colorHex: String
    let faces: Int
    let salientArea: Double
    let topLabel: String
    let topLabelConf: Double
    let floorConf: Double
    let wallConf: Double
    let softEmptyConf: Double
    var motionDhash: Int = 0
    var motionColor: Double = 0.0
    var cut: Bool = false
    var reason: String = ""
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

func tenengrad(_ px: [UInt8], _ w: Int, _ h: Int) -> Double {
    if w < 3 || h < 3 { return 0 }
    var sum = 0.0
    px.withUnsafeBufferPointer { p in
        for y in 1..<(h - 1) {
            let a = (y - 1) * w, b = y * w, c = (y + 1) * w
            var rowSum = 0
            for x in 1..<(w - 1) {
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
    return sum / Double((w - 2) * (h - 2))
}

func fingerprintFrame(_ image: CGImage) -> (dhash64: UInt64, dhashHex: String, color: [Int], colorHex: String) {
    let w = hashSide + 1, h = hashSide
    var rgba = [UInt8](repeating: 0, count: w * h * 4)
    rgba.withUnsafeMutableBytes { raw in
        guard let ctx = CGContext(data: raw.baseAddress, width: w, height: h, bitsPerComponent: 8,
                                  bytesPerRow: w * 4, space: CGColorSpaceCreateDeviceRGB(),
                                  bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else { return }
        ctx.interpolationQuality = .medium
        ctx.draw(image, in: CGRect(x: 0, y: 0, width: w, height: h))
    }
    // 256-bit dhash (64 hex chars, matching index.py)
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
    // 4x4 RGB colour grid (48 values -> 96 hex chars, matching index.py)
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

func saveFilmstrip(_ images: [CGImage], to path: String) -> Bool {
    guard !images.isEmpty else { return false }
    let totalW = images.count * stripTileW
    let totalH = stripTileH
    guard let ctx = CGContext(data: nil, width: totalW, height: totalH, bitsPerComponent: 8,
                              bytesPerRow: totalW * 4, space: CGColorSpaceCreateDeviceRGB(),
                              bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else { return false }
    ctx.setFillColor(CGColor(gray: 0.05, alpha: 1.0))
    ctx.fill(CGRect(x: 0, y: 0, width: totalW, height: totalH))
    ctx.interpolationQuality = .medium
    for (idx, img) in images.enumerated() {
        // Aspect-fill crop into stripTileW x stripTileH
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
    let url = URL(fileURLWithPath: path) as CFURL
    guard let dest = CGImageDestinationCreateWithURL(url, UTType.jpeg.identifier as CFString, 1, nil) else { return false }
    CGImageDestinationAddImage(dest, outImg, [kCGImageDestinationLossyCompressionQuality: 0.72] as CFDictionary)
    return CGImageDestinationFinalize(dest)
}

func sampleTimes(duration: Double) -> [Double] {
    guard duration > 0.05 else { return [0.0] }
    let step: Double
    if duration <= 12.0 {
        step = 0.5
    } else if duration <= 45.0 {
        step = 1.0
    } else {
        step = duration / 45.0
    }
    var times: [Double] = []
    var t = min(step * 0.4, duration * 0.25)
    while t < duration - 0.05 && times.count < 48 {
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

func analyzeVideo(_ path: String, stripPath: String?) -> [String: Any] {
    var out: [String: Any] = ["path": path, "v": 1]
    let url = URL(fileURLWithPath: path)
    let asset = AVURLAsset(url: url)
    let duration = CMTimeGetSeconds(asset.duration)
    guard duration.isFinite && duration > 0 else {
        out["error"] = "unreadable"
        return out
    }
    guard let vtrack = asset.tracks(withMediaType: .video).first else {
        out["error"] = "no_video_track"
        return out
    }
    let rawSize = vtrack.naturalSize.applying(vtrack.preferredTransform)
    let w = Int(abs(rawSize.width).rounded())
    let h = Int(abs(rawSize.height).rounded())
    let fps = Double(vtrack.nominalFrameRate)
    let hasAudio = !asset.tracks(withMediaType: .audio).isEmpty
    out["duration"] = (duration * 100).rounded() / 100
    out["w"] = w
    out["h"] = h
    out["fps"] = (fps * 100).rounded() / 100
    out["has_audio"] = hasAudio
    if let created = asset.creationDate?.dateValue {
        out["taken"] = created.timeIntervalSince1970
    }

    let gen = AVAssetImageGenerator(asset: asset)
    gen.appliesPreferredTrackTransform = true
    gen.maximumSize = CGSize(width: sampleMaxSide, height: sampleMaxSide)
    let tol = CMTime(seconds: 0.25, preferredTimescale: 600)
    gen.requestedTimeToleranceBefore = tol
    gen.requestedTimeToleranceAfter = tol

    let times = sampleTimes(duration: duration)
    var frames: [FrameMetrics] = []
    var stripImages: [CGImage] = []

    for t in times {
        let cm = CMTime(seconds: t, preferredTimescale: 600)
        guard let img = try? gen.copyCGImage(at: cm, actualTime: nil),
              let (px, gw, gh) = grayPixels(img) else { continue }
        stripImages.append(img)
        let sharp = tenengrad(px, gw, gh)

        // Histogram + mean + stdDev
        var hist = [Int](repeating: 0, count: 256)
        var i = 0
        while i < px.count { hist[Int(px[i])] += 1; i += 5 }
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

        let fp = fingerprintFrame(img)

        // Apple Vision: faces + attention saliency + scene/object classification
        let faceReq = VNDetectFaceCaptureQualityRequest()
        let salReq = VNGenerateAttentionBasedSaliencyImageRequest()
        let clsReq = VNClassifyImageRequest()
        try? VNImageRequestHandler(cgImage: img, options: [:]).perform([faceReq, salReq, clsReq])

        let faces = (faceReq.results ?? []).filter { $0.boundingBox.width * $0.boundingBox.height > 0.0006 }.count
        var salientArea = 0.0
        if let objs = salReq.results?.first?.salientObjects, !objs.isEmpty {
            let box = objs.reduce(objs[0].boundingBox) { $0.union($1.boundingBox) }
            salientArea = Double(box.width * box.height)
        }
        var topLabel = ""
        var topLabelConf = 0.0
        var floorConf = 0.0
        var wallConf = 0.0
        var softEmptyConf = 0.0
        for obs in (clsReq.results ?? []).prefix(12) {
            let id = obs.identifier.lowercased()
            let c = Double(obs.confidence)
            if topLabel.isEmpty && c >= 0.25 { topLabel = id; topLabelConf = c }
            if floorLabels.contains(id) { floorConf = max(floorConf, c) }
            if wallCeilingLabels.contains(id) { wallConf = max(wallConf, c) }
            if softEmptyLabels.contains(id) { softEmptyConf = max(softEmptyConf, c) }
        }

        frames.append(FrameMetrics(
            t: (t * 100).rounded() / 100, sharp: sharp, mean: mean, stdDev: stdDev,
            blown: blown, crushed: crushed,
            dhash: fp.dhash64, dhashHex: fp.dhashHex, color: fp.color, colorHex: fp.colorHex,
            faces: faces, salientArea: salientArea,
            topLabel: topLabel, topLabelConf: topLabelConf,
            floorConf: floorConf, wallConf: wallConf, softEmptyConf: softEmptyConf
        ))
    }

    guard !frames.isEmpty else {
        out["error"] = "no_frames"
        return out
    }

    // Motion between consecutive sampled frames
    for idx in 1..<frames.count {
        let prev = frames[idx - 1]
        let cur = frames[idx]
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

    // Relative sharpness baseline (75th percentile so a mostly-bad clip still knows what sharp looks like)
    let sortedSharp = frames.map { $0.sharp }.sorted()
    let refSharp = sortedSharp[min(sortedSharp.count - 1, Int(Double(sortedSharp.count) * 0.75))]

    // Classify each sampled frame as keep vs meaningless cut
    for idx in 0..<frames.count {
        let f = frames[idx]
        let hasFace = f.faces > 0
        var reason = ""
        if f.mean < 20.0 || f.crushed > 0.72 {
            reason = "dark"
        } else if f.blown > 0.65 || f.mean > 240.0 {
            reason = "blank"
        } else if !hasFace && f.stdDev < 15.0 {
            reason = "empty"
        } else if !hasFace && f.floorConf >= 0.38 {
            reason = "floor"
        } else if !hasFace && f.wallConf >= 0.45 && f.stdDev < 42.0 {
            reason = "wall"
        } else if !hasFace && f.softEmptyConf >= 0.55 && f.stdDev < 32.0 {
            reason = "pocket"
        } else if !hasFace && f.sharp < 55.0 {
            reason = "blur"
        } else if !hasFace && f.motionDhash >= 24 && f.motionColor >= 28.0 && f.sharp < max(180.0, refSharp * 0.55) {
            reason = "shake"
        } else if !hasFace && refSharp > 260.0 && f.sharp < refSharp * 0.24 {
            reason = "blur"
        }
        if !reason.isEmpty {
            frames[idx].cut = true
            frames[idx].reason = reason
        }
    }

    // Light temporal smoothing: absorb an isolated 1-frame cut in the middle unless dark/floor/blank,
    // and absorb an isolated 1-frame keep sandwiched between two cuts when short.
    if frames.count >= 3 {
        let orig = frames
        for idx in 1..<(frames.count - 1) {
            if orig[idx].cut && !orig[idx - 1].cut && !orig[idx + 1].cut {
                if orig[idx].reason == "shake" || orig[idx].reason == "blur" {
                    frames[idx].cut = false
                    frames[idx].reason = ""
                }
            } else if !orig[idx].cut && orig[idx - 1].cut && orig[idx + 1].cut && orig[idx].faces == 0 {
                frames[idx].cut = true
                frames[idx].reason = orig[idx - 1].reason
            }
        }
    }

    // Build contiguous timeline segments [start, end] covering 0..duration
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
            if !frames[endIdx].reason.isEmpty {
                reasonCounts[frames[endIdx].reason, default: 0] += 1
            }
            endIdx += 1
        }
        let mainReason = reasonCounts.max(by: { $0.value < $1.value })?.key ?? ""
        segments.append([
            "start": bounds[segIdx],
            "end": bounds[endIdx],
            "cut": isCut,
            "reason": mainReason,
            "f0": segIdx,
            "f1": endIdx,
        ])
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

    // Representative keyframes (up to 5 evenly spaced from kept frames, else all frames)
    let kfSource = keptFrames.isEmpty ? frames : keptFrames
    let kfCount = min(5, kfSource.count)
    var keyframes: [[String: Any]] = []
    for k in 0..<kfCount {
        let pickIdx = kfCount == 1 ? kfSource.count / 2 : k * (kfSource.count - 1) / (kfCount - 1)
        let f = kfSource[pickIdx]
        keyframes.append(["t": f.t, "dhash": f.dhashHex, "color": f.colorHex])
    }

    // Save filmstrip sprite if requested
    var stripSaved = false
    if let sp = stripPath, !sp.isEmpty {
        stripSaved = saveFilmstrip(stripImages, to: sp)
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
    out["strip_n"] = stripSaved ? stripImages.count : 0
    out["strip_w"] = stripTileW
    out["strip_h"] = stripTileH
    out["frames"] = frames.map { f -> [String: Any] in
        [
            "t": f.t,
            "cut": f.cut,
            "reason": f.reason,
            "label": f.topLabel,
            "sharp": Int(f.sharp.rounded()),
            "motion": f.motionDhash,
        ]
    }
    return out
}

func trimVideo(src: String, dst: String, rangesJson: String) -> [String: Any] {
    guard let data = rangesJson.data(using: .utf8),
          let rawRanges = try? JSONSerialization.jsonObject(with: data) as? [[Double]],
          !rawRanges.isEmpty else {
        return ["error": "Invalid trim ranges."]
    }
    let srcURL = URL(fileURLWithPath: src)
    let dstURL = URL(fileURLWithPath: dst)
    let asset = AVURLAsset(url: srcURL)
    let duration = CMTimeGetSeconds(asset.duration)
    guard duration.isFinite && duration > 0 else {
        return ["error": "Could not read video duration."]
    }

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
        let s = max(0.0, min(duration, pair[0]))
        let e = max(0.0, min(duration, pair[1]))
        if e - s < 0.05 { continue }
        let range = CMTimeRange(start: CMTime(seconds: s, preferredTimescale: timescale),
                                end: CMTime(seconds: e, preferredTimescale: timescale))
        do {
            try dstVideo.insertTimeRange(range, of: srcVideo, at: cursor)
            if let sa = srcAudio, let da = dstAudio {
                try? da.insertTimeRange(range, of: sa, at: cursor)
            }
            cursor = CMTimeAdd(cursor, range.duration)
        } catch {
            return ["error": "Could not assemble clip segments: \(error.localizedDescription)"]
        }
    }
    let outDur = CMTimeGetSeconds(cursor)
    guard outDur >= 0.05 else {
        return ["error": "Nothing left to keep after cutting."]
    }

    let ext = dstURL.pathExtension.lowercased()
    let preferredFileType: AVFileType = (ext == "mp4" || ext == "m4v") ? .mp4 : .mov

    // Try Passthrough first (lossless & near-instant), fall back to HighestQuality if needed.
    for (presetName, label) in [(AVAssetExportPresetPassthrough, "passthrough"),
                                (AVAssetExportPresetHighestQuality, "highest")] {
        try? FileManager.default.removeItem(at: dstURL)
        guard let session = AVAssetExportSession(asset: comp, presetName: presetName) else { continue }
        let fileType: AVFileType
        if session.supportedFileTypes.contains(preferredFileType) {
            fileType = preferredFileType
        } else if let first = session.supportedFileTypes.first {
            fileType = first
        } else {
            continue
        }
        session.outputURL = dstURL
        session.outputFileType = fileType
        session.shouldOptimizeForNetworkUse = false
        if let created = asset.creationDate {
            session.metadata = [created]
        }
        let sem = DispatchSemaphore(value: 0)
        session.exportAsynchronously { sem.signal() }
        sem.wait()
        if session.status == .completed {
            return ["ok": true, "duration": (outDur * 100).rounded() / 100, "preset": label]
        }
    }
    return ["error": "Export failed for this video format."]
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
    guard args.count >= 5 else {
        emit(["error": "usage: videopipe trim <src> <dst> <ranges_json>"])
        exit(1)
    }
    let res = autoreleasepool { trimVideo(src: args[2], dst: args[3], rangesJson: args[4]) }
    emit(res)
    exit(res["ok"] as? Bool == true ? 0 : 1)
} else {
    // analyze mode: one JSON object per line {"path": ..., "strip": ...} (or plain path)
    while let line = readLine() {
        let trimmed = line.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.isEmpty { continue }
        let res: [String: Any] = autoreleasepool {
            if trimmed.hasPrefix("{"),
               let data = trimmed.data(using: .utf8),
               let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
               let path = obj["path"] as? String {
                return analyzeVideo(path, stripPath: obj["strip"] as? String)
            }
            return analyzeVideo(trimmed, stripPath: nil)
        }
        emit(res)
    }
}
