import hashlib
import json
import struct
import tempfile
import unittest
import wave
from pathlib import Path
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


def revision(frame, segment, sequence, revision_number, text, final=False, source="localUser"):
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
    def test_short_quality_slices_keep_reference_order_and_boundary_words(self):
        words = [
            {"start": 9.5, "end": 10, "text": "before"},
            {"start": 10.1, "end": 15, "text": "first"},
            {"start": 13, "end": 14, "text": "overlap"},
            {"start": 14.9, "end": 15.1, "text": "crossing"},
            {"start": 19.5, "end": 20, "text": "last"},
            {"start": 24.8, "end": 25.1, "text": "after"},
        ]
        self.assertEqual(
            [[word["text"] for word in window]
             for window in product_ami.short_quality_slices(words, 10, 15, 5)],
            [["first", "overlap"], ["crossing", "last"], []],
        )

    def test_hosted_soak_publishes_verified_little_endian_pair(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            manifest = root / "soak.json"
            source_manifest = root / "recordings.json"
            input_samples = (-32768, -1, 0, 1, 32767)
            tail = bytes((16000 - len(input_samples)) * 2)
            expected = struct.pack("<5f", -1, -1 / 32768, 0, 1 / 32768, 32767 / 32768) + bytes(2 * len(tail))
            expected_sha256 = hashlib.sha256(expected).hexdigest()
            fixtures, recordings = [], []
            for source in ("local", "remote"):
                wav = root / f"{source}.wav"
                with wave.open(str(wav), "wb") as output:
                    output.setparams((1, 2, 16000, 0, "NONE", "not compressed"))
                    output.writeframes(bytes(32000) + struct.pack("<5h", *input_samples) + tail)
                recordings.append({"meeting": source, "file": wav.name, "bytes": wav.stat().st_size,
                                   "sha256": product_ami.sha256(wav)})
                fixtures.append({"meeting": source, "name": f"{source}.f32", "size": len(expected),
                                 "sha256": expected_sha256})
            product_ami.write_json(manifest, {"cutStartSeconds": 1, "loopSeconds": 1, "fixtures": fixtures})
            product_ami.write_json(source_manifest, {
                "license": "CC-BY-4.0", "licenseSource": "test", "attribution": "test", "recordings": recordings,
            })
            output = root / "prepared"
            with (patch.object(product_ami, "HOSTED_SOAK_MANIFEST", manifest),
                  patch.object(product_ami, "RELEASE_AMI_MANIFEST", source_manifest)):
                product_ami.prepare_hosted_soak(root, output)
                for fixture in fixtures:
                    self.assertEqual((output / fixture["name"]).read_bytes(), expected)
                receipt = json.loads((output / "prepared.json").read_text())
                self.assertEqual([entry["recording"] for entry in receipt["fixtures"]], recordings)
                with self.assertRaisesRegex(ValueError, "Output already exists"):
                    product_ami.prepare_hosted_soak(root, output)
                wav = root / "remote.wav"
                wav.write_bytes(wav.read_bytes()[:-1] + b"\x01")
                rejected = root / "rejected"
                with self.assertRaisesRegex(ValueError, "Pinned AMI WAV size or SHA-256 mismatch"):
                    product_ami.prepare_hosted_soak(root, rejected)
                self.assertFalse(rejected.exists())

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
        with (
            patch.object(product_ami, "FRAMES_PER_SOURCE", 4),
            self.assertRaisesRegex(ValueError, "precedes its decode"),
        ):
            product_ami.derive_observations(rows)

    def test_decode_start_is_optional_and_must_match_a_covered_nonempty_frame_range(self):
        rows = [*input_rows(4), *revision(2, "one", 0, 1, "hello world"), *end_rows(4)]
        decode = next(row for row in rows if row["event"] == "decode")
        with patch.object(product_ami, "FRAMES_PER_SOURCE", 4):
            legacy = product_ami.derive_observations(rows)
            for start in (0, -1e-12, .02):
                decode["representedStartSeconds"] = start
                self.assertEqual(product_ami.derive_observations(rows), legacy)
            for start in (-.02, .011, .04, .06, float("nan"), True, None):
                with self.subTest(start=start), self.assertRaisesRegex(ValueError, "input start|decode start"):
                    decode["representedStartSeconds"] = start
                    product_ami.derive_observations(rows)

    def test_remote_timing_uses_the_same_words_for_stage_and_one_token_comparisons(self):
        source = "systemAudio"
        rows = [
            *input_rows(4),
            *revision(1, "remote", 0, 1, "hello", source=source),
            *revision(3, "remote", 0, 2, "hello world", source=source),
            *end_rows(4),
        ]
        fixtures = [{
            "id": product_ami.fixture_id(lane), "sourceStart": 0, "duration": .08,
            "words": [{"text": "hello", "end": .02}, {"text": "world", "end": .04}],
        } for lane in product_ami.SOURCES]
        sources = {lane: (name, 2) for lane, (name, _) in product_ami.SOURCES.items()}
        with (patch.object(product_ami, "FRAMES_PER_SOURCE", 4),
              patch.object(product_ami, "SOURCES", sources)):
            report = product_ami.remote_timing(rows, fixtures, product_ami.fixture_plan())
        self.assertEqual(report["matchedWords"], 2)
        self.assertEqual(report["oneTokenEarlierMatches"], 1)
        self.assertEqual(report["p95Tail"]["matchingFinalRevisions"], 0)
        timings = report["stageTimings"]
        self.assertAlmostEqual(timings["wordToAcceptedRevision"]["p95Seconds"], .046)
        self.assertAlmostEqual(timings["wordToMatchingRepresentedBoundary"]["p95Seconds"], .04)
        self.assertAlmostEqual(timings["oneTokenWordToAcceptedRevision"]["p95Seconds"], .026)
        self.assertAlmostEqual(timings["reportedNativeProcessing"]["p95Seconds"], .002)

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
            decode = next(row for row in tape if row["event"] == "decode")
            decode["preSuppressionHypothesis"] = "private benchmark candidate"
            trace.write_text("".join(json.dumps(row) + "\n" for row in tape))
            with_hypotheses = root / "score-with-hypotheses"
            product_ami.score(trace, prepared, with_hypotheses)
            self.assertEqual(
                (with_hypotheses / "accepted-observations.jsonl").read_bytes(),
                (output / "accepted-observations.jsonl").read_bytes(),
            )
            augmented = json.loads((with_hypotheses / "report.json").read_text())
            self.assertNotEqual(augmented.pop("traceSha256"), report.pop("traceSha256"))
            self.assertEqual(augmented, report)
            tape[0]["pcmSha256"]["localUser"] = "0" * 64
            trace.write_text("".join(json.dumps(row) + "\n" for row in tape))
            with self.assertRaisesRegex(ValueError, "two-source PCM hashes"):
                product_ami.score(trace, prepared, root / "rejected")


if __name__ == "__main__":
    unittest.main()
