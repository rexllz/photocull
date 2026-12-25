import json
import unittest

from photocull.grouping import build_shots, group_shots
from photocull.index import dhash_rows


def row(path, dhash, taken=0.0, size=1000, qhash=None, w=6000, h=4000, kind="image", color=100,
        quality=None, video_meta=None):
    return {"path": path, "size": size, "mtime": taken, "taken": taken, "w": w, "h": h,
            "dhash": "%064x" % dhash, "qhash": qhash, "thumb": None, "kind": kind,
            "color": "%02x" % color * 48,
            "quality": json.dumps(quality) if quality else None,
            "video_meta": json.dumps(video_meta) if video_meta else None}


def quality(sharp=1000, roll=0.0, line=0.9, blown=0.0, mean=120, subject="salient"):
    return {"v": 1, "sharp": sharp, "sharp_top": sharp, "subject": subject, "roll": roll,
            "roll_length": line, "blown": blown, "crushed": 0.0, "mean": mean}


A = int("0f" * 32, 16)
B = int("f0" * 32, 16)  # every bit differs from A


def names(groups):
    return [(g["kind"], sorted(s["name"] for s in g["shots"])) for g in groups]


class GroupingTest(unittest.TestCase):
    def test_dhash_bits(self):
        self.assertEqual(dhash_rows([[2, 1, 1, 3]]), 0b100)

    def test_raw_and_jpeg_are_one_shot(self):
        shots = build_shots([row("/p/DSC_1.NEF", A), row("/p/DSC_1.JPG", A), row("/p/DSC_2.JPG", B, color=200)])
        self.assertEqual(sorted(len(s["files"]) for s in shots), [1, 2])
        self.assertEqual(group_shots(shots), [])

    def test_identical_copies_suggest_trashing_the_extra(self):
        shots = build_shots([row("/a/DSC_1.JPG", A, qhash="x"), row("/b/DSC_1 copy.JPG", A, qhash="x"),
                             row("/a/DSC_2.JPG", B, taken=5000)])
        (g,) = group_shots(shots)
        self.assertEqual(g["kind"], "exact")
        self.assertEqual([(s["folder"], s["suggest_trash"]) for s in g["shots"]],
                         [("/a", False), ("/b", True)])

    def test_similar_only_when_taken_together(self):
        near = A ^ (2 ** 30 - 1)  # 30 of 256 bits differ
        together = build_shots([row("/a/1.JPG", A, taken=100), row("/a/2.JPG", near, taken=110)])
        apart = build_shots([row("/a/1.JPG", A, taken=100), row("/a/2.JPG", near, taken=9000)])
        self.assertEqual(names(group_shots(together)), [("similar", ["1.JPG", "2.JPG"])])
        self.assertEqual(group_shots(apart), [])

    def test_resaved_copy_matches_at_any_time(self):
        shots = build_shots([row("/a/1.JPG", A, taken=100), row("/b/1s.JPG", A ^ 0b11, taken=9e6, w=800, h=600)])
        (g,) = group_shots(shots)
        self.assertEqual([s["name"] for s in g["shots"]], ["1.JPG", "1s.JPG"])  # bigger one ranked best
        self.assertFalse(any(s["suggest_trash"] for s in g["shots"]))

    def test_same_shape_but_different_colours_do_not_group(self):
        shots = build_shots([row("/a/1.JPG", A, taken=1, color=40), row("/a/2.JPG", A, taken=2, color=160)])
        self.assertEqual(group_shots(shots), [])

    def test_gradual_drift_does_not_chain_into_one_group(self):
        # Each shot is close to the previous one, but the last is far from the first.
        colors = [100, 112, 124, 136, 148]
        shots = build_shots([row("/a/%d.JPG" % i, B if i % 2 else A, taken=i, color=c)
                             for i, c in enumerate(colors)])
        groups = group_shots(shots)
        self.assertTrue(groups and all(len(g["shots"]) < 5 for g in groups))

    def test_moved_subject_in_same_scene_groups(self):
        # Shapes disagree completely (the subject moved) but colours sit in the same places.
        shots = build_shots([row("/a/1.JPG", A, taken=1, color=100), row("/a/2.JPG", B, taken=4, color=104)])
        self.assertEqual(names(group_shots(shots)), [("similar", ["1.JPG", "2.JPG"])])

    def best(self, **shots):
        rows = [row("/a/%s.JPG" % name, A, taken=i, size=1000 + i, quality=q)
                for i, (name, q) in enumerate(sorted(shots.items()))]
        (g,) = group_shots(build_shots(rows))
        return g["shots"][0]["name"][0], {s["name"][0]: s["score"] for s in g["shots"]}

    def test_sharper_shot_is_best(self):
        best, scores = self.best(a=quality(sharp=300), b=quality(sharp=1200))
        self.assertEqual(best, "b")
        self.assertEqual(scores["b"]["focus"], 100)
        self.assertEqual(scores["a"]["focus"], 50)

    def test_level_shot_beats_slightly_sharper_tilted_one(self):
        best, scores = self.best(a=quality(sharp=1000, roll=-4.0), b=quality(sharp=900, roll=0.3))
        self.assertEqual(best, "b")
        self.assertEqual(scores["a"]["tilt"], 4.0)

    def test_steep_or_short_lines_are_not_treated_as_tilt(self):
        _, scores = self.best(a=quality(roll=7.9), b=quality(roll=3.0, line=0.2))
        self.assertIsNone(scores["a"]["tilt"])
        self.assertIsNone(scores["b"]["tilt"])

    def test_clearly_overexposed_shot_is_never_best(self):
        best, scores = self.best(a=quality(sharp=5000, blown=0.4), b=quality(sharp=500))
        self.assertEqual(best, "b")
        self.assertEqual(scores["a"]["flag"], "over")

    def test_photo_and_video_never_group(self):
        shots = build_shots([row("/a/1.JPG", A, taken=1), row("/a/2.MOV", A, taken=2, kind="video")])
        self.assertEqual(group_shots(shots), [])


