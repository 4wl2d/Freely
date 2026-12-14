#!/usr/bin/env python3
"""Prepare frozen AMI PCM, or analyze a private product transcript timing trace."""

import argparse
import hashlib
import json
import math
import os
import re
import struct
import sys
import wave
import zipfile
from array import array
from bisect import bisect_left, bisect_right
from collections import defaultdict
from contextlib import ExitStack
from itertools import pairwise
from pathlib import Path
from tempfile import TemporaryDirectory

from aligned_latency import has_paced_replay_clock, measure, observed_input_clocks
from analyze import percentile
from prepare_corpus import read_ami_words
from prepare_questions import read_ami_questions
from prepare_release_ami import MANIFEST as RELEASE_AMI_MANIFEST
from text_metrics import words

SOURCES = {"localUser": ("local.f32", 28), "systemAudio": ("remote.f32", 893)}
CUT_START = 1200
CUT_END = 1500
CLIP_SECONDS = 15
PADDING_SECONDS = 1
SAMPLE_RATE = 16000
FRAME_RATE = 50
SAMPLES_PER_FRAME = SAMPLE_RATE // FRAME_RATE
FRAMES_PER_SOURCE = (CUT_END - CUT_START + PADDING_SECONDS) * FRAME_RATE
CHECKSUMS_SHA256 = "51f1d044682bae04550c601db9201d339eaa48f87933d8d9923e528642172d21"
HOSTED_SOAK_MANIFEST = Path(__file__).with_name("hosted-soak-ami-manifest.json")
EPSILON = 1e-8


def check(condition, message):
    if not condition:
        raise ValueError(message)


