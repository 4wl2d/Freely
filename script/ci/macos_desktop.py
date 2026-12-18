#!/usr/bin/env python3
"""Exercise the mounted Desktop app from a fresh macOS CI profile.

The process checks are shared with the optional text-size diagnostic. The
first-run capture can be unavailable. Launch, Hide, Show and Quit must work.
"""

import json
import os
import subprocess
import sys
import tempfile
import time
from contextlib import contextmanager
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
CAPTURE = ROOT / "script/capture_macos_ci_window.swift"
# A cold Swift invocation also compiles the ScreenCaptureKit and Vision probe.
SWIFT_PROBE_TIMEOUT_SECONDS = 90
PANEL = "Contents/Helpers/FreelyPanel.app/Contents/MacOS/FreelyPanel"
HOST = "Contents/Helpers/FreelyHost.app/Contents/MacOS/FreelyHost"
LAUNCHER = "Contents/MacOS/Freely"


class DiagnosticFailure(ValueError):
    def __init__(self, reason, operation=None):
        super().__init__(reason)
        self.operation = operation


def require(condition, message, operation=None):
    if not condition:
        raise DiagnosticFailure(message, operation)


def failure_details(error):
    if isinstance(error, DiagnosticFailure):
        details = {"reason": str(error)}
        if error.operation is not None:
            details["operation"] = error.operation
        return details
    if isinstance(error, subprocess.TimeoutExpired):
        return {"reason": "diagnostic_command_timed_out"}
    if isinstance(error, subprocess.CalledProcessError):
        return {"reason": "diagnostic_command_failed", "exitCode": error.returncode}
    if isinstance(error, OSError):
        return {"reason": "diagnostic_system_operation_failed"}
    if isinstance(error, (KeyError, TypeError, ValueError)):
        return {"reason": "invalid_diagnostic_data"}
    return {"reason": "unexpected_diagnostic_failure"}


@contextmanager
def cleanup_preserving_failure(cleanup):
    try:
        yield
    except BaseException as primary:
        try:
            cleanup()
        except Exception as secondary:  # noqa: BLE001 - never mask the original failure.
            primary.welcome_cleanup_failure = failure_details(secondary)
        raise
    else:
        cleanup()


def run(*args, timeout=20):
    return subprocess.run(args, check=True, capture_output=True, text=True, timeout=timeout).stdout


def absent(path):
    return not path.exists() and not path.is_symlink()


def wait_for(read, operation, timeout=8):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if result := read():
            return result
        time.sleep(0.1)
    raise DiagnosticFailure("diagnostic_wait_timed_out", operation)


def process(pid):
    require(type(pid) is int and pid > 0, "The mounted application returned an invalid PID")
    result = subprocess.run(
        ["/bin/ps", "-ww", "-p", str(pid), "-o", "uid=,comm="],
        capture_output=True, text=True, timeout=4, check=False,
    )
    if result.returncode == 1 and not result.stdout.strip() and not result.stderr.strip():
        return None
    result.check_returncode()
    fields = result.stdout.strip().split(maxsplit=1)
    require(len(fields) == 2, "Could not read the application process owner")
    return int(fields[0]), Path(fields[1]).resolve()


