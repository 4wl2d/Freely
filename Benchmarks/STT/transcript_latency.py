#!/usr/bin/env python3
"""Score reviewed, actually visible transcript revisions against timed speech fixtures."""
import argparse
from collections import Counter
import hashlib
import json
from pathlib import Path

from aligned_latency import aligned_matches
from answer_latency import CLOCKS, capture_clock_anchor, compositor_frame_times, digest, statistics, timestamp, verify_artifact
from automatic_help import LANGUAGES, read_replays, seconds
from text_metrics import UNICODE_WORD_PROFILE, words


SOURCES = {"localUser", "systemAudio"}
OUTCOMES = {"reviewed", "failed", "cancelled", "empty", "notVisible"}
WORD_LIMIT_SECONDS = 0.9
FINAL_LIMIT_SECONDS = 1.2
NS = 1_000_000_000


def reference_words(replay):
    if replay.get("source") not in SOURCES:
        raise ValueError("Each planned replay must identify its audio source")
    digest(replay.get("fixtureSha256"))
    references = replay.get("words")
    if not isinstance(references, list) or not references:
        raise ValueError("Each planned replay needs a nonempty timed transcript")
    tokens = []
    previous = 0
    for reference in references:
        if not isinstance(reference, dict) or not isinstance(reference.get("text"), str):
            raise ValueError("Invalid reference word")
        end = seconds(reference.get("endSeconds"), "reference word end")
        tokenized = words(reference["text"], word_profile=UNICODE_WORD_PROFILE)
        if end <= 0 or end < previous or not tokenized:
            raise ValueError("Reference words require text and ordered positive end times")
        tokens.extend((token, end) for token in tokenized)
        previous = end
    return tokens


def revision_key(segment, revision, final):
    if (not isinstance(segment, str) or not segment
            or type(revision) is not int or revision < 0 or type(final) is not bool):
        raise ValueError("Invalid transcript segment, revision or final state")
    return segment, revision, final


def scene_paints(data, clock):
    paints = {}
    for line in data.splitlines():
        record = json.loads(line)
        if not isinstance(record, dict):
            raise ValueError("Invalid GPUI scene record")
        if record.get("event") == "trace_incomplete":
            return None
        if record.get("event") != "scene_painted" or record.get("clock") != clock:
            raise ValueError("Invalid GPUI scene trace or clock")
        if record.get("surface") == "transcript":
            key = revision_key(record.get("segment_id"), record.get("revision"), record.get("final_text"))
            if key in paints:
                raise ValueError("Duplicate GPUI transcript paint")
            paints[key] = timestamp(record.get("timestamp_ns"), "GPUI transcript paint")
    return paints


def transcript_events(trace, anchor):
    origin, captured, started, stopped, _ = anchor
    events = {}
    for event in trace["transcriptTiming"]:
        if not isinstance(event, dict) or event.get("source") not in SOURCES:
            raise ValueError("Invalid transcript timing event")
        kind = event.get("event")
        if kind not in ("transcript.partial", "transcript.final"):
            raise ValueError("Invalid transcript timing event type")
        key = revision_key(event.get("segmentId"), event.get("revision"), kind == "transcript.final")
        if key in events:
            raise ValueError("Duplicate transcript timing event")
        acceptance = seconds(event.get("captureClockSeconds"), "transcript acceptance", stopped)
        audio_end = started + seconds(event.get("audioEndSessionSeconds"), "segment audio end")
        if acceptance < started:
            raise ValueError("Transcript timing precedes the session")
        admitted = timestamp(origin + round((acceptance - captured) * NS), "transcript acceptance")
        end = timestamp(origin + round((audio_end - captured) * NS), "segment audio end")
        events[key] = (event["source"], admitted, end)
    return events


def verify_media(directory, artifact, verified):
    if not isinstance(artifact, dict) or not isinstance(artifact.get("path"), str):
        raise ValueError("Each media file needs a path and SHA-256")
    key = ((directory / artifact["path"]).resolve(), digest(artifact.get("sha256")))
    if key not in verified:
        verify_artifact(directory, artifact)
        verified.add(key)