class VideoTest(unittest.TestCase):
    def test_videos_are_found(self):
        import os
        import tempfile
        from photocull import index
        with tempfile.TemporaryDirectory() as d:
            for name in ("a.JPG", "b.MOV", "c.mp4"):
                open(os.path.join(d, name), "w").close()
            found = sorted((os.path.basename(p), k) for p, k in index.find_media(d))
        self.assertEqual(found, [("a.JPG", "image"), ("b.MOV", "video"), ("c.mp4", "video")])

    def test_video_pipeline_separates_from_photos_and_ranks_best_take(self):
        from photocull import server
        kf_a = [{"t": 1.0, "dhash": "%064x" % A, "color": "64" * 48}]
        kf_b = [{"t": 1.0, "dhash": "%064x" % B, "color": "c8" * 48}]
        vm_junk = {"v": 1, "duration": 1.5, "usable_ratio": 0.1, "cut_seconds": 1.35,
                   "junk_clip": True, "needs_trim": False, "sharp": 400, "exposure": 90,
                   "stability": 40, "reasons": ["floor"], "keyframes": kf_a, "segments": []}
        vm_good = {"v": 1, "duration": 12.0, "usable_ratio": 0.85, "cut_seconds": 1.8,
                   "junk_clip": False, "needs_trim": True, "sharp": 500, "exposure": 95,
                   "stability": 92, "reasons": ["floor"], "keyframes": kf_a,
                   "segments": [{"start": 0.0, "end": 1.8, "cut": True, "reason": "floor"},
                                {"start": 1.8, "end": 12.0, "cut": False, "reason": ""}]}
        vm_other = {"v": 1, "duration": 8.0, "usable_ratio": 1.0, "cut_seconds": 0.0,
                    "junk_clip": False, "needs_trim": False, "sharp": 450, "exposure": 90,
                    "stability": 90, "reasons": [], "keyframes": kf_b, "segments": []}
        app = server.App()
        app.status, app.root = "ready", "/a"
        app.rows = [
            row("/a/1.MOV", A, taken=10, size=2000, kind="video", video_meta=vm_junk),
            row("/a/2.MOV", A, taken=40, size=9000, kind="video", video_meta=vm_good),
            row("/a/3.MOV", B, taken=900, size=5000, kind="video", video_meta=vm_other),
            row("/a/4.JPG", A, taken=11, size=1000),
        ]
        app._group()
        # Photo pipeline stays isolated from videos.
        self.assertEqual(app.groups, [])
        self.assertEqual([s["name"] for s in app.singles], ["4.JPG"])
        # Video pipeline groups the two retakes of scene A and ranks the usable take best.
        self.assertEqual(len(app.video_groups), 1)
        self.assertEqual([s["name"] for s in app.video_groups[0]["shots"]], ["2.MOV", "1.MOV"])
        self.assertEqual([s["name"] for s in app.video_singles], ["3.MOV"])
        st = app.state()
        self.assertEqual(st["photos"], 1)
        self.assertEqual(st["videos"], 3)
        self.assertEqual(st["needs_trim"], 1)
        self.assertEqual(st["junk_videos"], 1)

    def test_video_trim_replaces_in_place_and_supports_undo(self):
        import os
        import shutil
        import tempfile
        from unittest import mock
        from photocull import index, server
        with tempfile.TemporaryDirectory() as d:
            trash = os.path.join(d, "Trash")
            os.mkdir(trash)
            orig = os.path.join(d, "clip.MOV")
            with open(orig, "wb") as f:
                f.write(b"original-video-bytes" * 100)
            app = server.App()
            app.status, app.root = "ready", d
            app.rows = [row(orig, A, taken=10, size=2000, kind="video")]
            app._group()
            sid = app.videos[0]["id"]

            def fake_trim(src, dst, keep):
                with open(dst, "wb") as f:
                    f.write(b"trimmed-video")
                return {"ok": True, "duration": 4.2, "preset": "passthrough"}

            def fake_trash(paths):
                landed = {}
                for p in paths:
                    landed[p] = os.path.join(trash, os.path.basename(p))
                    shutil.move(p, landed[p])
                return [], landed

            with mock.patch.object(index, "trim_video", fake_trim), \
                 mock.patch.object(server, "move_to_trash", fake_trash):
                res = app.trim_video(sid, [[1.5, 5.7]])
            self.assertTrue(res["ok"])
            self.assertTrue(res["undo"])
            self.assertEqual(open(orig, "rb").read(), b"trimmed-video")
            # Undo restores the exact original video from Trash.
            undone = app.undo()
            self.assertEqual(undone["restored"], 1)
            self.assertEqual(undone["kind"], "trim")
            self.assertEqual(open(orig, "rb").read(), b"original-video-bytes" * 100)


