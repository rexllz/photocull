"""Scan a folder of photos/videos and cache a thumbnail + fingerprint per file.

Everything here uses tools that ship with macOS (`sips`, `qlmanage`), so there
is nothing to install and Nikon RAW (.NEF) files are decoded by the system.
"""
import hashlib
import json
import os
import queue
import shutil
import sqlite3
import struct
import subprocess
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

RAW_EXTS = {".nef", ".nrw"}
JPEG_EXTS = {".jpg", ".jpeg"}
IMAGE_EXTS = RAW_EXTS | JPEG_EXTS | {".heic", ".heif", ".png", ".tif", ".tiff"}
VIDEO_EXTS = {".mov", ".mp4", ".m4v", ".avi"}
PREVIEW_CACHE_BYTES = 500 * 1024 * 1024   # full-size previews kept on the Mac, oldest dropped first

THUMB_PX = 480
QHASH_CHUNK = 1 << 20  # 1 MB

SCHEMA = """
CREATE TABLE IF NOT EXISTS files (
    path  TEXT PRIMARY KEY,
    size  INTEGER NOT NULL,
    mtime REAL NOT NULL,
    taken REAL NOT NULL,
    w     INTEGER,
    h     INTEGER,
    dhash TEXT,
    qhash TEXT,
    thumb TEXT,
    kind  TEXT NOT NULL,
    color TEXT,
    quality TEXT,
    video_meta TEXT
)
"""
COLUMNS = ("path", "size", "mtime", "taken", "w", "h", "dhash", "qhash", "thumb", "kind", "color",
           "quality", "video_meta")
QUALITY_VERSION = 1            # bump when photoscore.swift changes what it measures
VIDEO_VERSION = 1              # bump when videopipe.swift changes what it measures
SCORER_SOURCE = Path(__file__).parent / "photoscore.swift"
VIDEO_PIPE_SOURCE = Path(__file__).parent / "videopipe.swift"
HASH_SIDE = 16                 # 16x16 comparisons -> 256-bit shape fingerprint
HASH_HEX = HASH_SIDE * HASH_SIDE // 4
COLOR_GRID = 4                 # 4x4 grid of average colours


def cache_dir(root):
    """Per-library cache, kept out of the photo folder itself."""
    key = hashlib.sha1(str(root).encode()).hexdigest()[:12]
    d = Path.home() / "Library" / "Caches" / "photocull" / key
    (d / "thumbs").mkdir(parents=True, exist_ok=True)
    (d / "previews").mkdir(exist_ok=True)
    (d / "strips").mkdir(exist_ok=True)
    return d


def open_db(cache):
    db = sqlite3.connect(str(cache / "index.db"), check_same_thread=False)
    db.execute(SCHEMA)
    have = [c[1] for c in db.execute("PRAGMA table_info(files)")]
    for column in ("color", "quality", "video_meta"):  # cache made by an older version
        if column not in have:
            db.execute("ALTER TABLE files ADD COLUMN %s TEXT" % column)
    return db


def find_media(root):
    """Yield (path, kind) for every photo/video under root, skipping hidden files."""
    for dirpath, dirnames, filenames in os.walk(str(root)):
        dirnames[:] = [d for d in dirnames if not d.startswith(".")]
        for name in filenames:
            if name.startswith("."):  # includes ._ sidecars found on camera cards
                continue
            ext = os.path.splitext(name)[1].lower()
            if ext in IMAGE_EXTS:
                yield os.path.join(dirpath, name), "image"
            elif ext in VIDEO_EXTS:   # listed for review, never checked for duplicates
                yield os.path.join(dirpath, name), "video"


def _run(cmd, timeout=180):
    return subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=timeout)


def make_jpeg(src, dest, max_px, quality=75):
    """Resize any image the system can read (incl. NEF) to a JPEG. True on success."""
    _run(["sips", "-Z", str(max_px), "-s", "format", "jpeg",
          "-s", "formatOptions", str(quality), src, "--out", dest])
    return os.path.exists(dest) and os.path.getsize(dest) > 0