class MountedApp:
    def __init__(self, app):
        self.bundle = app
        self.launcher = app / LAUNCHER
        self.host = app / HOST
        self.panel = app / PANEL
        self.host_pid = None
        self.panel_pid = None
        self.start_requested = False
        self.welcome_stage = None

    def status(self, action="--status"):
        return json.loads(run(self.launcher, action))

    def require_host(self, pid, operation):
        current = process(pid)
        require(current is not None, "host_process_missing", operation)
        uid, executable = current
        require(uid == os.geteuid(), "host_uid_mismatch", operation)
        require(executable == self.host, "host_executable_mismatch", operation)

    def owned_status(self, status, operation):
        require(status is not None, "host_status_missing", operation)
        require(status["host_pid"] == self.host_pid, "host_status_pid_mismatch", operation)
        self.require_host(self.host_pid, operation)
        return status

    def launch(self, *, via_finder=False):
        require(self.status() is None, "A Freely Desktop host is already running")
        self.start_requested = True
        if via_finder:
            run("/usr/bin/open", "-n", self.bundle)
            status = wait_for(self.status, "wait_for_launch_services", timeout=20)
        else:
            status = self.status("--show")
        require(status is not None, "host_status_missing", "launch")
        self.require_host(status["host_pid"], "launch")
        self.host_pid = status["host_pid"]
        return self.wait_for_panel()

    def wait_for_panel(self):
        def visible():
            current = self.owned_status(self.status(), "wait_for_visible_panel")
            require(current["session_pid"] is None and not current["display_share"]["active"],
                    "The mounted Desktop must remain in idle setup")
            if current["visible"] and current["panel_pid"]:
                return current
            return None

        current = wait_for(visible, "wait_for_visible_panel", timeout=20)
        self.panel_pid = current["panel_pid"]
        require(process(self.panel_pid) == (os.geteuid(), self.panel),
                "The visible panel does not match the mounted bundle")
        return current

    def hide_and_reopen(self, before):
        self.require_same_panel(before)
        prior_pid = self.panel_pid
        hidden = self.owned_status(self.status("--hide"), "hide")

        def concealed():
            state = self.owned_status(self.status(), "wait_for_hide")
            require(state["session_pid"] is None and state["revision"] == hidden["revision"] == before["revision"] + 1,
                    "unexpected_host_change", "wait_for_hide")
            require(not state["desired_visible"] and state["panel_pid"] == prior_pid
                    and state["panel_exit"] is None and not state["display_share"]["active"]
                    and process(prior_pid) == (os.geteuid(), self.panel),
                    "panel_changed_during_hide", "wait_for_hide")
            return not state["visible"]

        wait_for(concealed, "wait_for_hide")
        self.owned_status(self.status("--show"), "reopen")
        current = self.wait_for_panel()
        require(current["panel_pid"] == prior_pid and current["revision"] == hidden["revision"] + 1
                and current["desired_visible"] and current["panel_exit"] is None,
                "panel_changed_during_show", "reopen")
        return current

    def require_same_panel(self, before):
        after = self.owned_status(self.status(), "after_window_capture")
        require(all(before[key] == after[key] for key in ("host_pid", "panel_pid", "revision"))
                and after["visible"] and after["session_pid"] is None and not after["display_share"]["active"]
                and process(self.panel_pid) == (os.geteuid(), self.panel),
                "The mounted Desktop changed during window capture")

    def quit(self):
        if not self.start_requested:
            return
        require(self.host_pid is not None, "Could not confirm ownership after the Desktop launch request")
        status = self.owned_status(self.status(), "quit")
        require(status["session_pid"] is None, "unexpected_active_meeting", "quit")
        self.status("--quit")
        # An exiting host can still accept a status connection after its
        # event loop has stopped replying. Observe both owned processes first,
        # then check for a successor without sending a second Quit.
        wait_for(lambda: process(self.host_pid) is None
                 and (self.panel_pid is None or process(self.panel_pid) is None),
                 "wait_for_owned_exit")
        require(self.status() is None, "unexpected_host_change", "wait_for_owned_exit")
        self.start_requested = False
        self.host_pid = None
        self.panel_pid = None


def capture_first_run(app, before, profile, temporary):
    require(absent(profile), "Expected a fresh Desktop profile")
    evidence = Path(tempfile.mkdtemp(prefix="freely-first-run.", dir=temporary))
    png = evidence / "Freely-first-run.png"
    run("/usr/bin/swift", CAPTURE, str(app.panel_pid), app.panel, png,
        timeout=SWIFT_PROBE_TIMEOUT_SECONDS)
    app.require_same_panel(before)
    require(absent(profile) and png.is_file() and not png.is_symlink() and png.stat().st_size,
            "First-run profile or window changed")
    with Path(os.environ["GITHUB_OUTPUT"]).open("a", encoding="utf-8") as outputs:
        print(f"first_run_png={png}", file=outputs)


def smoke(bundle):
    temporary = Path(os.environ["RUNNER_TEMP"]).resolve(strict=True)
    bundle = bundle.resolve(strict=True)
    require(sys.platform == "darwin" and os.environ.get("GITHUB_ACTIONS") == "true"
            and os.environ.get("FREELY_CI_RUNNER_ENVIRONMENT") == "github-hosted"
            and bundle.is_relative_to(temporary), "Expected a mounted product on a hosted Mac")
    profile = Path.home() / "Library/Application Support/Freely/Desktop/settings.json"
    require(absent(profile), "Expected a fresh Desktop profile")
    app = MountedApp(bundle)
    with cleanup_preserving_failure(app.quit):
        before = app.launch(via_finder=True)
        try:
            capture_first_run(app, before, profile, temporary)
        except (OSError, subprocess.SubprocessError, ValueError):
            print("::notice::Optional macOS first-run window image was not collected.")
        app.hide_and_reopen(before)
    print("Verified mounted Desktop host, same-panel Hide and Show, and clean exit.")


def run_diagnostic(check, *args):
    """Return only classified details to CI. Child errors may contain account data."""
    try:
        return check(*args) or 0
    except Exception as error:  # noqa: BLE001 - redact unexpected failures at the CLI boundary.
        details = failure_details(error)
        if stage := getattr(error, "welcome_stage", None):
            details["stage"] = stage
        if cleanup := getattr(error, "welcome_cleanup_failure", None):
            details["cleanup"] = cleanup
        print(json.dumps(details), file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(run_diagnostic(lambda: smoke(Path(sys.argv[1]))))
