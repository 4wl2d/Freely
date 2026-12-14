"""Synthetic Preview-only windows, captured separately from desktop-wide acceptance."""
import hashlib
import json
import os
import plistlib
import re
import select
import signal
import subprocess
import time

from preview_runtime import (
    HELPERS,
    PREVIEW_EVIDENCE_ID,
    PREVIEW_EVIDENCE_MODELS,
    ROOT,
    CheckError,
    command,
    end_session,
    fixture_login_home,
    outside_freely_profiles,
    require,
    verify_local_fixture_model,
    wait_for,
)

CAPTURE_HELPER = ROOT / "script/capture_macos_ci_window.swift"
TIMED_WINDOW_HELPER = ROOT / "script/record_macos_compositor.swift"
TIMED_WINDOW_SECONDS = 8
TIMED_WINDOW_BYTES_LIMIT = 16 * 1024 * 1024


def fixture_capture_command(local, *args, preview=None):
    env = os.environ.copy()
    env.pop("FREELY_CI_RUNNER_ENVIRONMENT", None)
    if local:
        for key in (PREVIEW_EVIDENCE_ID, PREVIEW_EVIDENCE_MODELS, "FREELY_PREVIEW_FIXTURE"):
            env.pop(key, None)
        if preview is not None:
            env[PREVIEW_EVIDENCE_ID] = preview.evidence_id
            env[PREVIEW_EVIDENCE_MODELS] = str(preview.fixture_models)
            env["FREELY_PREVIEW_FIXTURE"] = str(preview.fixture)
    else:
        env["FREELY_CI_RUNNER_ENVIRONMENT"] = os.environ["RUNNER_ENVIRONMENT"]
    return command("/usr/bin/swift", CAPTURE_HELPER, *args, env=env, timeout=30)


def fixture_snapshot_inputs(app, output, model_cache, *, local=False):
    if not local:
        require(os.environ.get("RUNNER_ENVIRONMENT") == "github-hosted",
                "Use a disposable GitHub-hosted macOS login for the fixture snapshots")
    home = fixture_login_home()
    require(model_cache is not None and model_cache.is_dir(), "Provide an existing --fixture-model-cache")
    outside_freely_profiles(home, model_cache)
    if local:
        outside_freely_profiles(home, app, output.parent)
    expected = [(app, "local.freely.rust-preview", "FreelyRustPreview")]
    expected.extend((app / HELPERS / f"Freely{role.title()}.app", f"local.freely.rust-preview.{role}",
                     f"Freely{role.title()}") for role in ("host", "panel", "session"))
    for bundle, identifier, name in expected:
        with (bundle / "Contents/Info.plist").open("rb") as stream:
            info = plistlib.load(stream)
        require(info["CFBundleIdentifier"] == identifier, "Expected the Preview package")
        if local:
            binary = bundle / "Contents/MacOS" / name
            require(info["CFBundleExecutable"] == name and binary.resolve(strict=True) == binary
                    and binary.is_file() and os.access(binary, os.X_OK),
                    "Expected the exact Preview launcher and bundled helper executables")
    if local:
        fixture_capture_command(True, "--local-preview-preflight")
        verify_local_fixture_model(app, model_cache)
    images = output.with_name(output.stem + "-fixture-snapshots")
    images.mkdir(mode=0o700)
    images = images.resolve()
    fixture = images / "synthetic-pcm"
    fixture.mkdir(mode=0o700)
    silence = bytes(16_000 * 4 * 2)
    for source in ("local", "remote"):
        (fixture / f"{source}.f32").write_bytes(silence)
    return fixture, images


class TimedWindowFailure(CheckError):
    pass


TIMED_WINDOW_NATIVE_REASONS = {
    "arguments", "permission", "geometry", "window", "session", "output",
    "clock", "stream", "encoder", "pts", "frame_bounds",
}


def timed_window_require(condition, reason):
    if not condition:
        raise TimedWindowFailure(reason)


def timed_window_native_reason(line, fallback):
    match = re.fullmatch(rb"FAILED ([a-z_]+)\n", line)
    code = match.group(1).decode("ascii") if match else None
    return code if code in TIMED_WINDOW_NATIVE_REASONS else fallback


def timed_window_failure(phase, error, fallback):
    reason = fallback
    if isinstance(error, TimedWindowFailure):
        reason = str(error)
    elif isinstance(error, subprocess.TimeoutExpired):
        reason = "timeout"
    return {"status": "failed", "phase": phase, "reason": reason}


