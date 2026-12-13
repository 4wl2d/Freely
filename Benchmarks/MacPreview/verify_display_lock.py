#!/usr/bin/env python3
"""Check the packaged Preview display lock using an isolated fixture profile."""

import argparse
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import secrets
import shutil
import subprocess
import time

import verify


def panel_absent(status):
    return not status["visible"] and status["panel_pid"] is None


def locked(status, session):
    share = status["display_share"]
    return panel_absent(status) and status["session_pid"] == session and share["active"] and share["ready"]


def awaiting_show(status, session):
    share = status["display_share"]
    return (
        panel_absent(status) and status["session_pid"] == session
        and not share["active"] and share["reason"] == "awaiting_show"
    )


def lock_panel(preview, session, panel):
    preview.cli("begin-display-share")
    status = verify.wait_for(preview.status, lambda value: locked(value, session), 8, "ready hidden display lock")
    verify.normal_hide(status, panel)
    return status


def check_active(preview, evidence, panel):
    preview.cli("start")
    # A correction to selected interim speech rightly cancels an answer.
    # Exercise the sharing lock with a finalized excerpt on both tracks.
    running = verify.wait_for(
        preview.status,
        lambda status: status["session_status"] == "Running" and status["session_pid"]
        and status["preview_evidence"]["capture_ready"] and status["transcript_segments"] >= 2
        and status["preview_evidence"]["interim_segments"] == 0,
        70, "active fixture session and finalized transcript",
    )
    session = running["session_pid"]
    verify.require(preview.owned_helper(session, preview.session_exe), "Expected the owned native session helper")
    workers = [
        row["pid"] for row in verify.process_snapshot(preview.app)
        if row["parent"] == session and Path(row["image"]) == preview.session_exe
        and "--coreml-worker" in verify.command(
            "/bin/ps", "-ww", "-p", str(row["pid"]), "-o", "command="
        ).split()
    ]
    verify.require(len(workers) == 1, "Expected one owned Core ML worker")
    responding = verify.RESPONDING
    preview.cli("ask", verify.DRAFT)
    verify.wait_for(preview.status, lambda status: status["generation_status"] in responding,
                    3, "response in progress")
    hidden = lock_panel(preview, session, panel)
    verify.require(hidden["generation_status"] in responding, "Response completed before Hide")
    preview.cli("show")

    def check_progress():
        status = preview.status()
        verify.require(locked(status, session) and status["session_status"] == "Running",
                       "The panel reappeared or the locked session changed")
        if (status["audio_seconds"] > hidden["audio_seconds"]
                and status["transcript_segments"] > hidden["transcript_segments"]
                and status["generation_status"] == "Completed"):
            return status
        return None

    complete = verify.wait_for(check_progress, bool, 33, "new transcript and completed answer while hidden")
    verify.require(any(row["pid"] == workers[0] and row["parent"] == session and Path(row["image"]) == preview.session_exe
                       for row in verify.process_snapshot(preview.app)), "Core ML worker did not survive the lock")
    evidence["audio_seconds"] = [hidden["audio_seconds"], complete["audio_seconds"]]
    evidence["transcript_segments"] = [hidden["transcript_segments"], complete["transcript_segments"]]
    evidence["same_session_and_worker"] = True
    evidence["response_completed_while_locked"] = True
    preview.cli("end-display-share")
    verify.wait_for(preview.status, lambda status: awaiting_show(status, session), 6, "hidden session after unlocking")
    preview.cli("show")
    reopened = preview.visible(previous_pid=panel)
    verify.require(preview.owned_panel(reopened["panel_pid"]) and reopened["session_pid"] == session
                   and reopened["generation_status"] == "Completed"
                   and reopened["transcript_segments"] >= complete["transcript_segments"],
                   "Explicit Show did not restore the same session and answer")
    stopped = verify.end_session(preview)
    verify.require(stopped["session_exit"]["pid"] == session and stopped["session_exit"]["code"] == 0,
                   "End did not retire the same session cleanly")
    verify.require(not any(item["pid"] in (session, workers[0]) for item in verify.process_snapshot(preview.app)),
                   "The session or Core ML worker survived End")
    evidence["worker_retired_on_end"] = True


