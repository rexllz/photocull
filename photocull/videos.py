"""Video-specific grouping, quality scoring, and Best-take ranking.

Unlike photos, videos have duration, multiple keyframes over time, stability,
and meaningless segments (floor/ground/ceiling/dark/blur/shake) that can be cut.
"""
import json

from .grouping import _Union, color_distance, hamming

# Weights for a video's overall quality score (0-100).
W_USABLE, W_STABILITY, W_FOCUS, W_EXPOSURE = 0.35, 0.25, 0.20, 0.20
NEAR_VIDEO_BITS = 14
NEAR_VIDEO_COLOR = 9


def parse_video_meta(text):
    try:
        return json.loads(text) if text else None
    except ValueError:
        return None


def prepare_video(shot):
    """Attach parsed video analysis & decoded keyframe fingerprints to a video shot."""
    vm = parse_video_meta(shot["rep"].get("video_meta"))
    shot["video_meta"] = vm
    kfs = []
    if vm:
        for kf in vm.get("keyframes") or []:
            try:
                kfs.append((int(kf["dhash"], 16), list(bytes.fromhex(kf["color"]))))
            except (KeyError, TypeError, ValueError):
                pass
    shot["keyframes"] = kfs
    shot["duration"] = float(vm.get("duration") or 0.0) if vm else 0.0
    return shot


def keyframe_distance(a, b):
    """Best (dhash bits, color distance) across sampled keyframes of two videos, or None."""
    ka, kb = a.get("keyframes") or [], b.get("keyframes") or []
    if not ka or not kb:
        return None
    best = None
    for da, ca in ka:
        for db, cb in kb:
            bits = hamming(da, db)
            col = color_distance(ca, cb)
            score = col + bits * 0.4
            if best is None or score < best[0]:
                best = (score, bits, col)
    return (best[1], best[2]) if best else None


def near_identical_videos(a, b):
    """Re-saved or re-encoded copy of the same clip at any time."""
    if a["duration"] > 0 and b["duration"] > 0:
        hi = max(a["duration"], b["duration"])
        lo = min(a["duration"], b["duration"])
        if hi - lo > max(1.5, hi * 0.15):
            return False
    dist = keyframe_distance(a, b)
    return dist is not None and dist[0] <= NEAR_VIDEO_BITS and dist[1] <= NEAR_VIDEO_COLOR


def same_video_scene(a, b, looseness):
    """Two video takes filmed within `window` seconds showing the same scene."""
    dist = keyframe_distance(a, b)
    if dist is None:
        return False
    bits, col = dist
    if col <= 1.9 * looseness:
        return True
    return col <= 12 + 3.2 * looseness and bits <= 6.5 * looseness


def assess_video_alone(shot):
    """Video quality score for a clip by itself."""
    vm = shot.get("video_meta")
    if not vm:
        return None
    usable = int(round(max(0.0, min(1.0, float(vm.get("usable_ratio", 1.0)))) * 100))
    stability = int(round(max(0.0, min(100.0, float(vm.get("stability", 100))))))
    exposure = int(round(max(0.0, min(100.0, float(vm.get("exposure", 100))))))
    sharp = float(vm.get("sharp", 0.0))
    focus = int(round(min(100.0, 100.0 * (max(0.0, sharp) / 500.0) ** 0.5))) if sharp > 0 else 50
    overall = int(round(W_USABLE * usable + W_STABILITY * stability
                        + W_FOCUS * focus + W_EXPOSURE * exposure))
    return {
        "overall": overall,
        "usable": usable,
        "stability": stability,
        "focus": focus,
        "exposure": exposure,
        "junk": bool(vm.get("junk_clip")),
    }


