#!/usr/bin/env python3
"""Measure installed Freely after ten ordinary End and Hide cycles on Apple Silicon."""

import argparse
import ctypes
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import platform
import plistlib
import re
import socket
import stat
import struct
import subprocess
import tempfile
import time


LIMIT_BYTES = 30 * 1024 * 1024
CYCLES = 10
OFFSETS = (2, 30)
LATENESS_NS = 125_000_000
RUSAGE_INFO_V0 = 0
MAX_STATUS_BYTES = 64 * 1024
FREELY_NAMES = {"Freely", "FreelyRustPreview", "FreelyHost", "FreelyPanel", "FreelySession"}


class AuditError(RuntimeError):
    pass


def require(condition, message):
    if not condition:
        raise AuditError(message)


def native(*args, timeout=10, env=None):
    result = subprocess.run(args, capture_output=True, text=True, timeout=timeout, check=False, env=env)
    require(result.returncode == 0, f"{Path(args[0]).name} exited {result.returncode}: {result.stderr.strip()}")
    return result


def digest(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def verify_developer_id(path, team):
    details = native("/usr/bin/codesign", "--display", "--verbose=4", path).stderr.splitlines()
    require(f"TeamIdentifier={team}" in details, "Unexpected Developer ID team")
    require(any(line.startswith("Authority=Developer ID Application:") for line in details),
            "The candidate has no Developer ID Application signature")


def bundle_inventory(app):
    entries = {}
    for child in (app / "Contents").rglob("*"):
        name = str(child.relative_to(app))
        mode = child.lstat().st_mode
        if stat.S_ISLNK(mode):
            entries[name] = ("link", os.readlink(child))
        elif stat.S_ISDIR(mode):
            entries[name] = ("directory", "")
        elif stat.S_ISREG(mode):
            entries[name] = ("file", digest(child))
        else:
            raise AuditError(f"Unsupported bundle entry: {name}")
    return entries


def verify_candidate(app, dmg, expected, team):
    require(digest(dmg) == expected, "The disk image does not match the expected SHA-256")
    native("/usr/bin/codesign", "--verify", "--strict", dmg)
    verify_developer_id(dmg, team)
    native("/usr/sbin/spctl", "--assess", "--type", "open", "--context", "context:primary-signature", dmg)
    native("/usr/bin/codesign", "--verify", "--deep", "--strict", app)
    verify_developer_id(app, team)
    native("/usr/sbin/spctl", "--assess", "--type", "execute", app)
    return verify_installed_payload(app, dmg, expected)


def verify_ad_hoc_package(app, dmg, expected):
    require(digest(dmg) == expected, "The disk image does not match the expected SHA-256")
    native("/usr/bin/codesign", "--verify", "--deep", "--strict", app)
    helpers = app / "Contents/Helpers"
    for bundle, identifier in (
        (app, "local.freely.app"),
        (helpers / "FreelyHost.app", "local.freely.app.host"),
        (helpers / "FreelyPanel.app", "local.freely.app.panel"),
        (helpers / "FreelySession.app", "local.freely.app.session"),
    ):
        details = native("/usr/bin/codesign", "--display", "--verbose=4", bundle).stderr.splitlines()
        require("Signature=adhoc" in details and f"Identifier={identifier}" in details,
                f"Expected the ad hoc Desktop code signature for {bundle.name}")
    return verify_installed_payload(app, dmg, expected)


def verify_ad_hoc_account(qa_name, protected_name):
    import pwd

    qa = pwd.getpwnam(qa_name)
    protected = pwd.getpwnam(protected_name)
    require(qa.pw_uid > 0 and protected.pw_uid > 0 and qa.pw_uid != protected.pw_uid,
            "Provide separate non-root QA and protected accounts")
    require(qa.pw_uid == os.getuid() == os.geteuid() == Path("/dev/console").stat().st_uid,
            "Run the diagnostic from the logged-in QA account")
    qa_home = Path(qa.pw_dir).resolve(strict=True)
    protected_home = Path(protected.pw_dir).resolve(strict=True)
    require(qa_home != protected_home and qa_home.stat().st_uid == qa.pw_uid
            and Path.home().resolve(strict=True) == qa_home,
            "Use the QA account's own home directory")
    return {"qa_uid": qa.pw_uid, "protected_uid": protected.pw_uid}


def verify_installed_payload(app, dmg, expected):
    for name in (
        "Contents/MacOS/Freely",
        "Contents/Helpers/FreelyHost.app/Contents/MacOS/FreelyHost",
        "Contents/Helpers/FreelyPanel.app/Contents/MacOS/FreelyPanel",
        "Contents/Helpers/FreelySession.app/Contents/MacOS/FreelySession",
    ):
        with (app / name).open("rb") as binary:
            machine = binary.read(8)
        require(machine == struct.pack("<II", 0xFEEDFACF, 0x0100000C),
                f"Expected native ARM64 Mach-O: {name}")
    inventory = bundle_inventory(app)
    with tempfile.TemporaryDirectory(prefix="freely-hidden-audit-") as location:
        mount = Path(location)
        native("/usr/bin/hdiutil", "attach", "-readonly", "-nobrowse", "-mountpoint", mount, dmg, timeout=60)
        try:
            require(inventory == bundle_inventory(mount / "Freely.app"),
                    "The installed app does not match the SHA-256-pinned disk image")
        finally:
            native("/usr/bin/hdiutil", "detach", mount, timeout=30)
    require(digest(dmg) == expected, "The disk image changed during verification")
    return inventory


class DarwinUsage(ctypes.Structure):
    # Darwin sys/resource.h rusage_info_v0. Keep absolute start time for PID identity.
    _fields_ = [("uuid", ctypes.c_uint8 * 16)] + [
        (name, ctypes.c_uint64) for name in (
            "user_time", "system_time", "pkg_idle_wkups", "interrupt_wkups", "pageins",
            "wired_size", "resident_size", "phys_footprint", "start_abstime", "exit_abstime",
        )
    ]


class ProcessInventory:
    def __init__(self, app):
        self.app = app
        self.uid = os.geteuid()
        libproc = ctypes.CDLL("/usr/lib/libproc.dylib", use_errno=True)
        self.pidpath = libproc.proc_pidpath
        self.pidpath.argtypes = (ctypes.c_int, ctypes.c_void_p, ctypes.c_uint32)
        self.pidpath.restype = ctypes.c_int
        self.pid_usage = libproc.proc_pid_rusage
        self.pid_usage.argtypes = (ctypes.c_int, ctypes.c_int, ctypes.c_void_p)
        self.pid_usage.restype = ctypes.c_int
        self.known = {}

    def image(self, pid):
        path = ctypes.create_string_buffer(4096)
        if self.pidpath(pid, path, len(path)) <= 0:
            return None
        return Path(os.fsdecode(path.value)).resolve()

    def usage(self, pid):
        reading = DarwinUsage()
        require(self.pid_usage(pid, RUSAGE_INFO_V0, ctypes.byref(reading)) == 0
                and reading.start_abstime > 0 and reading.exit_abstime == 0,
                f"Could not read native process identity and RSS for PID {pid}")
        return reading

    def census(self, host_pid=None):
        # Like the Preview observer, combine ancestry and executable images. The
        # latter retains bundled helpers if a parent exits and launchd adopts them.
        processes = {}
        for line in native("/bin/ps", "-ww", "-axo", "pid=,ppid=,uid=,comm=").stdout.splitlines():
            fields = line.split(None, 3)
            require(len(fields) == 4, "Incomplete native process inventory")
            pid, parent, uid = map(int, fields[:3])
            processes[pid] = (parent, uid, Path(fields[3]))
        owned = {host_pid} if host_pid is not None else set()
        while True:
            descendants = {pid for pid, (parent, _, _) in processes.items() if parent in owned}
            if descendants <= owned:
                break
            owned.update(descendants)
        readings = {}
        for pid, (_, uid, reported_image) in processes.items():
            if uid != self.uid and pid not in owned:
                continue
            image = self.image(pid)
            looks_like_freely = (reported_image.name in FREELY_NAMES
                                  or reported_image.is_relative_to(self.app))
            if image is None:
                require(pid not in owned and pid not in self.known and not looks_like_freely,
                        f"Could not identify possible Freely process {pid}")
                continue
            in_bundle = image.is_relative_to(self.app / "Contents")
            if not in_bundle and image.name in FREELY_NAMES:
                raise AuditError("A concurrent Freely installation is running")
            if in_bundle or pid in owned or pid in self.known:
                usage = self.usage(pid)
                if in_bundle or pid in owned or self.known.get(pid) == usage.start_abstime:
                    require(self.image(pid) == image, f"PID {pid} changed image during inventory")
                    readings[pid] = {
                        "pid": pid, "image": str(image), "start_abstime": usage.start_abstime,
                        "rss_bytes": usage.resident_size,
                    }
        self.known = {pid: reading["start_abstime"] for pid, reading in readings.items()}
        return readings


def status(host_pid):
    # The launcher's Request::Status wire format. Query it without spawning an
    # extra Freely executable that could be counted near a sampling checkpoint.
    runtime = Path(f"/tmp/freely-desktop-{os.geteuid()}")
    info = runtime.lstat()
    require(stat.S_ISDIR(info.st_mode) and info.st_uid == os.geteuid() and info.st_mode & 0o077 == 0,
            "Freely's runtime directory is not private to the audit user")
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as peer:
        peer.settimeout(3)
        peer.connect(str(runtime / "host.sock"))
        # Darwin SOL_LOCAL / LOCAL_PEERPID authenticates the Unix socket owner.
        pid, = struct.unpack("=i", peer.getsockopt(0, 2, struct.calcsize("=i")))
        require(pid == host_pid, "The status socket changed owner during the audit")
        peer.sendall(b'"status"\n')
        with peer.makefile("rb") as source:
            frame = source.readline(MAX_STATUS_BYTES + 1)
    require(frame.endswith(b"\n") and len(frame) <= MAX_STATUS_BYTES, "Invalid Freely status response")
    snapshot = json.loads(frame)
    require(snapshot["host_pid"] == host_pid, "The Freely status PID changed during the audit")
    return snapshot


def proof(snapshot, previous_generation):
    result = snapshot.get("hidden_idle")
    if result is None or result["end_generation"] <= previous_generation:
        return None
    acknowledged = result.get("acknowledged_monotonic_ns")
    require(type(acknowledged) is int and acknowledged > 0, "The host did not timestamp the clean Hide")
    panel = snapshot.get("panel_exit") or {}
    session = snapshot.get("session_exit") or {}
    require(not snapshot["desired_visible"] and not snapshot["visible"]
            and snapshot["panel_pid"] is None and snapshot["session_pid"] is None
            and not snapshot["display_share"]["active"] and not snapshot["display_share"]["reason"]
            and snapshot["revision"] == result["hide_revision"] == panel.get("revision")
            and panel.get("pid") == result["panel_pid"] and panel.get("code") == 0
            and panel.get("acknowledged") is True and panel.get("forced") is False
            and session.get("pid") == result["session_pid"] and session.get("code") == 0,
            "The hidden state has no matching clean End and Hide acknowledgment")
    return result


def identity(readings):
    return {pid: (value["image"], value["start_abstime"]) for pid, value in readings.items()}


def clock_ns():
    # time.monotonic_ns can use a different Darwin clock and epoch.
    return time.clock_gettime_ns(time.CLOCK_MONOTONIC)


def measure(app, report):
    inventory = ProcessInventory(app)
    require(not inventory.census(), "Close all Freely processes before starting the audit")
    exe = app / "Contents/MacOS/Freely"
    host_image = app / "Contents/Helpers/FreelyHost.app/Contents/MacOS/FreelyHost"
    environment = os.environ.copy()
    environment.pop("FREELY_PREVIEW_FIXTURE", None)
    environment.pop("FREELY_BENCHMARK_SCENE_DIR", None)
    launched = json.loads(native(exe, "--show", env=environment).stdout)
    require(not launched["display_share"]["active"] and not launched["display_share"]["reason"],
            "Recover the ordinary panel from display-sharing lock before starting the audit")
    host_pid = launched["host_pid"]
    initial = inventory.census(host_pid)
    original = identity(initial).get(host_pid)
    require(original is not None and original[0] == str(host_image), "Freely started a different host executable")
    report["host"] = initial[host_pid]

    def observed():
        reading = inventory.census(host_pid)
        require(identity(reading).get(host_pid) == original, "The original Freely host exited or changed identity")
        return reading

    previous_generation = 0
    previous_anchor = 0
    for cycle_number in range(1, CYCLES + 1):
        print(f"Cycle {cycle_number}/{CYCLES}. Start a meeting, End it, then Hide Freely.", flush=True)
        deadline = time.monotonic() + 600
        while True:
            observed()
            acknowledged = proof(status(host_pid), previous_generation)
            if acknowledged is not None:
                observed_at = clock_ns()
                anchor = acknowledged["acknowledged_monotonic_ns"]
                require(previous_anchor < anchor <= observed_at, "The host's monotonic Hide timestamp is inconsistent")
                break
            require(time.monotonic() < deadline, "Timed out before a clean local capture, End, and Hide")
            time.sleep(0.1)
        cycle = {"proof": acknowledged, "observer_saw_ack_monotonic_ns": observed_at, "samples": []}
        report["cycles"].append(cycle)
        for seconds in OFFSETS:
            offset = seconds * 1_000_000_000
            target = anchor + offset
            time.sleep(max(0, (target - clock_ns()) / 1_000_000_000))
            started = clock_ns() - anchor
            readings = observed()
            require(identity(readings) == identity(observed()), "Owned process inventory changed during a sample")
            completed = clock_ns() - anchor
            require(proof(status(host_pid), previous_generation) == acknowledged,
                    "The panel did not stay hidden across the sample")
            require(all(item["rss_bytes"] > 0 for item in readings.values()), "An owned process had no RSS reading")
            total = sum(item["rss_bytes"] for item in readings.values())
            cycle["samples"].append({
                "target_seconds": seconds, "started_ns": started, "completed_ns": completed,
                "target_monotonic_ns": target,
                "processes": sorted(readings.values(), key=lambda item: item["pid"]),
                "total_rss_bytes": total,
                "passed": started >= offset and completed <= offset + LATENESS_NS and total <= LIMIT_BYTES,
            })
        previous_generation = acknowledged["end_generation"]
        previous_anchor = anchor
        print(f"Cycle {cycle_number} recorded.", flush=True)
        if cycle_number < CYCLES:
            print("Show Freely again before the next meeting.", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app", required=True, type=Path, help="installed Freely.app")
    parser.add_argument("--dmg", required=True, type=Path, help="matching disk image")
    parser.add_argument("--sha256", required=True, help="trusted expected disk image SHA-256")
    parser.add_argument("--notary-response-sha256", help="trusted Apple response SHA-256 from the signed build log")
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--team", help="expected Developer ID team identifier")
    mode.add_argument("--ad-hoc-qa", nargs=2, metavar=("QA_ACCOUNT", "PROTECTED_ACCOUNT"),
                      help="ad hoc diagnostics in a separate macOS login")
    parser.add_argument("--output", required=True, type=Path, help="new report path")
    args = parser.parse_args()
    require(platform.system() == "Darwin" and platform.machine() == "arm64", "Run on native Apple Silicon macOS")
    require(int(platform.mac_ver()[0].split(".")[0]) >= 15, "Freely requires macOS 15 or later")
    require(re.fullmatch(r"[0-9a-fA-F]{64}", args.sha256) is not None, "Expected a SHA-256 digest")
    if args.team is not None:
        require(re.fullmatch(r"[A-Z0-9]{10}", args.team) is not None, "Expected a Developer ID team identifier")
        require(re.fullmatch(r"[0-9a-fA-F]{64}", args.notary_response_sha256 or "") is not None,
                "Expected --notary-response-sha256 from the signed build log")
    else:
        require(args.notary_response_sha256 is None, "--notary-response-sha256 requires --team")
    app = args.app.resolve(strict=True)
    dmg = args.dmg.resolve(strict=True)
    require(app.name == "Freely.app" and app.is_dir() and dmg.is_file(), "Expected the installed Freely app and DMG")
    with (app / "Contents/Info.plist").open("rb") as source:
        bundle = plistlib.load(source)
    require(bundle["CFBundleIdentifier"] == "local.freely.app" and bundle["CFBundleExecutable"] == "Freely",
            "Expected the Freely Desktop release bundle")
    report = {
        "schema_version": 2, "started_at": datetime.now(timezone.utc).isoformat(),
        "app": str(app), "expected_dmg_sha256": args.sha256.lower(),
        "developer_team": args.team, "rss_limit_bytes": LIMIT_BYTES,
        "monotonic_clock": "CLOCK_MONOTONIC", "maximum_sample_lateness_ns": LATENESS_NS,
        "cycles": [], "passed": False,
    }
    if args.ad_hoc_qa:
        report.update(evidence_scope="ad_hoc_diagnostics", candidate_verified=False,
                      diagnostic_artifact_verified=False, diagnostic_passed=False)
    with args.output.open("x", encoding="utf-8") as output:
        try:
            report["macos"] = native("/usr/bin/sw_vers").stdout.strip()
            if args.ad_hoc_qa:
                report.update(verify_ad_hoc_account(*args.ad_hoc_qa))
                expected_inventory = verify_ad_hoc_package(app, dmg, args.sha256.lower())
                report["diagnostic_artifact_verified"] = True
                print("Ad hoc Desktop diagnostics. See diagnostic_passed in the report.", flush=True)
            else:
                notary_hash = digest(dmg.with_name(f"{dmg.name}.notary.json"))
                require(notary_hash == args.notary_response_sha256.lower(),
                        "The Apple notarization response does not match the expected SHA-256")
                expected_inventory = verify_candidate(app, dmg, args.sha256.lower(), args.team)
                report["notary_response_sha256"] = notary_hash
                report["candidate_verified"] = True
            measure(app, report)
            require(bundle_inventory(app) == expected_inventory, "The installed app changed during the audit")
            measured = len(report["cycles"]) == CYCLES and all(
                len(cycle["samples"]) == len(OFFSETS) and all(sample["passed"] for sample in cycle["samples"])
                for cycle in report["cycles"]
            )
            require(measured, "A sample missed its checkpoint or exceeded 30 MiB RSS")
            report["diagnostic_passed" if args.ad_hoc_qa else "passed"] = True
        except (AuditError, OSError, subprocess.SubprocessError, ValueError, KeyError) as error:
            report["error"] = str(error)
        finally:
            report["finished_at"] = datetime.now(timezone.utc).isoformat()
            json.dump(report, output, indent=2)
            output.write("\n")
            output.flush()
            os.fsync(output.fileno())
    return 0 if report["passed"] or report.get("diagnostic_passed") else 1


if __name__ == "__main__":
    raise SystemExit(main())