def read_review(observation, planned, reference, directory, clock, seen, verified):
    if observation.get("source") != planned["source"] or observation.get("clock") != clock:
        raise ValueError("The observed source and clock must match the replay")
    playback = observation.get("fixture")
    if not isinstance(playback, dict) or digest(playback.get("sha256")) != planned["fixtureSha256"]:
        raise ValueError("The playback fixture differs from the frozen plan")
    verify_media(directory, playback, verified)

    trace = json.loads(verify_artifact(directory, observation["session"], load=True))
    index = observation["compositorIndex"]
    recording = json.loads(verify_artifact(directory, index, load=True))
    frames = compositor_frame_times(recording, clock)
    capture = recording.get("capture")
    capture_directory = (directory / index["path"]).resolve().parent
    verify_media(capture_directory, capture, verified)
    paints = scene_paints(verify_artifact(directory, observation["scene"], load=True), clock)
    if (not isinstance(trace, dict) or trace.get("schemaVersion") != 1
            or not isinstance(observation.get("sessionId"), str) or not observation["sessionId"]
            or trace.get("sessionId") != observation["sessionId"]):
        raise ValueError("The review must identify the exact recorded session")
    start = timestamp(observation.get("fixtureStartHostNs"), "fixture start")
    utterance_end = timestamp(observation.get("utteranceEndHostNs"), "independent utterance end")
    end_times = [start + round(end * NS) for _, end in reference]
    if utterance_end <= start or end_times[-1] > utterance_end:
        raise ValueError("The independently measured utterance does not cover the planned words")
    revisions = observation.get("revisions")
    if not isinstance(revisions, list):
        raise ValueError("Each replay review needs a list of observed revisions")
    anchor = capture_clock_anchor(trace, clock)
    if anchor is None or not isinstance(trace.get("transcriptTiming"), list) or paints is None:
        return {"outcome": "incompleteEvidence"}, [], None
    events = transcript_events(trace, anchor)
    origin, captured, session_start, session_stop, width = anchor
    uncertainty = (width + 1) // 2
    lower = origin + round((session_start - captured) * NS) - uncertainty
    upper = origin + round((session_stop - captured) * NS) + uncertainty
    if not lower <= start < utterance_end <= upper:
        raise ValueError("The playback must lie inside the retained session")

    reference_tokens = [token for token, _ in reference]
    first = {}
    final = None
    empty = unproven = proved = 0
    for review in revisions:
        if not isinstance(review, dict) or not isinstance(review.get("text"), str):
            raise ValueError("Each reviewed revision needs the text visible in its frame")
        key = revision_key(review.get("segmentId"), review.get("revision"), review.get("final"))
        identity = (observation["sessionId"], *key)
        if identity in seen:
            raise ValueError("A transcript revision may be reviewed once in the frozen plan")
        seen.add(identity)
        position = review.get("frameIndex")
        if type(position) is not int or not 0 <= position < len(frames):
            raise ValueError("A reviewed frame must be inside the compositor recording")
        displayed = frames[position]
        if not start <= displayed <= upper:
            raise ValueError("A reviewed frame is outside the fixture session")
        event = events.get(key)
        paint = paints.get(key)
        if event is None or paint is None:
            unproven += 1
            continue
        source, accepted, audio_end = event
        if source != planned["source"]:
            raise ValueError("The reviewed segment came from the wrong audio source")
        if displayed < paint or paint + uncertainty < accepted:
            raise ValueError("A reviewed frame precedes its GPUI paint or transcript acceptance")
        hypothesis = words(review["text"], word_profile=UNICODE_WORD_PROFILE)
        if not hypothesis:
            empty += 1
            continue
        proved += 1
        available = sum(end <= min(displayed, audio_end + uncertainty) for end in end_times)
        for match in aligned_matches(reference_tokens[:available], hypothesis):
            delay = (displayed - end_times[match]) / NS
            first[match] = min(first.get(match, delay), delay)
        if key[2] and displayed >= utterance_end and audio_end + uncertainty >= end_times[-1]:
            delay = (displayed - utterance_end) / NS
            final = delay if final is None else min(final, delay)
    return {
        "outcome": "reviewed",
        "provedRevisions": proved,
        "emptyRevisions": empty,
        "unprovenRevisions": unproven,
        "anchorWidthNs": width,
        "captureSha256": capture["sha256"],
        "evidenceSha256": {key: observation[key]["sha256"] for key in ("fixture", "session", "scene", "compositorIndex")},
    }, list(first.values()), final


