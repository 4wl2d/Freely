"""Package identity, owned processes and IPC for the two macOS Preview test suites."""
import hashlib
import json
import os
import plistlib
import pwd
import stat
import subprocess
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
HELPERS = Path("Contents/Helpers")
DRAFT = "draft"
PREVIEW_EVIDENCE_ID = "FREELY_PREVIEW_EVIDENCE_ID"
RESPONDING = ("Waiting for response", "Waiting for Grok", "Streaming",
              "Selected conversation was corrected · answering again")
PREVIEW_EVIDENCE_MODELS = "FREELY_PREVIEW_EVIDENCE_MODELS"


class CheckError(RuntimeError):
    pass


def require(condition, reason):
    if not condition:
        raise CheckError(reason)


def command(*args, env=None, timeout=6):
    result = subprocess.run(
        args, text=True, env=env, capture_output=True, timeout=timeout, check=False
    )
    if result.returncode:
        raise CheckError(f"{Path(args[0]).name} {args[1:]} exited {result.returncode}: {result.stderr.strip()}")
    return result.stdout.strip()


def wait_for(read, predicate, timeout, description):
    deadline = time.monotonic() + timeout
    while True:
        value = read()
        if predicate(value):
            return value
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise CheckError(f"Timed out waiting for {description}; last observation: {value}")
        time.sleep(min(0.06, remaining))


def process_snapshot(app):
    """Include nested helpers after reparenting and any concurrent installed Freely."""
    output = command("/bin/ps", "-ww", "-axo", "pid=,ppid=,uid=,rss=,stat=,comm=")
    processes = {}
    children = {}
    for line in output.splitlines():
        fields = line.split(None, 5)
        if len(fields) != 6:
            continue
        pid, parent, uid, rss = map(int, fields[:4])
        state, image = fields[4:]
        if uid == os.getuid():
            children.setdefault(parent, set()).add(pid)
            processes[pid] = {"pid": pid, "parent": parent, "rss_kib": rss, "state": state, "image": image}

    def matches(image):
        path = Path(image)
        return path.is_relative_to(app) or path.name in {
            "Freely", "FreelyRustPreview", "FreelyHost", "FreelyPanel", "FreelySession"
        }

    included = {pid for pid, info in processes.items() if matches(info["image"])}
    pending = list(included)
    while pending:
        parent = pending.pop()
        unseen = children.get(parent, set()) - included
        pending.extend(unseen)
        included.update(unseen)
    return [processes[pid] for pid in sorted(included)]


