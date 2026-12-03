import os
from pathlib import Path
import subprocess
import unittest
from unittest.mock import patch

import verify_macos_desktop_text_size as probe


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
        with patch.object(self.app, "status", return_value={"host_pid": 25}) as status:
            with patch.object(probe, "process", return_value=(os.geteuid(), foreign)):
                with self.assertRaises(probe.DiagnosticFailure) as caught:
                    self.app.quit()
        status.assert_called_once_with()
        self.assertEqual(probe.failure_details(caught.exception), {
            "reason": "host_executable_mismatch", "operation": "quit",
        })

    def test_primary_failure_survives_a_cleanup_ownership_rejection(self):
        primary = subprocess.CalledProcessError(
            3, ["/private/user/private-tool"], stderr="private stderr")

        with patch.object(self.app, "status", return_value=None) as status:
            with self.assertRaises(subprocess.CalledProcessError) as caught:
                with probe.cleanup_preserving_failure(self.app.quit):
                    raise primary
        status.assert_called_once_with()
        self.assertIs(caught.exception, primary)
        self.assertEqual(probe.failure_details(primary), {
            "reason": "diagnostic_command_failed", "exitCode": 3,
        })
        self.assertEqual(primary.welcome_cleanup_failure, {
            "reason": "host_status_missing", "operation": "quit",
        })

    def test_expired_wait_keeps_its_own_operation(self):
        with patch.object(probe.time, "monotonic", side_effect=(0, 9)):
            with self.assertRaises(probe.DiagnosticFailure) as caught:
                probe.wait_for(lambda: None, "wait_for_owned_exit")
        self.assertEqual(probe.failure_details(caught.exception), {
            "reason": "diagnostic_wait_timed_out", "operation": "wait_for_owned_exit",
        })


if __name__ == "__main__":
    unittest.main()
