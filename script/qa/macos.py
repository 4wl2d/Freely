#!/usr/bin/env python3
"""Run the actual macOS bundle inside a fresh, offline, silent Tart guest."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import plistlib
import re
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
IMAGES = {
    "15": ("ghcr.io/cirruslabs/macos-sequoia-base@sha256:"
           "9221c8e58f8c16d20571fd17ea6ede7655cfb0256a9a5efc947bf81280949738"),
    "26": ("ghcr.io/cirruslabs/macos-tahoe-base@sha256:"
           "f747a1980f560701c3f91ea5559371df4d12d2ff78a4b0bf34ba2d48135bb51a"),
}
SHARE = "/Volumes/My Shared Files/Input"
WHISPER = "ggml-base-q5_1.bin"


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def configuration(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app", type=Path, required=True, help="Path printed by build_and_run.sh --build-only")
    parser.add_argument("--upgrade-from", type=Path, metavar="FREELY_APP",
                        help="Open a 1.0.0 copy in the guest first and upgrade its synthetic shortcut profile")
    parser.add_argument("--locked-position", action="store_true",
                        help="Start with a locked, unfinished setup and current shortcuts")
    parser.add_argument("--narrow", action="store_true",
                        help="Check a locked 520-point panel alongside an offline update notice")
    parser.add_argument("--tart", default="tart", help="Tart executable (tested with 2.43.0)")
    parser.add_argument("--macos", choices=IMAGES, default="15", help="Pinned macOS guest, default 15")
    parser.add_argument("--output", type=Path, help="New private evidence directory")
    parser.add_argument("--scenario", choices=("smoke", "guide", "meeting", "transcription-only", "deny-audio"),
                        default="smoke")
    parser.add_argument("--cycles", type=int, default=6, choices=range(1, 101), metavar="1..100")
    parser.add_argument("--hidden-minutes", type=int, default=0, choices=range(61), metavar="0..60",
                        help="Keep the meeting hidden and require a new transcript sample every minute")
    speech = parser.add_mutually_exclusive_group()
    speech.add_argument("--whisper", type=Path, help="Local ggml-base-q5_1.bin for meeting scenarios")
    speech.add_argument("--parakeet", type=Path, help="Installed public Parakeet model directory")
    parser.add_argument("--input-test", type=Path, help="Built spike_b_gpui for the guest editor test")
    providers = parser.add_mutually_exclusive_group()
    providers.add_argument("--llama", type=Path, help="Unpacked macOS arm64 llama.cpp binary directory")
    providers.add_argument("--ollama", type=Path, help="Unpacked macOS arm64 Ollama CLI directory")
    providers.add_argument("--lm-studio", type=Path, help="Pinned full macOS arm64 llmster archive")
    providers.add_argument("--custom", choices=("key", "no-key"), help="Exercise a custom loopback endpoint and auth mode")
    parser.add_argument("--gguf", type=Path, help="Local text model for the selected server")
    parser.add_argument("--vault-tests", type=Path, nargs=2, metavar=("LLM", "API"),
                        help="Run the two compiled freely-llm test binaries against the guest Keychain")
    parser.add_argument("--text-size", type=int, choices=(100, 200), default=100)
    parser.add_argument("--dark", action="store_true", help="Check the panel in Dark Mode in the guest")
    parser.add_argument("--conflict", action="store_true",
                        help="Test a competing shortcut and, for locked profiles, a busy settings writer")
    parser.add_argument("--idle-samples", action="store_true",
                        help="Measure native guest RSS at +2 and +30 seconds after a transcription-only End and Hide")
    parser.add_argument("--microphone", type=Path, help="Use the pinned BlackHole 2ch installer in the guest for microphone input")
    parser.add_argument("--prepare", action="store_true", help="Allow the initial pinned image download (~26 GB)")
    parser.add_argument("--language", choices=("en", "ru"), default="en")
    options = parser.parse_args(argv)
    if options.narrow:
        if options.scenario != "smoke" or options.upgrade_from:
            parser.error("The narrow layout check uses a current smoke profile.")
        options.locked_position = True
    if options.scenario == "guide":
        if not options.parakeet or options.microphone or options.upgrade_from:
            parser.error("Guide checks use --parakeet with a current locked profile and no microphone installer.")
        options.locked_position = True
    if options.scenario != "smoke" and not (options.whisper or options.parakeet):
        parser.error("Meeting scenarios need --whisper or --parakeet.")
    if bool(options.gguf) != bool(options.llama or options.ollama or options.lm_studio):
        parser.error("Supply a server directory and --gguf together.")
    if (options.gguf or options.custom) and options.scenario != "meeting":
        parser.error("Use --scenario meeting to test the local provider.")
    if options.scenario == "smoke" and (options.microphone or options.whisper or options.parakeet):
        parser.error("Smoke tests do not need audio inputs or models.")
    if (options.language != "en" or options.text_size != 100) and options.scenario not in ("smoke", "guide"):
        parser.error("Run alternate layouts with --scenario smoke or guide.")
    if options.idle_samples and options.scenario != "transcription-only":
        parser.error("Use --scenario transcription-only with --idle-samples.")
    if options.hidden_minutes and options.scenario not in ("meeting", "transcription-only"):
        parser.error("A sustained hidden meeting needs a successful capture scenario.")
    if options.upgrade_from and options.text_size != 100:
        parser.error("Run the large-text profile and the shortcut upgrade separately.")
    return options


def stage_bundle(source, destination, expected_version=None):
    app = source.expanduser().resolve(strict=True)
    if app.name != "Freely.app" or not (app / "Contents/MacOS/Freely").is_file():
        raise ValueError("Expected a built Freely.app")
    if expected_version:
        info = plistlib.loads((app / "Contents/Info.plist").read_bytes())
        if (info.get("CFBundleIdentifier") != "local.freely.app"
                or info.get("CFBundleShortVersionString") != expected_version):
            raise ValueError(f"Expected Freely {expected_version} for the upgrade journey")
    subprocess.run(["/usr/bin/codesign", "--verify", "--deep", "--strict", app], check=True)
    shutil.copytree(app, destination, symlinks=True)
    return {str(p.relative_to(destination)): sha256(p)
            for p in destination.glob("**/MacOS/Freely*") if p.is_file()}


def upgrade_shortcuts():
    # Reproduce the 1.0 Desktop bindings, including the unassigned action.
    # Never open a user's settings, even in an upgrade test.
    legacy = (("startStopSession", 18, 7), ("toggleOverlay", 49, 6), ("answerNow", 20, 7),
              ("captureAnalyze", 21, 7), ("expandCollapse", 23, 7), ("clearAnswer", 22, 7),
              ("pinUnpin", 26, 7), ("pauseResumeMicrophone", 28, 7),
              ("pauseResumeSystemAudio", 25, 7), ("endSession", 29, 7), ("focusQuestion", 36, 6))
    return [{"action": action, "chord": {"keyCode": code, "modifiers": modifiers}}
            for action, code, modifiers in legacy] + [{"action": "togglePresentationUI"}]


def stage(options, directory, token):
    """Never share the checkout, the host's home or a live Freely profile."""
    bundle = stage_bundle(options.app, directory / "Freely.app", "1.1.0" if options.upgrade_from else None)
    for name in ("FreelyProbe.swift", "journey.py", "provider.py"):
        shutil.copyfile(HERE / name, directory / name)
    if options.idle_samples:
        shutil.copyfile(ROOT / "script/measure_macos_hidden_idle.py", directory / "measure_macos_hidden_idle.py")
    (directory / "qa-token").write_text(token)
    config = {"scenario": options.scenario, "cycles": options.cycles, "language": options.language,
              "macos": options.macos,
              "provider": "none" if options.scenario != "meeting" else "fixture",
              "text_size": options.text_size, "vault_tests": bool(options.vault_tests),
              "idle_samples": options.idle_samples, "input_test": bool(options.input_test),
              "hidden_minutes": options.hidden_minutes, "dark": options.dark,
              "conflict": options.conflict, "microphone": bool(options.microphone),
              "bundle": bundle}
    if options.upgrade_from:
        config["upgrade_from"] = stage_bundle(options.upgrade_from, directory / "previous.app", "1.0.0")
    if options.vault_tests:
        for name, path in zip(("llm", "api"), options.vault_tests, strict=True):
            shutil.copy2(path, directory / name)
    if options.input_test:
        shutil.copy2(options.input_test, directory / "input-test")
    if options.microphone:
        installer = directory / "loopback.pkg"
        shutil.copyfile(options.microphone, installer)
        if sha256(installer) != "57b540f27a3e29c37e310e01bee0fdfab76733087e47f997ef9dccf851400dcf":
            raise ValueError("Expected the signed BlackHole2ch 0.7.1 package")
    if options.locked_position or options.text_size != 100 or options.upgrade_from:
        config["locked_position"] = True
        sys.path.insert(0, str(ROOT / "script"))
        from verify_macos_desktop_text_size import settings
        profile = json.loads(settings(options.text_size, options.language))
        prefs = profile["preferences"]
        prefs["panel"]["positionLocked"] = True
        if options.narrow:
            config["narrow"] = True
            prefs["panel"]["geometries"] = [dict(displayID=1, expanded=True, x=180, y=180,
                                                   width=520, height=520)]
        prefs["shortcuts"] = upgrade_shortcuts()
        if not options.upgrade_from:
            toggle = next(v for v in prefs["shortcuts"] if v["action"] == "toggleOverlay")
            toggle["chord"] = {"keyCode": 42, "modifiers": 1}
            prefs["audio"]["microphoneEnabled"] = True
        if options.text_size == 100:
            profile.pop("appearance")
        (directory / "settings.json").write_text(json.dumps(profile))
    if options.whisper:
        catalog = json.loads((ROOT / "crates/freely-stt/models/whisper-cpu.json").read_text())
        row = next(v for v in catalog["models"] if v["profile"] == "base" and v["precision"] == "q5_1")
        shutil.copyfile(options.whisper, directory / WHISPER)
        if sha256(directory / WHISPER) != row["sha256"]:
            raise ValueError("Whisper model does not match the application manifest")
        config["whisper_revision"] = catalog["revision"]
    if options.parakeet:
        # Use the same pin as the application. No other files from the
        # source folder, such as a developer's profile, enter the guest.
        manifest = json.loads((ROOT / "Resources/Models/macos-parakeet-v3.json").read_text())
        for row in manifest["files"]:
            relative = Path(row["path"])
            if relative.is_absolute() or ".." in relative.parts:
                raise ValueError("Unsafe model path")
            target = directory / "parakeet" / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(options.parakeet / relative, target)
            if sha256(target) != row["sha256"]:
                raise ValueError("Parakeet model does not match the application manifest")
        config["parakeet"] = manifest["id"] + "-" + manifest["revision"]
    if options.custom:
        config["provider"] = "custom-" + options.custom
    elif options.lm_studio:
        sys.path.insert(0, str(ROOT / "script"))
        from verify_hosted_lm_studio import ARCHIVE_SHA512, ARCHIVE_BYTES, MODEL_SHA256
        archive = directory / "llmster.tar.gz"
        shutil.copyfile(options.lm_studio, archive)
        with archive.open("rb") as stream:
            if archive.stat().st_size != ARCHIVE_BYTES or hashlib.file_digest(stream, "sha512").hexdigest() != ARCHIVE_SHA512:
                raise ValueError("Expected the project-pinned llmster archive")
        if sha256(options.gguf) != MODEL_SHA256:
            raise ValueError("Use the pinned Qwen 0.5B model for the LM Studio fixture")
        config["provider"] = "lm-studio"
    elif options.gguf:
        source = (options.llama or options.ollama).resolve(strict=True)
        binary = "llama-server" if options.llama else "ollama"
        if not (source / binary).is_file():
            raise ValueError(f"Missing {binary} in server directory")
        target = directory / "provider"
        target.mkdir()
        # Only copy executable code and its runtime libraries. In particular,
        # a directory containing a CLI may also contain account settings.
        for path in source.iterdir():
            if path.name in (binary, "llama-server") or path.suffix in (".dylib", ".so", ".metallib"):
                if path.resolve(strict=True).parent != source:
                    raise ValueError("Unexpected dependency outside the provider directory")
                shutil.copy2(path, target / path.name)
        config["provider"] = binary
    if options.gguf:
        shutil.copyfile(options.gguf, directory / "answer.gguf")
        config["gguf_sha256"] = sha256(directory / "answer.gguf")
    (directory / "config.json").write_text(json.dumps(config))
    return config


