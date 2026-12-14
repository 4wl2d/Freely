#!/usr/bin/env python3
"""Run the named Freely LM Studio adapter against the signed headless server."""

import ctypes
import hashlib
import json
import os
import platform
import pwd
import shutil
import signal
import socket
import subprocess
import sys
import tarfile
import tempfile
import time
from pathlib import Path

RELEASE = "0.1.2-1-darwin-arm64.full"
ARCHIVE_SHA512 = (
    "35679c48ab0d6d3667df4eacec75f75c4a11cff7892f6b592af5419e1c188bad35"
    "d86c1adf4636dc985a921c5a897ac54d8d6f0b0ed7a6becb56a36ce9297703"
)
ARCHIVE_BYTES = 965_187_327
LLMSTER_SHA256 = "a4420e432721d7edc85671a921ddb40888e460167ef6a9973a36f92e9d668213"
LMS_SHA256 = "0176c85e964fb7a4c89d39286fb40e49a60431769f737b0aceb087b986afdd96"
ENGINE = "llama.cpp-mac-arm64-apple-metal-advsimd"
ENGINE_VERSION = "2.83.0"
ENGINE_ID = f"{ENGINE}@{ENGINE_VERSION}"
ENGINE_MANIFEST = Path("extensions/backends") / f"{ENGINE}-{ENGINE_VERSION}" / "backend-manifest.json"
ENGINE_MANIFEST_SHA256 = "bc5d0efe6cd5b3ca6c4332ed17f93d9e6d3aaf15d64fb9bb26cd0a70ec104668"
PENDING_RUNTIME_INVENTORIES = ("empty", "exact-engine-absent")
MODEL_REPO = "Qwen/Qwen2.5-0.5B-Instruct-GGUF"
MODEL_REVISION = "9217f5db79a29953eb74d5343926648285ec7e67"
MODEL_FILE = "qwen2.5-0.5b-instruct-q4_k_m.gguf"
MODEL_SHA256 = "74a4da8c9fdbcd15bd1f6d01d621410d31c6fc00986f5eb687824e7b93d7a9db"
MODEL_BYTES = 491_400_032
MODEL_NAMESPACE = "freely-fixture/qwen25-05b"
MODEL_KEY = "qwen25-05b"
MODEL_ID = "freely-hosted-qwen25-05b-q4-k-m"
CONTEXT_TOKENS = 2_048


class VerificationError(Exception):
    pass


def require(condition, message):
    if not condition:
        raise VerificationError(message)


def read_json(path, limit=16_384):
    require(path.is_file() and not path.is_symlink() and path.stat().st_size <= limit,
            "missing or oversized JSON receipt")
    value = json.loads(path.read_bytes())
    require(isinstance(value, dict), "expected a JSON object receipt")
    return value


def digest(path, algorithm="sha256"):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, algorithm).hexdigest()


def manifest_state(path, disposable_root):
    try:
        resolved = path.resolve()
        if not resolved.is_relative_to(disposable_root):
            return "outside-disposable-profile"
        if not resolved.exists():
            return "missing"
        if not resolved.is_file() or resolved.stat().st_size > 65_536:
            return "invalid"
        return "verified" if digest(resolved) == ENGINE_MANIFEST_SHA256 else "digest-mismatch"
    except (OSError, RuntimeError):
        return "invalid"


def runtime_inventory(path):
    if path.stat().st_size > 65_536:
        return "unrecognized", False
    rows = [line.split() for line in path.read_text(encoding="utf-8", errors="replace").splitlines()]
    rows = [row for row in rows if row]
    if rows == [["No", "runtimes", "found."]]:
        return "empty", False
    if not rows or rows[0] != ["LLM", "ENGINE", "SELECTED", "MODEL", "FORMAT"]:
        return "unrecognized", False
    matches = [row[1:] for row in rows[1:] if row[0] == ENGINE_ID]
    if len(matches) != 1:
        return ("ambiguous" if matches else "exact-engine-absent"), False
    markers = matches[0]
    selected = bool(markers and markers[0] == "✓")
    formats = {part.strip().casefold() for part in " ".join(markers[1:] if selected else markers).split(",")}
    return ("exact-gguf-engine-present" if "gguf" in formats else "exact-engine-missing-gguf"), selected


