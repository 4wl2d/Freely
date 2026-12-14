"""Archive only the fixture windows identified by the Preview verifier.

A late failure may leave a valid prefix of stills. Keep the receipt and those
stills for diagnosis, and validate the optional recording independently.
"""

import hashlib
import json
import struct
import sys
import tempfile
from pathlib import Path

SCENES = ("meeting", "answer", "presentation", "connection-error")
LAUNCH_CHECKS = ("signed_package", "launch", "owned_process_cleanup", "same_signed_release")


def require(condition, message):
    if not condition:
        raise ValueError(message)


def positive_integer(value):
    return type(value) is int and value > 0


def verified_bytes(path, digest, maximum=None):
    require(path.is_file() and not path.is_symlink(), f"Missing fixture file {path.name}")
    if maximum is not None:
        require(0 < path.stat().st_size <= maximum, f"Invalid size for {path.name}")
    data = path.read_bytes()
    require(hashlib.sha256(data).hexdigest() == digest, f"Checksum mismatch for {path.name}")
    return data


def verified_frame(images, scene, frame, session):
    keys = ("windowId", "width", "height", "revision", "panel_pid", "window_pid")
    require(frame["scene"] == scene and all(positive_integer(frame[key]) for key in keys),
            f"Invalid native window for {scene}")
    panel = frame["panel_pid"]
    owner = session if scene == "presentation" else panel
    require(panel != session and frame["window_pid"] == owner, f"Wrong window owner for {scene}")
    png = images / f"{scene}.png"
    require(Path(frame["path"]) == png, f"Unexpected image path for {scene}")
    data = verified_bytes(png, frame["sha256"])
    require(len(data) >= 24, "Missing PNG header")
    signature, length, chunk, width, height = struct.unpack(">8sI4sII", data[:24])
    require(signature == b"\x89PNG\r\n\x1a\n" and length == 13 and chunk == b"IHDR"
            and (width, height) == (frame["width"], frame["height"]),
            f"Unexpected PNG dimensions for {scene}")
    return data


def archive_recording(directory, output, timing, meeting):
    require(directory.is_dir() and not directory.is_symlink(), "Missing timed-window directory")
    receipt = verified_bytes(directory / "window.json", timing["receiptSha256"], 256 * 1024)
    movie = verified_bytes(directory / "window.mov", timing["movieSha256"], 16 * 1024 * 1024)
    window = json.loads(receipt)
    require(window["method"] == "owned_preview_window"
            and window["previewWindow"]["windowId"] == meeting["windowId"]
            and window["previewWindow"]["panelPid"] == meeting["panel_pid"]
            and window["capture"] == {"path": "window.mov", "sha256": timing["movieSha256"]},
            "Timed-window artifact does not match the verified meeting panel")
    with tempfile.TemporaryDirectory(dir=output.parent) as temporary:
        staged = Path(temporary) / "timed-window"
        staged.mkdir()
        (staged / "window.json").write_bytes(receipt)
        (staged / "window.mov").write_bytes(movie)
        staged.replace(output / staged.name)


def archive(report, output, passed):
    require(report.is_file() and not report.is_symlink(), "Missing fixture receipt")
    report = report.resolve(strict=True)
    receipt = report.read_bytes()
    (output / "receipt.json").write_bytes(receipt)
    result = json.loads(receipt)
    checks = result["checks"]
    require(result["suite"] == "fixture-snapshots" and result["passed"] is passed,
            "Verifier exit and fixture receipt disagree")
    require(all(checks.get(check, {}).get("passed") is True for check in LAUNCH_CHECKS),
            "Preview launch, cleanup or signing verification did not pass")
    surface = checks.get("native_fixture_windows", {})
    frames = surface.get("frames", {})
    require(isinstance(frames, dict) and tuple(frames) == SCENES[:len(frames)],
            "Unexpected scene sequence")
    if passed:
        require(surface.get("passed") is True and len(frames) == len(SCENES),
                "Successful fixture run lacks verified scenes")
    else:
        require(len(frames) < len(SCENES), "Complete fixture run did not pass")

    images = report.with_name(report.stem + "-fixture-snapshots")
    session = surface.get("session_pid")
    if frames:
        require(positive_integer(session) and images.is_dir() and not images.is_symlink(),
                "The fixture session or image directory cannot be identified")
        # Validate the entire prefix before publishing any still.
        with tempfile.TemporaryDirectory(dir=output.parent) as temporary:
            staged = Path(temporary)
            for scene, frame in frames.items():
                data = verified_frame(images, scene, frame, session)
                (staged / f"{scene}.png").write_bytes(data)
            for png in staged.iterdir():
                png.replace(output / png.name)
    timing = surface.get("timed_preview_window", {})
    if timing.get("status") == "passed":
        require("meeting" in frames, "Timed recording lacks a verified meeting panel")
        archive_recording(images / "timed-window", output, timing, frames["meeting"])


if __name__ == "__main__":
    archive(Path(sys.argv[1]), Path(sys.argv[2]), int(sys.argv[3]) == 0)
