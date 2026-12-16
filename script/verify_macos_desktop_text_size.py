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
from pathlib import Path

from ci.macos_desktop import (
    CAPTURE,
    HOST,
    LAUNCHER,
    PANEL,
    ROOT,
    SWIFT_PROBE_TIMEOUT_SECONDS,
    MountedApp,
    absent,
    cleanup_preserving_failure,
    require,
    run,
    run_diagnostic,
)

SEED = ROOT / "crates/freely-storage/tests/fixtures/windows-upgrade-v1.json"


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def identity(path):
    info = path.lstat()
    return info.st_dev, info.st_ino, info.st_uid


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


def create_owned_setting(path, data, owned_settings):
    with path.open("xb") as stream:
        info = os.fstat(stream.fileno())
        owned_settings[path] = (info.st_dev, info.st_ino, info.st_uid)
        stream.write(data)


def remove_owned_settings(owned_settings):
    for path, original in owned_settings.items():
        if not absent(path):
            require(identity(path) == original, "The owned synthetic settings file changed")
            path.unlink()


def measure(app, profile, output, owned_settings):
    # The shortcut migration opens the settings writer even for an unbound
    # toggle. Create its lock first so cleanup can verify ownership after Quit.
    create_owned_setting(profile.with_name(".settings.lock"), b"", owned_settings)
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
            create_owned_setting(profile, expected, owned_settings)
        require(identity(profile) == owned_settings[profile] and profile.read_bytes() == expected,
                "The synthetic settings changed")
        before = app.launch()
        png = output / f"{stage}.png"
        capture_mode = "--desktop-welcome-size" if language == "en" else "--desktop-welcome-ru"
        pixels = json.loads(run("/usr/bin/swift", CAPTURE, capture_mode,
                                str(app.panel_pid), app.panel, png,
                                timeout=SWIFT_PROBE_TIMEOUT_SECONDS))
        app.require_same_panel(before)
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
            and info["CFBundleExecutable"] == "Freely" and info["CFBundleShortVersionString"] == "1.1.0",
            "Expected the Freely 1.1.0 Desktop bundle")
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
                               capture_output=True, text=True, check=False,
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
        remove_owned_settings(owned_settings)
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
    sys.exit(run_diagnostic(main, *sys.argv[1:]))