class Preview:
    def __init__(self, app, probe, fixture, fixture_models=None):
        self.app = app
        self.probe = probe
        self.host = None
        self.exe = executable(app)
        self.host_exe = executable(app / HELPERS / "FreelyHost.app")
        self.panel_exe = executable(app / HELPERS / "FreelyPanel.app")
        self.session_exe = executable(app / HELPERS / "FreelySession.app")
        self.fixture = fixture
        self.fixture_models = fixture_models
        self.evidence_id = None

    def cli(self, action, *values, env=None, timeout=6):
        env = (os.environ if env is None else env).copy()
        env.pop(PREVIEW_EVIDENCE_ID, None)
        env.pop(PREVIEW_EVIDENCE_MODELS, None)
        if self.evidence_id is not None:
            env.pop("FREELY_BENCHMARK_SCENE_DIR", None)
            env[PREVIEW_EVIDENCE_ID] = self.evidence_id
            env[PREVIEW_EVIDENCE_MODELS] = str(self.fixture_models)
            env["FREELY_PREVIEW_FIXTURE"] = str(self.fixture)
        return json.loads(command(self.exe, "--" + action, *values, env=env, timeout=timeout))

    def desktop(self, action, *values, timeout=6):
        return json.loads(command(self.probe, action, *map(str, values), timeout=timeout))

    def status(self):
        status = self.cli("status")
        require(isinstance(status, dict) and status.get("host_pid") == self.host,
                "Preview host PID changed unexpectedly")
        if self.evidence_id is not None:
            require((status.get("preview_evidence") or {}).get("run_id") == self.evidence_id,
                    "Fixture host identity changed")
        return status

    def fixture_host(self, status):
        require(isinstance(status, dict) and (status.get("preview_evidence") or {}).get("run_id") == self.evidence_id,
                "The preview did not acknowledge the isolated evidence fixture")
        pid = status["host_pid"]
        require(any(p["pid"] == pid and Path(p["image"]) == self.host_exe for p in process_snapshot(self.app)),
                "The fixture host executable did not match the preview bundle")
        return pid

    def launch(self, evidence_id=None):
        require(not process_snapshot(self.app), "An existing Freely process would interfere with this run")
        env = os.environ.copy()
        env.pop("FREELY_PREVIEW_FIXTURE", None)
        if self.fixture:
            env["FREELY_PREVIEW_FIXTURE"] = str(self.fixture)
        # Record the requested scope before LaunchServices can start a host.
        self.evidence_id = evidence_id
        status = self.cli("show", env=env)
        if evidence_id is not None:
            self.host = self.fixture_host(status)
        else:
            self.host = status["host_pid"]

    def visible(self, previous_pid=None):
        return wait_for(
            self.status,
            lambda s: s["visible"] and s["panel_pid"] and s["panel_pid"] != previous_pid,
            6,
            "a visible panel",
        )

    def hidden(self):
        return wait_for(
            self.status, lambda s: not s["visible"] and s["panel_pid"] is None, 4, "panel process exit"
        )

    def hide(self):
        self.cli("hide")
        return self.hidden()

    def owned_helper(self, pid, executable):
        return any(
            info["pid"] == pid and info["parent"] == self.host and Path(info["image"]) == executable
            for info in process_snapshot(self.app)
        )

    def owned_panel(self, pid):
        return self.owned_helper(pid, self.panel_exe)

    def panel_pids(self):
        return {
            info["pid"]
            for info in process_snapshot(self.app)
            if Path(info["image"]) == self.panel_exe
        }

    def cleanup(self):
        if self.evidence_id is not None:
            if self.host is None:
                # A launcher error does not prove that LaunchServices failed to start the host.
                observed = wait_for(lambda: self.cli("status"), lambda s: s is not None, 10,
                                    "fixture host discovery to confirm cleanup")
                self.host = self.fixture_host(observed)
            status = self.cli("status")
            if status is not None:
                require(self.fixture_host(status) == self.host, "Fixture host changed during cleanup")
                self.cli("quit")
            wait_for(lambda: [
                process for process in process_snapshot(self.app)
                if Path(process["image"]).is_relative_to(self.app)
            ], lambda remaining: not remaining, 10, "fixture quit")
            return
        if self.host is None:
            return
        if any(info["pid"] == self.host for info in process_snapshot(self.app)):
            self.status()
            self.cli("quit")
            wait_for(lambda: process_snapshot(self.app), lambda remaining: not remaining, 10, "preview quit")

    def rss(self):
        processes = process_snapshot(self.app)
        require(any(info["pid"] == self.host for info in processes), "RSS sample is missing the host")
        total = sum(info["rss_kib"] for info in processes)
        return {"total_kib": total, "total_mib": total / 1024, "processes": processes}

    def click(self, pid, label, *fallback, aim_pointer=False):
        require(self.owned_panel(pid), f"PID {pid} is not the owned panel")
        return self.desktop("aimed-click" if aim_pointer else "click", pid, label, *fallback)

    def scroll(self, pid):
        require(self.owned_panel(pid), f"PID {pid} is not the owned panel")
        return self.desktop("scroll", pid, 360, 300, -325)

    def editor(self, pid):
        require(self.owned_panel(pid), f"PID {pid} is not the owned panel")
        return self.desktop("editor", pid)

    def keys(self, foreground, focus, modifiers, *keys):
        return self.desktop("keys", foreground, focus, modifiers, *keys)

    def frontmost(self):
        return self.desktop("frontmost")["pid"]

    def set_input(self, source):
        self.desktop("input-select", source)
        observed = wait_for(
            lambda: self.desktop("preflight")["current_input"], lambda value: value == source, 2, source
        )
        require(observed == source, f"Unexpected input source: {observed}")


def executable(app):
    with (app / "Contents/Info.plist").open("rb") as stream:
        name = plistlib.load(stream)["CFBundleExecutable"]
    return app / "Contents/MacOS" / name


def normal_hide(status, pid):
    exit_status = status["panel_exit"]
    require(
        exit_status and exit_status["pid"] == pid and exit_status["code"] == 0
        and exit_status["acknowledged"] and not exit_status["forced"],
        f"Panel PID {pid} had no acknowledged normal exit: {exit_status}",
    )
    return exit_status


def end_session(preview):
    active = preview.status()
    if active.get("session_pid") is not None:
        preview.cli("end")
    return wait_for(
        preview.status, lambda s: s["session_pid"] is None, 25, "session service and STT worker exit"
    )


def fixture_login_home():
    home = Path(pwd.getpwuid(os.geteuid()).pw_dir).resolve()
    require(Path.home().resolve() == home, "Use the logged-in QA user's home")
    return home


