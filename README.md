# photocull

Clear out duplicate and look-alike photos and videos from a camera card or
media folder — and quickly cut meaningless segments out of your video clips.

photocull automatically separates **Photos** and **Videos** into dedicated
workflows:

- **Photos pipeline:** groups identical and look-alike shots, scores each one
  for focus, tilt and exposure, and lets you move unwanted shots to the Trash
  in one batch.
- **Videos pipeline:** groups duplicate and retake clips, ranks the best take
  by usability and stability, flags meaningless footage (floor, wall/ceiling,
  pocket/empty, dark, blank, blur, heavy shake), and provides an interactive
  filmstrip cutter with lossless export and Undo.
- **Phone workflow:** review from your phone over Wi-Fi via QR code, or push
  original photos and videos directly from your Mac to your connected phone in
  one click.

It runs entirely on your Mac: a local web page, no account, no upload, no
cloud. Powered by a compiled **Rust** core paired with a native macOS **Swift**
media bridge.

![Review page: groups of similar shots with scores](docs/review.png)

> [!NOTE]
> photocull moves files to the Trash at your request (including original videos
> replaced by a trim). Review before you empty the Trash, and see
> [Privacy and safety](#privacy-and-safety) for the risks, in particular the
> [warning about phone access](#review-from-your-phone).

## Requirements

- macOS (uses Apple's ImageIO, AVFoundation and Vision frameworks)
- Xcode command line tools (provides the Swift compiler):

  ```sh
  xcode-select --install
  ```

- Rust / Cargo (`brew install rust` or `rustup`)

## Quick start

```sh
git clone https://github.com/rexllz/photocull.git
cd photocull
./photocull.sh
```

The first run builds the Rust release binary and compiles the Swift media
helper once, prints a startup health check, config summary and local session
URL in the terminal (with live timestamped event logs as you scan, trim or
connect a phone), and opens the Web UI automatically in your browser. Choose a
folder (or paste its path), wait for the fast initial scan, then review. Click
**Quit** in the page (Mac-only — also disconnects any active phone link), run
`./photocull.sh stop`, or press `Ctrl+C` in the terminal to stop the server.

![Start page](docs/welcome.png)

To skip the chooser, pass the folder: `./photocull.sh /path/to/photos`.

### Try it without your own photos

```sh
python3 demo/make_demo.py      # draws 17 synthetic photos and a short video into ./demo-photos
./photocull.sh demo-photos
```

The script only ever replaces a folder it created itself.

The demo set contains bursts where one frame is good, one is tilted and one is
out of focus, plus exact copies, a few one-off scenes and a 3-second clip (made
only if the Swift compiler is installed). The screenshots in this README were
taken from it.

### What to expect on the first run

- **Progressive loading (Rust core):** the initial pass reads metadata and
  thumbnails in parallel and opens the review page right away. Deeper Vision
  photo scoring and video segment analysis continue in the background (shown as
  a live status pill in the header), and clicking any video analyzes it on
  demand immediately.
- Later scans reuse the SQLite cache and only read new or changed files.
- The first run compiles the native Swift media helper once (about 20–30
  seconds).
- macOS may ask whether the terminal can access the folder or removable volume
  you picked. Allow it, or the scan finds nothing.

## Dual workflows: Photos & Videos

When a folder contains both photos and videos, photocull shows a top-level
**Photos | Videos** switcher in the header so each media type uses its own
grouping rules, scoring weights, sort options, and controls. Default ordering
is **Newest first** across both pipelines.

### Reviewing photos

Each group shows the shots side by side, best first.

Each group has two buttons that finish it in one tap:

- **Keep best** moves every shot except the best one to the Trash straight
  away. **Keep best in all shown groups** in the toolbar does the same for
  every group on screen, after one confirmation.
- **Keep all** keeps every shot and marks the group done: it leaves the group
  list and its shots move to Unique, tagged "Not a duplicate". This is kept in
  memory only: it lasts through Refresh and setting changes, and is forgotten
  when you open another folder or restart photocull. **Restore N skipped** in
  the toolbar brings those groups back.

After anything is moved to the Trash (or replaced by a video trim), an **Undo**
button appears for ten seconds and puts that batch back where it was. Files
stay in the macOS Trash until you empty it either way.

For anything in between, click a shot to switch it between **KEEP** and
**TRASH**, then press **Move to Trash**.

- **View** opens a shot full size; `←` `→` flip between shots.
- **Move to Trash** moves everything marked to the macOS Trash. Nothing is
  deleted permanently until you empty the Trash.

Photo tabs:

| Tab | Shows |
|---|---|
| **All** | Every photo group |
| **Identical** | Byte-for-byte copies, e.g. a card imported twice. Extras start out marked for the Trash. |
| **Similar** | Look-alike shots: bursts, retakes, a subject that moved. Nothing is pre-marked. |
| **Unique** | Every photo with no look-alike, so you can see what was left out and trash any of those too. |
| **Every photo** | All photos, newest first. **Review one by one** opens them full size: `←` `→` (or swipe) to move, `X` (or tap KEEP/TRASH) to mark, **Move N to Trash** without leaving the viewer, and send/download originals. |

![Unique tab](docs/unique.png)

![Every photo tab, with find, day, order and size controls](docs/every.png)

![Reviewing one by one in the full-size viewer](docs/viewer.png)

### Reviewing & trimming videos

![Playing a video](docs/videos.png)

Switching to the **Videos** pipeline applies video-specific grouping, ranking,
and segment cutting:

| Tab | Shows |
|---|---|
| **All** | Every video duplicate or retake group |
| **Identical** | Byte-for-byte duplicate video files (extras pre-marked for Trash) |
| **Similar** | Multiple takes of the same scene filmed within the video retake window (default 2 minutes, adjustable up to 30 minutes) |
| **Needs trim** | Clips with auto-detected meaningless segments (`floor`, `wall`, `pocket`, `empty`, `dark`, `blank`, `blur`, `shake`) or accidental junk clips |
| **Unique** | Videos with no duplicate or retake |
| **Every video** | All videos, newest first, with **Review & trim one by one** |

Every video tile displays its duration, video score, detected junk badges
(e.g. `✂ Cut 4.5s · floor, shake` or `Junk clip`), and a **red/green mini
timeline bar** showing where bad segments sit at a glance.

Toolbar actions in the Videos pipeline:

- **Auto-trim N shown:** cuts detected meaningless segments across all shown
  clips in one go (originals move to Trash with Undo).
- **Mark N junk clips:** marks accidental floor/pocket micro-clips for Trash.

#### Interactive video timeline cutter

Click **✂ Trim** or **Play** on any video to open the player with the
interactive filmstrip timeline underneath:

- **Skip cuts preview:** enabled by default — while playing, the player
  automatically jumps over red **CUT** segments so you preview the final result
  before saving.
- **Click any segment** (or press `C`) to toggle it between **KEEP** and
  **CUT** across the head, tail, or middle of the clip.
- **Drag the white boundary handles** between segments to fine-tune cut points
  while live-scrubbing the video frame.
- **Live manual controls while watching:**
  - `⊣ Cut before` (`[`) — cut everything before the playhead.
  - `Cut after ⊢` (`]`) — cut everything after the playhead.
  - `✂ Cut range` (`I` to mark start → `O` to cut to playhead, `Esc` to cancel)
    — cut any mid-clip range on the fly.
  - `Split` (`T`) — split the segment at the current playhead.
  - `−1s` / `+1s` (`Shift+←` / `Shift+→`), `1×` / `1.5×` / `2×` playback speed,
    click/drag ruler scrubbing, and `↶ Undo edit` (`Z`).
  - Presets: **Auto**, **Ends only** (trim head/tail only), **Keep all**.
- **Apply Cut** / **Apply & Next →**: exports the kept segments via
  AVFoundation (`AVAssetExportPresetPassthrough` for fast lossless remuxing,
  falling back to `HighestQuality` if needed), replaces the clip in place,
  moves the original to macOS Trash, and offers **Undo**.

### Filtering, sorting & shortcuts

Finding files among thousands (the row under the toolbar):

- **Find**: type any part of a file or folder name, e.g. `0154` for
  `DSC_0154.JPG`.
- **Day**: show one day only (newest day first); each day lists its count.
- **Order**: newest first (default), oldest first, file name, largest first,
  lowest score first, plus photo-specific (**most tilted**, **worst exposure**)
  and video-specific (**most junk to cut**, **longest**) orders.
- **S / M / L**: fluid grid picture size.

Controls:

- **Strict / Loose**: visual similarity threshold (configured independently for
  Photos and Videos).
- **Taken within**: burst / retake time window (independent for Photos and
  Videos).
- **Refresh**: pick up files added to the folder since the scan.

Keyboard shortcuts:

- Grid: `J`/`K` next/previous group, `1`–`9` toggle a shot, `B` keep best
  (trash the rest), `A` keep all (group done), `Space` open viewer.
- Viewer: `←`/`→` previous/next item, `X` toggle KEEP/TRASH, `S` send to
  connected phone, `Esc` close.
- Video trimmer: `Space` play/pause, `[` cut before, `]` cut after, `I`/`O`
  mark cut range, `T` split, `C` toggle segment at playhead, `Z` undo timeline
  edit, `Shift+←`/`→` seek ±1s.

## Review from your phone & Send to phone

<img src="docs/phone.png" alt="Review page on a phone" width="300">

> [!WARNING]
> **Phone access is not encrypted.** While it is switched on, the page, its
> key and **the photos and videos themselves** (thumbnails, previews and
> downloads) travel over your Wi-Fi as plain HTTP. On a network shared with
> people you don't know (public, office, hotel, some apartment-building Wi-Fi),
> someone capturing traffic could see those files, or read the key and then
> **view, download or trash the files in the open folder**. Only switch it on
> when you trust everyone on the Wi-Fi (or use your phone's own hotspot), and
> switch it off when you're done. It is off by default, and the page shows a
> warning bar on both the Mac and the phone while it is on.

You can review on a phone while the files stay on the Mac:

1. On the Mac's review page, click **Phone** and confirm. macOS may ask to
   allow incoming connections; choose Allow.
2. Scan the QR code with the phone's camera. The Mac's toolbar updates from
   **Phone: waiting…** to **Phone: connected** as soon as the phone opens the
   page.
3. Tap a shot to mark it, tap **View** to see it full size (swipe to flip
   between shots, pinch to zoom), and use **Move to Trash** as on the Mac.
   Files are moved to the Trash on the Mac; nothing on the phone is touched.
4. Click **Phone: connected** → **Turn off phone access** when you're done.

### Send originals directly from your Mac to your phone

Once Phone access is on, you can push original photos and videos from your Mac
across **every tab** (Photos & Videos) and from the full-size viewer:

- **One-click send:** click **↗ Phone** on any tile — or click **Send to
  phone** (press `S`) in the full-size viewer — to immediately trigger the
  download on your connected phone.
- **Batch send:** click **+** on several tiles across any tabs, then click
  **Send N to phone** in the top bar.
- **No duplicate sends:** sent items are automatically unselected and marked
  green **✓ Sent** so they won't be sent twice during the session.
- **Originals only (no `.zip`):** files pushed from the Mac always download
  individually as their untouched originals (`.JPG`, `.PNG`, `.HEIC`, `.MOV`,
  `.MP4`, etc.). On Android/desktop they download sequentially; on iPhone
  Safari, the first original triggers immediately and a **From Mac** banner
  lists each file with **Download next**, individual **Download**, and
  **Original** (long-press → *Save to Photos*).

### Download directly from the phone

- **One file:** tap **View**, then **Download** to save the original file, or
  **Original** to open it full size (on an iPhone, long-press it to save to
  Photos).
- **Several files:** tap **↓ Select** on each shot you want, then **Download
  N** at the top to download them as a stored `.zip` archive (up to 500 files).

For a RAW + JPEG pair the JPEG is the file sent. Both devices must be on the
same Wi-Fi, and the Mac must stay awake. Some networks (guest, hotel, some
shared building Wi-Fi) isolate devices from each other; phone access cannot work
there.

## Scores and the "Best" shot

### Photos

Every photo in a group gets a score out of 100:

| Check | Weight | How it is measured |
|---|---|---|
| **Focus** | 40% | Edge sharpness (Tenengrad) inside the subject: the faces if there are any, otherwise the region that draws the eye. Shown relative to the sharpest shot in the group. With faces, Apple's face capture quality (blur, eyes, expression) is blended in. |
| **Level** | 35% | The tilt of the longest straight near-level edge (horizon, shoreline, railing), found with a Hough transform. "Tilt n/a" means there is no such line; the check is then left out of the score. |
| **Exposure** | 25% | Share of the frame blown to white or crushed to black, plus overall brightness. |

A clearly over- or under-exposed shot is never best while another is available;
then the highest score wins; ties fall back to having a RAW file, more pixels,
a larger file, and a name without "copy".

### Videos

Every analyzed video gets a score out of 100:

| Check | Weight | How it is measured |
|---|---|---|
| **Usable** | 35% | Share of clip duration not flagged as floor, wall/ceiling, pocket/empty, dark, blank, blur, or heavy shake. |
| **Stability** | 25% | Camera steadiness measured from frame-to-frame motion deltas across kept frames. |
| **Focus** | 20% | Median edge sharpness (Tenengrad) across kept frames (relative to the sharpest take in a group). |
| **Exposure** | 20% | Average exposure quality across kept frames. |

Accidental junk clips are never ranked best take when a usable take exists;
ties favor higher resolution, longer usable duration, and original filenames.

Scores and auto-detected cuts are starting suggestions, not verdicts — always
compare by eye before emptying the Trash.

## How it works

```mermaid
flowchart LR
    subgraph Browser
        P[Review page on the Mac<br>or a phone via QR code]
    end
    subgraph "Rust core (127.0.0.1; Wi-Fi only when phone access is on)"
        S[Async Axum HTTP server<br>session key + Notify long-poll]
        G[Parallel grouping & ranking<br>Photos pipe + Videos pipe]
    end
    subgraph "Native macOS Swift bridge (mediabridge.swift)"
        M[ImageIO · AVFoundation · Vision<br>thumbs · fingerprints · scores · filmstrips · passthrough trim]
    end
    C[(SQLite WAL + Cache<br>~/Library/Caches/photocull)]
    T[(macOS Trash)]
    P <-->|JSON + media + Range| S
    S <--> G
    G <--> M
    G <--> C
    S -->|trashed files & replaced originals| T
```

1. **Fast parallel scan (Phase 1).** Rust walks the folder (`walkdir`), checks
   the WAL SQLite cache, and dispatches new files over persistent multi-core
   `mediabridge` worker pipes (ImageIO for photos, AVFoundation for videos —
   eliminating per-file `sips` and `qlmanage` process launches). Content hashes
   run in parallel via `rayon`, and the UI opens immediately.
2. **Background analysis (Phase 2).** While you browse, background workers
   compute Vision photo scores and fast video segment analysis (320px decode,
   pixel pre-filtering before Apple Vision classification + face protection,
   horizontal filmstrip sprite, and multi-keyframe fingerprints). Clicking an
   unanalyzed video analyzes it on demand immediately.
3. **Separate grouping & ranking.** Photos group by byte identity, 16-band LSH
   near-identity, or burst window; videos group by byte identity, near-identical
   keyframes + duration, or retake window. A RAW file and its same-named JPEG
   (`DSC_0001.NEF` + `DSC_0001.JPG`) count as one shot and stay paired.
4. **Safe Trash & lossless trim.** Deletions and trim replacements move files
   to the macOS Trash via `NSFileManager` with Undo support.

Layout:

```
photocull.sh                launcher (auto-builds and runs the Rust release binary)
rust/Cargo.toml             Rust core crate manifest
rust/src/main.rs            CLI entry and local server bootstrap
rust/src/server.rs          async Axum server, Range streaming, phone LAN & inbox, trim + Undo
rust/src/scanner.rs         parallel directory walk, fast ingest, qhash, background analysis
rust/src/grouping.rs        photo & video grouping, LSH banding, scoring, and ranking
rust/src/db.rs              SQLite WAL cache and cache pruning
rust/src/bridge.rs          persistent Swift bridge worker pool, Trash, QR, folder picker
rust/src/log.rs             TTY-aware formatted startup checks and runtime event logs
rust/src/model.rs           shared data structures and JSON DTOs
photocull/mediabridge.swift unified native macOS helper (ImageIO, AVFoundation, Vision, Trash, QR)
photocull/web/index.html    single-file frontend (Photos & Videos pipes, timeline cutter, phone UI)
demo/make_demo.py           optional synthetic demo media generator
```

## Privacy and safety

- **Nothing leaves your network.** There are no calls to the internet,
  analytics or third-party services, and the page loads no external scripts or
  fonts.
- **Local only by default.** The server listens on `127.0.0.1`, so other
  devices on your network cannot reach it.
- **Phone access is opt-in.** Only while you switch it on does the app also
  answer on your Wi-Fi address (printing the phone URL in the terminal and
  showing a QR code on the Mac). The phone gets its own random key, which stops
  working the moment you switch phone access off or quit photocull. From the
  phone you can review, download and trash within the open folder only:
  choosing folders, trimming videos, sending to phone, toggling phone access,
  and quitting the server stay on the Mac.
- **Phone access is not encrypted.** The connection is plain HTTP inside your
  network, so files you view or download travel in the clear. Use phone access
  on Wi-Fi you trust and switch it off afterwards.
- **Session key & browser hardening.** Every request requires the random
  session key, state-changing requests need both the `HttpOnly; SameSite=Lax`
  cookie and the page's `X-Token` header, unknown `Host` headers are rejected,
  and responses forbid framing and external resources.
- **Trash, not delete.** Deleted files and original videos replaced by a trim
  always go to the macOS Trash and can be restored with Undo or from Finder
  until you empty the Trash. On a camera card or external drive they go to that
  volume's own Trash.
- **Read-only until you act.** Scanning, thumbnails, filmstrips, scores and the
  index live exclusively in `~/Library/Caches/photocull/`. Your media folder is
  only modified when you explicitly move files to Trash or apply a video trim.

### Reporting a security problem

Please open an issue on the repository, without including private details of
your own setup.

## Where data is stored

**On the Mac**, in `~/Library/Caches/photocull/` (delete the folder any time;
it is rebuilt as needed):

- SQLite scan index (`index.db`), thumbnails (`thumbs/`, ~50 KB each), and
  video filmstrips (`strips/`);
- compiled native Swift helper binaries (`bin/`);
- full-size photo previews (`previews/`, ~1 MB each), created on demand and
  capped at 500 MB (least recently viewed dropped first).

**On the phone**, nothing is kept unless you save it:

- Thumbnails, filmstrips and previews may sit in the browser's temporary cache
  for up to an hour. Closing the tab or clearing website data removes them.
- Videos and full-size originals are streamed and not cached by the browser.
- **Download** / **Send to phone** saves originals to the browser's downloads
  (`Files › Downloads` on iPhone). Long-press on **Original** → **Save to
  Photos** saves a copy to your photo library.

## Limitations

- macOS only.
- Developed and checked mostly against camera JPEGs and H.264/HEVC `.MOV`/`.MP4`
  clips. RAW formats rely on macOS ImageIO decoding.
- Files larger than 4 MB are compared by size plus three 1 MB samples (start,
  middle, end) rather than every byte, to keep scanning fast.
- A retake with a very different exposure may not be grouped with its siblings,
  because grouping looks at colour.
- Lossless video passthrough cuts align to keyframe boundaries; when a codec or
  container doesn't support passthrough, photocull automatically falls back to
  high-quality re-encoding.
- Score weights and segment-detection thresholds are sensible defaults living
  at the top of `rust/src/grouping.rs` and `photocull/mediabridge.swift`.

## Command line options

```
./photocull.sh [run] [folder] [--port N] [--no-open]
./photocull.sh stop

--port N     port for the page (default 8777)
--no-open    don't open the browser; use the printed link
```

To run `photocull run` / `photocull stop` from any folder, symlink the launcher
into your `PATH` (e.g. `ln -sfn "$PWD/photocull.sh" ~/.local/bin/photocull`).

## Tests

```sh
cargo test --manifest-path rust/Cargo.toml
```

## Licence

MIT. See [LICENSE](LICENSE).