def _video_thumb(src, dest):
    tmp = tempfile.mkdtemp(prefix="photocull-")
    try:
        _run(["qlmanage", "-t", "-s", str(THUMB_PX), "-o", tmp, src], timeout=60)
        png = os.path.join(tmp, os.path.basename(src) + ".png")
        return os.path.exists(png) and make_jpeg(png, dest, THUMB_PX)
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def _image_meta(src):
    """Capture time and pixel size from the file's own metadata."""
    taken = w = h = None
    out = _run(["sips", "-g", "creation", "-g", "pixelWidth", "-g", "pixelHeight", src],
               timeout=60).stdout.decode("utf-8", "replace")
    for line in out.splitlines():
        key, _, val = line.strip().partition(": ")
        try:
            if key == "creation":
                taken = time.mktime(time.strptime(val.strip(), "%Y:%m:%d %H:%M:%S"))
            elif key == "pixelWidth":
                w = int(val)
            elif key == "pixelHeight":
                h = int(val)
        except ValueError:
            pass
    return taken, w, h


def bmp_pixels(data):
    """Rows of (r, g, b) from an uncompressed 24/32-bit BMP."""
    (offset,) = struct.unpack_from("<I", data, 10)
    w, h = struct.unpack_from("<ii", data, 18)
    (bpp,) = struct.unpack_from("<H", data, 28)
    step = bpp // 8
    stride = (w * step + 3) & ~3
    rows = []
    for y in range(abs(h)):
        base = offset + y * stride
        rows.append([(data[base + x * step + 2], data[base + x * step + 1], data[base + x * step])
                     for x in range(w)])
    if h > 0:  # positive height means the rows are stored bottom-up
        rows.reverse()
    return rows


def dhash_rows(rows):
    """Difference hash: one bit per horizontally adjacent pair of brightness values."""
    bits = 0
    for row in rows:
        for x in range(len(row) - 1):
            bits = (bits << 1) | (1 if row[x] > row[x + 1] else 0)
    return bits