def check_timed_preview_window(preview, meeting, session, output, ready_ns, asked_ns):
    receipt = output / "window.json"
    movie = output / "window.mov"
    timed_window_require(output.is_dir() and not output.is_symlink(), "missing_receipt")
    timed_window_require(receipt.is_file() and not receipt.is_symlink(), "missing_receipt")
    timed_window_require(receipt.stat().st_size <= 256 * 1024, "invalid_receipt")
    timed_window_require(movie.is_file() and not movie.is_symlink(), "missing_movie")
    timed_window_require(0 < movie.stat().st_size <= TIMED_WINDOW_BYTES_LIMIT, "movie_size")
    data = receipt.read_bytes()
    record = json.loads(data)
    owner = record["previewWindow"]
    panel = meeting["panel_pid"]
    try:
        status = preview.status()
    except CheckError:
        raise TimedWindowFailure("session") from None
    timed_window_require(record["schemaVersion"] == 1 and record["method"] == "owned_preview_window"
                         and record["clock"] == "macos_uptime_raw" and "displayId" not in record
                         and record["durationLimitSeconds"] == TIMED_WINDOW_SECONDS, "invalid_receipt")
    timed_window_require((record["width"], record["height"]) == (meeting["width"], meeting["height"]),
                         "geometry")
    timed_window_require(owner["hostPid"] == preview.host and owner["runId"] == preview.evidence_id
                         and status["session_pid"] == session and not status["display_share"]["active"], "session")
    timed_window_require(owner["windowId"] == meeting["windowId"] and owner["panelPid"] == panel
                         and owner["panelExecutable"] == str(preview.panel_exe)
                         and status["visible"] and status["panel_pid"] == panel and preview.owned_panel(panel),
                         "window")
    frames = record["frames"]
    timed_window_require(isinstance(frames, list) and 2 <= len(frames) <= TIMED_WINDOW_SECONDS * 60 + 1
                         and record["frameRateLimit"] == 60, "frame_bounds")
    timed_window_require(record["movieTimeScale"] == 90_000, "pts")
    previous_host_ns = previous_pts = -1
    for frame in frames:
        host_ns = frame["displayHostNs"]
        pts = frame["movieTimeValue"]
        timed_window_require(type(host_ns) is int and ready_ns <= host_ns and host_ns > previous_host_ns,
                             "clock")
        timed_window_require(type(pts) is int and pts > previous_pts
                             and pts == (host_ns - ready_ns) * 90_000 // 1_000_000_000, "pts")
        previous_host_ns, previous_pts = host_ns, pts
    timed_window_require(frames[0]["displayHostNs"] == ready_ns < asked_ns < previous_host_ns,
                         "frame_bounds")
    timed_window_require(record["capture"]["path"] == movie.name, "invalid_receipt")
    with movie.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    timed_window_require(digest == record["capture"]["sha256"], "checksum")
    return {
        "status": "passed", "readyHostNs": ready_ns, "askHostNs": asked_ns, "frameCount": len(frames),
        "receiptSha256": hashlib.sha256(data).hexdigest(), "movieSha256": digest,
    }


def reap_timed_window(process):
    try:
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=4)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=4)
        return True
    except (OSError, subprocess.TimeoutExpired):
        return False
    finally:
        process.stdout.close()


def ask_with_timed_preview_window(preview, evidence, images, session, question):
    meeting = evidence["frames"]["meeting"]
    output = images / "timed-window"
    env = os.environ.copy()
    env.update({
        PREVIEW_EVIDENCE_ID: preview.evidence_id,
        PREVIEW_EVIDENCE_MODELS: str(preview.fixture_models),
        "FREELY_PREVIEW_FIXTURE": str(preview.fixture),
    })
    process = None
    phase = "preflight"
    evidence["timed_preview_window"] = {"status": "failed", "phase": phase, "reason": "preflight"}
    errors = (CheckError, OSError, ValueError, KeyError, TypeError, subprocess.TimeoutExpired)
    try:
        preflight = command("/usr/bin/swift", TIMED_WINDOW_HELPER, "--preflight", env=env, timeout=90)
        if preflight == "screenRecordingAuthorized=false":
            evidence["timed_preview_window"] = {"status": "blocked", "phase": "preflight", "reason": "permission"}
        else:
            require(preflight == "screenRecordingAuthorized=true", "Invalid timed window preflight")
            require(hasattr(time, "CLOCK_UPTIME_RAW"), "Timed window host clock is unavailable")
            phase = "ready"
            process = subprocess.Popen(
                ["/usr/bin/swift", TIMED_WINDOW_HELPER, "--qa-preview-window", str(meeting["windowId"]),
                 str(meeting["panel_pid"]), preview.panel_exe, str(TIMED_WINDOW_SECONDS), output],
                env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
            )
            readable, _, _ = select.select([process.stdout], [], [], 90)
            timed_window_require(readable, "timeout")
            line = process.stdout.readline(64)
            marker = re.fullmatch(rb"READY macos_uptime_raw ([1-9][0-9]{0,19})\n", line)
            if not marker:
                fallback = "ready" if line else "recorder_exit"
                if process.poll() == -signal.SIGALRM:
                    fallback = "timeout"
                raise TimedWindowFailure(timed_window_native_reason(line, fallback))
            ready_ns = int(marker.group(1))
            asked_ns = time.clock_gettime_ns(time.CLOCK_UPTIME_RAW)
            evidence["timed_preview_window"] = {"status": "failed", "phase": "ask", "reason": "ask"}
    except errors as error:
        evidence["timed_preview_window"] = timed_window_failure(phase, error, phase)
        if process is not None:
            if not reap_timed_window(process):
                evidence["timed_preview_window"] = {"status": "failed", "phase": "cleanup", "reason": "cleanup"}
            process = None
    try:
        preview.cli("ask", question)
        if process is not None:
            try:
                exit_code = process.wait(timeout=32)
                if exit_code != 0:
                    readable, _, _ = select.select([process.stdout], [], [], 0)
                    line = process.stdout.readline(64) if readable else b""
                    fallback = "timeout" if exit_code == -signal.SIGALRM else "recorder_exit"
                    raise TimedWindowFailure(timed_window_native_reason(line, fallback))
                evidence["timed_preview_window"] = check_timed_preview_window(
                    preview, meeting, session, output, ready_ns, asked_ns,
                )
            except errors as error:
                evidence["timed_preview_window"] = timed_window_failure("recording", error, "invalid_receipt")
    finally:
        if process is not None and not reap_timed_window(process):
            evidence["timed_preview_window"] = {"status": "failed", "phase": "cleanup", "reason": "cleanup"}


