import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import product_ami


def input_rows(frames):
    return [{"event": "clock", "clock": "monotonic", "unit": "seconds",
             "origin": "before_paced_input", "sampleRate": 16000}, *[
        {"event": "input", "source": source, "fixture": product_ami.fixture_id(source),
         "frameIndex": frame, "endSample": frame * 320, "fixtureEnd": frame / 50, "wallElapsed": frame / 50}
        for frame in range(1, frames + 1) for source in product_ami.SOURCES
    ]]


def end_rows(frames):
    return [{"event": "end", "source": source, "fixture": product_ami.fixture_id(source),
             "frames20ms": frames, "passed": True} for source in product_ami.SOURCES]


def revision(frame, segment, sequence, revision_number, text, final=False):
    source = "localUser"
    identity = {"source": source, "fixture": product_ami.fixture_id(source),
                "segmentId": segment, "streamEpoch": 1}
    boundary = frame / 50
    return [
        {**identity, "event": "decode", "emittedRevision": revision_number,
         "representedEndSeconds": boundary, "submittedWallElapsed": boundary + .001,
         "returnedWallElapsed": boundary + .004, "nativeProcessingMilliseconds": 2, "isFinal": final},
        {**identity, "event": "accepted", "kind": "revision", "sequence": sequence,
         "revision": revision_number, "text": text, "final": final, "wallElapsed": boundary + .006},
    ]


