#!/usr/bin/env python3
"""Verify the signed, packaged macOS preview on a logged-in test desktop."""

import argparse
import json
import os
import platform
import secrets
import shutil
import subprocess
import sys
import tempfile
import time
from datetime import UTC, datetime
from pathlib import Path

from desktop_checks import (
    DesktopSession,
    repeat_fixture_session,
    rss_cycle,
    verify_answer_scroll,
    verify_desktop_scroll,
    verify_display_share,
    verify_editor,
    verify_finder,
    verify_hidden_images,
    verify_launchservices,
    verify_layout_hotkeys,
    verify_passive,
    verify_recovery,
    verify_session,
)
from fixture_snapshots import fixture_snapshot_inputs, verify_fixture_windows
from preview_runtime import (
    ROOT,
    CheckError,
    Preview,
    command,
    compile_probe,
    end_session,
    executable,
    fixture_login_home,
    local_fixture_output,
    outside_freely_profiles,
    package_evidence,
    private_directory_identity,
    require,
    stage_fixture_audio,
    verify_local_fixture_model,
)

CYCLES = 10
CHECK_ERRORS = (CheckError, OSError, ValueError, KeyError, subprocess.TimeoutExpired)


def parse_arguments():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("app", type=Path, help="absolute or workspace-relative path to the packaged release")
    parser.add_argument("--output", required=True, type=Path, help="path to a new JSON results file")
    parser.add_argument("--fixture", type=Path, default=ROOT / ".cache/redesign-soak-corpus")
    parser.add_argument("--fixture-model-cache", type=Path,
                        help="use an isolated profile and verified models for memory, session or fixture-snapshots")
    parser.add_argument("--local-fixture-snapshots", action="store_true",
                        help="capture only synthetic Preview windows on a permitted local login")
    parser.add_argument("--hosted-timed-window", action="store_true",
                        help="also record the owned synthetic window on the hosted macOS 26 scene job")
    parser.add_argument("--enable-hotkeys", action="store_true", help="explicitly enable hotkeys and request macOS permission")
    parser.add_argument("--suite",
                        choices=("all", "memory", "session", "desktop", "recovery", "startup", "privacy",
                                 "fixture-snapshots"),
                        default="all")
    args = parser.parse_args()
    if args.hosted_timed_window and (
        args.suite != "fixture-snapshots" or args.local_fixture_snapshots or args.enable_hotkeys
        or os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted"
        or platform.mac_ver()[0].split(".")[0] != "26"
    ):
        parser.error("--hosted-timed-window requires the GitHub-hosted macOS 26 fixture-snapshots suite")
    app = args.app.resolve(strict=True)
    fixture = args.fixture.resolve() if args.suite in ("all", "memory", "session", "desktop", "privacy") else None
    if fixture and not all((fixture / f"{source}.f32").is_file() for source in ("local", "remote")):
        if args.suite != "desktop":
            parser.error("session verification requires the synthetic fixture from prepare_redesign_soak.sh")
        fixture = None
    if args.local_fixture_snapshots and (args.suite != "fixture-snapshots" or args.enable_hotkeys):
        parser.error("--local-fixture-snapshots requires fixture-snapshots without --enable-hotkeys")
    args.isolated_session = args.suite in ("memory", "session") and args.fixture_model_cache is not None
    if args.fixture_model_cache and not args.isolated_session and args.suite != "fixture-snapshots":
        parser.error("--fixture-model-cache requires memory, session or fixture-snapshots")
    if args.isolated_session and args.enable_hotkeys:
        parser.error("isolated sessions use launcher commands without global hotkeys")
    args.local_profile = args.local_fixture_snapshots or args.isolated_session
    if args.local_profile:
        try:
            args.output = local_fixture_output(args.output)
        except (CheckError, OSError) as error:
            parser.error(str(error))
    else:
        args.output.parent.mkdir(parents=True, exist_ok=True)
    if args.output.exists() or args.output.is_symlink():
        parser.error("--output must be a new results file")
    fixture_images = None
    fixture_models = None
    if args.isolated_session:
        try:
            fixture_models = args.fixture_model_cache.resolve(strict=True)
            outside_freely_profiles(fixture_login_home(), app, fixture, fixture_models, args.output)
        except (CheckError, OSError) as error:
            parser.error(str(error))
    if args.suite == "fixture-snapshots":
        os.umask(0o077)
        try:
            fixture_models = args.fixture_model_cache.resolve() if args.fixture_model_cache else None
            fixture, fixture_images = fixture_snapshot_inputs(
                app, args.output.resolve(), fixture_models, local=args.local_fixture_snapshots,
            )
        except (CheckError, OSError, ValueError, subprocess.TimeoutExpired) as error:
            parser.error(str(error))
    args.app = app
    args.fixture = fixture
    args.fixture_images = fixture_images
    args.fixture_model_cache = fixture_models
    return args


