"""Offline cache checks. No real download or model is required."""
import hashlib
import io
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest.mock import patch

from fetch_candidates import fetch


class ModelCacheTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.path = self.root / "model.bin"
        self.data = b"test model"
        self.sha = hashlib.sha256(self.data).hexdigest()
        self.entry = {"path": self.path.name, "size": len(self.data)}

    def fetch(self, entry):
        with redirect_stdout(io.StringIO()):
            return fetch("test/fixture", "pinned", [entry], self.root)

    def test_cached_bytes_need_an_expected_digest(self):
        self.path.write_bytes(self.data)
        with patch("urllib.request.urlopen") as request:
            with self.assertRaisesRegex(ValueError, "digest"):
                self.fetch(self.entry)
            request.assert_not_called()

    def test_bad_download_preserves_cache_and_cleans_only_its_temporary_file(self):
        self.path.write_bytes(b"previous")
        wrong = b"x" * len(self.data)
        with (
            patch("urllib.request.urlopen", return_value=io.BytesIO(wrong)),
            self.assertRaises(RuntimeError),
        ):
            self.fetch({**self.entry, "lfs": {"oid": self.sha}})
        self.assertEqual(self.path.read_bytes(), b"previous")
        self.assertEqual(list(self.root.iterdir()), [self.path])

    def test_complete_verified_download_publishes_only_the_final_file(self):
        with patch("urllib.request.urlopen", return_value=io.BytesIO(self.data)) as request:
            row, = self.fetch({**self.entry, "lfs": {"oid": self.sha}})
            self.assertEqual(row["sha256"], self.sha)
            request.assert_called_once_with(row["url"], timeout=60)
        self.assertEqual(self.path.read_bytes(), self.data)
        self.assertEqual(list(self.root.iterdir()), [self.path])

    def test_interrupted_or_oversized_input_does_not_leave_partial_files(self):
        for data in [self.data[:-1], self.data + b"x"]:
            with self.subTest(size=len(data)), patch("urllib.request.urlopen", return_value=io.BytesIO(data)):
                with self.assertRaises(RuntimeError):
                    self.fetch({**self.entry, "lfs": {"oid": self.sha}})
                self.assertEqual(list(self.root.iterdir()), [])

    def test_lfs_and_git_blobs_reuse_verified_cached_files(self):
        self.path.write_bytes(self.data)
        blob = f"blob {len(self.data)}\0".encode() + self.data
        for pin in ({"lfs": {"oid": self.sha}}, {"oid": hashlib.sha1(blob).hexdigest()}):
            with self.subTest(pin=pin), patch("urllib.request.urlopen") as request:
                row, = self.fetch({**self.entry, **pin})
                self.assertEqual(row["sha256"], self.sha)
                request.assert_not_called()


if __name__ == "__main__":
    unittest.main()
