"""Offline cache checks. No real download or model is required."""
import hashlib
import io
import tempfile
import unittest
from contextlib import redirect_stdout
from email.message import Message
from pathlib import Path
from unittest.mock import call, patch
from urllib.error import HTTPError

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
        for data, error, attempts in [
            (self.data[:-1], ConnectionError, 3), (self.data + b"x", RuntimeError, 1),
        ]:
            with (
                self.subTest(size=len(data)),
                patch("urllib.request.urlopen", side_effect=lambda *_, **__: io.BytesIO(data)) as request,
                patch("time.sleep"),
            ):
                with self.assertRaises(error):
                    self.fetch({**self.entry, "lfs": {"oid": self.sha}})
                self.assertEqual(request.call_count, attempts)
                self.assertEqual(list(self.root.iterdir()), [])

    def unavailable(self, code=503, **headers):
        message = Message()
        for name, value in headers.items():
            message[name.replace("_", "-")] = value
        return HTTPError("https://example.test", code, "Unavailable", message, io.BytesIO())

    def test_a_passing_failure_is_retried_and_the_result_still_verified(self):
        for failure in (self.unavailable(), TimeoutError(), io.BytesIO(self.data[:4])):
            self.path.write_bytes(b"previous")
            with (
                self.subTest(failure=failure),
                patch("urllib.request.urlopen", side_effect=[failure, io.BytesIO(self.data)]) as request,
                patch("time.sleep") as sleep,
            ):
                row, = self.fetch({**self.entry, "lfs": {"oid": self.sha}})
                self.assertEqual(request.call_args_list, [call(row["url"], timeout=60)] * 2)
                sleep.assert_called_once_with(1)
            self.assertEqual(self.path.read_bytes(), self.data)
            self.assertEqual(list(self.root.iterdir()), [self.path])

    def test_a_lasting_failure_is_not_retried(self):
        for failure in (self.unavailable(404), self.unavailable(503, Retry_After="60")):
            with (
                self.subTest(code=failure.code),
                patch("urllib.request.urlopen", side_effect=[failure]) as request,
                self.assertRaises(HTTPError),
            ):
                self.fetch({**self.entry, "lfs": {"oid": self.sha}})
            request.assert_called_once()
            self.assertEqual(list(self.root.iterdir()), [])

    def test_a_retry_does_not_excuse_a_wrong_checksum(self):
        wrong = io.BytesIO(b"x" * len(self.data))
        self.path.write_bytes(b"previous")
        with (
            patch("urllib.request.urlopen", side_effect=[self.unavailable(), wrong]) as request,
            patch("time.sleep"),
            self.assertRaisesRegex(RuntimeError, "Checksum"),
        ):
            self.fetch({**self.entry, "lfs": {"oid": self.sha}})
        self.assertEqual(request.call_count, 2)
        self.assertEqual(self.path.read_bytes(), b"previous")
        self.assertEqual(list(self.root.iterdir()), [self.path])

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