def measure(plan, observations, directory):
    expected = read_replays(plan, "frozen transcript replays")
    observed = read_replays(observations, "transcript observations")
    if not expected or set(observed).difference(expected):
        raise ValueError("Transcript observations must belong to the nonempty frozen plan")
    profile = plan.get("profile")
    language = plan.get("language")
    if not isinstance(profile, str) or not profile or profile != observations.get("profile") or language not in LANGUAGES:
        raise ValueError("The plan needs the observed speech profile and a declared EN, RU or mixed cohort")
    host = observations.get("host")
    if not isinstance(host, dict) or host.get("platform") not in CLOCKS or not all(
        isinstance(host.get(field), str) and host[field]
        for field in ("architecture", "osVersion", "cpu")
    ) or type(host.get("memoryBytes")) is not int or host["memoryBytes"] <= 0:
        raise ValueError("Expected the measurement host platform, architecture, OS, CPU and RAM")

    first, finals, replays = [], [], []
    reference_count = 0
    seen, verified = set(), set()
    for replay_id, replay in expected.items():
        reference = reference_words(replay)
        reference_count += len(reference)
        observation = observed.get(replay_id)
        status = observation.get("outcome") if observation is not None else "missing"
        if observation is not None and status not in OUTCOMES:
            raise ValueError("Invalid transcript replay outcome")
        result, latencies, final = read_review(
            observation, replay, reference, directory, CLOCKS[host["platform"]], seen, verified,
        ) if status == "reviewed" else ({"outcome": status}, [], None)
        first.extend(latencies)
        if final is not None:
            finals.append(final)
        replays.append({
            "id": replay_id,
            "source": replay["source"],
            "referenceWords": len(reference),
            "matchedWords": len(latencies),
            "finalVisibleSeconds": final,
            **result,
        })
    word_timing = statistics(first, reference_count)
    final_timing = statistics(finals, len(expected))
    gates = {
        key: samples["plannedP95Seconds"] is not None and samples["plannedP95Seconds"] <= limit
        for key, samples, limit in (
            ("firstCorrectVisibleWord", word_timing, WORD_LIMIT_SECONDS),
            ("utteranceEndToVisibleFinal", final_timing, FINAL_LIMIT_SECONDS),
        )
    }
    return {
        "candidateSha256": digest(observations.get("candidateSha256")),
        "host": host,
        "language": language,
        "profile": profile,
        "referenceWords": reference_count,
        "matchedWords": len(first),
        "wordCoverage": len(first) / reference_count,
        "observedFinals": len(finals),
        "plannedReplays": len(expected),
        "outcomes": dict(Counter(replay["outcome"] for replay in replays)),
        "emptyRevisions": sum(replay.get("emptyRevisions", 0) for replay in replays),
        "unprovenRevisions": sum(replay.get("unprovenRevisions", 0) for replay in replays),
        "firstCorrectVisibleWord": word_timing,
        "utteranceEndToVisibleFinal": final_timing,
        "replays": replays,
        "gates": gates,
        "passed": all(gates.values()),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--plan", type=Path, required=True)
    parser.add_argument("--observations", type=Path, required=True)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    try:
        plan = args.plan.read_bytes()
        observations = args.observations.read_bytes()
        report = measure(json.loads(plan), json.loads(observations), args.observations.resolve().parent)
        report["planSha256"] = hashlib.sha256(plan).hexdigest()
        report["observationsSha256"] = hashlib.sha256(observations).hexdigest()
        if args.output is not None:
            with args.output.open("x", encoding="utf-8") as stream:
                json.dump(report, stream, ensure_ascii=False, indent=2)
                stream.write("\n")
    except (OSError, ValueError, KeyError, TypeError) as error:
        parser.error(str(error))
    if args.output is None:
        print(json.dumps(report, ensure_ascii=False, indent=2))
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
