import hashlib
import json
import tempfile
import unittest
from pathlib import Path

from transcript_latency import measure


class TranscriptLatencyTests(unittest.TestCase):
    def setup_evidence(self, directory):
        def save(name, payload):
            blob = payload if isinstance(payload, bytes) else json.dumps(payload).encode()
            (directory / name).write_bytes(blob)
            return {"path": name, "sha256": hashlib.sha256(blob).hexdigest()}

        clock = "windows_qpc"
        fixture = save("fixture.wav", b"synthetic waveform")
        plan = {
            "schemaVersion": 1, "profile": "fixture-parakeet", "language": "ru",
            "replays": [{
                "id": "ru-1", "source": "systemAudio", "fixtureSha256": fixture["sha256"],
                "words": [{"text": "точная", "endSeconds": 0.2}, {"text": "проверка", "endSeconds": 0.4}],
            }],
        }
        trace = {
            "schemaVersion": 1, "sessionId": "session", "traceComplete": True,
            "sessionStart": {"captureClockSeconds": 99},
            "sessionStop": {"captureClockSeconds": 103},
            "captureClockAnchor": {
                "clock": clock, "hostBeforeNs": 10_000_000_000, "hostAfterNs": 10_000_000_000,
                "captureClockSeconds": 100,
            },
            "transcriptTiming": [
                {"segmentId": "segment", "source": "systemAudio", "audioEndSessionSeconds": 1.45,
                 "event": event, "captureClockSeconds": accepted, "revision": revision}
                for event, accepted, revision in [("transcript.partial", 100.5, 1), ("transcript.final", 100.9, 2)]
            ],
        }
        paints = [
            {"event": "scene_painted", "clock": clock, "surface": "transcript", "segment_id": "segment",
             "revision": revision, "timestamp_ns": painted, "final_text": revision == 2}
            for revision, painted in [(1, 10_600_000_000), (2, 11_000_000_000)]
        ]
        recording = {
            "schemaVersion": 1, "clock": clock, "method": "composed_desktop",
            "capture": save("display.bin", b"synthetic frame recording"),
            "frames": [{"displayHostNs": ns} for ns in (10_700_000_000, 11_150_000_000)],
        }
        observation = {
            "schemaVersion": 1, "profile": "fixture-parakeet", "candidateSha256": "c" * 64,
            "host": {"platform": "windows", "architecture": "arm64", "osVersion": "25H2",
                     "cpu": "fixture", "memoryBytes": 16 * 1024**3},
            "replays": [{
                "id": "ru-1", "source": "systemAudio", "outcome": "reviewed", "clock": clock,
                "sessionId": "session", "fixtureStartHostNs": 10_000_000_000,
                "utteranceEndHostNs": 10_500_000_000, "fixture": fixture,
                "session": save("session.json", trace), "compositorIndex": save("compositor.json", recording),
                "scene": save("scene.jsonl", ("\n".join(map(json.dumps, paints)) + "\n").encode()),
                "revisions": [
                    {"segmentId": "segment", "revision": revision, "final": revision == 2,
                     "frameIndex": revision - 1, "text": "Точная проверка."}
                    for revision in (1, 2)
                ],
            }],
        }
        return plan, observation, trace, recording, save

    def test_native_revision_and_compositor_frame_prove_distinct_latencies(self):
        with tempfile.TemporaryDirectory() as path:
            directory = Path(path)
            plan, evidence, _, recording, save = self.setup_evidence(directory)
            report = measure(plan, evidence, directory)
            self.assertTrue(report["passed"])
            self.assertEqual(report["matchedWords"], 2)
            self.assertAlmostEqual(report["firstCorrectVisibleWord"]["plannedP95Seconds"], 0.5)
            self.assertAlmostEqual(report["utteranceEndToVisibleFinal"]["plannedP95Seconds"], 0.65)
            evidence["replays"][0]["utteranceEndHostNs"] = 10_550_000_000
            shifted = measure(plan, evidence, directory)
            self.assertAlmostEqual(shifted["utteranceEndToVisibleFinal"]["plannedP95Seconds"], 0.6)
            self.assertEqual(report["firstCorrectVisibleWord"], shifted["firstCorrectVisibleWord"])
            recording["frames"][1]["displayHostNs"] = 11_800_000_000
            evidence["replays"][0]["compositorIndex"] = save("compositor.json", recording)
            delayed = measure(plan, evidence, directory)
            self.assertEqual(delayed["gates"], {
                "firstCorrectVisibleWord": True,
                "utteranceEndToVisibleFinal": False,
            })

    def test_missing_replay_and_unmatched_words_stay_in_the_denominator(self):
        with tempfile.TemporaryDirectory() as path:
            directory = Path(path)
            plan, evidence, _, _, _ = self.setup_evidence(directory)
            plan["replays"].append({**plan["replays"][0], "id": "absent"})
            report = measure(plan, evidence, directory)
            self.assertFalse(report["passed"])
            self.assertEqual(report["wordCoverage"], 0.5)
            self.assertEqual(report["outcomes"], {"reviewed": 1, "missing": 1})
            self.assertIsNone(report["firstCorrectVisibleWord"]["plannedP95Seconds"])
            self.assertIsNone(report["utteranceEndToVisibleFinal"]["plannedP95Seconds"])
            evidence["replays"][0]["revisions"][0]["text"] = ""
            evidence["replays"][0]["revisions"][1]["text"] = "иная фраза"
            report = measure(plan, evidence, directory)
            self.assertEqual(report["emptyRevisions"], 1)
            self.assertEqual(report["matchedWords"], 0)

    def test_paint_only_unproven_frames_and_incomplete_traces_do_not_pass(self):
        with tempfile.TemporaryDirectory() as path:
            directory = Path(path)
            plan, evidence, trace, _, save = self.setup_evidence(directory)
            replay = evidence["replays"][0]
            replay["revisions"] = []
            self.assertFalse(measure(plan, evidence, directory)["passed"])
            replay["revisions"] = [{"segmentId": "segment", "revision": 5, "final": True,
                                    "frameIndex": 1, "text": "точная проверка"}]
            self.assertEqual(measure(plan, evidence, directory)["unprovenRevisions"], 1)
            trace["traceComplete"] = False
            replay["session"] = save("session.json", trace)
            report = measure(plan, evidence, directory)
            self.assertFalse(report["passed"])
            self.assertEqual(report["outcomes"], {"incompleteEvidence": 1})

    def test_rejects_changed_capture_wrong_clock_and_frame_before_paint(self):
        with tempfile.TemporaryDirectory() as path:
            directory = Path(path)
            plan, evidence, trace, recording, save = self.setup_evidence(directory)
            replay = evidence["replays"][0]
            recording["frames"][0]["displayHostNs"] = 10_599_000_000
            replay["compositorIndex"] = save("compositor.json", recording)
            with self.assertRaisesRegex(ValueError, "precedes its GPUI paint"):
                measure(plan, evidence, directory)
            recording["frames"][0]["displayHostNs"] = 10_700_000_000
            replay["compositorIndex"] = save("compositor.json", recording)
            trace["captureClockAnchor"]["clock"] = "macos_uptime_raw"
            replay["session"] = save("session.json", trace)
            with self.assertRaisesRegex(ValueError, "Capture clock"):
                measure(plan, evidence, directory)
            (directory / "display.bin").write_bytes(b"replaced")
            with self.assertRaisesRegex(ValueError, "SHA-256 mismatch"):
                measure(plan, evidence, directory)
            replay["fixture"]["sha256"] = "f" * 64
            with self.assertRaisesRegex(ValueError, "differs from the frozen"):
                measure(plan, evidence, directory)


if __name__ == "__main__":
    unittest.main()
