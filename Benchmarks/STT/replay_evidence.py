"""Read the frozen plan, native clock and recording shared by the replay scorers."""
import argparse
import hashlib
import json
import math
import re
from dataclasses import dataclass
from pathlib import Path

from analyze import percentile

LANGUAGES = ("en", "ru", "mixed")
CLOCKS = {"macos": "macos_uptime_raw", "windows": "windows_qpc"}
NS = 1_000_000_000


def require(condition, message):
    """Keep malformed evidence on the scorers' common ValueError path."""
    if not condition:
        raise ValueError(message)


def by_id(rows, description):
    require(isinstance(rows, list), f"Expected a list of {description}")
    indexed = {}
    for row in rows:
        key = row.get("id") if isinstance(row, dict) else None
        if not isinstance(key, str) or not key or key in indexed:
            raise ValueError(f"Missing or duplicate ID in {description}")
        indexed[key] = row
    return indexed


def seconds(value, description, maximum=math.inf):
    if type(value) not in (int, float) or not math.isfinite(value) or not 0 <= value <= maximum:
        raise ValueError(f"Invalid timestamp for {description}")
    return value


def read_replays(document, description):
    if not isinstance(document, dict) or document.get("schemaVersion") != 1:
        raise ValueError(f"Unsupported schema for {description}")
    return by_id(document.get("replays"), description)


def host_clock(host):
    if not isinstance(host, dict) or host.get("platform") not in CLOCKS or not all(
        isinstance(host.get(field), str) and host[field]
        for field in ("architecture", "osVersion", "cpu")
    ) or type(host.get("memoryBytes")) is not int or host["memoryBytes"] <= 0:
        raise ValueError("Expected the measurement host platform, architecture, OS, CPU and RAM")
    return CLOCKS[host["platform"]]


def digest(value):
    if not isinstance(value, str) or not re.fullmatch(r"[0-9a-f]{64}", value):
        raise ValueError("Expected a lowercase SHA-256 digest")
    return value


def timestamp(value, name):
    if type(value) is not int or not 0 <= value < 2**64:
        raise ValueError(f"Invalid host clock timestamp for {name}")
    return value


def artifact_reference(directory, reference):
    require(isinstance(reference, dict) and isinstance(reference.get("path"), str) and reference["path"],
            "Each evidence file needs a path and SHA-256")
    return directory / reference["path"], digest(reference.get("sha256"))


def verify_artifact(directory, reference, *, load=False):
    path, expected = artifact_reference(directory, reference)
    with path.open("rb") as stream:
        if not stream.read(1):
            raise ValueError(f"Empty evidence file {path.name}")
        stream.seek(0)
        data = stream.read() if load else None
        actual = (hashlib.sha256(data) if load else hashlib.file_digest(stream, "sha256")).hexdigest()
    if actual != expected:
        raise ValueError(f"Evidence SHA-256 mismatch for {path.name}")
    return data


def scene_record(line, clock):
    """Both surfaces share a native GPUI clock. Any loss invalidates the whole trace."""
    record = json.loads(line)
    require(isinstance(record, dict), "Invalid GPUI scene record")
    if record.get("event") == "trace_incomplete":
        return None
    if record.get("event") != "scene_painted" or record.get("clock") != clock:
        raise ValueError("Invalid GPUI scene trace or clock")
    return record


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


@dataclass(frozen=True)
class CaptureAnchor:
    """Map the session clock to the midpoint between bracketing native clock reads."""

    origin_ns: int
    captured: float
    started: float
    stopped: float
    width_ns: int

    @property
    def uncertainty_ns(self):
        return (self.width_ns + 1) // 2

    def host_ns(self, capture_time, name):
        elapsed_ns = round((capture_time - self.captured) * NS)
        return timestamp(self.origin_ns + elapsed_ns, name)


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
    require(isinstance(start, dict) and isinstance(stop, dict),
            "Complete session traces require session boundaries")
    started = seconds(start.get("captureClockSeconds"), "session start")
    stopped = seconds(stop.get("captureClockSeconds"), "session stop")
    if stopped < started:
        raise ValueError("Reversed session boundaries")
    return CaptureAnchor((before + after) // 2, captured, started, stopped, after - before)


def statistics(samples, planned):
    """Keep missing observations slower than every measured value for planned p95."""
    ordered = sorted(samples)
    planned_rank = math.ceil(0.95 * planned)
    return {
        "observed": len(ordered),
        "p50Seconds": percentile(ordered, 0.5),
        "p95Seconds": percentile(ordered, 0.95),
        "plannedP95Seconds": ordered[planned_rank - 1] if len(ordered) >= planned_rank else None,
    }


def run_latency_cli(description, measure):
    """Hash exactly the bytes being scored and never replace an existing report."""
    parser = argparse.ArgumentParser(description=description)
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
