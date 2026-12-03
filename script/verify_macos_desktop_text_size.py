#!/usr/bin/env python3
"""Measure the mounted Desktop welcome at 100%, 200%, and after relaunch."""

import hashlib
import json
import math
import os
import plistlib
import pwd
import shutil
import subprocess
import sys
import time
from contextlib import contextmanager
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
CAPTURE = ROOT / "script/capture_macos_ci_window.swift"
# A cold Swift invocation also compiles the ScreenCaptureKit and Vision probe.
SWIFT_PROBE_TIMEOUT_SECONDS = 90
SEED = ROOT / "crates/freely-storage/tests/fixtures/windows-upgrade-v1.json"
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
        except Exception as secondary:
            primary.welcome_cleanup_failure = failure_details(secondary)
        raise
    else:
        cleanup()


def run(*args, timeout=20):
    return subprocess.run(args, check=True, capture_output=True, text=True, timeout=timeout).stdout


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def absent(path):
    return not path.exists() and not path.is_symlink()


def identity(path):
    info = path.lstat()
    return info.st_dev, info.st_ino, info.st_uid


def wait_for(read, operation):
    deadline = time.monotonic() + 8
    while time.monotonic() < deadline:
        if result := read():
            return result
        time.sleep(0.1)
    raise DiagnosticFailure("diagnostic_wait_timed_out", operation)


def process(pid):
    require(type(pid) is int and pid > 0, "The mounted application returned an invalid PID")
    result = subprocess.run(
        ["/bin/ps", "-ww", "-p", str(pid), "-o", "uid=,comm="],
        capture_output=True, text=True, timeout=4,
    )
    if result.returncode == 1 and not result.stdout.strip() and not result.stderr.strip():
        return None
    result.check_returncode()
    fields = result.stdout.strip().split(maxsplit=1)
    require(len(fields) == 2, "Could not read the application process owner")
    return int(fields[0]), Path(fields[1]).resolve()


def settings(percent, language):
    document = json.loads(SEED.read_bytes())
    require(document["format"] == "freely-desktop" and document["schemaVersion"] == 1,
            "The synthetic Desktop settings fixture must use schema version 1")
    document["interfaceLanguage"] = language
    preferences = document["preferences"]
    preferences["onboardingCompleted"] = False
    preferences["audio"]["microphoneEnabled"] = False
    preferences["audio"]["systemAudioEnabled"] = False
    document["appearance"] = {"textSizePercent": percent}
    return json.dumps(document).encode("utf-8")


def verify_scale(stages):
    baseline, scaled, relaunched = [stage["pixels"] for stage in stages]
    require(len({(row["width"], row["height"]) for row in (baseline, scaled, relaunched)}) == 1,
            "The captured window dimensions changed between samples")
    heights = [row["titleHeightPx"] for row in (baseline, scaled, relaunched)]
    require(all(math.isfinite(height) and height > 0 for height in heights),
            "The welcome title does not have a measured pixel height")
    require(heights[1] / heights[0] >= 1.6 and heights[2] / heights[0] >= 1.6,
            "The welcome title is less than 1.6 times taller at 200%")
    require(abs(heights[2] - heights[1]) <= max(2, heights[1] * 0.12),
            "The measured welcome title changed after reopening the 200% profile")


class MountedApp:
    def __init__(self, app):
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

    def launch(self):
        require(self.status() is None, "A Freely Desktop host is already running")
        self.start_requested = True
        status = self.status("--show")
        require(status is not None, "host_status_missing", "launch")
        pid = status["host_pid"]
        self.require_host(pid, "launch")
        self.host_pid = pid

        def visible():
            current = self.owned_status(self.status(), "wait_for_visible_panel")
            require(current["session_pid"] is None and not current["display_share"]["active"],
                    "The mounted Desktop must remain in idle setup")
            if current["visible"] and current["panel_pid"]:
                return current
            return None

        current = wait_for(visible, "wait_for_visible_panel")
        self.panel_pid = current["panel_pid"]
        require(process(self.panel_pid) == (os.geteuid(), self.panel),
                "The visible panel does not match the mounted bundle")
        return current

    def quit(self):
        if not self.start_requested:
            return
        require(self.host_pid is not None, "Could not confirm ownership after the Desktop launch request")
        self.owned_status(self.status(), "quit")
        self.status("--quit")
        wait_for(lambda: self.status() is None and process(self.host_pid) is None
                 and (self.panel_pid is None or process(self.panel_pid) is None),
                 "wait_for_owned_exit")
        self.start_requested = False
        self.host_pid = None
        self.panel_pid = None


