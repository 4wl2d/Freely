"""Local replay checks without a speech model, Swift package or microphone."""
import json
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

import analyze_synthetic
import dual_replay
import local_results
import prepare_synthetic


class LocalReplayTests(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.enterContext(patch.object(local_results, "LOCAL", self.root / "local"))

    def test_runs_have_distinct_destinations_and_preserve_published_evidence(self):
        previous = self.root / "synthetic-regression-summary.json"
        previous.write_bytes(b"earlier evidence")
        first, second = (local_results.new_run("synthetic") for _ in range(2))
        self.assertNotEqual(first, second)
        self.assertEqual(first.parent, self.root / "local")
        prepare_synthetic.write_json(first / previous.name, [1])
        with self.assertRaises(FileExistsError):
            prepare_synthetic.write_json(first / previous.name, [2])
        self.assertEqual(json.loads((first / previous.name).read_bytes()), [1])
        self.assertEqual(previous.read_bytes(), b"earlier evidence")

    def test_synthetic_summary_requires_observed_words_and_retains_case(self):
        path = self.root / "synthetic.jsonl"
        path.write_bytes(b'{"event":"partial"}\n')
        with self.assertRaisesRegex(ValueError, "No scored final"):
            analyze_synthetic.summarize(path)
        row = {"event": "final", "engine": "test", "reference": "Do not use Kotlin",
               "text": "Do not use kotlin", "duration": 1, "fixture": "negation-correction"}
        path.write_text(json.dumps(row), encoding="utf-8")
        result = analyze_synthetic.summarize(path)
        self.assertTrue(result["excludedFromSelection"])
        self.assertTrue(result["negationCorrectionContainsNot"])
        self.assertEqual(result["caseSensitiveIdentifierRecall"], 0)
        self.assertEqual(result["WER"], 0)

    def test_ps_exit_race_never_turns_a_failed_probe_into_zero_rss(self):
        process = Mock(pid=42)
        process.poll.side_effect = [0, None]
        missing = subprocess.CompletedProcess(["ps"], 1, "", "")
        with patch.object(subprocess, "run", return_value=missing):
            self.assertIsNone(dual_replay.sample(process))
            with self.assertRaises(subprocess.CalledProcessError):
                dual_replay.sample(process)

    def test_broken_monitor_reaps_an_unresponsive_child(self):
        process = Mock()
        process.poll.return_value = None
        process.wait.side_effect = [subprocess.TimeoutExpired("decoder", 5), -9]
        with (
            patch.object(dual_replay, "sample", side_effect=ValueError("bad sample")),
            self.assertRaisesRegex(ValueError, "bad sample"),
        ):
            dual_replay.monitor(process, Mock())
        process.terminate.assert_called_once_with()
        process.kill.assert_called_once_with()
        self.assertEqual(process.wait.call_count, 2)

    def test_two_decoders_use_one_process_and_keep_the_exit_code(self):
        process = Mock(pid=42)
        process.__enter__ = Mock(return_value=process)
        process.__exit__ = Mock(return_value=False)
        process.poll.side_effect = [None, 3, 3]
        process.returncode = 3
        sample = subprocess.CompletedProcess(["ps"], 0, "42  11.2  15\n", "")
        with (
            patch.object(subprocess, "run", return_value=sample),
            patch.object(subprocess, "Popen", return_value=process) as spawn,
        ):
            self.assertEqual(dual_replay.replay("whisper.cpp", 10, .32, self.root), 3)
        spawn.assert_called_once()
        self.assertEqual(spawn.call_args.args[0][-1], "dual")
        timing = json.loads(next(self.root.glob("*-resources.jsonl")).read_bytes())
        self.assertEqual(timing["totalRSSBytes"], 15 * 1024)
        status = json.loads(next(self.root.glob("*-status.json")).read_bytes())
        self.assertEqual(status["exitCodes"], [3])
        self.assertFalse(status["processIsolation"])


if __name__ == "__main__":
    unittest.main()
