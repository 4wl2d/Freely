#!/usr/bin/env python3
"""Measure answer latency across provider, GPUI paint, and compositor evidence."""
import argparse
from collections import Counter, defaultdict
import hashlib
import json
import math
from pathlib import Path
import re

from analyze import percentile
from automatic_help import by_id, read_replays, seconds


CLOCKS = {"macos": "macos_uptime_raw", "windows": "windows_qpc"}
ANSWER_EVENTS = {
    "llm.provider_request_admitted": "providerAdmitted",
    "llm.provider_first_text": "providerFirstText",
    "llm.first_text_published": "answerPublished",
}
STAGES = (*ANSWER_EVENTS.values(), "gpuiFirstPaint", "gpuiCompletedPaint",
          "firstVisible", "completedVisible")
OUTCOMES = {"completed", "empty", "failed", "cancelled", "notVisible"}


def digest(value):
    if not isinstance(value, str) or not re.fullmatch(r"[0-9a-f]{64}", value):
        raise ValueError("Expected a lowercase SHA-256 digest")
    return value


def timestamp(value, name):
    if type(value) is not int or not 0 <= value < 2**64:
        raise ValueError(f"Invalid host clock timestamp for {name}")
    return value


def verify_artifact(directory, reference, *, load=False):
    if not isinstance(reference, dict) or not isinstance(reference.get("path"), str):
        raise ValueError("Each evidence file needs a path and SHA-256")
    path = directory / reference["path"]
    with path.open("rb") as stream:
        if not stream.read(1):
            raise ValueError(f"Empty evidence file {path.name}")
        stream.seek(0)
        data = stream.read() if load else None
        actual = (hashlib.sha256(data) if load else hashlib.file_digest(stream, "sha256")).hexdigest()
    if actual != digest(reference.get("sha256")):
        raise ValueError(f"Evidence SHA-256 mismatch for {path.name}")
    return data


def compositor_frame_times(recording, clock):
    if (not isinstance(recording, dict) or recording.get("schemaVersion") != 1
            or recording.get("method") != "composed_desktop"
            or clock not in CLOCKS.values() or recording.get("clock") != clock):
        raise ValueError("The reviewed frames need a composed desktop index on the same host clock")
    frames = recording.get("frames")
    if not isinstance(frames, list) or not frames or any(not isinstance(frame, dict) for frame in frames):
        raise ValueError("Missing compositor frame index")
    dates = [timestamp(frame.get("displayHostNs"), "compositor frame") for frame in frames]
    if dates != sorted(dates):
        raise ValueError("Reversed compositor display time")
    return dates


def compositor_times(recording, review):
    dates = compositor_frame_times(recording, review.get("clock"))
    question_end = timestamp(review.get("questionEndHostNs"), "question end")
    outcome = review.get("outcome")
    if outcome not in OUTCOMES:
        raise ValueError("Invalid answer outcome")
    observed = {}
    for index_key, time_key in (
        ("firstVisibleFrameIndex", "firstVisibleHostNs"),
        ("completedVisibleFrameIndex", "completedVisibleHostNs"),
    ):
        index = review.get(index_key)
        if index is None:
            continue
        if type(index) is not int or not 0 <= index < len(dates) or dates[index] < question_end:
            raise ValueError("The reviewed frame must be inside the recording after the question")
        observed[time_key] = dates[index]
    if observed and outcome in ("empty", "notVisible"):
        raise ValueError("A replay without visible output cannot select a visible frame")
    if "completedVisibleHostNs" in observed and (
        outcome != "completed" or "firstVisibleHostNs" not in observed
        or review["completedVisibleFrameIndex"] < review["firstVisibleFrameIndex"]
    ):
        raise ValueError("The completed visible frame must follow the first visible frame")
    return observed


def capture_clock_anchor(trace, clock):
    anchor = trace.get("captureClockAnchor")
    if trace.get("traceComplete") is not True or not isinstance(anchor, dict):
        return None
    if anchor.get("clock") != clock:
        raise ValueError("Capture clock does not match the measurement host")
    before = timestamp(anchor.get("hostBeforeNs"), "capture anchor start")
    after = timestamp(anchor.get("hostAfterNs"), "capture anchor end")
    captured = seconds(anchor.get("captureClockSeconds"), "capture clock anchor")
    if after < before:
        raise ValueError("Reversed capture clock anchor")
    start, stop = trace.get("sessionStart"), trace.get("sessionStop")
    if not isinstance(start, dict) or not isinstance(stop, dict):
        raise ValueError("Complete session traces require session boundaries")
    started = seconds(start.get("captureClockSeconds"), "session start")
    stopped = seconds(stop.get("captureClockSeconds"), "session stop")
    if stopped < started:
        raise ValueError("Reversed session boundaries")
    return (before + after) // 2, captured, started, stopped, after - before