class ProductAmiTests(unittest.TestCase):
    def test_scorer_reconstructs_revisions_and_removes_retracted_text(self):
        rows = [
            *input_rows(4),
            *revision(1, "prior", 0, 1, "hello world"),
            *revision(2, "prior", 0, 2, "hello again", final=True),
            *revision(3, "later", 1, 1, "good day"),
            {"event": "accepted", "kind": "retract", "source": "localUser",
             "fixture": product_ami.fixture_id("localUser"), "segmentId": "later",
             "streamEpoch": 1, "revision": 2, "wallElapsed": .085},
            *end_rows(4),
        ]
        with patch.object(product_ami, "FRAMES_PER_SOURCE", 4):
            observations, delays = product_ami.derive_observations(rows)
        hypotheses = [row for row in observations if row["event"] == "partial"]
        self.assertEqual([row["text"] for row in hypotheses],
                         ["hello world", "hello again", "hello again good day", "hello again"])
        self.assertEqual(hypotheses[-1]["fixtureEnd"], .06)
        self.assertAlmostEqual(hypotheses[0]["wallElapsed"], .026)
        self.assertAlmostEqual(hypotheses[0]["returnedWallElapsed"], .024)
        self.assertEqual(len(delays["localUser"]), 3)
        self.assertAlmostEqual(delays["localUser"][0], .002)

    def test_rejects_a_revision_accepted_before_the_worker_response(self):
        rows = [*input_rows(4), *revision(2, "one", 0, 1, "hello world"), *end_rows(4)]
        rows[-3]["wallElapsed"] = .043
        with patch.object(product_ami, "FRAMES_PER_SOURCE", 4):
            with self.assertRaisesRegex(ValueError, "precedes its decode"):
                product_ami.derive_observations(rows)

    def test_rejects_drops_gaps_and_missing_end(self):
        rows = [*input_rows(4), *end_rows(4)]
        with patch.object(product_ami, "FRAMES_PER_SOURCE", 4):
            with self.assertRaisesRegex(ValueError, "Missing clean completion"):
                product_ami.derive_observations(rows[:-1])
            with self.assertRaisesRegex(ValueError, "skipped an input frame"):
                product_ami.derive_observations(rows[:3] + rows[4:])
            gap = {"event": "accepted", "kind": "gap", "source": "localUser",
                   "fixture": product_ami.fixture_id("localUser")}
            with self.assertRaisesRegex(ValueError, "Unscorable.*gap"):
                product_ami.derive_observations([*rows[:-2], gap, *rows[-2:]])

    def test_prepares_verified_cuts_and_preserves_word_denominator_with_padding(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            paired = root / "paired-corpus-v1"
            paired.mkdir()
            hashes = {}
            for source in product_ami.SOURCES:
                filename = f"{source}-EN2001a-1200-1215.f32"
                pcm = paired / filename
                pcm.write_bytes(b"\0" * (15 * 16000 * 4))
                hashes[filename] = product_ami.sha256(pcm)
                metadata = paired / f"{source}-endpoint-heldout.json"
                product_ami.write_json(metadata, [{
                    "sourceStart": 1200, "duration": 15, "split": "heldout",
                    "file": filename, "sha256": hashes[filename], "words": [
                        {"text": "hello", "start": 1200.1, "end": 1200.2, "channel": "A"},
                        {"text": "excluded", "start": 1214.9, "end": 1215.1, "channel": "A"},
                    ],
                }])
                hashes[metadata.name] = product_ami.sha256(metadata)
            hashes.update({f"source{index}": "a" * 64 for index in range(45)})
            checksums = root / "inputs.sha256"
            checksums.write_text("".join(f"{sha}  {name}\n" for name, sha in hashes.items()))
            output = root / "prepared"
            with (patch.object(product_ami, "CHECKSUMS_SHA256", product_ami.sha256(checksums)),
                  patch.object(product_ami, "CUT_END", 1215),
                  patch.object(product_ami, "SOURCES", {"localUser": ("local.f32", 1), "systemAudio": ("remote.f32", 1)})):
                product_ami.prepare(root, checksums, output)
            fixtures = json.loads((output / "timed-fixtures.json").read_text())
            self.assertEqual([item["duration"] for item in fixtures], [16, 16])
            self.assertEqual([[word["text"] for word in item["words"]] for item in fixtures], [["hello"], ["hello"]])
            self.assertEqual((output / "local.f32").stat().st_size, 15 * 16000 * 4)

    def test_score_aligns_accepted_text_and_keeps_unmatched_source_words(self):
        sources = {"localUser": ("local.f32", 2), "systemAudio": ("remote.f32", 2)}
        with (tempfile.TemporaryDirectory() as temporary,
              patch.object(product_ami, "CUT_START", 0),
              patch.object(product_ami, "CUT_END", .06),
              patch.object(product_ami, "PADDING_SECONDS", .02),
              patch.object(product_ami, "FRAMES_PER_SOURCE", 4),
              patch.object(product_ami, "SOURCES", sources)):
            root = Path(temporary)
            prepared = root / "prepared"
            prepared.mkdir()
            fixtures = [{
                "id": product_ami.fixture_id(source), "sourceStart": 0, "duration": .08,
                "words": [{"text": "hello", "end": .02}, {"text": "world", "end": .04}],
            } for source in sources]
            for filename, _ in sources.values():
                (prepared / filename).write_bytes(b"")
            product_ami.write_json(prepared / "timed-fixtures.json", fixtures)
            product_ami.write_json(prepared / "replay-plan.json", product_ami.fixture_plan())
            product_ami.write_json(prepared / "prepared.json", {
                "upstreamChecksumReceiptSha256": product_ami.CHECKSUMS_SHA256,
                "filesSha256": {path.name: product_ami.sha256(path) for path in prepared.iterdir()},
            })
            trace = root / "trace.jsonl"
            tape = [*input_rows(4), *revision(2, "one", 0, 1, "hello world"), *end_rows(4)]
            tape[0].update(
                mode="macos_session_coreml_component",
                pcmSha256={source: product_ami.sha256(prepared / filename) for source, (filename, _) in sources.items()},
            )
            trace.write_text("".join(json.dumps(row) + "\n" for row in tape))
            output = root / "score"
            product_ami.score(trace, prepared, output)
            report = json.loads((output / "report.json").read_text())
            self.assertEqual(report["referenceWords"], 4)
            self.assertEqual(report["matchedWords"], 2)
            self.assertAlmostEqual(report["firstCorrectWordLatencyP95Seconds"], .026)
            self.assertAlmostEqual(report["workerResponseToAcceptedRevision"]["localUser"]["p95Seconds"], .002)
            tape[0]["pcmSha256"]["localUser"] = "0" * 64
            trace.write_text("".join(json.dumps(row) + "\n" for row in tape))
            with self.assertRaisesRegex(ValueError, "two-source PCM hashes"):
                product_ami.score(trace, prepared, root / "rejected")


if __name__ == "__main__":
    unittest.main()