def run_command(tart, name, directory, fd):
    # No host-graphics fallback. Tart maps this audio configuration to one
    # null output in the guest, with neither host speakers nor a microphone.
    return [tart, "run", name, "--no-graphics", "--no-audio", "--no-clipboard",
            "--no-usb-accessories", "--net-fd", str(fd), f"--dir=Input:{directory}:ro"]


def discard_network(sock, vm):
    # Drain guest Ethernet frames without forwarding them to any network.
    sock.settimeout(1)
    while vm.poll() is None:
        try:
            sock.recv(65536)
        except TimeoutError:
            continue
        except OSError:
            break


def write_overview(directory, config):
    """Index the guest's images and observable transitions without copying free text."""
    report = directory / "result.json"
    try:
        result = json.loads(report.read_text()) if report.exists() else {}
    except (UnicodeError, json.JSONDecodeError):
        # A guest that stopped during collection can leave a partial file.
        # Keep the existing failure and link the available screenshots.
        result = {}
    events = result.get("events", [])
    outcome = "Passed" if result.get("passed") is True else "Incomplete"
    provider = {"none": "No answer provider", "fixture": "Simulated local server",
                "custom-key": "Simulated endpoint with a test key",
                "custom-no-key": "Simulated endpoint without a key",
                "llama-server": "llama.cpp", "ollama": "Ollama", "lm-studio": "LM Studio"}[config["provider"]]
    version = next((e["os"] for e in events if e.get("stage") == "first-launch"
                    and re.fullmatch(r"[0-9.]+", str(e.get("os", "")))), config.get("macos", ""))
    cycles = config["cycles"]
    unit = "cycle" if cycles == 1 else "cycles"
    lines = [f"# Freely · {config['scenario'].replace('-', ' ').capitalize()}", "",
             f"**{outcome}** · macOS {version} · {provider} · {cycles} hide/show {unit} per phase",
             "", "[Run configuration and binary hashes](run.json) · [VM log](guest.log)"]
    if report.exists():
        lines[-1] += " · [Events](result.json)"
    if (directory / "failure.txt").exists():
        lines.extend(["", "[Failure details](failure.txt)"])
    if any(e.get("stage") == "guest-idle-sample" and not e.get("within_limit") for e in events):
        lines.extend(["", "**Memory target exceeded.** The journey result covers application behavior. "
                      "The guest's idle RSS exceeded 30 MiB."])
    images = [p.name for p in sorted(directory.glob("*.png"))
              if re.fullmatch(r"[a-zA-Z0-9-]+\.png", p.name) and p.name != "desktop.png"]
    if images:
        lines.extend(["", "## Rendered windows", ""])
        for name in sorted(images, key=lambda name: name != "failure.png"):
            lines.append(f"- [{name[:-4].replace('-', ' ')}]({name})")
    lines.extend(["", "## Native observations", "",
                  "| Event | Host | Panel | Meeting | Revision | Visible | Segments | Last final (s) |",
                  "| --- | ---: | ---: | ---: | ---: | --- | ---: | ---: |"])
    for event in events:
        stage = event.get("stage", "")
        if not re.fullmatch("[a-z0-9-]+", stage):
            continue
        if stage == "guest-idle-sample":
            rss = event.get("total_rss_bytes")
            if type(rss) is int:
                verdict = "within target" if event.get("within_limit") else "above target"
                lines.append(f"| Idle RSS · {rss / 1048576:.1f} MiB · {verdict} | | | | | | | |")
        elif stage in ("quit", "permission-denied", "permission-granted"):
            lines.append(f"| {stage.replace('-', ' ')} | | | | | | | |")
        elif "revision" in event:
            cells = [stage.replace("-", " ")]
            for field in ("host_pid", "panel_pid", "session_pid", "revision", "visible",
                          "transcript_segments", "latest_final_start_seconds"):
                value = event.get(field)
                cells.append(str(value) if type(value) in (int, bool) else "—")
            lines.append("| " + " | ".join(cells) + " |")
    (directory / "overview.md").write_text("\n".join(lines) + "\n")


