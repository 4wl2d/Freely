"""Offline checks for Preview evidence and cleanup. Never launch or capture an app."""
import io
import json
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, call, patch

import desktop_checks
import preview_runtime as qa
import verify


class PreviewVerificationTests(unittest.TestCase):
    def test_isolated_memory_retires_a_new_session_before_each_idle_sample(self):
        preview = Mock()
        preview.status.return_value = {"visible": True, "session_pid": 41}
        preview.rss.return_value = {"processes": []}
        desktop = SimpleNamespace(available=False, receiver=None)
        args = SimpleNamespace(suite="memory", isolated_session=True)
        order = []

        def check(name, step):
            step({})
            order.append(name)
            return True

        with (
            patch.object(verify, "verify_session"),
            patch.object(verify, "end_session", return_value={"session_exit": {"pid": 41, "code": 0}}),
            patch.object(verify, "repeat_fixture_session") as repeat,
            patch.object(verify, "rss_cycle") as sample,
        ):
            verify.run_session(args, preview, desktop, SimpleNamespace(check=check))
        self.assertEqual(repeat.call_count, verify.CYCLES - 1)
        self.assertEqual(sample.call_count, verify.CYCLES)
        expected = ["active_session_through_hide", "end_reaps_session_and_stt", "rss_cycle_01"]
        for index in range(2, verify.CYCLES + 1):
            expected.extend([f"session_cycle_{index:02d}", f"rss_cycle_{index:02d}"])
        self.assertEqual(order, expected)

    def test_only_two_pcm_inputs_are_staged_and_existing_output_is_preserved(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            staged = root / "stage"
            (root / "ignored").write_bytes(b"other data")
            (root / "local.f32").write_bytes(bytes(8))
            (root / "remote.f32").write_bytes(bytes(4))
            digests = qa.stage_fixture_audio(root, staged)
            self.assertEqual(set(digests), {"local.f32", "remote.f32"})
            self.assertEqual({path.name for path in staged.iterdir()}, set(digests))
            (root / "local.f32").write_bytes(b"bad")
            with self.assertRaises(qa.CheckError):
                qa.stage_fixture_audio(root, root / "invalid")
            with self.assertRaises(FileExistsError):
                qa.stage_fixture_audio(root, staged)
            self.assertEqual((staged / "local.f32").read_bytes(), bytes(8))

    def test_memory_and_session_keep_the_requested_separate_model_cache(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            models = root / "models"
            models.mkdir()
            for name in ("local.f32", "remote.f32"):
                (root / name).write_bytes(bytes(320 * 4))
            for suite in ("memory", "session"):
                output = root / suite
                output.mkdir(mode=0o700)
                argv = ["verify.py", str(root), "--suite", suite, "--output", str(output / "report.json"),
                        "--fixture", str(root), "--fixture-model-cache", str(models)]
                with self.subTest(suite=suite), patch.object(sys, "argv", argv):
                    self.assertEqual(verify.parse_arguments().fixture_model_cache, models)

    def test_failed_launch_still_checks_cleanup_and_does_not_replace_neighboring_files(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            report = root / "receipt.json"
            previous_probe = root / "receipt-desktop-probe"
            previous_probe.write_bytes(b"existing")
            args = ["verify.py", str(root), "--output", str(report), "--suite", "recovery"]
            preview = Mock()
            preview.launch.side_effect = verify.CheckError("launch failed")
            with (
                patch.object(sys, "argv", args),
                patch.object(verify, "Preview", return_value=preview),
                patch.object(verify, "package_evidence", return_value={"app": "digest"}),
                patch.object(verify, "command", return_value="15.0"),
                patch.object(verify, "compile_probe", side_effect=lambda path: path.write_bytes(b"probe")),
                redirect_stdout(io.StringIO()),
            ):
                self.assertEqual(verify.main(), 1)
            preview.cleanup.assert_called_once_with()
            receipt = json.loads(report.read_bytes())
            self.assertFalse(receipt["passed"])
            self.assertEqual(receipt["checks"]["launch"]["error"], "launch failed")
            self.assertTrue(receipt["checks"]["same_signed_release"]["passed"])
            self.assertEqual(previous_probe.read_bytes(), b"existing")

    def test_hidden_host_sampling_does_not_replace_previous_evidence(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "sample.txt"
            path.write_text("previous", encoding="utf-8")
            preview = Mock(host=123)
            preview.rss.return_value = {"processes": [{"pid": 123}]}

            def sample(*args, **_):
                args[-1].write_text("123 Binary Images: FreelyHost", encoding="utf-8")

            with patch.object(desktop_checks, "command", side_effect=sample), self.assertRaises(FileExistsError):
                verify.verify_hidden_images(preview, {}, path)
            self.assertEqual(path.read_text(encoding="utf-8"), "previous")

    def test_fixture_cleanup_refuses_a_replacement_host(self):
        with patch.object(qa, "executable", side_effect=lambda bundle: bundle / "launcher"):
            preview = qa.Preview(Path("Preview.app"), None, None)
        preview.evidence_id = "ours"
        preview.host = 42
        foreign = {"host_pid": 42, "preview_evidence": {"run_id": "other"}}
        with patch.object(preview, "cli", return_value=foreign) as cli:
            with self.assertRaisesRegex(qa.CheckError, "isolated evidence fixture"):
                preview.cleanup()
            cli.assert_called_once_with("status")

    def test_receiver_shutdown_reaps_an_unresponsive_owned_process(self):
        desktop = desktop_checks.DesktopSession(Mock())
        receiver = desktop.receiver = Mock()
        receiver.wait.side_effect = [subprocess.TimeoutExpired("probe", 5), 0]
        desktop.restore_receiver()
        receiver.terminate.assert_called_once_with()
        receiver.kill.assert_called_once_with()
        self.assertEqual(receiver.wait.call_args_list, [call(timeout=5), call(timeout=5)])
        self.assertIsNone(desktop.receiver)

    def test_snapshot_counts_descendants_once_and_ignores_other_users(self):
        ps = """\
1 0 99 10 S /irrelevant
2 1 99 10 S /Test.app/Contents/MacOS/FreelyHost
3 2 99 10 S /Test.app/Contents/MacOS/FreelyPanel
4 2 99 10 S /tmp/owned-worker
5 4 99 10 S /tmp/child
6 0 100 10 S /Test.app/Contents/MacOS/FreelyHost
"""
        with patch.object(qa, "command", return_value=ps), patch.object(qa.os, "getuid", return_value=99):
            observed = qa.process_snapshot(Path("/Test.app"))
        self.assertEqual([row["pid"] for row in observed], [2, 3, 4, 5])


if __name__ == "__main__":
    unittest.main()
