#!/usr/bin/env python3
"""Measure answer latency across provider, GPUI paint, and compositor evidence."""
import json
import math
from collections import Counter, defaultdict

from replay_evidence import (
    capture_clock_anchor,
    compositor_frame_times,
    digest,
    host_clock,
    read_replays,
    run_latency_cli,
    scene_record,
    seconds,
    statistics,
    timestamp,
    verify_artifact,
)

ANSWER_EVENTS = {
    "llm.provider_request_admitted": "providerAdmitted",
    "llm.provider_first_text": "providerFirstText",
    "llm.first_text_published": "answerPublished",
}
STAGES = (*ANSWER_EVENTS.values(), "gpuiFirstPaint", "gpuiCompletedPaint",
          "firstVisible", "completedVisible")
OUTCOMES = {"completed", "empty", "failed", "cancelled", "notVisible"}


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


def read_trace_stages(trace, generation, clock):
    anchor = capture_clock_anchor(trace, clock)
    if anchor is None:
        return {}, None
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
        time = seconds(event.get("captureClockSeconds"), name, anchor.stopped)
        if time < anchor.started:
            raise ValueError("Answer timing precedes its session")
        stages[name] = anchor.host_ns(time, name)
    ordered = [stages[name] for name in ANSWER_EVENTS.values() if name in stages]
    if ordered != sorted(ordered):
        raise ValueError("Reversed provider or publication timing")
    return stages, anchor


def read_paint_stages(data, generation, clock):
    stages = {}
    for line in data.splitlines():
        row = scene_record(line, clock)
        if row is None:
            return {}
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


def verify_visibility(directory, visible):
    """Accept an unobserved attempt, but bind every reported time to its reviewed frame."""
    index = visible.get("compositorIndex")
    times = ("firstVisibleHostNs", "completedVisibleHostNs")
    if index is None:
        if any(visible.get(key) is not None for key in times):
            raise ValueError("Visible answer timing requires a compositor index")
    else:
        recording = json.loads(verify_artifact(directory, index, load=True))
        indexed = compositor_times(recording, visible)
        capture = recording.get("capture")
        if (not isinstance(capture, dict)
                or digest(capture.get("sha256")) != digest(visible["capture"]["sha256"])
                or any(visible.get(key) != indexed.get(key) for key in times)):
            raise ValueError("The visibility record does not match its compositor index")
    verify_artifact(directory, visible["capture"])
    return index["sha256"] if index is not None else None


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
    index_digest = verify_visibility(directory, visible)
    question_end = timestamp(visible.get("questionEndHostNs"), "question end")
    tokens = visible.get("outputTokens")
    if tokens is not None and (type(tokens) is not int or tokens <= 0):
        raise ValueError("Invalid output token count")
    stages, anchor = read_trace_stages(trace, identity[1], clock)
    provider_recorded = all(name in stages for name in ANSWER_EVENTS.values())
    stages.update(read_paint_stages(scene, identity[1], clock))
    if (provider_recorded and "gpuiFirstPaint" in stages
            and stages["gpuiFirstPaint"] + anchor.uncertainty_ns < stages["answerPublished"]):
        raise ValueError("The GPUI paint precedes answer publication")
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
    return {
        "outcome": outcome,
        "sessionId": identity[0],
        "generationId": identity[1],
        "anchorWidthNs": anchor.width_ns if anchor is not None else None,
        "outputTokens": tokens,
        "captureSha256": visible["capture"]["sha256"],
        "compositorIndexSha256": index_digest,
        "evidenceSha256": {key: observation[key]["sha256"] for key in ("session", "scene", "visibility")},
        "latenciesSeconds": {name: (stamp - question_end) / 1e9 for name, stamp in stages.items()},
    }


def measure(plan, observations, directory):
    expected = read_replays(plan, "answer replay plan")
    observed = read_replays(observations, "answer observations")
    if not expected or set(observed).difference(expected):
        raise ValueError("Answer observations must belong to a nonempty frozen plan")
    host = observations.get("host")
    clock = host_clock(host)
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
    return run_latency_cli(__doc__, measure)


if __name__ == "__main__":
    raise SystemExit(main())
