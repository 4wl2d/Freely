"""Offline tests for the hosted LM Studio fixture's process and model checks."""

import subprocess
import unittest
from pathlib import Path
from unittest.mock import patch

import verify_hosted_lm_studio as probe


class ListenerTests(unittest.TestCase):
    def sample(self, owners, samples, port=None):
        # macOS lsof returns 1 with partial output if one requested PID exited.
        replies = [
            subprocess.CompletedProcess([], code, output, "")
            for code, output in samples
        ]
        with patch.object(probe, "owned_processes", side_effect=owners), \
             patch.object(probe.subprocess, "run", side_effect=replies):
            return probe.checked_listeners(Path("/fixture"), 10, port)

    def test_a_runtime_child_can_exit_before_lsof_reads_its_descriptors(self):
        initial = {10: "daemon", 11: "runtime"}
        current = {10: "daemon"}
        lines = "p10\nf4\nn127.0.0.1:1234\n"
        self.assertEqual(
            self.sample([initial, current], [(1, lines), (0, lines)], 1234),
            ["127.0.0.1:1234"],
        )

    def test_incomplete_listing_with_a_nonlocal_listener_always_fails(self):
        with self.assertRaises(probe.VerificationError):
            self.sample([{10: "daemon", 11: "runtime"}], [(1, "p10\nn*:1234\n")])

    def test_missing_daemon_missing_port_and_unexplained_lsof_failure_are_errors(self):
        current = {10: "daemon"}
        lines = "p10\nn127.0.0.1:1234\n"
        for owners, samples in [
            ([{11: "runtime"}], []),
            ([current], [(0, lines)]),
            ([current, current], [(1, lines)]),
            ([{**current, 11: "runtime"}, {11: "runtime"}], [(1, lines)]),
        ]:
            with self.subTest(owners=owners, samples=samples), self.assertRaises(probe.VerificationError):
                self.sample(owners, samples, 9000)


if __name__ == "__main__":
    unittest.main()