def sha256(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def write_json(path, value, *, newline=None):
    path.write_text(json.dumps(value, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline=newline)


def prepare_hosted_soak(cache, output):
    manifest = json.loads(HOSTED_SOAK_MANIFEST.read_text(encoding="utf-8"))
    upstream = json.loads(RELEASE_AMI_MANIFEST.read_text(encoding="utf-8"))
    recordings = {recording["meeting"]: recording for recording in upstream["recordings"]}
    cut_start = manifest["cutStartSeconds"] * SAMPLE_RATE
    loop_seconds = manifest["loopSeconds"]
    check(not output.exists() and not output.is_symlink(), f"Output already exists: {output}")
    with TemporaryDirectory(dir=output.parent) as temp:
        staged = Path(temp) / "pcm"
        staged.mkdir()
        sources = []
        for fixture in manifest["fixtures"]:
            recording = recordings[fixture["meeting"]]
            wav = cache / recording["file"]
            pcm = staged / fixture["name"]
            with wav.open("rb") as source:
                check(os.fstat(source.fileno()).st_size == recording["bytes"]
                      and hashlib.file_digest(source, "sha256").hexdigest() == recording["sha256"],
                      f"Pinned AMI WAV size or SHA-256 mismatch: {wav}")
                source.seek(0)
                with wave.open(source, "rb") as audio, pcm.open("xb") as target:
                    check((audio.getnchannels(), audio.getsampwidth(), audio.getframerate(), audio.getcomptype())
                          == (1, 2, SAMPLE_RATE, "NONE"), f"Unexpected AMI WAV format: {wav}")
                    audio.setpos(cut_start)
                    for _ in range(loop_seconds):
                        samples = audio.readframes(SAMPLE_RATE)
                        check(len(samples) == SAMPLE_RATE * 2, f"Incomplete AMI cut: {wav}")
                        target.write(struct.pack(f"<{SAMPLE_RATE}f", *(
                            sample / 32768 for (sample,) in struct.iter_unpack("=h", samples))))
            check(pcm.stat().st_size == fixture["size"] and sha256(pcm) == fixture["sha256"],
                  f"Derived AMI PCM size or SHA-256 mismatch: {fixture['name']}")
            sources.append({**fixture, "recording": recording})
        write_json(staged / "prepared.json", {
            **manifest, "sampleRate": SAMPLE_RATE, "fixtures": sources,
            **{key: upstream[key] for key in ("license", "licenseSource", "attribution")},
        })
        check(not output.exists() and not output.is_symlink(), f"Output already exists: {output}")
        staged.rename(output)


def fixture_id(source):
    return f"{source}-EN2001a-{CUT_START}-{CUT_END}"


def fixture_plan():
    return [{"source": source, "fixture": fixture_id(source)} for source in SOURCES]


def pinned_heldout_hashes(checksums):
    check(sha256(checksums) == CHECKSUMS_SHA256, "Expected the pinned AMI input checksum receipt")
    hashes = dict(line.split("  ", 1)[::-1] for line in checksums.read_text().splitlines())
    check(len(hashes) == 49, "Expected 49 distinct input checksum entries")
    return hashes


def prepare(cache, checksums, output):
    hashes = pinned_heldout_hashes(checksums)
    paired = cache / "paired-corpus-v1"
    output.mkdir(mode=0o700)
    fixtures, verified_pcm = [], {}
    for source, (filename, expected_words) in SOURCES.items():
        metadata = paired / f"{source}-endpoint-heldout.json"
        check(sha256(metadata) == hashes[metadata.name], f"AMI fixture metadata changed for {source}")
        clips = json.loads(metadata.read_text())
        starts = range(CUT_START, CUT_END, CLIP_SECONDS)
        check(len(clips) == len(starts), f"Unexpected clip count for {source}")
        reference = []
        with (output / filename).open("xb") as stream:
            for first, clip in zip(starts, clips):
                expected = f"{source}-EN2001a-{first}-{first + CLIP_SECONDS}.f32"
                check(clip["file"] == expected and clip["sourceStart"] == first
                      and clip["duration"] == CLIP_SECONDS and clip["split"] == "heldout"
                      and clip["sha256"] == hashes[expected], f"Unexpected cut for {expected}")
                pcm = (paired / expected).read_bytes()
                check(len(pcm) == CLIP_SECONDS * SAMPLE_RATE * 4
                      and hashlib.sha256(pcm).hexdigest() == hashes[expected], f"PCM changed for {expected}")
                stream.write(pcm)
                reference.extend(word for word in clip["words"] if CUT_START < word["end"] <= CUT_END)
        reference.sort(key=lambda item: (item["start"], item["channel"]))
        check(sum(len(words(item["text"])) for item in reference) == expected_words,
              f"Unexpected heldout timed reference denominator for {source}")
        fixtures.append({
            "id": fixture_id(source), "sourceStart": CUT_START,
            "duration": CUT_END - CUT_START + PADDING_SECONDS, "words": reference,
        })
        verified_pcm[filename] = sha256(output / filename)
    write_json(output / "timed-fixtures.json", fixtures)
    write_json(output / "replay-plan.json", fixture_plan())
    write_json(output / "prepared.json", {
        "upstreamChecksumReceiptSha256": CHECKSUMS_SHA256,
        "audioSecondsPerSource": CUT_END - CUT_START,
        "runtimeSilenceSecondsPerSource": PADDING_SECONDS,
        "timedReferenceWords": {source: count for source, (_, count) in SOURCES.items()},
        "filesSha256": {
            **verified_pcm,
            **{name: sha256(output / name) for name in ("timed-fixtures.json", "replay-plan.json")},
        },
    })


def short_quality_slices(words_by_time, start, seconds, window_seconds):
    # Assign each word by its end time and keep crossing words in the denominator.
    ending_order = sorted(enumerate(words_by_time), key=lambda entry: entry[1]["end"])
    stops = [word["end"] for _, word in ending_order]
    index_by_second = [bisect_right(stops, start + offset)
                       for offset in range(0, seconds + 1, window_seconds)]
    for begin, end in pairwise(index_by_second):
        yield [word for _, word in sorted(ending_order[begin:end])]


def rebuild_paired_heldout(cache, checksums, paired):
    hashes = pinned_heldout_hashes(checksums)
    paired.mkdir(parents=True)
    manifests = {source: [] for source in SOURCES}
    with ExitStack() as stack:
        def open_pinned(name):
            stream = stack.enter_context((cache / name).open("rb"))
            check(hashlib.file_digest(stream, "sha256").hexdigest() == hashes[name],
                  f"Pinned original AMI source changed: {name}")
            stream.seek(0)
            return stream

        archive = stack.enter_context(zipfile.ZipFile(open_pinned("ami_public_manual_1.6.2.zip")))
        labels = read_ami_words(archive)
        questions = read_ami_questions(archive)
        headsets = [stack.enter_context(wave.open(open_pinned(f"EN2001a.Headset-{index}.wav"), "rb"))
                    for index in range(5)]
        for audio in headsets:
            check((audio.getnchannels(), audio.getsampwidth(), audio.getframerate(), audio.getcomptype())
                  == (1, 2, SAMPLE_RATE, "NONE"), "Unexpected AMI headset format")
        sample_count = CLIP_SECONDS * SAMPLE_RATE
        for start in range(CUT_START, CUT_END, CLIP_SECONDS):
            end = start + CLIP_SECONDS
            channels = []
            for audio in headsets:
                audio.setpos(start * SAMPLE_RATE)
                samples = array("h")
                samples.frombytes(audio.readframes(sample_count))
                check(len(samples) == sample_count, "Incomplete pinned AMI headset clip")
                if sys.byteorder != "little":
                    samples.byteswap()
                channels.append(samples)
            # PCM16 scaling and equal weights reconstruct the frozen ffmpeg mix exactly.
            local = array("f", (sample / 32768 for sample in channels[0]))
            remote = array("f", ((a + b + c + d) / 131072 for a, b, c, d in zip(*channels[1:], strict=True)))
            for source, pcm in (("localUser", local), ("systemAudio", remote)):
                identifier = f"{source}-EN2001a-{start}-{end}"
                filename = f"{identifier}.f32"
                if sys.byteorder != "little":
                    pcm.byteswap()
                raw = pcm.tobytes()
                digest = hashlib.sha256(raw).hexdigest()
                check(digest == hashes[filename], f"Reconstructed AMI PCM changed: {filename}")
                (paired / filename).write_bytes(raw)
                is_local = source == "localUser"
                words_in_clip = [word for word in labels if start <= word["start"] < end
                                 and (word["channel"] == "A") == is_local]
                questions_in_clip = [question for question in questions if start <= question["end"] < end
                                     and (question["channel"] == "A") == is_local]
                manifests[source].append({
                    "id": identifier, "file": filename, "duration": float(CLIP_SECONDS), "split": "heldout",
                    "reference": " ".join(word["text"] for word in words_in_clip), "words": words_in_clip,
                    "sourceStart": start, "sha256": digest, "questions": questions_in_clip,
                })
    for source, manifest in manifests.items():
        name = f"{source}-endpoint-heldout.json"
        encoded = (json.dumps(manifest, indent=2) + "\n").encode("utf-8")
        check(hashlib.sha256(encoded).hexdigest() == hashes[name], f"Reconstructed AMI metadata changed: {name}")
        (paired / name).write_bytes(encoded)


def prepare_short_quality(cache, checksums, output, from_original_ami=False):
    check(not output.exists() and not output.is_symlink(), f"Output already exists: {output}")
    with TemporaryDirectory(dir=output.parent) as temp:
        staged = Path(temp) / "quality"
        if from_original_ami:
            originals = cache
            cache = Path(temp) / "inputs"
            rebuild_paired_heldout(originals, checksums, cache / "paired-corpus-v1")
        prepare(cache, checksums, staged)
        paired = json.loads((staged / "timed-fixtures.json").read_text(encoding="utf-8"))
        fixtures, counts = [], {}
        for (source, (filename, expected_words)), source_data in zip(SOURCES.items(), paired, strict=True):
            check(source_data["id"] == fixture_id(source), f"Unexpected prepared source: {source}")
            pcm = (staged / filename).read_bytes()
            for seconds, window_seconds in ((CUT_END - CUT_START, 5), (60, 1)):
                profile = f"{source}-{window_seconds}s"
                count = {"windows": 0, "referenceWords": 0, "boundaryCrossingWords": 0,
                         "emptyReferenceWindows": 0}
                label_slices = short_quality_slices(source_data["words"], CUT_START, seconds, window_seconds)
                for offset, labels in zip(range(0, seconds, window_seconds), label_slices, strict=True):
                    start_sample = offset * SAMPLE_RATE
                    sample_count = window_seconds * SAMPLE_RATE
                    samples = pcm[4 * start_sample:4 * (start_sample + sample_count)]
                    check(len(samples) == 4 * sample_count, f"Incomplete short AMI clip for {source}")
                    reference = " ".join(word["text"] for word in labels)
                    token_count = len(words(reference))
                    count["windows"] += 1
                    count["referenceWords"] += token_count
                    count["emptyReferenceWindows"] += token_count == 0
                    count["boundaryCrossingWords"] += sum(
                        len(words(word["text"])) for word in labels if word["start"] < CUT_START + offset
                    )
                    fixtures.append({
                        "id": f"{profile}-{CUT_START + offset}", "source": source, "file": filename,
                        "startSample": start_sample, "sampleCount": sample_count,
                        "sha256": hashlib.sha256(samples).hexdigest(), "reference": reference,
                    })
                if window_seconds == 5:
                    check(count["referenceWords"] == expected_words, f"Lost reference words for {source}")
                counts[profile] = count
        write_json(staged / "short-quality-fixtures.json", fixtures, newline="\n")
        write_json(staged / "short-quality-receipt.json", {
            "schemaVersion": 1,
            "sampleRate": SAMPLE_RATE,
            "upstreamChecksumReceiptSha256": CHECKSUMS_SHA256,
            "fixturePlanSha256": sha256(staged / "short-quality-fixtures.json"),
            "pcmSha256": {filename: sha256(staged / filename) for filename, _ in SOURCES.values()},
            "profiles": counts,
        }, newline="\n")
        check(not output.exists() and not output.is_symlink(), f"Output already exists: {output}")
        staged.rename(output)


def elapsed(row, field):
    value = row[field]
    check(type(value) in (int, float) and math.isfinite(value) and value >= 0,
          f"Invalid {field} on {row['event']} row")
    return value


def segment_identity(row):
    epoch, segment = row["streamEpoch"], row["segmentId"]
    check(type(epoch) is int and epoch >= 0 and isinstance(segment, str) and segment,
          f"Invalid segment identity for {row['source']}")
    return row["source"], epoch, segment


def identity(row, revision_field):
    source, epoch, segment = segment_identity(row)
    revision = row[revision_field]
    check(type(revision) is int and revision > 0, f"Invalid revision for {row['source']} segment {segment}")
    return source, epoch, segment, revision


def derive_observations(rows):
    check(has_paced_replay_clock(rows), "Missing observed monotonic input clock")
    clocks = observed_input_clocks(rows, enforce_pace=True)
    expected = {(source, fixture_id(source)) for source in SOURCES}
    check(set(clocks) == expected and all(len(clock) == FRAMES_PER_SOURCE for clock in clocks.values()),
          f"Expected {FRAMES_PER_SOURCE} paced input frames for each source")

    ended, decodes, accepted, epochs = set(), {}, [], {}
    for row in rows:
        event = row["event"]
        if event == "clock":
            continue
        source, fixture = row["source"], row["fixture"]
        check((source, fixture) in expected and source not in ended,
              f"Unexpected or already ended source {source!r}")
        if event == "input":
            continue
        if event == "end":
            check(row["passed"] is True and type(row["frames20ms"]) is int
                  and row["frames20ms"] == FRAMES_PER_SOURCE,
                  f"Source {source} did not finish cleanly")
            ended.add(source)
        elif event == "decode":
            _, epoch, _ = segment_identity(row)
            check(epochs.setdefault(source, epoch) == epoch, f"Source epoch changed during replay for {source}")
            boundary = elapsed(row, "representedEndSeconds")
            frame = round(boundary * FRAME_RATE)
            clock = clocks[(source, fixture)]
            check(frame in clock and abs(boundary - frame / FRAME_RATE) <= EPSILON,
                  f"Decode has no exact observed input boundary for {source}")
            if "representedStartSeconds" in row:
                start = row["representedStartSeconds"]
                check(type(start) in (int, float) and math.isfinite(start)
                      and -EPSILON <= start < boundary, f"Invalid decode start for {source}")
                first_boundary = round(start * FRAME_RATE)
                check(0 <= first_boundary < frame and abs(start - first_boundary / FRAME_RATE) <= EPSILON
                      and first_boundary + 1 in clock, f"Decode has no exact covered input start for {source}")
            submitted = elapsed(row, "submittedWallElapsed")
            returned = elapsed(row, "returnedWallElapsed")
            elapsed(row, "nativeProcessingMilliseconds")
            check(clock[frame] <= submitted + EPSILON and submitted <= returned + EPSILON,
                  f"Impossible input, decode submit or worker response order for {source}")
            check(type(row["isFinal"]) is bool, f"Invalid decode finality for {source}")
            if row["emittedRevision"] is not None:
                key = identity(row, "emittedRevision")
                check(key not in decodes, f"Duplicate decode for emitted revision {key!r}")
                decodes[key] = (frame, row)
        elif event == "accepted":
            check(row["kind"] in ("revision", "retract"),
                  f"Unscorable accepted transcript event {row['kind']!r} on {source}")
            elapsed(row, "wallElapsed")
            accepted.append(row)
        else:
            raise ValueError(f"Unexpected benchmark event {event!r}")
    check(ended == set(SOURCES), "Missing clean completion for a source")

    segments, last_revisions, boundaries = defaultdict(dict), {}, {}
    response_to_acceptance = defaultdict(list)
    observations = [row for row in rows if row["event"] in ("clock", "input")]
    for row in sorted(accepted, key=lambda item: item["wallElapsed"]):
        source, epoch, segment, revision = key = identity(row, "revision")
        check(epochs.setdefault(source, epoch) == epoch, f"Source epoch changed during replay for {source}")
        segment_key = source, epoch, segment
        check(revision > last_revisions.get(segment_key, 0), f"Non-increasing revision {key!r}")
        last_revisions[segment_key] = revision
        lane = segments[source]
        previous = lane.get(segment)
        if row["kind"] == "retract":
            check(previous is not None, f"Retract refers to unknown segment {key!r}")
            del lane[segment]
            frame = boundaries[source]
            decode = None
        else:
            check(key in decodes, f"No observed decode for accepted revision {key!r}")
            frame, decode = decodes.pop(key)
            check(type(row["sequence"]) is int and row["sequence"] >= 0
                  and type(row["final"]) is bool and row["final"] == decode["isFinal"]
                  and isinstance(row["text"], str) and row["text"],
                  f"Invalid accepted transcript revision {key!r}")
            check(previous is None or row["sequence"] == previous["sequence"],
                  f"Sequence changed within segment {key!r}")
            check(previous is not None or all(item["sequence"] != row["sequence"] for item in lane.values()),
                  f"Duplicate live sequence for {key!r}")
            check(frame >= boundaries.get(source, 0) and decode["returnedWallElapsed"] <= row["wallElapsed"] + EPSILON,
                  f"Accepted revision precedes its decode or audio boundary {key!r}")
            lane[segment] = row
            boundaries[source] = frame
            response_to_acceptance[source].append(max(0.0, row["wallElapsed"] - decode["returnedWallElapsed"]))
        observation = {
            "event": "partial", "source": source, "fixture": row["fixture"],
            "streamEpoch": epoch, "segmentId": segment, "revision": revision, "kind": row["kind"],
            "sourceEnd": frame / FRAME_RATE, "fixtureEnd": frame / FRAME_RATE, "wallElapsed": row["wallElapsed"],
            "text": " ".join(item["text"] for item in sorted(lane.values(), key=lambda item: item["sequence"])),
        }
        if decode is not None:
            observation.update(
                submittedWallElapsed=decode["submittedWallElapsed"], returnedWallElapsed=decode["returnedWallElapsed"],
                nativeProcessingMilliseconds=decode["nativeProcessingMilliseconds"], final=row["final"],
            )
        observations.append(observation)
    check(not decodes, "An emitted decode did not reach accepted transcript state")
    return observations, response_to_acceptance


def read_verified_replay(trace, prepared):
    receipt_bytes = (prepared / "prepared.json").read_bytes()
    receipt = json.loads(receipt_bytes)
    files = receipt["filesSha256"]
    check(set(files) == {"local.f32", "remote.f32", "timed-fixtures.json", "replay-plan.json"}
          and receipt["upstreamChecksumReceiptSha256"] == CHECKSUMS_SHA256,
          "Unexpected prepared AMI receipt")
    for name, digest in files.items():
        check(sha256(prepared / name) == digest, f"Prepared input hash changed for {name}")
    fixtures = json.loads((prepared / "timed-fixtures.json").read_text())
    plan = json.loads((prepared / "replay-plan.json").read_text())
    check(plan == fixture_plan(), "Unexpected prepared AMI replay plan")
    for fixture in fixtures:
        check(fixture["sourceStart"] == CUT_START and fixture["duration"] == CUT_END - CUT_START + PADDING_SECONDS
              and all(CUT_START < word["end"] <= CUT_END for word in fixture["words"]),
              "Prepared plan includes reference words outside the scored audio cut")
    trace_bytes = trace.read_bytes()
    rows = [json.loads(line) for line in trace_bytes.decode("utf-8").splitlines() if line.strip()]
    clock = next((row for row in rows if row["event"] == "clock"), {})
    check(clock.get("mode") == "macos_session_coreml_component"
          and clock.get("pcmSha256") == {source: files[filename] for source, (filename, _) in SOURCES.items()},
          "Native trace does not match the prepared AMI two-source PCM hashes")
    return rows, fixtures, plan, {
        "traceSha256": hashlib.sha256(trace_bytes).hexdigest(),
        "preparedReceiptSha256": hashlib.sha256(receipt_bytes).hexdigest(),
    }


def score(trace, prepared, output):
    rows, fixtures, plan, digests = read_verified_replay(trace, prepared)
    observations, response_wait = derive_observations(rows)
    report = measure(observations, fixtures, expected_replays=plan, require_input_clock=True)
    check({item["source"]: item["referenceWords"] for item in report["perFixture"]}
          == {source: count for source, (_, count) in SOURCES.items()}, "Timed reference denominator changed")
    report.update({
        "scope": "Private headless paired AMI benchmark through the native product transcript path",
        "method": report["method"] + " Hypothesis timestamps are the coordinator's actual revision acceptance.",
        "notMeasured": "Physical audio capture, GPUI/compositor visibility, and question-answer latency.",
        **digests,
        "workerResponseToAcceptedRevision": {
            source: {
                "acceptedRevisions": len(response_wait[source]),
                "p50Seconds": percentile(response_wait[source], .5),
                "p95Seconds": percentile(response_wait[source], .95),
            } for source in SOURCES
        },
    })
    output.mkdir(mode=0o700)
    with (output / "accepted-observations.jsonl").open("x", encoding="utf-8") as stream:
        for row in observations:
            stream.write(json.dumps(row, ensure_ascii=False) + "\n")
    write_json(output / "report.json", report)


def remote_timing(rows, fixtures, plan):
    source = "systemAudio"
    remote_fixture = fixture_id(source)
    clock = observed_input_clocks(rows, enforce_pace=True)[(source, remote_fixture)]
    decode_boundaries = sorted({
        round(row["representedEndSeconds"] * FRAME_RATE) for row in rows
        if row["event"] == "decode" and row["source"] == source
    })
    observations, _ = derive_observations(rows)
    matches = {}
    single_token = {}

    def matched(lane, _, index, end, word_time, row):
        if lane != source:
            return
        word_frame = max(1, math.ceil(end * FRAME_RATE - EPSILON))
        represented_frame = round(row["fixtureEnd"] * FRAME_RATE)
        first = bisect_left(decode_boundaries, word_frame)
        check(first < len(decode_boundaries) and decode_boundaries[first] <= represented_frame,
              "No represented decode boundary before the first matched revision")
        first_time = clock[decode_boundaries[first]]
        represented = clock[represented_frame]
        accepted = row["wallElapsed"]
        stages = {
            "wordToAcceptedRevision": accepted - word_time,
            "wordToFirstRepresentedBoundary": first_time - word_time,
            "firstToMatchingRepresentedBoundary": represented - first_time,
            "wordToMatchingRepresentedBoundary": represented - word_time,
            "matchingRepresentedBoundaryToAcceptedRevision": accepted - represented,
        }
        if row["kind"] == "revision":
            submitted = row["submittedWallElapsed"]
            returned = row["returnedWallElapsed"]
            stages.update({
                "matchingRepresentedBoundaryToDecodeSubmit": submitted - represented,
                "decodeSubmitToObservedWorkerResponse": returned - submitted,
                "reportedNativeProcessing": row["nativeProcessingMilliseconds"] / 1000,
                "observedWorkerResponseToAcceptedRevision": accepted - returned,
            })
        matches[index] = (stages, row.get("final") is True)

    def matched_single_token(lane, _fixture, index, _end, word_time, row):
        if lane == source:
            single_token[index] = row["wallElapsed"] - word_time

    report = measure(observations, fixtures, expected_replays=plan, require_input_clock=True,
                     observe_first_match=matched)
    check({item["source"]: item["referenceWords"] for item in report["perFixture"]}
          == {lane: count for lane, (_, count) in SOURCES.items()}, "Timed reference denominator changed")
    remote = next(item for item in report["perFixture"] if item["source"] == source)
    check(matches and len(matches) == remote["firstMatchedWords"], "Remote first-match cohort changed")
    measure(observations, fixtures, expected_replays=plan, require_input_clock=True,
            minimum_block=1, observe_first_match=matched_single_token)
    for index, (stages, _) in matches.items():
        check(index in single_token, "The one-token analysis lost a two-token match")
        stages["oneTokenWordToAcceptedRevision"] = single_token[index]

    accepted = [stages["wordToAcceptedRevision"] for stages, _ in matches.values()]
    cutoff = percentile(accepted, .95)
    check(cutoff == remote["firstCorrectWordLatencyP95Seconds"], "Remote latency percentile changed")
    tail = [(stages, final) for stages, final in matches.values()
            if stages["wordToAcceptedRevision"] >= cutoff]
    stage_samples = defaultdict(list)
    for stages, _ in matches.values():
        for stage, value in stages.items():
            stage_samples[stage].append(value)
    total_tail_delay = sum(stages["wordToAcceptedRevision"] for stages, _ in tail)
    return {
        "source": source,
        "referenceWords": remote["referenceWords"],
        "matchedWords": remote["firstMatchedWords"],
        "matchingFinalRevisions": sum(final for _, final in matches.values()),
        "stageTimings": {
            stage: {"samples": len(values), "p50Seconds": percentile(values, .5),
                    "p95Seconds": percentile(values, .95)} for stage, values in stage_samples.items()
        },
        "oneTokenEarlierMatches": sum(single_token[index] < stages["wordToAcceptedRevision"]
                                      for index, (stages, _) in matches.items()),
        "p95Tail": {
            "minimumWordToAcceptedRevisionSeconds": cutoff,
            "words": len(tail),
            "matchingFinalRevisions": sum(final for _, final in tail),
            "wordToMatchingRepresentedBoundaryShare": (
                sum(stages["wordToMatchingRepresentedBoundary"] for stages, _ in tail) / total_tail_delay
                if total_tail_delay > 0 else None
            ),
            "additionalAudioAfterFirstRepresentedBoundaryShare": (
                sum(stages["firstToMatchingRepresentedBoundary"] for stages, _ in tail) / total_tail_delay
                if total_tail_delay > 0 else None
            ),
        },
    }


def decompose(trace, prepared, source_receipt, output):
    rows, fixtures, plan, digests = read_verified_replay(trace, prepared)
    source_bytes = source_receipt.read_bytes()
    receipt = json.loads(source_bytes)
    check(receipt["schemaVersion"] == 1 and receipt["sha256"]["privateReplayTrace"] == digests["traceSha256"]
          and receipt["sha256"]["preparedReceipt"] == digests["preparedReceiptSha256"],
          "The source receipt does not identify this trace and prepared corpus")
    source = {key: receipt[key] for key in ("sourceRevision", "sourceTree", "modelRevision")}
    check(all(isinstance(value, str) and re.fullmatch(r"[0-9a-f]{40}", value) for value in source.values()),
          "Missing native source or model revision")
    result = {
        "schemaVersion": 1,
        "method": "ami_product_accepted_word_timing",
        **source,
        **digests,
        "sourceReceiptSha256": hashlib.sha256(source_bytes).hexdigest(),
        "clock": "paced_monotonic_elapsed_seconds",
        "measuredThrough": "coordinator_accepted_revision",
        "visibleObservations": 0,
        "firstBoundary": "Earliest observed remote decode boundary on or after the word's input frame.",
        "remote": remote_timing(rows, fixtures, plan),
    }
    payload = json.dumps(result, indent=2, allow_nan=False) + "\n"
    with output.open("x", encoding="utf-8") as stream:
        stream.write(payload)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    for name, arguments in (("prepare", ("cache",)), ("prepare-short-quality", ("cache",)),
                            ("score", ("trace", "prepared")),
                            ("decompose", ("trace", "prepared", "source-receipt")),
                            ("prepare-hosted-soak", ("cache",))):
        command = commands.add_parser(name)
        for argument in (*arguments, "output"):
            command.add_argument(f"--{argument}", required=True, type=Path)
        if name in ("prepare", "prepare-short-quality"):
            command.add_argument("--checksums", type=Path,
                                 default=Path(__file__).with_name("product-ami-heldout.sha256"))
        if name == "prepare-short-quality":
            command.add_argument("--from-original-ami", action="store_true")
    args = parser.parse_args()
    try:
        if args.command == "prepare":
            prepare(args.cache, args.checksums, args.output)
        elif args.command == "prepare-short-quality":
            prepare_short_quality(args.cache, args.checksums, args.output, args.from_original_ami)
        elif args.command == "prepare-hosted-soak":
            prepare_hosted_soak(args.cache, args.output)
        elif args.command == "decompose":
            decompose(args.trace, args.prepared, args.source_receipt, args.output)
        else:
            score(args.trace, args.prepared, args.output)
    except (OSError, ValueError, KeyError, TypeError, wave.Error, EOFError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    main()