class UndoTest(unittest.TestCase):
    def test_put_back_uses_the_name_given_in_the_trash(self):
        import os
        import tempfile
        from photocull.trash import put_back
        with tempfile.TemporaryDirectory() as d:
            original = os.path.join(d, "DSC_0001.JPG")
            # macOS renames a file whose name is already taken in the Trash.
            landed = os.path.join(d, "DSC_0001.JPG 00-36-47-048.JPG")
            with open(landed, "wb") as f:
                f.write(b"our photo")
            self.assertEqual(put_back({original: landed, "/nope/x.JPG": None}), [original])
            self.assertEqual(open(original, "rb").read(), b"our photo")

    def test_trash_then_undo_brings_the_group_back(self):
        import os
        import shutil
        import tempfile
        from unittest import mock
        from photocull import index, server
        with tempfile.TemporaryDirectory() as d:
            trash = os.path.join(d, "Trash")
            os.mkdir(trash)
            app = server.App()
            app.status, app.root = "ready", d
            app.db = index.open_db(index.Path(d))
            app.rows = []
            for i in range(3):
                path = os.path.join(d, "%d.JPG" % i)
                with open(path, "wb") as f:
                    f.write(b"x" * (10 + i))
                app.rows.append(row(path, A, taken=i, size=10 + i))
            app._group()
            ids = [s["id"] for s in app.groups[0]["shots"][1:]]

            def fake_trash(paths):
                landed = {}
                for p in paths:
                    landed[p] = os.path.join(trash, os.path.basename(p) + " 12-00-00-000.JPG")
                    shutil.move(p, landed[p])
                return [], landed
            with mock.patch.object(server, "move_to_trash", fake_trash):
                result = app.trash(ids)
            self.assertEqual(result["files"], 2)
            self.assertEqual(app.groups, [])
            self.assertEqual(app.undo()["restored"], 2)
            self.assertEqual(len(app.groups[0]["shots"]), 3)
            self.assertEqual(app.undo()["restored"], 0)   # only the latest batch, once