def verify_fixture_windows(preview, evidence, images, *, local=False, hosted_timed_window=False):
    require(preview.evidence_id is not None, "Expected the acknowledged fixture preview")
    preview.cli("start")
    try:
        running = wait_for(
            preview.status, lambda s: (
                s["session_status"] == "Running" and s["session_pid"] and s["preview_evidence"]["capture_ready"]
            ),
            60, "running fixture meeting",
        )
        session = running["session_pid"]
        evidence["session_pid"] = session
        evidence["frames"] = {}

        def take(scene, predicate):
            snapshot = wait_for(
                preview.status, lambda s: s["visible"] and s["session_pid"] == session and predicate(s),
                12, f"visible fixture {scene}",
            )
            panel = snapshot["panel_pid"]
            require(panel and preview.owned_panel(panel) and not snapshot["display_share"]["active"],
                    "The fixture panel could not be authenticated for capture")
            target_pid, target_exe = (
                (session, preview.session_exe) if scene == "presentation" else (panel, preview.panel_exe)
            )
            require(preview.owned_helper(target_pid, target_exe), "The fixture target process is not owned")
            png = images / f"{scene}.png"
            result = json.loads(fixture_capture_command(
                local, "--local-preview-fixture" if local else "--preview-fixture",
                scene, str(target_pid), target_exe, png, preview=preview,
            ))
            after = preview.status()
            require(after["visible"] and not after["display_share"]["active"] and predicate(after)
                    and all(after[key] == snapshot[key] for key in ("revision", "panel_pid", "session_pid"))
                    and preview.owned_panel(panel) and preview.owned_helper(target_pid, target_exe),
                    "The fixture panel or session state changed during capture")
            require(result.get("scene") == scene and result.get("windowId", 0) > 0,
                    "The capture did not identify the requested fixture window")
            with png.open("rb") as stream:
                result["sha256"] = hashlib.file_digest(stream, "sha256").hexdigest()
            evidence["frames"][scene] = {
                **result, "path": str(png), "panel_pid": panel, "window_pid": target_pid,
                "revision": snapshot["revision"],
            }

        take("meeting", lambda s: s["preview_evidence"]["capture_ready"] and not s["session_error"])
        question = "How should the fictional team organize its fixture data?"
        if hosted_timed_window:
            ask_with_timed_preview_window(preview, evidence, images, session, question)
        else:
            preview.cli("ask", question)
        take("answer", lambda s: s["generation_status"] == "Completed" and not s["session_error"])
        approval = preview.fixture / "presentation-approved"
        approval.touch(exist_ok=False)
        try:
            take("presentation", lambda s: s["generation_status"] == "Completed" and not s["session_error"])
        finally:
            approval.unlink()
        (preview.fixture / "network-error").touch(exist_ok=False)
        preview.cli("ask", "What is the preview connection test?")
        take("connection-error",
             lambda s: "connection was interrupted" in (s["session_error"] or "").lower())
    finally:
        stopped = end_session(preview)
        exit_status = stopped["session_exit"]
        require(exit_status and exit_status["code"] == 0, "Fixture session did not end cleanly")