def color_grid(pixels):
    """Average colour of each cell in a COLOR_GRID x COLOR_GRID grid, as a flat list."""
    cell = HASH_SIDE // COLOR_GRID
    out = []
    for gy in range(COLOR_GRID):
        for gx in range(COLOR_GRID):
            block = [pixels[y][x] for y in range(gy * cell, (gy + 1) * cell)
                     for x in range(gx * cell, (gx + 1) * cell)]
            out.extend(sum(p[c] for p in block) // len(block) for c in range(3))
    return out


def fingerprint(image):
    """(shape hash, colour grid) as hex strings, or (None, None) if unreadable.

    The shape hash says where the picture gets brighter or darker; the colour grid
    says what colours sit where. Two shots must agree on both to count as similar.
    """
    fd, tmp = tempfile.mkstemp(suffix=".bmp", prefix="photocull-")
    os.close(fd)
    try:
        _run(["sips", "-z", str(HASH_SIDE), str(HASH_SIDE + 1), "-s", "format", "bmp",
              image, "--out", tmp], timeout=60)
        with open(tmp, "rb") as f:
            data = f.read()
        if len(data) < 54:
            return None, None
        pixels = bmp_pixels(data)
        if len(pixels) == HASH_SIDE + 1:  # rotated images come back as 16 wide x 17 high
            pixels = [list(col) for col in zip(*pixels)]
        if len(pixels) != HASH_SIDE or len(pixels[0]) != HASH_SIDE + 1:
            return None, None
        gray = [[r * 299 + g * 587 + b * 114 for r, g, b in row] for row in pixels]
        return ("%0*x" % (HASH_HEX, dhash_rows(gray)),
                "".join("%02x" % v for v in color_grid(pixels)))
    except (OSError, struct.error, IndexError):
        return None, None
    finally:
        try:
            os.unlink(tmp)
        except OSError:
            pass


def quick_hash(path, size):
    """Content hash. Whole file when small, else size + start/middle/end samples."""
    h = hashlib.sha1(str(size).encode())
    with open(path, "rb") as f:
        if size <= 4 * QHASH_CHUNK:
            for block in iter(lambda: f.read(QHASH_CHUNK), b""):
                h.update(block)
        else:
            for pos in (0, size // 2, size - QHASH_CHUNK):
                f.seek(pos)
                h.update(f.read(QHASH_CHUNK))
    return h.hexdigest()


def _process(path, kind, st, thumbs):
    thumb = str(thumbs / (hashlib.sha1(path.encode()).hexdigest() + ".jpg"))
    taken = w = h = None
    try:
        if kind == "image":
            ok = make_jpeg(path, thumb, THUMB_PX)
            taken, w, h = _image_meta(path)
        else:
            ok = _video_thumb(path, thumb)
        # Videos get no fingerprint, so they are never grouped as duplicates.
        dhash, color = fingerprint(thumb) if ok and kind == "image" else (None, None)
    except (subprocess.TimeoutExpired, OSError):
        ok, dhash, color = False, None, None
    return {"path": path, "size": st.st_size, "mtime": st.st_mtime,
            "taken": taken or st.st_mtime, "w": w, "h": h, "dhash": dhash,
            "qhash": None, "thumb": thumb if ok else None, "kind": kind, "color": color,
            "quality": None, "video_meta": None}


def _refingerprint(row):
    """Upgrade a cached row made by an older version, reusing its thumbnail."""
    try:
        row["dhash"], row["color"] = fingerprint(row["thumb"])
    except (subprocess.TimeoutExpired, OSError):
        row["dhash"], row["color"] = None, None
    return row


def _save(db, row):
    db.execute("INSERT OR REPLACE INTO files VALUES (%s)" % ",".join("?" * len(COLUMNS)),
               [row[c] for c in COLUMNS])


def prune_previews(cache, keep_ids=None, limit=PREVIEW_CACHE_BYTES):
    """Keep the preview cache small: drop previews of photos that are gone, then the
    least recently viewed ones until the total is under `limit`."""
    folder = Path(cache) / "previews"
    entries = []
    for f in folder.glob("*.jpg"):
        try:
            st = f.stat()
        except OSError:
            continue
        if keep_ids is not None and f.stem not in keep_ids:
            try:
                f.unlink()
            except OSError:
                pass
            continue
        entries.append((st.st_mtime, st.st_size, f))
    total = sum(size for _, size, _ in entries)
    for _, size, f in sorted(entries):
        if total <= limit:
            break
        try:
            f.unlink()
            total -= size
        except OSError:
            pass


def prune_thumbs(cache, keep):
    """Delete thumbnails no file refers to any more."""
    for f in (Path(cache) / "thumbs").glob("*.jpg"):
        if str(f) not in keep:
            try:
                f.unlink()
            except OSError:
                pass


def strip_path(cache, path):
    """Filmstrip JPEG path for a video in the library cache."""
    return str(Path(cache) / "strips" / (hashlib.sha1(path.encode()).hexdigest() + ".jpg"))


def prune_strips(cache, keep_video_paths):
    """Delete video filmstrips no video refers to any more."""
    keep = {strip_path(cache, p) for p in keep_video_paths}
    for f in (Path(cache) / "strips").glob("*.jpg"):
        if str(f) not in keep:
            try:
                f.unlink()
            except OSError:
                pass


def forget(db, paths, keep_thumbs=False):
    """Drop files (and their thumbnails) from the cache."""
    for p in paths:
        for (thumb,) in db.execute("SELECT thumb FROM files WHERE path=?", (p,)):
            if thumb and not keep_thumbs:
                try:
                    os.unlink(thumb)
                except OSError:
                    pass
        db.execute("DELETE FROM files WHERE path=?", (p,))
    db.commit()


def scan(root, db, cache, progress=None, rescan=False):
    """Index every media file under root. Unchanged files are reused from the cache."""
    cached = {}
    if not rescan:
        for values in db.execute("SELECT %s FROM files" % ",".join(COLUMNS)):
            row = dict(zip(COLUMNS, values))
            cached[row["path"]] = row

    rows, todo, stale, seen = [], [], [], set()
    for path, kind in find_media(root):
        try:
            st = os.stat(path)
        except OSError:
            continue
        seen.add(path)
        old = cached.get(path)
        fresh = old and old["size"] == st.st_size and abs(old["mtime"] - st.st_mtime) < 1
        if fresh and old["thumb"] is None:
            rows.append(old)
        elif fresh and os.path.exists(old["thumb"]):
            current = old["dhash"] and len(old["dhash"]) == HASH_HEX and old["color"]
            (rows if current else stale).append(old)
        else:
            todo.append((path, kind, st))

    forget(db, [p for p in cached if p not in seen])

    thumbs = cache / "thumbs"
    done, total = 0, len(todo) + len(stale)

    def work(job):
        return _refingerprint(job) if isinstance(job, dict) else _process(job[0], job[1], job[2], thumbs)

    with ThreadPoolExecutor(max_workers=os.cpu_count() or 4) as pool:
        for row in pool.map(work, stale + todo):
            _save(db, row)
            rows.append(row)
            done += 1
            if done % 25 == 0:
                db.commit()
            if progress:
                progress(done, total, "Reading new files")
    db.commit()
    score_quality(rows, db, progress)
    analyze_videos(rows, db, cache, progress)
    return rows


def _compile_swift(source, name):
    """Compile a Swift helper into ~/Library/Caches/photocull/bin, cached by source hash."""
    if not source.exists():
        return None
    tag = hashlib.sha1(source.read_bytes()).hexdigest()[:10]
    out = Path.home() / "Library" / "Caches" / "photocull" / "bin" / ("%s-%s" % (name, tag))
    if out.exists():
        return str(out)
    out.parent.mkdir(parents=True, exist_ok=True)
    try:
        _run(["swiftc", "-O", "-o", str(out), str(source)], timeout=600)
    except (OSError, subprocess.TimeoutExpired):
        return None
    return str(out) if out.exists() else None


def scorer_binary():
    """Path to the compiled photoscore helper, building it on first use. None if it can't be built."""
    return _compile_swift(SCORER_SOURCE, "photoscore")


def videopipe_binary():
    """Path to the compiled videopipe helper, building it on first use. None if it can't be built."""
    return _compile_swift(VIDEO_PIPE_SOURCE, "videopipe")


def _has_video_meta(row, cache):
    try:
        meta = json.loads(row["video_meta"]) if row.get("video_meta") else None
        if not meta or meta.get("v") != VIDEO_VERSION:
            return False
        if meta.get("strip_n", 0) > 0 and not os.path.exists(strip_path(cache, row["path"])):
            return False
        return True
    except ValueError:
        return False


def analyze_videos(rows, db, cache, progress=None, workers=3):
    """Sample frames, generate filmstrips, and detect meaningless segments for videos."""
    todo = [r for r in rows if r["kind"] == "video" and "\n" not in r["path"]
            and not _has_video_meta(r, cache)]
    if not todo:
        return
    if progress:
        progress(0, len(todo), "Preparing the video analyzer")
    binary = videopipe_binary()
    if not binary:
        return
    (Path(cache) / "strips").mkdir(exist_ok=True)
    results = queue.Queue()

    def work(batch):
        proc = subprocess.Popen([binary, "analyze"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                stderr=subprocess.DEVNULL, universal_newlines=True)
        try:
            for row in batch:
                measured = None
                try:
                    req = json.dumps({"path": row["path"], "strip": strip_path(cache, row["path"])})
                    proc.stdin.write(req + "\n")
                    proc.stdin.flush()
                    line = proc.stdout.readline()
                    if line:
                        measured = json.loads(line)
                        measured.pop("path", None)
                except (OSError, ValueError):
                    pass
                results.put((row, measured))
                if proc.poll() is not None:
                    break
        finally:
            proc.kill()
            results.put(None)

    workers = min(workers, len(todo))
    for k in range(workers):
        threading.Thread(target=work, args=(todo[k::workers],), daemon=True).start()
    done = finished = 0
    while finished < workers:
        item = results.get()
        if item is None:
            finished += 1
            continue
        row, measured = item
        done += 1
        if measured and "error" not in measured:
            if measured.get("w"):
                row["w"] = measured["w"]
            if measured.get("h"):
                row["h"] = measured["h"]
            if measured.get("taken"):
                row["taken"] = measured["taken"]
            row["video_meta"] = json.dumps(measured)
            _save(db, row)
            if done % 10 == 0:
                db.commit()
        if progress:
            progress(done, len(todo), "Analyzing video scenes and junk segments")
    db.commit()


def reprocess_video(path, db, cache):
    """Re-index a single video file after trimming and return its updated row."""
    st = os.stat(path)
    row = _process(path, "video", st, Path(cache) / "thumbs")
    _save(db, row)
    db.commit()
    analyze_videos([row], db, cache)
    return row


def trim_video(src, dst, keep_ranges):
    """Export kept [[start, end], ...] ranges of src to dst using AVFoundation."""
    binary = videopipe_binary()
    if not binary:
        return {"error": "Swift compiler is required to trim videos."}
    try:
        proc = _run([binary, "trim", src, dst, json.dumps(keep_ranges)], timeout=600)
        return json.loads(proc.stdout.decode("utf-8", "replace") or "{}")
    except (OSError, ValueError, subprocess.TimeoutExpired) as exc:
        return {"error": "Trim failed: %s" % exc}


def _has_quality(row):
    try:
        return bool(row["quality"]) and json.loads(row["quality"]).get("v") == QUALITY_VERSION
    except ValueError:
        return False


def score_quality(rows, db, progress=None, workers=6):
    """Measure sharpness, tilt and exposure for photos that have no score yet."""
    todo = [r for r in rows if r["kind"] == "image" and "\n" not in r["path"] and not _has_quality(r)]
    if not todo:
        return
    if progress:
        progress(0, len(todo), "Preparing the photo scorer")
    binary = scorer_binary()
    if not binary:
        return  # no Swift compiler: the app still works, just without quality scores
    results = queue.Queue()

    def work(batch):
        proc = subprocess.Popen([binary], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                stderr=subprocess.DEVNULL, universal_newlines=True)
        try:
            for row in batch:
                measured = None
                try:
                    proc.stdin.write(row["path"] + "\n")
                    proc.stdin.flush()
                    measured = json.loads(proc.stdout.readline())
                    measured.pop("path", None)
                except (OSError, ValueError):
                    pass
                results.put((row, measured))
                if proc.poll() is not None:
                    break
        finally:
            proc.kill()
            results.put(None)

    workers = min(workers, len(todo))
    for k in range(workers):
        threading.Thread(target=work, args=(todo[k::workers],), daemon=True).start()
    done = finished = 0
    while finished < workers:
        item = results.get()
        if item is None:
            finished += 1
            continue
        row, measured = item
        done += 1
        if measured and "error" not in measured:
            row["quality"] = json.dumps(measured)
            db.execute("UPDATE files SET quality=? WHERE path=?", (row["quality"], row["path"]))
            if done % 50 == 0:
                db.commit()
        if progress:
            progress(done, len(todo), "Checking sharpness, tilt and exposure")
    db.commit()


def fill_qhashes(rows, db):
    """Content-hash only files whose byte size collides with another file's."""
    by_size = {}
    for row in rows:
        by_size.setdefault(row["size"], []).append(row)
    for size, same in by_size.items():
        if len(same) < 2:
            continue
        for row in same:
            if row["qhash"]:
                continue
            try:
                row["qhash"] = quick_hash(row["path"], size)
            except OSError:
                continue
            db.execute("UPDATE files SET qhash=? WHERE path=?", (row["qhash"], row["path"]))
    db.commit()
