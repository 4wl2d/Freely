#!/usr/bin/env python3
"""Pace two decoders in one process and sample their combined RSS and CPU."""
import argparse
import json
import math
import subprocess
import time
from pathlib import Path

from local_results import new_run

BASE = Path(__file__).resolve().parent


def command(engine, seconds, step):
    corpus = BASE / ".cache/corpus-v1"
    options = [str(seconds), "1", str(step), "dual"]
    if engine == "whisper.cpp":
        return [BASE / ".cache/whisper-native", BASE / ".cache/ggml-base.en.bin",
                corpus / "corpus.tsv", *options]
    models = ".cache/whisperkit-models" if engine == "whisperkit" else ".cache/models"
    return [BASE / ".build/release/stt-gate", engine, corpus / "calibration.json",
            BASE / models, *options]


def sample(process):
    result = subprocess.run(
        ["ps", "-o", "pid=,%cpu=,rss=", "-p", str(process.pid)],
        capture_output=True, text=True, check=False, timeout=5,
    )
    # A decoder can exit between poll() and ps. A missing measurement for
    # a live decoder is an error, never a zero-memory sample.
    if result.returncode == 1 and not result.stdout.strip() and process.poll() is not None:
        return None
    result.check_returncode()
    pid, cpu, rss = result.stdout.split()
    if int(pid) != process.pid:
        raise ValueError("Resource sample belongs to another decoder")
    return {"pid": int(pid), "cpuPercent": float(cpu), "rssBytes": int(rss) * 1024}


def monitor(process, stream):
    started = time.monotonic()
    try:
        while process.poll() is None:
            observation = sample(process)
            if observation is None:
                break
            row = {"elapsedSeconds": time.monotonic() - started, "processes": [observation],
                   "totalRSSBytes": observation["rssBytes"]}
            print(json.dumps(row), file=stream, flush=True)
            try:
                process.wait(timeout=1)
            except subprocess.TimeoutExpired:
                continue
        return process.returncode
    finally:
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()


def replay(engine, seconds, step, output):
    label = f"{engine}-dual-{int(seconds)}s-{step}s"
    with (
        (output / f"{label}-dual.jsonl").open("x", encoding="utf-8") as stdout,
        (output / f"{label}-dual.stderr").open("x", encoding="utf-8") as stderr,
        (output / f"{label}-resources.jsonl").open("x", encoding="utf-8") as samples,
        subprocess.Popen(command(engine, seconds, step), stdout=stdout, stderr=stderr) as process,
    ):
        status = monitor(process, samples)

    # Preserve the historical schema, including one exit code for both decoders.
    report = {
        "engine": engine, "secondsPerSource": seconds, "stepSeconds": step,
        "exitCodes": [status], "processIsolation": False,
        "scope": (
            "Two independent decoders receive the same licensed mixed-meeting fixture at wall-clock "
            "pace. This measures concurrent compute load. Both inputs contain the same speakers."
        ),
        "memoryMethod": "ps samples the RSS of the process containing both decoders once per second",
        "hardwareCounterLimit": "This run measures no GPU or ANE utilization or energy consumption.",
    }
    with (output / f"{label}-status.json").open("x", encoding="utf-8") as stream:
        print(json.dumps(report, indent=2), file=stream)
    return status


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("engine", choices=["fluid-tdt", "fluid-eou", "whisperkit", "whisper.cpp"])
    parser.add_argument("--seconds", type=float, default=1200)
    parser.add_argument("--step", type=float, default=.32)
    args = parser.parse_args()
    if not all(math.isfinite(number) and number > 0 for number in (args.seconds, args.step)):
        parser.error("seconds and step must be positive and finite")
    output = new_run("dual")
    print(f"Writing {args.engine} replay to {output}", flush=True)
    if replay(args.engine, args.seconds, args.step, output):
        raise SystemExit(1)


if __name__ == "__main__":
    main()
