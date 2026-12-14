#!/usr/bin/env python3
"""Recompute the four-hour headless replay gates from a finished report and memory trace."""
import argparse
import hashlib
import json
import math
from itertools import pairwise
from pathlib import Path
from statistics import median

SAMPLE_SECONDS = 5
WARMUP_SECONDS = 30
WINDOW_SECONDS = 60
COMPARISON_SECONDS = 4 * 60 * 60
DURATION_SECONDS = WARMUP_SECONDS + COMPARISON_SECONDS + WINDOW_SECONDS
FRAMES_PER_SOURCE = DURATION_SECONDS * 50
LIMIT_PERCENT = 5
SOURCE_QUEUE_CAP_SECONDS = 2


def positive_integer(value, name):
    if type(value) is not int or value <= 0:
        raise ValueError(f"{name} must be a positive integer")
    return value


def finite_number(value, name):
    if type(value) not in (int, float) or not math.isfinite(value):
        raise ValueError(f"{name} must be finite")
    return value


def finalized_in_tail(source):
    final_end = source["transcript_coverage"]["last_final_end_seconds"]
    return final_end is not None and finite_number(final_end, "tail final") >= DURATION_SECONDS - WINDOW_SECONDS


def measure(report, rows):
    if report.get("phase") != "phase2-headless-soak":
        raise ValueError("Expected the headless speech replay report")
    growth = report["release_memory_growth"]
    schedule = {
        "warmup_seconds": WARMUP_SECONDS,
        "window_seconds": WINDOW_SECONDS,
        "comparison_offset_seconds": COMPARISON_SECONDS,
        "sample_interval_seconds": SAMPLE_SECONDS,
        "limit_percent_exclusive": LIMIT_PERCENT,
    }
    if not isinstance(growth, dict) or any(growth.get(key) != value for key, value in schedule.items()):
        raise ValueError("The report does not use the release memory comparison schedule")
    if report.get("duration_seconds") != DURATION_SECONDS or report.get("expected_frames_per_source") != FRAMES_PER_SOURCE:
        raise ValueError("The report does not describe the complete paced release replay")

    ticks = list(range(0, DURATION_SECONDS, SAMPLE_SECONDS))
    if [row.get("audio_seconds") for row in rows] != ticks:
        raise ValueError("The memory trace is missing samples or does not preserve their order")
    host_pids = {positive_integer(row.get("host_pid"), "host PID") for row in rows}
    worker_pids = {positive_integer(row.get("worker_pid"), "worker PID") for row in rows}
    wall = [finite_number(row.get("wall_seconds"), "sample wall time") for row in rows]
    elapsed = finite_number(report.get("actual_wall_seconds"), "report wall time")
    pacing_deviation = max(abs(actual - expected) for actual, expected in zip(wall, ticks))
    paced = (wall[0] >= 0 and all(current > prior for prior, current in pairwise(wall))
             and pacing_deviation < SAMPLE_SECONDS
             and elapsed >= max(wall[-1], DURATION_SECONDS))

    first, last = [], []
    for row, tick in zip(rows, ticks):
        rss = (positive_integer(row["host"]["resident_bytes"], "host RSS")
               + positive_integer(row["worker"]["rss_bytes"], "worker RSS"))
        if WARMUP_SECONDS <= tick < WARMUP_SECONDS + WINDOW_SECONDS:
            first.append(rss)
        if WARMUP_SECONDS + COMPARISON_SECONDS <= tick < DURATION_SECONDS:
            last.append(rss)
    start, end = median(first), median(last)
    percent = (end / start - 1) * 100
    same_processes = (len(host_pids) == len(worker_pids) == 1 and host_pids.isdisjoint(worker_pids)
                      and report.get("observed_worker_pids") == sorted(worker_pids))
    summary_agrees = (
        growth.get("complete_same_worker") is same_processes
        and growth.get("start_median_rss_bytes") == start
        and growth.get("end_median_rss_bytes") == end
        and math.isclose(finite_number(growth.get("growth_percent"), "reported growth"),
                         percent, rel_tol=1e-9, abs_tol=1e-9)
    )

    sources = {name: report[name] for name in ("local_source", "remote_source")}
    queue_peaks = {
        name: finite_number(source.get("max_queued_seconds"), f"{name} queue time")
        for name, source in sources.items()
    }
    reported_gates = report["gate_checks"]
    teardown = finite_number(report.get("teardown_ms"), "teardown time")
    gates = {
        "real_time_playback": paced,
        "same_host_and_worker": same_processes,
        "memory_summary_agrees": summary_agrees,
        "growth_lt_5_percent": end * 100 < start * (100 + LIMIT_PERCENT),
        "both_sources_complete_without_loss": report.get("gap_events") == 0 and all(
            source.get("received_frames") == FRAMES_PER_SOURCE and source.get("dropped_seconds") == 0
            for source in sources.values()
        ),
        "both_sources_finalized_in_tail": all(finalized_in_tail(source) for source in sources.values()),
        "both_source_queues_within_replay_caps": all(
            0 <= peak <= SOURCE_QUEUE_CAP_SECONDS for peak in queue_peaks.values()
        ),
        "queues_drained_in_report": reported_gates.get("queue_drained") is True,
        "worker_reaped_in_report": reported_gates.get("worker_reaped") is True,
        "teardown_le_2000_ms": 0 <= teardown <= 2000,
    }
    return {
        "scope": "paced headless fixture replay",
        "passed": all(gates.values()),
        "reportedFixturePassed": report.get("passed") is True,
        "checks": gates,
        "samples": len(rows),
        "hostPids": sorted(host_pids),
        "workerPids": sorted(worker_pids),
        "startMedianRssBytes": start,
        "endMedianRssBytes": end,
        "growthPercent": percent,
        "teardownMs": teardown,
        "actualWallSeconds": elapsed,
        "maximumObservedPacingDeviationSeconds": pacing_deviation,
        "receivedFrames": {name: source["received_frames"] for name, source in sources.items()},
        "maxQueuedSeconds": queue_peaks,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", type=Path, required=True)
    parser.add_argument("--trace", type=Path, required=True)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    try:
        report_bytes = args.report.read_bytes()
        trace_bytes = args.trace.read_bytes()
        result = measure(json.loads(report_bytes), [json.loads(line) for line in trace_bytes.splitlines()])
        result["reportSha256"] = hashlib.sha256(report_bytes).hexdigest()
        result["traceSha256"] = hashlib.sha256(trace_bytes).hexdigest()
        text = json.dumps(result, indent=2) + "\n"
        if args.output is None:
            print(text, end="")
        else:
            with args.output.open("x", encoding="utf-8") as stream:
                stream.write(text)
    except (OSError, ValueError, KeyError, TypeError, AttributeError) as error:
        parser.error(str(error))
    return 0 if result["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