class PreviewCacheTest(unittest.TestCase):
    def test_prune_drops_orphans_then_oldest(self):
        import os
        import tempfile
        from photocull import index
        with tempfile.TemporaryDirectory() as d:
            folder = os.path.join(d, "previews")
            os.mkdir(folder)
            for i, name in enumerate(["old", "mid", "new", "gone"]):
                path = os.path.join(folder, name + ".jpg")
                with open(path, "wb") as f:
                    f.write(b"x" * 100)
                os.utime(path, (1000 + i, 1000 + i))
            index.prune_previews(d, keep_ids={"old", "mid", "new"}, limit=250)
            self.assertEqual(sorted(os.listdir(folder)), ["mid.jpg", "new.jpg"])


class AccessTest(unittest.TestCase):
    def setUp(self):
        import threading
        from photocull import server
        self.app = server.App()
        self.httpd = server.serve(self.app, 0)
        self.port = self.httpd.server_address[1]
        threading.Thread(target=self.httpd.serve_forever, daemon=True).start()

    def tearDown(self):
        self.httpd.shutdown()
        self.httpd.server_close()

    def request(self, method, path, headers=None, body=None):
        import http.client
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=5)
        conn.request(method, path, body=body, headers=headers or {})
        resp = conn.getresponse()
        resp.read()
        conn.close()
        return resp

    def test_page_and_data_need_the_key(self):
        self.assertEqual(self.request("GET", "/").status, 403)
        self.assertEqual(self.request("GET", "/api/groups").status, 403)
        self.assertEqual(self.request("GET", "/?k=wrong").status, 403)

    def test_key_link_signs_in_with_a_cookie(self):
        resp = self.request("GET", "/?k=" + self.app.token)
        self.assertEqual(resp.status, 200)   # the page itself, no redirect to lose the cookie on
        self.assertIn("SameSite=Lax", resp.getheader("Set-Cookie"))
        cookie = resp.getheader("Set-Cookie").split(";")[0]
        self.assertIn("HttpOnly", resp.getheader("Set-Cookie"))
        self.assertEqual(self.request("GET", "/", {"Cookie": cookie}).status, 200)
        self.assertEqual(self.request("GET", "/api/state", {"Cookie": cookie}).status, 200)

    def test_responses_forbid_framing_and_outside_resources(self):
        for path in ("/", "/?k=" + self.app.token):
            resp = self.request("GET", path)
            self.assertEqual(resp.getheader("X-Frame-Options"), "DENY")
            self.assertIn("default-src 'none'", resp.getheader("Content-Security-Policy"))

    def test_malformed_requests_are_rejected(self):
        cookie = "photocull_%d=%s" % (self.port, self.app.token)
        headers = {"Cookie": cookie, "X-Token": self.app.token}
        post = lambda path, body: self.request("POST", path, headers, body=body).status
        self.assertEqual(post("/api/trash", '{"ids": "abc"}'), 400)
        self.assertEqual(post("/api/trash", '[1, 2]'), 400)
        self.assertEqual(post("/api/trash", "not json"), 400)
        self.assertEqual(self.request("GET", "/", {"Cookie": "photocull_%d=\xff\xfe" % self.port}).status, 403)

    def test_changes_need_cookie_and_token_and_a_local_host(self):
        cookie = "photocull_%d=%s" % (self.port, self.app.token)
        post = lambda h: self.request("POST", "/api/settings", h, body="{}").status
        self.assertEqual(post({"Cookie": cookie}), 403)
        self.assertEqual(post({"X-Token": self.app.token}), 403)
        self.assertEqual(post({"Cookie": cookie, "X-Token": self.app.token}), 200)
        self.assertEqual(post({"Cookie": cookie, "X-Token": self.app.token, "Host": "evil.example"}), 403)