def assess_video_group(members):
    """Score each video take in a group, normalizing sharpness against the sharpest take."""
    scored = [s for s in members if s.get("video_meta")]
    for s in members:
        s["score"] = None
    if not scored:
        return
    best_sharp = max(float(s["video_meta"].get("sharp", 0.0)) for s in scored) or 1.0
    for s in scored:
        vm = s["video_meta"]
        usable = int(round(max(0.0, min(1.0, float(vm.get("usable_ratio", 1.0)))) * 100))
        stability = int(round(max(0.0, min(100.0, float(vm.get("stability", 100))))))
        exposure = int(round(max(0.0, min(100.0, float(vm.get("exposure", 100))))))
        focus = int(round(100.0 * (max(0.0, float(vm.get("sharp", 0.0))) / best_sharp) ** 0.5))
        overall = int(round(W_USABLE * usable + W_STABILITY * stability
                            + W_FOCUS * focus + W_EXPOSURE * exposure))
        s["score"] = {
            "overall": overall,
            "usable": usable,
            "stability": stability,
            "focus": focus,
            "exposure": exposure,
            "junk": bool(vm.get("junk_clip")),
        }


def rank_video(shot):
    """Sort key, best take first: not a junk clip, highest video score, highest
    resolution, longer usable content, original name."""
    vm = shot.get("video_meta") or {}
    score = shot.get("score")
    usable_sec = float(vm.get("duration") or 0.0) * float(vm.get("usable_ratio", 1.0))
    return (
        bool(vm.get("junk_clip")),
        -(score["overall"] if score else -1),
        -shot["pixels"],
        -round(usable_sec, 1),
        shot["copy_name"],
        len(shot["rep"]["path"]),
        shot["rep"]["path"],
    )


def group_videos(videos, threshold=10, window=120):
    """Group duplicate and retake videos using multi-keyframe visual similarity."""
    for s in videos:
        prepare_video(s)
    u = _Union(len(videos))

    # 1. Byte-identical videos.
    by_sig = {}
    for i, s in enumerate(videos):
        if s["sig"]:
            by_sig.setdefault(s["sig"], []).append(i)
    for same in by_sig.values():
        for i in same[1:]:
            u.join(same[0], i)

    with_kf = [i for i, s in enumerate(videos) if s["keyframes"]]

    # 2. Near-identical copies at any time (bounded pairwise check; video counts are far smaller than photos).
    if len(with_kf) <= 500:
        for a_idx in range(len(with_kf)):
            i = with_kf[a_idx]
            for b_idx in range(a_idx + 1, len(with_kf)):
                j = with_kf[b_idx]
                if u.find(i) != u.find(j) and near_identical_videos(videos[i], videos[j]):
                    u.join(i, j)

    # 3. Similar takes filmed within `window` seconds of each other.
    runs = []
    for i in sorted(with_kf, key=lambda idx: videos[idx]["taken"]):
        shot = videos[i]
        runs = [r for r in runs if shot["taken"] - videos[r[-1]]["taken"] <= window]
        best = None
        for run in runs:
            if same_video_scene(shot, videos[run[-1]], threshold) and \
                    same_video_scene(shot, videos[run[0]], threshold):
                dist = keyframe_distance(shot, videos[run[-1]])
                d = dist[1] if dist else 999.0
                if best is None or d < best[0]:
                    best = (d, run)
        if best:
            best[1].append(i)
            u.join(best[1][0], i)
        else:
            runs.append([i])

    components = {}
    for i in range(len(videos)):
        components.setdefault(u.find(i), []).append(videos[i])

    groups = []
    for members in components.values():
        if len(members) < 2:
            continue
        assess_video_group(members)
        members.sort(key=rank_video)
        sigs = {s["sig"] for s in members}
        exact = len(sigs) == 1 and None not in sigs
        kept = set()
        for s in members:
            s["identical"] = s["sig"] is not None and sum(m["sig"] == s["sig"] for m in members) > 1
            s["suggest_trash"] = s["sig"] is not None and s["sig"] in kept
            if s["sig"]:
                kept.add(s["sig"])
        groups.append({"kind": "exact" if exact else "similar", "shots": members,
                       "taken": min(s["taken"] for s in members)})
    groups.sort(key=lambda g: (g["kind"] != "exact", g["taken"]))
    for n, g in enumerate(groups):
        g["id"] = n
    return groups