def check_restart(preview, evidence, nonce):
    old_host, old_panel = preview.host, preview.visible()["panel_pid"]
    lock_panel(preview, None, old_panel)
    preview.cli("quit")
    verify.wait_for(lambda: preview.cli("status") is None and not verify.process_snapshot(preview.app),
                    bool, 10, "retirement of the first host")
    preview.launch(nonce)
    status = verify.wait_for(preview.status, lambda value: locked(value, None), 6, "preserved lock after restart")
    verify.require(status["host_pid"] != old_host, "Expected a replacement host")
    evidence["replacement_host_preserved_lock"] = True
    preview.cli("end-display-share")
    verify.wait_for(preview.status, lambda value: awaiting_show(value, None), 5, "hidden panel after unlocking")
    for action in ("toggle", "focus-question"):
        preview.cli(action)
        started = time.monotonic()

        def stays_hidden():
            verify.require(awaiting_show(preview.status(), None), f"{action} opened a panel before explicit Show")
            return time.monotonic() - started >= 0.5

        verify.wait_for(stays_hidden, bool, 2, f"hidden state after {action}")
    preview.cli("show")
    reopened = preview.visible(previous_pid=old_panel)
    verify.require(preview.owned_panel(reopened["panel_pid"]), "Explicit Show did not open a new owned panel")
    evidence["explicit_show_restored_panel"] = True


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("app", type=Path)
    parser.add_argument("--fixture", type=Path, required=True)
    parser.add_argument("--fixture-model-cache", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    app, fixture, model_cache = (path.resolve(strict=True) for path in (args.app, args.fixture, args.fixture_model_cache))
    output = verify.local_fixture_output(args.output)
    verify.outside_freely_profiles(verify.fixture_login_home(), app, fixture, model_cache, output)
    verify.verify_local_fixture_model(app, model_cache)
    nonce = secrets.token_hex(16)
    runtime = Path("/tmp") / f"freely-qa-{os.geteuid()}-{nonce}"
    pcm = runtime / "pcm"
    preview = verify.Preview(app, None, pcm, model_cache)
    report = {
        "schemaVersion": 1,
        "startedAtUtc": datetime.now(timezone.utc).isoformat(),
        "scope": "Native packaged Preview, synthetic PCM and fixture provider, display lock through IPC.",
        "bundleExecutableSha256": verify.package_evidence(app),
        "inputPcmSha256": {},
        "activeSession": {},
        "restart": {},
        "passed": False,
    }
    os.umask(0o077)
    runtime.mkdir(mode=0o700)
    identity = verify.private_directory_identity(runtime)
    try:
        (runtime / "profile").mkdir(mode=0o700)
        # LaunchServices starts a separate helper. It must only open the two
        # QA clips, without needing access to the source folder or its markers.
        pcm.mkdir(mode=0o700)
        limit = 32 * 1024 * 1024
        for name in ("local.f32", "remote.f32"):
            clip = (fixture / name).resolve(strict=True)
            verify.outside_freely_profiles(verify.fixture_login_home(), clip)
            verify.require(clip.is_file(), f"Expected regular file {name}")
            with clip.open("rb") as stream:
                data = stream.read(limit + 1)
            verify.require(0 < len(data) <= limit and len(data) % 4 == 0,
                           f"Expected 32-bit floating-point fixture up to 32 MiB for {name}")
            with (pcm / name).open("xb") as staged:
                staged.write(data)
            report["inputPcmSha256"][name] = hashlib.sha256(data).hexdigest()
        preview.launch(nonce)
        initial_panel = preview.visible()["panel_pid"]
        verify.require(preview.owned_panel(initial_panel), "Expected an owned initial panel")
        check_active(preview, report["activeSession"], initial_panel)
        preview.cli("show")
        check_restart(preview, report["restart"], nonce)
        report["passed"] = True
    except (verify.CheckError, OSError, ValueError, subprocess.TimeoutExpired) as error:
        report["error"] = str(error)
    finally:
        try:
            if preview.evidence_id is not None and (status := preview.cli("status")) is not None:
                preview.host = preview.fixture_host(status)
                preview.cleanup()
            verify.require(not verify.process_snapshot(app), "An owned Preview process survived cleanup")
            verify.require(verify.private_directory_identity(runtime) == identity,
                           "The isolated Preview directory changed ownership")
            shutil.rmtree(runtime)
            report["cleanup"] = "passed"
        except (verify.CheckError, OSError, ValueError, subprocess.TimeoutExpired) as error:
            report["cleanup"] = str(error)
            report["passed"] = False
        with output.open("x") as stream:
            json.dump(report, stream, indent=2)
            stream.write("\n")
    if not report["passed"]:
        print(report.get("error") or report["cleanup"])
    print(output)
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
