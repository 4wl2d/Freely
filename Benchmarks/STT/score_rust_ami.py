#!/usr/bin/env python3
"""Summarize the direct-Core-ML AMI replay with the existing Swift-run scorers.

Verify the installed model with `spike_a_stt verify-model`, then capture stderr
from `/usr/bin/time -l spike_a_stt ami AMI_CACHE RUN` in RUN/native.log.
"""

import argparse
import json
from pathlib import Path
import re

from analyze import percentile, summarize
from endpoint_analyze import score


def report(run):
    runtime = json.loads((run / "runtime.json").read_text())
    dense = summarize(run / "dense.jsonl")
    heldout = {source["source"]: source for source in score(run / "heldout.jsonl")}
    local = heldout["localUser"]
    remote = heldout["systemAudio"]
    if not (
        dense["complete"]
        and dense["sourceAudioSeconds"] == {"localUser": 1200, "systemAudio": 1200}
        and dense["partialUpdates"] == 7520
        and local["frames20ms"] == remote["frames20ms"] == 15000
        and local["referenceWords"] == 28
        and remote["referenceWords"] == 894
    ):
        raise ValueError("The AMI replay did not cover the frozen benchmark")

    time_log = (run / "native.log").read_text()
    kernel_peak = re.search(r"^\s*(\d+)\s+maximum resident set size\s*$", time_log, re.MULTILINE)
    if kernel_peak is None:
        raise ValueError("Missing /usr/bin/time -l peak RSS measurement")
    peak_rss = int(kernel_peak[1])
    binary_digest_path = run / "binary.sha256"
    binary_digest = binary_digest_path.read_text().split()[0] if binary_digest_path.exists() else None
    memory = runtime["memory"]
    baseline = memory["baseline"]
    unloaded = memory["unloaded_after_200ms"]
    retained_rss = unloaded["resident_bytes"] - baseline["resident_bytes"]
    retained_footprint = unloaded["phys_footprint_bytes"] - baseline["phys_footprint_bytes"]
    active_attempts = [attempt for attempt in runtime["cancellation_attempts"] if attempt["active"]]
    cancel_p95 = percentile([attempt["termination_ms"] for attempt in active_attempts], .95)
    dual_rtf = dense["summedProcessingSecondsPerSourceTimelineSecond"]
    gates = {
        "heldout_remote_wer_le_24_percent": remote["WER"] <= .24,
        "dual_dense_processing_rtf_le_0_60": dual_rtf <= .60,
        "active_cancel_p95_le_45ms": (
            len(active_attempts) == 9
            and all(attempt["cancelled"] for attempt in active_attempts)
            and cancel_p95 <= 45
        ),
        "peak_rss_le_380_mib": peak_rss <= 380 * 1024 ** 2,
        "unload_returns_to_baseline": retained_rss <= 0 and retained_footprint <= 0,
        "warm_reload_le_250ms": runtime["warm_reload_ms"] <= 250,
    }
    return {
        "phase": "phase0-spike-a-stt",
        "platform": "macOS",
        "passed": all(gates.values()),
        "gate_checks": gates,
        "backend": runtime["backend"],
        "binary_sha256": binary_digest,
        "single_shared_model": runtime["single_shared_model"],
        "paced": runtime["paced"],
        "dense_calibration": {
            "seconds_per_source": 1200,
            "partial_updates": dense["partialUpdates"],
            "dual_processing_rtf": dual_rtf,
            "wall_seconds": runtime["dense_wall_seconds"],
        },
        "paired_heldout": {
            "seconds_per_source": 300,
            "local_word_errors": local["wordErrors"],
            "local_reference_words": local["referenceWords"],
            "local_wer": local["WER"],
            "remote_word_errors": remote["wordErrors"],
            "remote_reference_words": remote["referenceWords"],
            "remote_wer": remote["WER"],
        },
        "active_cancel_p95_ms": cancel_p95,
        "cancellation_attempts": runtime["cancellation_attempts"],
        "initial_load_ms": runtime["initial_load_ms"],
        "warm_reload_ms": runtime["warm_reload_ms"],
        "memory": {
            **memory,
            "kernel_peak_rss_bytes": peak_rss,
            "retained_rss_bytes": retained_rss,
            "retained_footprint_bytes": retained_footprint,
        },
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("run", type=Path)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    result = report(args.run)
    value = json.dumps(result, indent=2) + "\n"
    if args.output:
        args.output.write_text(value)
    print(value, end="")
    return 0 if result["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