def outside_freely_profiles(home, *paths):
    for name in ("Freely", "MeetingCopilot"):
        profile = (home / "Library/Application Support" / name).resolve()
        require(all(not path.is_relative_to(profile) and not profile.is_relative_to(path)
                    for path in paths), "Keep fixture models and output outside ordinary Freely profiles")


def private_directory_identity(path):
    metadata = path.lstat()
    require(stat.S_ISDIR(metadata.st_mode) and metadata.st_uid == os.geteuid()
            and stat.S_IMODE(metadata.st_mode) == 0o700, "Expected an owner-private directory with mode 0700")
    return metadata.st_dev, metadata.st_ino


def local_fixture_output(output):
    require(output.is_absolute(), "Use an absolute output path for the local fixture report")
    private_directory_identity(output.parent)
    parent = output.parent.resolve(strict=True)
    outside_freely_profiles(fixture_login_home(), parent)
    require(not any(parent.iterdir()), "Use a fresh empty directory for local fixture results")
    return parent / output.name


def stage_fixture_audio(fixture, pcm):
    """Stage just the two approved PCM clips in the fresh run directory."""
    digests = {}
    pcm.mkdir(mode=0o700)
    limit = 32 * 1024 * 1024
    for name in ("local.f32", "remote.f32"):
        clip = (fixture / name).resolve(strict=True)
        outside_freely_profiles(fixture_login_home(), clip)
        require(clip.is_file(), f"Expected regular file {name}")
        with clip.open("rb") as stream:
            data = stream.read(limit + 1)
        require(0 < len(data) <= limit and len(data) % 4 == 0,
                f"Expected 32-bit floating-point fixture up to 32 MiB for {name}")
        with (pcm / name).open("xb") as staged:
            staged.write(data)
        digests[name] = hashlib.sha256(data).hexdigest()
    return digests


def finalized_fixture(preview):
    # A correction to selected interim speech rightly cancels an answer.
    # Wait for finalized text before exercising continued work through Hide.
    return wait_for(
        preview.status,
        lambda status: status["session_status"] == "Running" and status["session_pid"]
        and status["preview_evidence"]["capture_ready"] and status["transcript_segments"] >= 2
        and status["preview_evidence"]["interim_segments"] == 0,
        70, "active fixture session and finalized transcript",
    )


def fixture_worker(preview, session):
    require(preview.owned_helper(session, preview.session_exe), "Expected the owned native session helper")
    workers = [
        row["pid"] for row in process_snapshot(preview.app)
        if row["parent"] == session and Path(row["image"]) == preview.session_exe
        and "--coreml-worker" in command(
            "/bin/ps", "-ww", "-p", str(row["pid"]), "-o", "command="
        ).split()
    ]
    require(len(workers) == 1, "Expected one owned Core ML worker")
    return workers[0]


def verify_local_fixture_model(app, model_cache):
    pinned = (ROOT / "Benchmarks/STT/tdt-model-manifest.json").read_bytes()
    require((app / "Contents/Resources/model-manifest.json").read_bytes() == pinned,
            "The Preview bundle does not contain the pinned model manifest")
    manifest = json.loads(pinned)
    model = model_cache / f"{manifest['id']}-{manifest['revision']}"
    for entry in manifest["files"]:
        path = model / entry["path"]
        require(path.resolve(strict=True) == path and path.is_file() and path.stat().st_size == entry["size"],
                f"Missing or invalid separate fixture model file: {entry['path']}")
        with path.open("rb") as stream:
            require(hashlib.file_digest(stream, "sha256").hexdigest() == entry["sha256"],
                    f"Fixture model file failed its checksum: {entry['path']}")


def compile_probe(destination):
    sdk = command("/usr/bin/xcrun", "--sdk", "macosx", "--show-sdk-path")
    command("/usr/bin/xcrun", "swiftc", "-sdk", sdk, HERE / "DesktopProbe.swift", "-o", destination, timeout=60)


def package_evidence(app):
    command("/usr/bin/codesign", "--verify", "--deep", "--strict", app, timeout=25)
    host = app / HELPERS / "FreelyHost.app"
    with (host / "Contents/Info.plist").open("rb") as stream:
        identifier = plistlib.load(stream)["CFBundleIdentifier"]
    require(identifier == "local.freely.rust-preview.host", f"Unexpected host bundle identifier: {identifier}")
    binaries = [executable(app)]
    binaries.extend(executable(helper) for helper in sorted((app / HELPERS).glob("*.app")))
    digests = {}
    for binary in binaries:
        with binary.open("rb") as stream:
            digests[str(binary.relative_to(app))] = hashlib.file_digest(stream, "sha256").hexdigest()
    return digests