def wait_for_runtime_inventory(read_inventory, wait_seconds):
    started = time.monotonic()
    deadline = started + wait_seconds
    attempts = 1
    inventory, selected = read_inventory(attempts, min(10, wait_seconds))
    initial = inventory
    while inventory in PENDING_RUNTIME_INVENTORIES:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            break
        time.sleep(min(1, remaining))
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            break
        attempts += 1
        try:
            inventory, selected = read_inventory(attempts, min(10, remaining))
        except subprocess.TimeoutExpired:
            if time.monotonic() < deadline:
                raise
            break
    return inventory, selected, initial, attempts, round((time.monotonic() - started) * 1000)


def imported_model_key(catalog_path):
    require(catalog_path.stat().st_size <= 65_536, "oversized local model catalog")
    catalog = json.loads(catalog_path.read_bytes())
    require(isinstance(catalog, list), "invalid local model catalog")
    models = [model for model in catalog if isinstance(model, dict)
              and model.get("path") == f"{MODEL_NAMESPACE}/{MODEL_FILE}"]
    require(len(models) == 1, "expected one exact imported model in the local catalog")
    model = models[0]
    require(model.get("type") == "llm" and model.get("format") == "gguf"
            and model.get("modelKey") == MODEL_KEY, "unexpected key or format for the imported model")
    return model["modelKey"]


def fetch(url, path, size, sha, algorithm):
    subprocess.run(
        ["/usr/bin/curl", "--silent", "--show-error", "--fail", "--location",
         "--proto", "=https", "--proto-redir", "=https", "--max-time", "160",
         "--max-filesize", str(size), "--output", path, url],
        check=True, timeout=170,
    )
    require(path.stat().st_size == size and digest(path, algorithm) == sha,
            "public download did not match the pinned bytes and digest")


def verify_signature(path, sha):
    require(digest(path) == sha, "vendor binary SHA-256 did not match")
    subprocess.run(
        ["/usr/bin/codesign", "--verify", "--strict",
         "-R=anchor apple generic and certificate leaf[subject.OU] = D65G88RHWN", path],
        check=True, timeout=25,
    )


def artifact_executable(build_log):
    executables = []
    for line in build_log.read_text().splitlines():
        if not line.startswith("{"):
            continue
        event = json.loads(line)
        if (event.get("reason") == "compiler-artifact"
                and event.get("target", {}).get("name") == "freely_llm"
                and event.get("profile", {}).get("test") is True and event.get("executable")):
            executables.append(Path(event["executable"]))
    require(len(executables) == 1 and executables[0].is_file(),
            "Cargo did not provide a unique production adapter test executable")
    return executables[0]


def owned_processes(work):
    paths = {}
    libproc = ctypes.CDLL("/usr/lib/libproc.dylib")
    libproc.proc_pidpath.argtypes = [ctypes.c_int, ctypes.c_void_p, ctypes.c_uint32]
    for raw in subprocess.check_output(["/bin/ps", "-ax", "-o", "pid="], text=True).split():
        pid = int(raw)
        buffer = ctypes.create_string_buffer(4096)
        if libproc.proc_pidpath(pid, buffer, len(buffer)) > 0:
            executable = Path(os.fsdecode(buffer.value))
            if executable.is_relative_to(work):
                paths[pid] = executable
    return paths


def terminate_owned(work):
    if not owned_processes(work):
        return True, "none"
    for sig in (signal.SIGTERM, signal.SIGKILL):
        for pid in owned_processes(work):
            try:
                os.kill(pid, sig)
            except ProcessLookupError:
                pass
        deadline = time.monotonic() + 4
        while time.monotonic() < deadline:
            if not owned_processes(work):
                return True, sig.name
            time.sleep(0.2)
    return not owned_processes(work), signal.SIGKILL.name