class Report:
    """Checkpoint each step privately, then link the final receipt at a fresh path."""

    def __init__(self, args, staging):
        self.staged = staging / "report.json"
        self.output = args.output
        self.data = {
            "schema": 2,
            "app": str(args.app),
            "started_at": datetime.now(UTC).isoformat(),
            "suite": args.suite,
            "fixture": str(args.fixture) if args.fixture else None,
            "checks": {},
            "manual_checks": {},
        }
        if args.local_profile:
            self.data["fixture_environment"] = "local"
        if args.isolated_session:
            self.data["scope"] = "Packaged Preview with synthetic audio, Core ML and the local fixture provider"

    def save(self):
        with tempfile.NamedTemporaryFile(mode="w", encoding="utf-8", dir=self.staged.parent, delete=False) as temporary:
            temporary.write(json.dumps(self.data, indent=2, ensure_ascii=False) + "\n")
        os.replace(temporary.name, self.staged)

    def publish(self):
        try:
            os.link(self.staged, self.output)
        except OSError as error:
            print(f"Could not publish to the new results file: {error}", file=sys.stderr)
            return False
        return True

    def check(self, name, test):
        entry = {"passed": False}
        self.data["checks"][name] = entry
        started = time.monotonic()
        try:
            test(entry)
            entry["passed"] = True
        except CHECK_ERRORS as error:
            entry["error"] = str(error)
        entry["duration_seconds"] = time.monotonic() - started
        self.save()
        print(f"{name}: {'pass' if entry['passed'] else entry['error']}", flush=True)
        return entry["passed"]

    def finish(self):
        data = self.data
        data["passed"] = not data.get("execution_error") and all(check["passed"] for check in data["checks"].values())
        if data["suite"] == "all":
            data["acceptance_passed"] = data["passed"] and not data["manual_checks"]
        data["finished_at"] = datetime.now(UTC).isoformat()
        self.save()


def no_input(_entry):
    raise CheckError("Desktop requires an unlocked console, Accessibility and input event access")


def run_desktop(args, preview, desktop, report):
    report.data["manual_checks"]["physical_japanese_ime"] = {
        "status": "unverified",
        "requires": "Physical kana and Return in the control NSTextView and Preview",
    }
    report.check("passive_show_and_100_updates", lambda e: desktop.with_receiver(
        lambda p, entry, _pid: verify_passive(p, entry), e
    ) if desktop.available else verify_passive(preview, e))
    desktop_checks = (
        ("finder_open_and_reopen", lambda e: verify_finder(preview, e)),
        ("english_and_russian_global_shortcut", lambda e: desktop.with_receiver(
            lambda p, entry, pid: verify_layout_hotkeys(p, entry, pid, args.enable_hotkeys), e
        )),
        ("native_editor_and_focus_restore", lambda e: desktop.with_receiver(verify_editor, e)),
    )
    for name, test in desktop_checks:
        passed = report.check(name, test if desktop.available else no_input)
        if passed and name == "english_and_russian_global_shortcut":
            sample = args.output.with_name(args.output.stem + "-after-hotkey-sample.txt")
            report.check("hidden_host_without_appkit_after_hotkey",
                         lambda e, sample=sample: verify_hidden_images(preview, e, sample))
    if args.suite == "desktop":
        report.check("gpui_answer_scroll_through_hide",
                     (lambda e: desktop.with_receiver(verify_desktop_scroll, e)) if desktop.available else no_input)


def run_session(args, preview, desktop, report):
    report.check("active_session_through_hide", lambda e: desktop.with_receiver(verify_session, e)
                 if desktop.available else verify_session(preview, e, None))
    if desktop.available:
        report.check("gpui_answer_scroll_through_hide", lambda e: desktop.with_receiver(
            lambda p, entry, _pid: verify_answer_scroll(p, entry), e
        ))

    def finish_session(entry):
        if not preview.status()["visible"]:
            preview.cli("show")
            preview.visible()
        session = preview.status()["session_pid"]
        entry["status"] = end_session(preview)
        require(
            session and entry["status"]["session_exit"]
            and entry["status"]["session_exit"]["pid"] == session
            and entry["status"]["session_exit"]["code"] == 0,
            f"No normal session exit after End: {entry['status']['session_exit']}",
        )
        entry["rss_before_hide"] = preview.rss()
        require(
            not any("FreelySession.app/" in p["image"] for p in entry["rss_before_hide"]["processes"]),
            "The session executable or its model worker survived End",
        )

    ended = report.check("end_reaps_session_and_stt", finish_session)
    # Desktop interaction is complete. The timed samples do not require a test window.
    if desktop.receiver:
        report.check("restore_before_rss", desktop.restore)
    if args.suite != "session" and ended:
        for index in range(1, CYCLES + 1):
            if not preview.status()["visible"]:
                preview.cli("show")
            # The first measured End was just verified above. Isolated runs
            # retire a fresh session and model worker before each later sample.
            if args.isolated_session and index > 1 and not report.check(
                f"session_cycle_{index:02d}", lambda e: repeat_fixture_session(preview, e)
            ):
                return
            report.check(f"rss_cycle_{index:02d}", lambda e, index=index: rss_cycle(preview, e, index))