class Guest:
    def __init__(self, options, output):
        self.name = "freely-" + secrets.token_hex(8)
        self.image = IMAGES[options.macos]
        self.tart = shutil.which(str(options.tart))
        if not self.tart:
            raise ValueError("Install Tart or supply --tart /path/to/tart")
        cache = Path.home() / "Library/Caches/Freely-QA/tart"
        self.env = dict(os.environ, TART_HOME=os.environ.get("FREELY_QA_TART_HOME", str(cache)),
                        TART_NO_AUTO_PRUNE="1", TART_NO_TELEMETRY="1", CI="1")
        Path(self.env["TART_HOME"]).mkdir(parents=True, exist_ok=True, mode=0o700)
        self.output = output
        self.proc = None

    def command(self, *args, timeout=60, **kwargs):
        return subprocess.run([self.tart, *args], env=self.env, check=True,
                              timeout=timeout, **kwargs)

    def execute(self, *args, **kwargs):
        if self.proc is None or self.proc.poll() is not None:
            raise RuntimeError("Test guest stopped")
        return self.command("exec", self.name, *args, **kwargs)

    def provision(self, prepare):
        inventory = json.loads(self.command("list", "--format", "json", capture_output=True).stdout)
        if not prepare and not any(item["Name"] == self.image for item in inventory):
            raise ValueError("Pinned guest is not cached. Use --prepare once to download it.")
        self.command("clone", self.image, self.name, timeout=3600)

    def boot(self, directory, network, log):
        self.command("set", self.name, "--cpu", "5", "--memory", "8192", "--display", "1440x900px@72")
        fd = network.fileno()
        self.proc = subprocess.Popen(run_command(self.tart, self.name, directory, fd),
                                     env=self.env, pass_fds=(fd,), stdin=subprocess.DEVNULL,
                                     stdout=log, stderr=subprocess.STDOUT)

    def wait_for_login(self):
        deadline = time.monotonic() + 150
        while time.monotonic() < deadline:
            try:
                self.execute("/bin/sh", "-c",
                             'case "$(sysctl -n hw.model)" in VirtualMac*) ;; *) exit 1;; esac\n'
                             'test "$(stat -f %Su /dev/console)" = "$(id -un)" && '
                             f'test -r "{SHARE}/qa-token"', timeout=6, capture_output=True)
                return
            except (subprocess.TimeoutExpired, subprocess.CalledProcessError):
                time.sleep(1)
        raise TimeoutError("The guest never established an isolated graphical session")

    def collect(self):
        # Never extract an archive supplied by a guest onto the host.
        listing = self.execute("/bin/ls", "-1", "/tmp/freely-results", capture_output=True)
        for name in listing.stdout.decode().splitlines():
            if not name.endswith((".png", ".json", ".txt")) or not name.replace("-", "").replace(".", "").isalnum():
                continue
            with (self.output / name).open("xb") as stream:
                self.execute("/bin/cat", "/tmp/freely-results/" + name, stdout=stream)

    def cleanup(self):
        if self.proc is not None:
            if self.proc.poll() is None:
                self.command("stop", self.name, "--timeout", "10", timeout=30)
            self.proc.wait(timeout=30)
        self.command("delete", self.name)