def checked_listeners(work, daemon_pid, port=None):
    processes = owned_processes(work)
    for _ in range(3):
        require(daemon_pid in processes, "daemon is not owned by the disposable proof")
        result = subprocess.run(
            ["/usr/sbin/lsof", "-nP", "-a", "-p", ",".join(map(str, processes)),
             "-iTCP", "-sTCP:LISTEN", "-Fn"], capture_output=True, text=True, timeout=15, check=False,
        )
        listeners = [line[1:] for line in result.stdout.splitlines() if line.startswith("n")]
        require(all(item.startswith(("127.0.0.1:", "[::1]:")) for item in listeners),
                "a runtime listener was not loopback-only")
        if result.returncode == 0:
            require(listeners and (port is None or f"127.0.0.1:{port}" in listeners),
                    "an expected loopback listener was missing")
            return listeners
        # A short-lived runtime discovery helper can exit between the PID
        # snapshot and lsof. Never accept partial output as a successful check.
        current = owned_processes(work)
        require(result.returncode == 1 and processes.keys() - current.keys(),
                "could not inspect all runtime listeners")
        processes = current
    raise VerificationError("runtime helper set did not stabilize")


def archive_receipt(probe):
    receipt = read_json(probe)
    require(receipt.get("profile") == "lm_studio"
            and receipt.get("modelId") == MODEL_ID
            and receipt.get("catalogContainsExactModel") is True
            and type(receipt.get("textDeltaCount")) is int
            and 0 < receipt["textDeltaCount"] <= 1000
            and receipt.get("finished") is True, "production adapter receipt did not prove the stream")
    return {key: receipt[key] for key in
            ("profile", "modelId", "catalogContainsExactModel", "textDeltaCount", "finished")}


