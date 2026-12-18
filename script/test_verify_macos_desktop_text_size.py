import io
import json
import os
import subprocess
import tempfile
import unittest
from contextlib import redirect_stderr
from pathlib import Path
from unittest.mock import patch

import verify_macos_desktop_text_size as text_size
from ci import macos_desktop as probe


class MountedDesktopOwnershipTests(unittest.TestCase):
    def setUp(self):
        self.app = probe.MountedApp(Path("/fixture/Freely.app"))
        self.app.host_pid = 25
        self.app.start_requested = True

    def test_status_rejections_only_expose_the_failed_ownership_condition(self):
        for status, observed, reason in (
            (None, None, "host_status_missing"),
            ({"host_pid": 26}, None, "host_status_pid_mismatch"),
            ({"host_pid": 25}, None, "host_process_missing"),
            ({"host_pid": 25}, (os.geteuid() + 1, self.app.host), "host_uid_mismatch"),
            ({"host_pid": 25}, (os.geteuid(), Path("/private/user/other")), "host_executable_mismatch"),
        ):
            with self.subTest(reason=reason), patch.object(probe, "process", return_value=observed):
                with self.assertRaises(probe.DiagnosticFailure) as caught:
                    self.app.owned_status(status, "after_window_capture")
                self.assertEqual(
                    probe.failure_details(caught.exception),
                    {"reason": reason, "operation": "after_window_capture"},
                )

    def test_cleanup_never_quits_when_the_live_executable_is_foreign(self):
        foreign = Path("/private/user/other")
        with (
            patch.object(self.app, "status", return_value={"host_pid": 25}) as status,
            patch.object(probe, "process", return_value=(os.geteuid(), foreign)),
            self.assertRaises(probe.DiagnosticFailure) as caught,
        ):
            self.app.quit()
        status.assert_called_once_with()
        self.assertEqual(probe.failure_details(caught.exception), {
            "reason": "host_executable_mismatch", "operation": "quit",
        })

    def test_primary_failure_survives_a_cleanup_ownership_rejection(self):
        primary = subprocess.CalledProcessError(
            3, ["/private/user/private-tool"], stderr="private stderr")

        with (
            patch.object(self.app, "status", return_value=None) as status,
            self.assertRaises(subprocess.CalledProcessError) as caught,
            probe.cleanup_preserving_failure(self.app.quit),
        ):
            raise primary
        status.assert_called_once_with()
        self.assertIs(caught.exception, primary)
        self.assertEqual(probe.failure_details(primary), {
            "reason": "diagnostic_command_failed", "exitCode": 3,
        })
        self.assertEqual(primary.welcome_cleanup_failure, {
            "reason": "host_status_missing", "operation": "quit",
        })

    def test_cli_redacts_unknown_errors_and_keeps_the_failed_stage(self):
        def fail():
            error = RuntimeError("private account and system paths")
            error.welcome_stage = "launch"
            error.welcome_cleanup_failure = {"reason": "host_status_missing"}
            raise error

        output = io.StringIO()
        with redirect_stderr(output):
            self.assertEqual(probe.run_diagnostic(fail), 1)
        self.assertEqual(json.loads(output.getvalue()), {
            "reason": "unexpected_diagnostic_failure", "stage": "launch",
            "cleanup": {"reason": "host_status_missing"},
        })

    def test_expired_wait_keeps_its_own_operation(self):
        with (
            patch.object(probe.time, "monotonic", side_effect=(0, 9)),
            self.assertRaises(probe.DiagnosticFailure) as caught,
        ):
            probe.wait_for(lambda: None, "wait_for_owned_exit")
        self.assertEqual(probe.failure_details(caught.exception), {
            "reason": "diagnostic_wait_timed_out", "operation": "wait_for_owned_exit",
        })

    def test_quit_waits_for_both_processes_before_querying_the_socket(self):
        self.app.panel_pid = 26
        host = (os.geteuid(), self.app.host)
        panel = (os.geteuid(), self.app.panel)
        live = {25: host, 26: panel}
        actions = []

        def status(action="--status"):
            if "--quit" in actions:
                self.assertEqual(live, {})
                self.assertEqual(action, "--status")
                return None
            actions.append(action)
            return {"host_pid": 25, "session_pid": None}

        def step(_delay):
            del live[min(live)]

        with (patch.object(self.app, "status", side_effect=status),
              patch.object(probe, "process", side_effect=live.get),
              patch.object(probe.time, "sleep", side_effect=step)):
            self.app.quit()
        self.assertEqual(actions, ["--status", "--quit"])
        self.assertFalse(self.app.start_requested)

    def test_quit_rejects_a_successor_without_stopping_it(self):
        ours = {"host_pid": 25, "session_pid": None}
        other = {"host_pid": 29, "session_pid": None}
        with (patch.object(self.app, "status", side_effect=[ours, ours, other]) as status,
              patch.object(probe, "process", side_effect=[(os.geteuid(), self.app.host), None]),
              self.assertRaisesRegex(probe.DiagnosticFailure, "unexpected_host_change")):
            self.app.quit()
        self.assertEqual(status.call_count, 3)

    def test_a_running_meeting_is_never_closed_during_diagnostic_cleanup(self):
        with (
            patch.object(probe, "process", return_value=(os.geteuid(), self.app.host)),
            patch.object(self.app, "status", return_value={"host_pid": 25, "session_pid": 18}) as status,
            self.assertRaisesRegex(probe.DiagnosticFailure, "unexpected_active_meeting"),
        ):
            self.app.quit()
        status.assert_called_once_with()

    def test_reopen_requires_the_exact_visibility_change_and_same_panel(self):
        self.app.panel_pid = 26
        initial = {"host_pid": 25, "panel_pid": 26, "revision": 1, "session_pid": None,
                   "visible": True, "desired_visible": True, "panel_exit": None, "display_share": {"active": False}}
        hidden = {**initial, "revision": 2, "visible": False, "desired_visible": False}
        opened = {**initial, "revision": 3}

        def reopen(changes, on_show=None):
            self.app.panel_pid = 26
            replies = iter([initial, hidden, {**hidden, **changes}, opened, {**opened, **(on_show or {})}])
            host, panel = (os.geteuid(), self.app.host), (os.geteuid(), self.app.panel)
            running = {25: host, 26: panel, 27: panel}

            def status(action="--status"):
                return next(replies)

            with (
                patch.object(self.app, "status", side_effect=status),
                patch.object(probe, "process", side_effect=running.get),
            ):
                return self.app.hide_and_reopen(initial)

        for change in ({"panel_pid": 27}, {"panel_pid": None}, {"panel_exit": {"pid": 26}},
                       {"desired_visible": True}, {"display_share": {"active": True}}):
            with (
                self.subTest(change=change),
                self.assertRaisesRegex(probe.DiagnosticFailure, "panel_changed_during_hide"),
            ):
                reopen(change)

        with self.assertRaisesRegex(probe.DiagnosticFailure, "unexpected_host_change"):
            reopen({"revision": 1})
        with self.assertRaisesRegex(probe.DiagnosticFailure, "panel_changed_during_show"):
            reopen({}, {"panel_pid": 27})
        self.assertEqual(reopen({}), opened)
        self.assertEqual(self.app.panel_pid, 26)

    def test_the_text_size_diagnostic_uses_the_same_disposable_bundle(self):
        self.assertIs(text_size.MountedApp, probe.MountedApp)
        self.assertTrue(text_size.SEED.is_file())
        self.assertTrue(text_size.CAPTURE.is_file())
        self.assertIn(b'"textSizePercent": 200', text_size.settings(200, "ru"))

    def test_failed_first_launch_cleans_its_settings_and_writer_lock(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            profile, lock = root / "settings.json", root / ".settings.lock"
            owned = {}

            def launch():
                self.assertEqual(lock.read_bytes(), b"")
                self.assertEqual(profile.read_bytes(), text_size.settings(100, "en"))
                raise RuntimeError("launch failed")

            with (patch.object(self.app, "launch", side_effect=launch),
                  self.assertRaisesRegex(RuntimeError, "launch failed")):
                text_size.measure(self.app, profile, root, owned)
            text_size.remove_owned_settings(owned)
            self.assertEqual(list(root.iterdir()), [])

    def test_diagnostic_never_adopts_or_deletes_a_foreign_writer_lock(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            profile, lock = root / "settings.json", root / ".settings.lock"
            owned = {}
            lock.write_bytes(b"prior")
            with patch.object(self.app, "launch") as launch, self.assertRaises(FileExistsError):
                text_size.measure(self.app, profile, root, owned)
            launch.assert_not_called()
            self.assertEqual(owned, {})
            self.assertEqual(lock.read_bytes(), b"prior")

            lock.rename(root / "prior")
            with (patch.object(self.app, "launch", side_effect=RuntimeError("launch failed")),
                  self.assertRaisesRegex(RuntimeError, "launch failed")):
                text_size.measure(self.app, profile, root, owned)
            (root / "prior").replace(lock)
            with self.assertRaises(probe.DiagnosticFailure):
                text_size.remove_owned_settings(owned)
            self.assertEqual(lock.read_bytes(), b"prior")


if __name__ == "__main__":
    unittest.main()