def read_trace_stages(trace, generation, clock):
    anchor = capture_clock_anchor(trace, clock)
    if anchor is None:
        return {}, None
    origin, captured, started, stopped, width = anchor
    stages = {}
    events = trace.get("answerTiming")
    if not isinstance(events, list) or any(not isinstance(event, dict) for event in events):
        raise ValueError("Expected retained answer timing events")
    for event in events:
        if event.get("generationId") != generation:
            continue
        name = ANSWER_EVENTS.get(event.get("event"))
        if name is None or name in stages:
            raise ValueError("Invalid or duplicate answer timing event")
        time = seconds(event.get("captureClockSeconds"), name, stopped)
        if time < started:
            raise ValueError("Answer timing precedes its session")
        elapsed = time - captured
        stages[name] = timestamp(origin + round(elapsed * 1_000_000_000), name)
    ordered = [stages[name] for name in ANSWER_EVENTS.values() if name in stages]
    if ordered != sorted(ordered):
        raise ValueError("Reversed provider or publication timing")
    return stages, width


def read_paint_stages(data, generation, clock):
    stages = {}
    for line in data.splitlines():
        row = json.loads(line)
        if not isinstance(row, dict):
            raise ValueError("Invalid GPUI scene record")
        if row.get("event") == "trace_incomplete":
            return {}
        if row.get("event") != "scene_painted" or row.get("clock") != clock:
            raise ValueError("Invalid GPUI scene trace")
        if row.get("surface") != "answer" or row.get("generation_id") != generation:
            continue
        if type(row.get("completed")) is not bool:
            raise ValueError("Missing GPUI completion state")
        name = "gpuiCompletedPaint" if row["completed"] else "gpuiFirstPaint"
        if name in stages:
            raise ValueError("Duplicate GPUI answer paint")
        stages[name] = timestamp(row.get("timestamp_ns"), name)
    if ("gpuiCompletedPaint" in stages
            and stages.get("gpuiFirstPaint", math.inf) > stages["gpuiCompletedPaint"]):
        raise ValueError("Reversed GPUI answer paint")
    return stages


def measure_replay(observation, directory, clock, profile, seen):
    trace = json.loads(verify_artifact(directory, observation["session"], load=True))
    visible = json.loads(verify_artifact(directory, observation["visibility"], load=True))
    scene = verify_artifact(directory, observation["scene"], load=True)
    if (not isinstance(trace, dict) or not isinstance(visible, dict)
            or trace.get("schemaVersion") != 1 or visible.get("schemaVersion") != 1):
        raise ValueError("Unsupported session or visibility evidence schema")
    if visible.get("method") != "composed_desktop" or visible.get("clock") != clock:
        raise ValueError("Visible latency requires composed desktop evidence on the host clock")
    if visible.get("profile") != profile:
        raise ValueError("The measured provider and model profile differs from the plan")
    identity = (trace.get("sessionId"), visible.get("generationId"))
    if (not all(isinstance(item, str) and item for item in identity)
            or identity[0] != visible.get("sessionId") or identity in seen):
        raise ValueError("Missing, mismatched or duplicate session and generation")
    seen.add(identity)
    outcome = visible.get("outcome")
    if outcome not in OUTCOMES:
        raise ValueError("Invalid answer outcome")
    index = visible.get("compositorIndex")
    if index is not None:
        recording = json.loads(verify_artifact(directory, index, load=True))
        indexed = compositor_times(recording, visible)
        if (digest(recording.get("capture", {}).get("sha256")) != digest(visible["capture"]["sha256"])
                or any(visible.get(key) != indexed.get(key)
                       for key in ("firstVisibleHostNs", "completedVisibleHostNs"))):
            raise ValueError("The visibility record does not match its compositor index")
    question_end = timestamp(visible.get("questionEndHostNs"), "question end")
    tokens = visible.get("outputTokens")
    if tokens is not None and (type(tokens) is not int or tokens <= 0):
        raise ValueError("Invalid output token count")
    stages, anchor_ns = read_trace_stages(trace, identity[1], clock)
    provider_recorded = all(name in stages for name in ANSWER_EVENTS.values())
    stages.update(read_paint_stages(scene, identity[1], clock))
    for name, key, paint in (
        ("firstVisible", "firstVisibleHostNs", "gpuiFirstPaint"),
        ("completedVisible", "completedVisibleHostNs", "gpuiCompletedPaint"),
    ):
        if visible.get(key) is None:
            continue
        if outcome in ("empty", "notVisible"):
            raise ValueError("A replay without visible output cannot report a visible timestamp")
        observed = timestamp(visible[key], name)
        if observed < question_end or (paint in stages and observed < stages[paint]):
            raise ValueError("Visible answer precedes the question end or its GPUI paint")
        if paint in stages and provider_recorded:
            stages[name] = observed
    if "completedVisible" in stages and (
        outcome != "completed" or "firstVisible" not in stages
        or stages["completedVisible"] < stages["firstVisible"]
    ):
        raise ValueError("Invalid completed visible answer")
    verify_artifact(directory, visible["capture"])
    return {
        "outcome": outcome,
        "sessionId": identity[0],
        "generationId": identity[1],
        "anchorWidthNs": anchor_ns,
        "outputTokens": tokens,
        "captureSha256": visible["capture"]["sha256"],
        "compositorIndexSha256": index["sha256"] if index is not None else None,
        "evidenceSha256": {key: observation[key]["sha256"] for key in ("session", "scene", "visibility")},
        "latenciesSeconds": {name: (stamp - question_end) / 1e9 for name, stamp in stages.items()},
    }


