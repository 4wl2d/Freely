import hashlib
import json
import struct
import tempfile
import unittest
from pathlib import Path

from ci.archive_macos_surfaces import LAUNCH_CHECKS, SCENES, archive


class SurfaceArchiveTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        root = Path(temporary.name).resolve()
        self.report = root / "receipt.json"
        self.images = root / "receipt-fixture-snapshots"
        self.images.mkdir()
        self.output = root / "evidence"
        self.output.mkdir()
        self.frames = {}
        self.surface = {"session_pid": 22, "frames": self.frames, "passed": True}
        self.checks = {key: {"passed": True} for key in LAUNCH_CHECKS}
        self.checks["native_fixture_windows"] = self.surface
        for scene in SCENES:
            path = self.images / f"{scene}.png"
            header = struct.pack(">8sI4sII", b"\x89PNG\r\n\x1a\n", 13, b"IHDR", 30, 40)
            path.write_bytes(header)
            self.frames[scene] = {
                "scene": scene, "windowId": 10, "width": 30, "height": 40, "revision": 1,
                "panel_pid": 11, "window_pid": 22 if scene == "presentation" else 11,
                "path": str(path), "sha256": hashlib.sha256(header).hexdigest(),
            }

    def collect(self, passed=True):
        self.report.write_text(json.dumps({
            "checks": self.checks, "suite": "fixture-snapshots", "passed": passed,
        }))
        archive(self.report, self.output, passed)

    def test_publishes_only_the_verified_prefix_on_failure(self):
        del self.frames["connection-error"]
        self.collect(False)
        self.assertEqual({item.name for item in self.output.iterdir()},
                         {"receipt.json", "meeting.png", "answer.png", "presentation.png"})

    def test_rejects_incomplete_success_or_out_of_order_prefix(self):
        del self.frames["answer"]
        for passed in (True, False):
            with self.assertRaisesRegex(ValueError, "sequence"):
                self.collect(passed)
        self.assertEqual(list(self.output.glob("*.png")), [])

    def test_bad_last_frame_does_not_publish_earlier_frames(self):
        (self.images / "connection-error.png").write_bytes(b"changed")
        with self.assertRaisesRegex(ValueError, "Checksum"):
            self.collect()
        self.assertEqual(list(self.output.glob("*.png")), [])

    def test_presentation_must_belong_to_session(self):
        self.frames["presentation"]["window_pid"] = 11
        with self.assertRaisesRegex(ValueError, "owner"):
            self.collect()

    def test_rejects_symlink_even_when_checksum_matches(self):
        image = self.images / "meeting.png"
        image.unlink()
        image.symlink_to(self.images / "answer.png")
        with self.assertRaisesRegex(ValueError, "Missing fixture file"):
            self.collect()

    def test_movie_must_belong_to_the_captured_panel(self):
        folder = self.images / "timed-window"
        folder.mkdir()
        movie = b"synthetic"
        (folder / "window.mov").write_bytes(movie)
        digest = hashlib.sha256(movie).hexdigest()
        for panel in (99, 11):
            receipt = json.dumps({
                "method": "owned_preview_window",
                "previewWindow": {"windowId": 10, "panelPid": panel},
                "capture": {"path": "window.mov", "sha256": digest},
            }).encode()
            (folder / "window.json").write_bytes(receipt)
            self.surface["timed_preview_window"] = {
                "status": "passed", "receiptSha256": hashlib.sha256(receipt).hexdigest(),
                "movieSha256": digest,
            }
            if panel != 11:
                with self.assertRaisesRegex(ValueError, "meeting panel"):
                    self.collect()
                self.assertFalse((self.output / "timed-window").exists())
            else:
                self.collect()
                self.assertEqual((self.output / "timed-window" / "window.mov").read_bytes(), movie)


if __name__ == "__main__":
    unittest.main()