def run_proof(work, report):
    disposable_home = Path(pwd.getpwuid(os.getuid()).pw_dir).resolve(strict=True)
    pointer = disposable_home / ".lmstudio-home-pointer"
    profile = work / "profile"
    internal = profile / ".internal/http-server.json"
    bootstrap_dir = work / "bootstrap"
    sandbox_path = work / "loopback.sb"
    script_env = {"PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "CI": "true", "NO_COLOR": "1"}
    pointer_written = False
    daemon_process = None
    installed_lms = None

    def log_command(label, arguments, *, env=None, timeout=60):
        with (work / f"{label}.log").open("xb") as output:
            subprocess.run(
                ["/usr/bin/sandbox-exec", "-f", sandbox_path, *arguments],
                stdin=subprocess.DEVNULL, stdout=output, stderr=subprocess.STDOUT,
                env=env or script_env, timeout=timeout, check=True,
            )

    try:
        require(not any(path.exists() or path.is_symlink() for path in
                        (pointer, disposable_home / ".lmstudio", disposable_home / ".cache/lm-studio",
                         disposable_home / "Library/Application Support/LM Studio")),
                "expected a fresh disposable runner user without an LM Studio profile")
        report["phase"] = "download"
        package = work / "llmster.tar.gz"
        weights = work / MODEL_FILE
        fetch(f"https://llmster.lmstudio.ai/download/{RELEASE}.tar.gz", package,
              ARCHIVE_BYTES, ARCHIVE_SHA512, "sha512")
        fetch(f"https://huggingface.co/{MODEL_REPO}/resolve/{MODEL_REVISION}/{MODEL_FILE}", weights,
              MODEL_BYTES, MODEL_SHA256, "sha256")
        report["publicInputsVerified"] = True
        report["phase"] = "archive"
        bootstrap_dir.mkdir()
        with tarfile.open(package, "r:gz") as archive:
            archive.extractall(bootstrap_dir, filter="data")
        package.unlink()
        bootstrap = bootstrap_dir / "llmster"
        verify_signature(bootstrap, LLMSTER_SHA256)
        verify_signature(bootstrap_dir / ".bundle/lms", LMS_SHA256)
        bundled_manifest = bootstrap_dir / ".bundle/bin" / ENGINE_MANIFEST
        require(manifest_state(bundled_manifest, work) == "verified",
                "GGUF runtime manifest did not match the signed archive pin")
        report["initialBinariesAndRuntimeVerified"] = True

        report["phase"] = "network-isolation"
        sandbox_path.write_text(
            '(version 1)\n(allow default)\n'
            '(deny network*)\n'
            '(allow network-bind network-inbound (local ip "localhost:*"))\n'
            '(allow network-outbound (remote ip "localhost:*"))\n'
            f'(deny file-write* (subpath {json.dumps(str(disposable_home))}))\n'
            f'(allow file-write* (subpath {json.dumps(str(work))}))\n',
        )
        log_command("network-control", [sys.executable, "-I", "-c",
            """import errno
import socket

with socket.socket() as listener:
    listener.bind(("127.0.0.1", 0))
    listener.listen()
    with socket.create_connection(listener.getsockname(), timeout=2) as client:
        connection, _ = listener.accept()
        with connection:
            client.sendall(b"x")
            assert connection.recv(1) == b"x"

for family, level, bound_if, address in (
    (socket.AF_INET, socket.IPPROTO_IP, 25, ("192.0.2.1", 9)),
    (socket.AF_INET6, socket.IPPROTO_IPV6, 125, ("2001:db8::1", 9)),
):
    with socket.socket(family) as probe:
        probe.settimeout(2)
        probe.setsockopt(level, bound_if, socket.if_nametoindex("lo0"))
        assert probe.connect_ex(address) in (errno.EPERM, errno.EACCES)
    with socket.socket(family, socket.SOCK_DGRAM) as probe:
        probe.setsockopt(level, bound_if, socket.if_nametoindex("lo0"))
        try:
            probe.sendto(b"x", address)
        except OSError as error:
            assert error.errno in (errno.EPERM, errno.EACCES)
        else:
            raise AssertionError("non-local UDP was allowed")
"""], timeout=12)
        report["nonLocalTcpAndUdpDenied"] = True

        report["phase"] = "metal-device"
        discovery = report["runtimeDiscovery"] = {"appleMetalDevice": "probe-failed"}
        try:
            log_command("metal-device", [sys.executable, "-I", "-c", """import ctypes

frameworks = "/System/Library/Frameworks"
ctypes.CDLL(f"{frameworks}/CoreGraphics.framework/CoreGraphics")
metal = ctypes.CDLL(f"{frameworks}/Metal.framework/Metal")
metal.MTLCreateSystemDefaultDevice.argtypes = []
metal.MTLCreateSystemDefaultDevice.restype = ctypes.c_void_p
print("available" if metal.MTLCreateSystemDefaultDevice() else "unavailable")
"""], timeout=15)
            output = (work / "metal-device.log").read_text().splitlines()
            if output and output[-1] in ("available", "unavailable"):
                discovery["appleMetalDevice"] = output[-1]
        except (OSError, subprocess.SubprocessError):
            pass

        report["phase"] = "bootstrap"
        profile.mkdir()
        with pointer.open("x") as stream:
            pointer_written = True
            print(profile, file=stream)
        log_command("bootstrap", [bootstrap, "bootstrap"],
                    env={**script_env, "LMS_BOOTSTRAP_INSTALL_SH": "1"}, timeout=150)
        profile_manifest = profile / ENGINE_MANIFEST
        discovery["bundledManifestAfterBootstrap"] = manifest_state(bundled_manifest, work)
        discovery["profileManifestAfterBootstrap"] = manifest_state(profile_manifest, work)
        installed_lms = (profile / "bin/lms").resolve(strict=True)
        locator = read_json(profile / ".internal/llmster-install-location.json")
        installed_daemon = Path(locator["path"]).resolve(strict=True)
        daemon_cwd = Path(locator.get("cwd", installed_daemon.parent)).resolve(strict=True)
        require(installed_lms.is_relative_to(work) and installed_daemon.is_relative_to(work)
                and daemon_cwd.is_relative_to(work),
                "installed vendor binaries were outside the disposable directory")
        installed_manifest = daemon_cwd / ".bundle/bin" / ENGINE_MANIFEST
        discovery["installedBundleManifest"] = manifest_state(installed_manifest, work)
        require(len(locator.get("argv", [])) < 2 or locator["argv"][1] != ".",
                "expected the vendor's release daemon invocation")
        verify_signature(installed_lms, LMS_SHA256)
        verify_signature(installed_daemon, LLMSTER_SHA256)
        report["installedBinariesVerified"] = True

        report["phase"] = "daemon"
        with (work / "daemon.log").open("xb") as output:
            daemon_process = subprocess.Popen(
                ["/usr/bin/sandbox-exec", "-f", sandbox_path, installed_daemon], cwd=daemon_cwd,
                stdin=subprocess.DEVNULL, stdout=output, stderr=subprocess.STDOUT,
                env=script_env, start_new_session=True,
            )
        daemon_pid = daemon_process.pid
        deadline = time.monotonic() + 65
        while not internal.is_file() and daemon_process.poll() is None and time.monotonic() < deadline:
            time.sleep(0.25)
        require(internal.is_file() and daemon_process.poll() is None,
                "owned daemon did not publish its internal API")
        script_env["LMS_API_SERVER_INFO_PATH"] = str(internal)
        log_command("daemon-status", [installed_lms, "daemon", "status", "--json"], timeout=15)
        daemon = read_json(work / "daemon-status.log")
        require(daemon.get("status") == "running" and daemon.get("isDaemon") is True
                and daemon.get("pid") == daemon_pid and owned_processes(work).get(daemon_pid) == installed_daemon,
                "installed vendor daemon did not start as an owned process")
        checked_listeners(work, daemon_pid)

        report["phase"] = "runtime-inventory"
        discovery["inventory"] = "command-failed"

        def read_inventory(attempt, timeout):
            require(daemon_process.poll() is None, "owned daemon stopped while discovering the pinned engine")
            label = f"runtime-list-{attempt:02}"
            log_command(label, [installed_lms, "runtime", "ls"], timeout=timeout)
            observation = runtime_inventory(work / f"{label}.log")
            discovery["inventory"] = observation[0]
            return observation

        metal_unavailable = discovery["appleMetalDevice"] == "unavailable"
        inventory, selected, initial, attempts, elapsed_ms = wait_for_runtime_inventory(
            read_inventory, 10 if metal_unavailable else 45,
        )
        discovery.update(
            inventory=inventory,
            initialInventory=initial,
            inventoryAttempts=attempts,
            inventoryElapsedMilliseconds=elapsed_ms,
            selectedBeforeSwitch=selected,
            profileManifestAtInventory=manifest_state(profile_manifest, work),
            installedBundleManifestAtInventory=manifest_state(installed_manifest, work),
        )
        if inventory in PENDING_RUNTIME_INVENTORIES and metal_unavailable:
            raise VerificationError("No Apple Metal device and the pinned Metal engine is absent from inventory")
        require(inventory == "exact-gguf-engine-present", "could not verify a unique pinned GGUF engine in inventory")
        require("verified" in (discovery["profileManifestAtInventory"],
                               discovery["installedBundleManifestAtInventory"]),
                "pinned manifest is missing or did not verify in the installed runtime")

        report["phase"] = "runtime-select"
        log_command("runtime-select", [installed_lms, "runtime", "select", ENGINE_ID])
        log_command("runtime-selected-list", [installed_lms, "runtime", "ls"], timeout=25)
        inventory, selected = runtime_inventory(work / "runtime-selected-list.log")
        discovery.update(inventoryAfterSwitch=inventory, selectedAfterSwitch=selected)
        require(inventory == "exact-gguf-engine-present" and selected,
                "the pinned GGUF engine did not become selected")
        checked_listeners(work, daemon_pid)
        report["phase"] = "model-import"
        log_command("model-import", [installed_lms, "import", weights, "--symbolic-link",
                                     "--user-repo", MODEL_NAMESPACE, "--yes"])
        imported = profile / "models" / MODEL_NAMESPACE / MODEL_FILE
        require(imported.is_symlink() and imported.resolve(strict=True) == weights,
                "the verified GGUF was not imported by reference")
        log_command("model-catalog", [installed_lms, "ls", "--llm", "--json"], timeout=15)
        model_key = imported_model_key(work / "model-catalog.log")
        report["importedModelCatalogKeyVerified"] = True
        report["phase"] = "load-small-cpu-model"
        load = [installed_lms, "load", model_key, "--yes",
                "--gpu", "off", "--context-length", str(CONTEXT_TOKENS), "--identifier", MODEL_ID]
        log_command("memory-estimate", [*load, "--estimate-only"])
        log_command("model-load", load, timeout=100)

        report["phase"] = "http-and-stream"
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            port = listener.getsockname()[1]
        log_command("http-start", [installed_lms, "server", "start", "--bind", "127.0.0.1",
                                   "--port", str(port)])
        checked_listeners(work, daemon_pid, port)
        report["ownedTcpListenersLoopbackOnly"] = True
        probe = work / "adapter.json"
        executable = artifact_executable(Path(os.environ["RUNNER_TEMP"]) / "freely-lm-studio-cargo.jsonl")
        log_command("adapter", [executable, "local_answer_tests::hosted_lm_studio_stream",
                                "--exact", "--ignored", "--nocapture"],
                    env={**script_env, "FREELY_HOSTED_LM_STUDIO_PORT": str(port),
                         "FREELY_HOSTED_LM_STUDIO_MODEL": MODEL_ID,
                         "FREELY_HOSTED_LM_STUDIO_RECEIPT": str(probe)}, timeout=80)
        checked_listeners(work, daemon_pid, port)
        report["adapter"] = archive_receipt(probe)
    finally:
        if (installed_lms and daemon_process and internal.is_file()
                and owned_processes(work).get(daemon_process.pid) == installed_daemon):
            try:
                log_command("daemon-stop", [installed_lms, "daemon", "down"],
                            env={**script_env, "LMS_API_SERVER_INFO_PATH": str(internal)}, timeout=15)
                report["daemonAcceptedStop"] = True
                daemon_process.wait(timeout=3)
            except (OSError, subprocess.SubprocessError):
                pass
        report["ownedProcessesReaped"], report["cleanupSignal"] = terminate_owned(work)
        if daemon_process and report["ownedProcessesReaped"]:
            daemon_process.wait(timeout=5)
        if pointer_written:
            report["ownProfilePointerRemoved"] = (
                pointer.is_file() and not pointer.is_symlink() and pointer.read_text().strip() == str(profile)
            )
            if report["ownProfilePointerRemoved"]:
                pointer.unlink()
        report["ownedLogsSha256"] = {item.stem: digest(item) for item in sorted(work.glob("*.log"))}


def main():
    require(os.environ.get("GITHUB_ACTIONS") == "true"
            and os.environ.get("GITHUB_EVENT_NAME") == "workflow_dispatch"
            and os.environ.get("RUNNER_ENVIRONMENT") == "github-hosted"
            and os.environ.get("RUNNER_ARCH") == "ARM64", "expected a hosted ARM64 manual run")
    require(platform.system() == "Darwin" and platform.machine() == "arm64"
            and platform.mac_ver()[0].split(".")[0] == "26" and sys.version_info >= (3, 12),
            "expected native macOS 26 and Python 3.12 or newer")
    runner_temp = Path(os.environ["RUNNER_TEMP"]).resolve(strict=True)
    output = runner_temp / "freely-hosted-lm-studio.json"
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    require(revision == os.environ.get("GITHUB_SHA"), "checkout did not match the manual dispatch")
    memory = int(subprocess.check_output(["/usr/sbin/sysctl", "-n", "hw.memsize"], text=True))
    disk_free = shutil.disk_usage(runner_temp).free
    report = {
        "schemaVersion": 1, "gitRevision": revision,
        "gitTree": subprocess.check_output(["git", "rev-parse", "HEAD^{tree}"], text=True).strip(),
        "environment": "github-hosted macOS 26 ARM64", "ramBytes": memory, "freeDiskBytes": disk_free,
        "status": "failed", "phase": "capacity", "archivePin": RELEASE, "archiveSha512": ARCHIVE_SHA512,
        "runtime": ENGINE_ID, "modelRepository": MODEL_REPO,
        "modelRevision": MODEL_REVISION, "modelSha256": MODEL_SHA256, "contextTokens": CONTEXT_TOKENS,
        "gpuOffload": False,
    }
    try:
        require(memory >= 6 * 2**30 and disk_free >= 8 * 2**30, "insufficient runner capacity")
        with tempfile.TemporaryDirectory(prefix="freely-lm-studio-", dir=runner_temp) as directory:
            run_proof(Path(directory).resolve(), report)
            require(report["ownedProcessesReaped"], "owned processes remained after teardown")
            require(report["ownProfilePointerRemoved"], "the disposable profile pointer was not removed")
        report.update(status="passed", phase="complete")
    except (OSError, subprocess.SubprocessError, ValueError, KeyError, VerificationError) as error:
        report["failure"] = type(error).__name__
        if isinstance(error, subprocess.CalledProcessError):
            report["failureExitCode"] = error.returncode
        if isinstance(error, VerificationError):
            report["failureDetail"] = str(error)
    with output.open("x") as stream:
        json.dump(report, stream, indent=2)
        stream.write("\n")
    print(f"Hosted LM Studio result: {report['status']} ({report['phase']})")
    return 0 if report["status"] == "passed" else 1


if __name__ == "__main__":
    sys.exit(main())