def statistics(samples, planned):
    ordered = sorted(samples)
    planned_rank = math.ceil(0.95 * planned)
    return {
        "observed": len(ordered),
        "p50Seconds": percentile(ordered, 0.5),
        "p95Seconds": percentile(ordered, 0.95),
        "plannedP95Seconds": ordered[planned_rank - 1] if len(ordered) >= planned_rank else None,
    }


def measure(plan, observations, directory):
    expected = read_replays(plan, "answer replay plan")
    observed = read_replays(observations, "answer observations")
    if not expected or set(observed).difference(expected):
        raise ValueError("Answer observations must belong to a nonempty frozen plan")
    host = observations.get("host")
    if not isinstance(host, dict) or host.get("platform") not in CLOCKS or not all(
        isinstance(host.get(field), str) and host[field]
        for field in ("architecture", "osVersion", "cpu")
    ) or type(host.get("memoryBytes")) is not int or host["memoryBytes"] <= 0:
        raise ValueError("Expected the measurement host platform, architecture, OS, CPU and RAM")
    clock = CLOCKS[host["platform"]]
    reference = plan.get("fastProfile")
    if not isinstance(reference, str) or not reference:
        raise ValueError("The replay plan must declare its reference fast profile")
    grouped = defaultdict(list)
    seen = set()
    for key, planned in expected.items():
        profile = planned.get("profile")
        if not isinstance(profile, str) or not profile:
            raise ValueError("Each replay must identify its provider and model profile")
        result = measure_replay(observed[key], directory, clock, profile, seen) if key in observed else {
            "outcome": "missing",
            "latenciesSeconds": {},
        }
        grouped[profile].append({"id": key, **result})

    profiles = {}
    for profile, replays in grouped.items():
        stages = {}
        for name in STAGES:
            samples = [
                replay["latenciesSeconds"][name] for replay in replays
                if name in replay["latenciesSeconds"]
                and (name != "completedVisible" or profile != reference
                     or (replay.get("outputTokens") or math.inf) <= 64)
            ]
            stages[name] = statistics(samples, len(replays))
        profiles[profile] = {
            "planned": len(replays),
            "outcomes": dict(Counter(replay["outcome"] for replay in replays)),
            "stages": stages,
            "replays": replays,
        }
    if reference not in profiles:
        raise ValueError("The reference fast profile has no frozen replays")
    fast = profiles[reference]["stages"]
    gates = {
        name: fast[name]["plannedP95Seconds"] is not None
        and fast[name]["plannedP95Seconds"] <= limit
        for name, limit in (("firstVisible", 3), ("completedVisible", 8))
    }
    return {
        "candidateSha256": digest(observations.get("candidateSha256")),
        "host": host,
        "fastProfile": reference,
        "profiles": profiles,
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