def run_checks(args, preview, report):
    desktop = DesktopSession(preview)
    local_runtime = None

    def launch_preview(entry):
        nonlocal local_runtime
        evidence_id = secrets.token_hex(16) if args.fixture_images is not None or args.isolated_session else None
        if evidence_id is not None:
            entry["requested_fixture_run_id"] = evidence_id
        if args.local_profile:
            runtime = Path("/tmp") / f"freely-qa-{os.geteuid()}-{evidence_id}"
            runtime.mkdir(mode=0o700)
            local_runtime = (runtime, private_directory_identity(runtime))
            (runtime / "profile").mkdir(mode=0o700)
            if args.isolated_session:
                preview.fixture = runtime / "pcm"
                entry["input_pcm_sha256"] = stage_fixture_audio(args.fixture, preview.fixture)
        preview.launch(evidence_id)
        entry["status"] = preview.visible()

    def remove_local_runtime(_entry):
        runtime, identity = local_runtime
        require(private_directory_identity(runtime) == identity, "The local Preview profile changed ownership")
        shutil.rmtree(runtime)

    def unchanged(entry):
        entry["sha256"] = package_evidence(args.app)
        require(entry["sha256"] == report.data["checks"]["signed_package"]["sha256"],
                "The signed executables changed during verification")

    try:
        if args.suite == "startup":
            report.check("launchservices_open_and_reopen", lambda e: verify_launchservices(preview, e))
            sample = args.output.with_name(args.output.stem + "-hidden-host-sample.txt")
            report.check("hidden_host_without_appkit", lambda e: verify_hidden_images(preview, e, sample))
        elif not report.check("launch", launch_preview):
            return

        if args.fixture_images is not None:
            report.check("native_fixture_windows", lambda e: verify_fixture_windows(
                preview, e, args.fixture_images, local=args.local_fixture_snapshots,
                hosted_timed_window=args.hosted_timed_window,
            ))

        if args.suite in ("all", "desktop", "privacy") and desktop.preflight(report.data):
            desktop.available = report.check("desktop_receiver", desktop.start_receiver)
            if not desktop.available:
                desktop.restore_receiver()

        if args.suite in ("all", "desktop"):
            run_desktop(args, preview, desktop, report)
        if args.suite in ("all", "recovery"):
            report.check("rapid_visibility_timeout_and_crash_recovery", lambda e: verify_recovery(preview, e))
        if args.suite in ("all", "memory", "session"):
            run_session(args, preview, desktop, report)
        if args.suite in ("all", "privacy"):
            report.data["manual_checks"]["display_share_recipient"] = {
                "status": "unverified",
                "requires": "Remote participant verifies no Freely window, menu icon or fixture text with the hotkey and host restart",
            }
            report.check("private_display_share_local", (lambda e: desktop.with_receiver(
                lambda p, entry, pid: verify_display_share(p, entry, pid, args.enable_hotkeys and args.suite == "privacy"),
                e,
            )) if desktop.available else no_input)
    except CHECK_ERRORS as error:
        report.data["execution_error"] = str(error)
        print(f"execution_error: {error}", file=sys.stderr)
    finally:
        if desktop.original_input or desktop.receiver:
            report.check("restore_desktop", desktop.restore)
        cleaned = report.check("owned_process_cleanup", lambda _e: preview.cleanup())
        if local_runtime is not None and cleaned:
            report.check("private_profile_cleanup", remove_local_runtime)
        report.check("same_signed_release", unchanged)


def main():
    args = parse_arguments()
    if args.isolated_session:
        os.umask(0o077)
    with tempfile.TemporaryDirectory(prefix=".freely-preview-report-", dir=args.output.parent) as staging:
        report = Report(args, Path(staging))
        probe = Path(staging) / "desktop-probe"

        def prepare(evidence):
            evidence["sha256"] = package_evidence(args.app)
            evidence["os"] = command("/usr/bin/sw_vers", "-productVersion")
            if args.local_profile:
                help_text = command(executable(args.app), "--help")
                require(help_text.splitlines()[:1] == ["Freely Rust Preview"],
                        "The bundled launcher was not built for Freely Rust Preview")
            if args.isolated_session:
                verify_local_fixture_model(args.app, args.fixture_model_cache)
            elif args.fixture_images is None:
                compile_probe(probe)

        if report.check("signed_package", prepare):
            preview = Preview(args.app, probe, args.fixture, args.fixture_model_cache)
            run_checks(args, preview, report)
        report.finish()
        return 0 if report.publish() and report.data["passed"] else 1


if __name__ == "__main__":
    sys.exit(main())