class PhoneAccessTest(unittest.TestCase):
    """Phone access, exercised by calling this Mac's own network address."""

    def setUp(self):
        import threading
        from unittest import mock
        from photocull import server
        self.server = server
        self.LAN = server.lan_address()
        if not self.LAN:
            self.skipTest("no network connection")
        self.app = server.App()
        self.app.root = "/photos"
        self.httpd = server.serve(self.app, 0)
        self.port = self.app.port
        threading.Thread(target=self.httpd.serve_forever, daemon=True).start()
        self.patches = [mock.patch.object(server, "qr_png", return_value=b"png")]
        for p in self.patches:
            p.start()

    def tearDown(self):
        self.app.phone_off()
        for p in self.patches:
            p.stop()
        self.httpd.shutdown()
        self.httpd.server_close()

    def request(self, host, method, path, key=None, body=None):
        import http.client
        conn = http.client.HTTPConnection(host, self.port, timeout=5)
        headers = {}
        if key:
            headers = {"Cookie": "photocull_%d=%s" % (self.port, key), "X-Token": key}
        conn.request(method, path, body=body, headers=headers)
        resp = conn.getresponse()
        resp.read()
        conn.close()
        return resp.status

    def phone(self, method, path, key=None, body=None):
        return self.request(self.LAN, method, path, key, body)

    def test_network_is_closed_until_switched_on(self):
        with self.assertRaises(OSError):
            self.phone("GET", "/")

    def test_phone_gets_in_only_with_the_phone_key(self):
        self.assertIsNone(self.app.phone_on())
        self.assertEqual(self.phone("GET", "/api/state"), 403)
        self.assertEqual(self.phone("GET", "/api/state", self.app.token), 403)       # Mac key is Mac-only
        self.assertEqual(self.phone("GET", "/api/state", self.app.phone_token), 200)
        self.assertEqual(self.request("127.0.0.1", "GET", "/api/state", self.app.phone_token), 403)

    def test_phone_cannot_choose_folders_or_change_phone_access(self):
        self.app.phone_on()
        key = self.app.phone_token
        self.assertEqual(self.phone("POST", "/api/open", key, '{"path": "/etc"}'), 403)
        self.assertEqual(self.phone("POST", "/api/pick", key, "{}"), 403)
        self.assertEqual(self.phone("POST", "/api/reveal", key, "{}"), 403)
        self.assertEqual(self.phone("POST", "/api/phone", key, '{"on": false}'), 403)
        self.assertEqual(self.phone("GET", "/api/phone/qr.png", key), 404)
        self.assertEqual(self.phone("POST", "/api/settings", key, "{}"), 200)

    def test_switching_off_revokes_the_key_and_closes_the_port(self):
        self.app.phone_on()
        old = self.app.phone_token
        self.app.phone_off()
        with self.assertRaises(OSError):
            self.phone("GET", "/api/state", old)
        self.app.phone_on()
        self.assertNotEqual(self.app.phone_token, old)
        self.assertEqual(self.phone("GET", "/api/state", old), 403)

    def test_send_to_phone_and_long_poll_inbox(self):
        import http.client
        import os
        import tempfile
        import threading
        import time

        def fetch_json(host, method, path, key, body=None):
            conn = http.client.HTTPConnection(host, self.port, timeout=5)
            headers = {"Cookie": "photocull_%d=%s" % (self.port, key), "X-Token": key}
            conn.request(method, path, body=body, headers=headers)
            resp = conn.getresponse()
            raw = resp.read()
            conn.close()
            return resp.status, json.loads(raw) if resp.status == 200 else None

        with tempfile.TemporaryDirectory() as d:
            self.app.root = d
            for i, name in enumerate(["A.JPG", "B.JPG"]):
                p = os.path.join(d, name)
                with open(p, "wb") as f:
                    f.write(b"img" * (100 + i))
                self.app.shots["s%d" % i] = {
                    "id": "s%d" % i, "name": name, "video": False,
                    "rep": {"path": p, "thumb": None, "size": 300 + 3 * i},
                }

            # Cannot send before phone access is switched on.
            status, body = fetch_json("127.0.0.1", "POST", "/api/phone/send",
                                      self.app.token, '{"ids": ["s0"]}')
            self.assertEqual(status, 200)
            self.assertIn("error", body)

            self.assertIsNone(self.app.phone_on())
            pkey = self.app.phone_token

            # Access boundaries: phone cannot send; Mac cannot read phone inbox.
            self.assertEqual(self.phone("POST", "/api/phone/send", pkey, '{"ids": ["s0"]}'), 403)
            self.assertEqual(self.request("127.0.0.1", "GET", "/api/phone/inbox?init=1", self.app.token), 403)

            # Queued before phone connects -> delivered once on init=1.
            status, sent = fetch_json("127.0.0.1", "POST", "/api/phone/send",
                                      self.app.token, '{"ids": ["s0"]}')
            self.assertEqual(status, 200)
            self.assertEqual(sent["count"], 1)
            self.assertEqual(sent["sent_ids"], ["s0"])
            self.assertEqual(sent["skipped"], 0)
            self.assertFalse(sent["connected"])
            self.assertEqual(self.app.state()["phone_sent"], ["s0"])

            # Re-sending an already-sent shot is skipped and does not queue a duplicate.
            status, dup = fetch_json("127.0.0.1", "POST", "/api/phone/send",
                                     self.app.token, '{"ids": ["s0"]}')
            self.assertEqual(status, 200)
            self.assertEqual(dup["count"], 0)
            self.assertEqual(dup["skipped"], 1)
            self.assertEqual(dup["sent_ids"], [])

            status, inbox = fetch_json(self.LAN, "GET", "/api/phone/inbox?init=1", pkey)
            self.assertEqual(status, 200)
            self.assertEqual(len(inbox["items"]), 1)
            self.assertEqual(inbox["items"][0]["ids"], ["s0"])
            self.assertEqual(inbox["items"][0]["files"],
                             [{"id": "s0", "name": "A.JPG", "bytes": 300, "video": False}])
            seq = inbox["seq"]

            # Reloading the phone does not redeliver already-delivered items.
            status, inbox2 = fetch_json(self.LAN, "GET", "/api/phone/inbox?init=1", pkey)
            self.assertEqual(status, 200)
            self.assertEqual(inbox2["items"], [])

            # Long-poll wakes up immediately when Mac sends a mix of already-sent and new shots;
            # only the unsent original file (s1) is pushed.
            got = {}
            def waiter():
                got["res"] = fetch_json(self.LAN, "GET", "/api/phone/inbox?after=%d&wait=5" % seq, pkey)
            t = threading.Thread(target=waiter, daemon=True)
            t.start()
            deadline = time.monotonic() + 2.0
            while self.app.phone_waiters == 0 and time.monotonic() < deadline:
                time.sleep(0.02)
            self.assertTrue(self.app.state()["phone_connected"])

            t0 = time.monotonic()
            status, sent2 = fetch_json("127.0.0.1", "POST", "/api/phone/send",
                                       self.app.token, '{"ids": ["s0", "s1", "s0"]}')
            t.join(timeout=2.0)
            self.assertLess(time.monotonic() - t0, 2.0)
            self.assertEqual(status, 200)
            self.assertTrue(sent2["connected"])
            self.assertEqual(sent2["count"], 1)
            self.assertEqual(sent2["skipped"], 1)
            self.assertEqual(sent2["sent_ids"], ["s1"])
            self.assertEqual(got["res"][0], 200)
            self.assertEqual(got["res"][1]["items"][0]["files"],
                             [{"id": "s1", "name": "B.JPG", "bytes": 303, "video": False}])
            self.assertEqual(self.app.state()["phone_sent"], ["s0", "s1"])