def measure(app, profile, output, owned_settings):
    stages = []
    previous = None
    for stage, percent, language in (
        ("baseline", 100, "en"), ("scaled", 200, "en"), ("relaunched", 200, "en"),
        ("welcome-ru", 100, "ru"),
    ):
        app.welcome_stage = stage
        expected = settings(percent, language)
        if previous != expected:
            if previous is not None:
                require(identity(profile) == owned_settings[profile] and profile.read_bytes() == previous,
                        "The synthetic settings changed before the next launch")
                profile.unlink()
            with profile.open("xb") as stream:
                owned_settings[profile] = identity(profile)
                stream.write(expected)
        require(identity(profile) == owned_settings[profile] and profile.read_bytes() == expected,
                "The synthetic settings changed")
        before = app.launch()
        png = output / f"{stage}.png"
        capture_mode = "--desktop-welcome-size" if language == "en" else "--desktop-welcome-ru"
        pixels = json.loads(run("/usr/bin/swift", CAPTURE, capture_mode,
                                str(app.panel_pid), app.panel, png,
                                timeout=SWIFT_PROBE_TIMEOUT_SECONDS))
        after = app.owned_status(app.status(), "after_window_capture")
        require(all(before[key] == after[key] for key in ("host_pid", "panel_pid", "revision"))
                and after["visible"] and after["session_pid"] is None and not after["display_share"]["active"]
                and process(app.panel_pid) == (os.geteuid(), app.panel),
                "The mounted Desktop changed during window capture")
        require(identity(profile) == owned_settings[profile] and profile.read_bytes() == expected,
                "Freely modified the synthetic settings")
        stages.append({"stage": stage, "percent": percent, "language": language,
                       "hostPid": app.host_pid, "panelPid": app.panel_pid,
                       "settingsSha256": digest(profile), "image": png.name, "imageSha256": digest(png),
                       "pixels": pixels})
        app.quit()
        require(identity(profile) == owned_settings[profile] and profile.read_bytes() == expected,
                "Freely modified the synthetic settings on exit")
        previous = expected
        if stage == "relaunched":
            verify_scale(stages)
    require(len({row["hostPid"] for row in stages}) == 4, "Each stage requires a fresh Desktop host")
    return stages[:3], stages[3]


def main(app_path, output_path):
    require(sys.platform == "darwin" and os.environ.get("GITHUB_ACTIONS") == "true"
            and os.environ.get("FREELY_CI_RUNNER_ENVIRONMENT") == "github-hosted",
            "The Desktop text-size diagnostic requires a GitHub-hosted macOS runner")
    home = Path.home().resolve(strict=True)
    require(home == Path(pwd.getpwuid(os.geteuid()).pw_dir).resolve() and os.geteuid() != 0,
            "The runner must use its own non-root macOS login")
    temp = Path(os.environ["RUNNER_TEMP"]).resolve(strict=True)
    bundle = Path(app_path).resolve(strict=True)
    output = Path(output_path)
    require(bundle.is_relative_to(temp) and output.parent.resolve(strict=True) == temp,
            "Use the mounted Desktop and a new evidence directory below RUNNER_TEMP")
    with (bundle / "Contents/Info.plist").open("rb") as stream:
        info = plistlib.load(stream)
    require(info["CFBundleIdentifier"] == "local.freely.app"
            and info["CFBundleExecutable"] == "Freely" and info["CFBundleShortVersionString"] == "1.0.0",
            "Expected the Freely 1.0.0 Desktop bundle")
    run("/usr/bin/codesign", "--verify", "--deep", "--strict", bundle)
    app = MountedApp(bundle)
    require(all(path.is_file() and path.resolve() == path for path in (app.launcher, app.host, app.panel)),
            "Expected the exact mounted executables")
    config = home / "Library/Application Support"
    require(config.resolve(strict=True) == config and config.stat().st_uid == os.geteuid(),
            "Expected the runner's own Application Support directory")
    profile_root = config / "Freely"
    runtime = Path("/private/tmp") / f"freely-desktop-{os.geteuid()}"
    require(all(map(absent, (profile_root, runtime, output))),
            "A Freely profile, runtime or evidence path already exists")
    # The existing helper checks Screen Recording without requesting it.
    preflight = subprocess.run(["/usr/bin/swift", CAPTURE, "--local-preview-preflight"],
                               capture_output=True, text=True,
                               timeout=SWIFT_PROBE_TIMEOUT_SECONDS)
    if preflight.returncode:
        if "Screen Recording is not already authorized" in preflight.stderr:
            print("Desktop text-size diagnostic unavailable because window capture is not already authorized")
            return 77
        preflight.check_returncode()
    os.umask(0o077)
    owned = {}
    owned_settings = {}
    desktop = profile_root / "Desktop"

    def cleanup():
        app.quit()
        for path, original in owned.items():
            require(identity(path) == original, "An owned diagnostic directory changed")
        for path, original in owned_settings.items():
            if not absent(path):
                require(identity(path) == original, "The owned synthetic settings file changed")
                path.unlink()
        if profile_root in owned:
            for path in (desktop / "Shell", desktop, profile_root):
                if not absent(path):
                    path.rmdir()
        if runtime in owned:
            shutil.rmtree(runtime)

    try:
        with cleanup_preserving_failure(cleanup):
            for path in (profile_root, runtime):
                path.mkdir(mode=0o700)
                owned[path] = identity(path)
            desktop.mkdir(mode=0o700)
            output.mkdir(mode=0o700)
            hashes = {name: digest(bundle / name) for name in (LAUNCHER, HOST, PANEL)}
            stages, russian_welcome = measure(app, desktop / "settings.json", output, owned_settings)
            require(all(digest(bundle / name) == value for name, value in hashes.items()),
                    "The mounted Desktop executables changed")
    except Exception as error:
        error.welcome_stage = app.welcome_stage
        raise

    with (output / "receipt.json").open("x", encoding="utf-8") as stream:
        json.dump({"schemaVersion": 1, "workflowCheckout": os.environ["GITHUB_SHA"],
                   "bundleExecutableSha256": hashes, "scope": "hosted-desktop-welcome-profile", "passed": True,
                   "stages": stages, "russianWelcome": russian_welcome}, stream, indent=2)
        stream.write("\n")
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main(*sys.argv[1:]))
    except Exception as error:
        details = failure_details(error)
        if stage := getattr(error, "welcome_stage", None):
            details["stage"] = stage
        if cleanup := getattr(error, "welcome_cleanup_failure", None):
            details["cleanup"] = cleanup
        print(json.dumps(details), file=sys.stderr)
        sys.exit(1)