def main():
    options = configuration()
    if platform.system() != "Darwin" or platform.machine() != "arm64":
        raise SystemExit("The isolated native test requires Apple Silicon macOS")
    os.umask(0o077)
    output = options.output or ROOT / "target/qa" / time.strftime("%Y%m%d-%H%M%S")
    output = output.resolve()
    output.mkdir(parents=True, mode=0o700)
    print(f"Evidence in {output}", flush=True)
    guest = Guest(options, output)
    token = secrets.token_hex(32)
    with tempfile.TemporaryDirectory(prefix="freely-qa-") as scratch:
        directory = Path(scratch)
        config = stage(options, directory, token)
        (output / "run.json").write_text(json.dumps({**config, "image": guest.image}, indent=2))
        guest.provision(options.prepare)
        try:
            nic, sink = socket.socketpair(socket.AF_UNIX, socket.SOCK_DGRAM)
            with nic, sink, (output / "guest.log").open("wb") as log:
                guest.boot(directory, nic, log)
                nic.close()
                threading.Thread(target=discard_network, args=(sink, guest.proc), daemon=True).start()
                guest.wait_for_login()
                try:
                    guest.execute("/opt/homebrew/bin/python3", "-I", f"{SHARE}/journey.py", token,
                                  timeout=900 + 60 * options.hidden_minutes)
                except BaseException as failure:
                    try:
                        guest.collect()
                    except Exception as collection_error:
                        failure.add_note(f"Guest evidence unavailable: {collection_error}")
                    raise
                else:
                    guest.collect()
        finally:
            try:
                guest.cleanup()
            finally:
                write_overview(output, config)
    result = json.loads((output / "result.json").read_text())
    if result.get("passed") is not True:
        raise SystemExit("The guest did not complete its journey")
    print(f"Passed {options.scenario} in a disposable macOS guest")


if __name__ == "__main__":
    sys.exit(main())