class DownloadTest(unittest.TestCase):
    def setUp(self):
        import os
        import tempfile
        import threading
        from photocull import server
        self.dir = tempfile.TemporaryDirectory()
        self.app = server.App()
        self.app.root = self.dir.name
        os.mkdir(os.path.join(self.dir.name, "day 2"))
        for i, rel in enumerate(["DSC_0001.JPG", os.path.join("day 2", "DSC_0001.JPG")]):
            path = os.path.join(self.dir.name, rel)
            with open(path, "wb") as f:
                f.write(b"photo-%d" % i * 1000)
            self.app.shots["s%d" % i] = {"id": "s%d" % i, "video": False,
                                         "rep": {"path": path, "thumb": None, "size": 7000}}
        self.httpd = server.serve(self.app, 0)
        threading.Thread(target=self.httpd.serve_forever, daemon=True).start()

    def tearDown(self):
        self.httpd.shutdown()
        self.httpd.server_close()
        self.dir.cleanup()

    def get(self, path, signed_in=True):
        import http.client
        conn = http.client.HTTPConnection("127.0.0.1", self.app.port, timeout=5)
        cookie = {"Cookie": "photocull_%d=%s" % (self.app.port, self.app.token)} if signed_in else {}
        conn.request("GET", path, headers=cookie)
        resp = conn.getresponse()
        body = resp.read()
        conn.close()
        return resp, body

    def test_single_download_is_the_original_as_an_attachment(self):
        resp, body = self.get("/download/s0")
        self.assertEqual(resp.status, 200)
        self.assertIn('attachment; filename="DSC_0001.JPG"', resp.getheader("Content-Disposition"))
        self.assertEqual(body, b"photo-0" * 1000)

    def test_batch_download_is_a_zip_with_folder_paths(self):
        import io
        import zipfile
        resp, body = self.get("/download.zip?ids=s0,s1,s0,missing")
        self.assertEqual(resp.status, 200)
        with zipfile.ZipFile(io.BytesIO(body)) as z:
            self.assertEqual(sorted(z.namelist()), ["DSC_0001.JPG", "day 2/DSC_0001.JPG"])
            self.assertEqual(z.read("day 2/DSC_0001.JPG"), b"photo-1" * 1000)
            self.assertIsNone(z.testzip())

    def test_downloads_need_the_key(self):
        self.assertEqual(self.get("/download/s0", signed_in=False)[0].status, 403)
        self.assertEqual(self.get("/download.zip?ids=s0", signed_in=False)[0].status, 403)
        self.assertEqual(self.get("/download.zip?ids=nope")[0].status, 404)


class SkipTest(unittest.TestCase):
    """'Not duplicates' moves a group's shots to Unique, in memory only."""

    def make_app(self):
        from photocull import server
        app = server.App()
        app.status, app.root = "ready", "/a"
        app.rows = [row("/a/1.JPG", A, taken=1), row("/a/2.JPG", A, taken=2),
                    row("/a/3.JPG", A, taken=3), row("/a/9.JPG", B, taken=900, color=200)]
        app._group()
        return app

    def test_skipping_a_group_moves_its_shots_to_unique(self):
        app = self.make_app()
        self.assertEqual(len(app.groups), 1)
        ids = [s["id"] for s in app.groups[0]["shots"]]
        app.skip(ids)
        self.assertEqual(app.groups, [])
        self.assertEqual(len(app.singles), 4)
        self.assertEqual(sum(s["skipped"] for s in app.payload()["singles"]), 3)

    def test_skipping_part_of_a_group_and_restoring(self):
        app = self.make_app()
        ids = [s["id"] for s in app.groups[0]["shots"]]
        app.skip(ids[:1])
        self.assertEqual(len(app.groups[0]["shots"]), 2)
        app.regroup(10, 30)                      # survives a settings change
        self.assertEqual(len(app.groups[0]["shots"]), 2)
        app.skip(None, False)
        self.assertEqual(len(app.groups[0]["shots"]), 3)
        self.assertEqual(app.state()["skipped"], 0)


class DemoScriptTest(unittest.TestCase):
    def test_refuses_to_replace_a_folder_it_did_not_make(self):
        import os
        import subprocess
        import sys
        import tempfile
        script = os.path.join(os.path.dirname(__file__), "..", "demo", "make_demo.py")
        with tempfile.TemporaryDirectory() as d:
            keep = os.path.join(d, "keep.txt")
            open(keep, "w").close()
            proc = subprocess.run([sys.executable, script, d], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            self.assertNotEqual(proc.returncode, 0)
            self.assertTrue(os.path.exists(keep))


if __name__ == "__main__":
    unittest.main()
