#!/usr/bin/env python3
"""Verify the signed, packaged macOS preview on a logged-in test desktop."""

import argparse
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import platform
import plistlib
import pwd
import re
import secrets
import select
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import time


HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
RSS_LIMIT_KIB = 30 * 1024
CYCLES = 10
ENGLISH = "com.apple.keylayout.US"
RUSSIAN = "com.apple.keylayout.Russian"
HELPERS = Path("Contents/Helpers")
DRAFT = "draft"
DRAFT_KEYS = (2, 15, 0, 3, 17)
PREVIEW_EVIDENCE_ID = "FREELY_PREVIEW_EVIDENCE_ID"
RESPONDING = ("Waiting for response", "Waiting for Grok", "Streaming")
PREVIEW_EVIDENCE_MODELS = "FREELY_PREVIEW_EVIDENCE_MODELS"
CAPTURE_HELPER = ROOT / "script/capture_macos_ci_window.swift"
TIMED_WINDOW_HELPER = ROOT / "script/record_macos_compositor.swift"
TIMED_WINDOW_SECONDS = 8
TIMED_WINDOW_BYTES_LIMIT = 16 * 1024 * 1024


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
    for line in output.splitlines():
        fields = line.split(None, 5)
        if len(fields) != 6:
            continue
        pid, parent, uid, rss = map(int, fields[:4])
        state, image = fields[4:]
        if uid == os.getuid():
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
        children = {pid for pid, info in processes.items() if info["parent"] == parent} - included
        pending.extend(children)
        included.update(children)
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


def verify_passive(preview, evidence):
    preview.hide()
    before = preview.desktop("frontmost")
    require(before.get("pid") and before.get("bundle_id") != "com.apple.loginwindow",
            "The interactive console must be unlocked for the passive focus check")
    preview.cli("probe-passive")
    status = wait_for(preview.status, lambda s: s.get("passive") is not None, 8, "100 passive updates")
    evidence["focus"] = status["passive"]
    evidence["visible_rss"] = preview.rss()
    evidence["independent_frontmost"] = [before, preview.desktop("frontmost")]
    result = status["passive"]
    require(status["visible"], "A visible panel is required")
    require(
        result["updates"] == 100 and result["cadence_ms"] == 40 and result["frontmost_unchanged"]
        and result["frontmost_before"] == result["frontmost_after"] == before["pid"]
        and not result["app_became_active"] and not result["window_became_key"]
        and evidence["independent_frontmost"][1] == before,
        "Passive Show or streaming changed foreground or key-window state",
    )
    evidence["panel_exit"] = normal_hide(preview.hide(), status["panel_pid"])


def reveal_in_finder(preview):
    command("/usr/bin/open", "-R", preview.app)
    return wait_for(
        lambda: preview.desktop("frontmost"), lambda s: s.get("bundle_id") == "com.apple.finder", 4, "Finder foreground"
    )["pid"]


def open_finder_item(preview, finder):
    wait_for(
        lambda: preview.desktop("finder-selected", finder, preview.app.stem),
        lambda s: s["selected"],
        3,
        f"Finder selection of {preview.app.name}",
    )

    def click_when_visible():
        try:
            return preview.desktop("finder-open", finder, preview.app.stem)
        except CheckError as error:
            if "no unobscured click target" not in str(error):
                raise
            return None

    return wait_for(click_when_visible, bool, 3, "unobscured selected Finder item")


def verify_finder(preview, evidence):
    preview.hide()
    previous_front = preview.frontmost()
    finder = reveal_in_finder(preview)
    try:
        evidence["finder_pid"] = finder
        evidence["opens"] = []
        previous_panel = None
        for _ in range(2):
            point = open_finder_item(preview, finder)
            visible = preview.visible(previous_pid=previous_panel)
            require(preview.frontmost() == finder, "Opening from Finder stole its focus")
            previous_panel = visible["panel_pid"]
            evidence["opens"].append({
                "double_click": point, "host_pid": visible["host_pid"], "panel_pid": previous_panel,
                "panel_exit": normal_hide(preview.hide(), previous_panel),
            })
    finally:
        if preview.frontmost() == finder and previous_front and previous_front != finder:
            preview.desktop("activate", previous_front)


def verify_launchservices(preview, evidence):
    require(not process_snapshot(preview.app), "An existing Freely process would interfere with cold open")
    command("/usr/bin/open", "-g", preview.app, timeout=12)

    def current_host():
        try:
            return preview.cli("status")
        except CheckError:
            return None

    started = wait_for(current_host, lambda status: status is not None, 8, "LaunchServices-created host")
    preview.host = started["host_pid"]
    first = preview.visible()
    evidence["first_open"] = {"host_pid": preview.host, "panel_pid": first["panel_pid"]}
    evidence["first_exit"] = normal_hide(preview.hide(), first["panel_pid"])

    command("/usr/bin/open", "-g", preview.app, timeout=12)
    reopened = preview.visible(previous_pid=first["panel_pid"])
    evidence["reopen"] = {"host_pid": reopened["host_pid"], "panel_pid": reopened["panel_pid"]}
    evidence["second_exit"] = normal_hide(preview.hide(), reopened["panel_pid"])


def verify_hidden_images(preview, evidence, output):
    require(preview.host is not None, "No host was started")
    processes = preview.rss()["processes"]
    require([info["pid"] for info in processes] == [preview.host], "The host is not alone after Hide")
    command("/usr/bin/sample", str(preview.host), "1", "50", "-file", output, timeout=20)
    log = output.read_text()
    source, separator, images = log.partition("Binary Images:")
    require(separator and "FreelyHost" in images and str(preview.host) in source,
            "Sample output is missing the host's binary images")
    evidence["host_pid"] = preview.host
    evidence["sample"] = str(output.resolve())
    evidence["appkit_loaded"] = (
        "AppKit.framework/" in images or "com.apple.AppKit" in images or "libAppKit" in images
    )
    require(not evidence["appkit_loaded"], "A hidden host had AppKit in its loaded images")


def verify_recovery(preview, evidence):
    preview.hide()
    preview.cli("show")
    old = preview.visible()["panel_pid"]
    require(preview.owned_panel(old), "Panel is not owned by this preview host")
    # Suspend the helper so concurrent visibility requests arrive while Hide is outstanding.
    os.kill(old, signal.SIGSTOP)
    try:
        requested_at = time.monotonic()
        hidden = preview.cli("hide")
        second = preview.cli("show")
        toggled = preview.cli("toggle")
        third = preview.cli("toggle")
        evidence["visibility_revisions"] = [s["revision"] for s in (hidden, second, toggled, third)]
        require(
            all(b > a for a, b in zip(evidence["visibility_revisions"], evidence["visibility_revisions"][1:]))
            and not hidden["desired_visible"] and second["desired_visible"]
            and not toggled["desired_visible"] and third["desired_visible"],
            "Concurrent visibility intents were not serialized",
        )
        require(third["panel_pid"] == old, "A replacement was started before the old panel exited")
        wait_for(preview.panel_pids, lambda children: old not in children, 4, "unresponsive helper reap")
        new = preview.visible(previous_pid=old)
        evidence["replacement_ms_after_hide_request"] = (time.monotonic() - requested_at) * 1000
    finally:
        if preview.owned_panel(old):
            os.kill(old, signal.SIGCONT)
    forced = new["panel_exit"]
    evidence["forced_exit"] = forced
    require(forced and forced["pid"] == old and forced["forced"] and not forced["acknowledged"],
            f"Timeout did not terminate and reap the unresponsive helper: {forced}")

    crashed = new["panel_pid"]
    require(preview.owned_panel(crashed), "Replacement panel is not owned by the preview")
    os.kill(crashed, signal.SIGKILL)
    exited = preview.hidden()["panel_exit"]
    evidence["crash_exit"] = exited
    require(
        exited and exited["pid"] == crashed and exited["signal"] == signal.SIGKILL and not exited["forced"],
        f"Host did not report the unexpected helper exit: {exited}",
    )
    preview.cli("show")
    recovered = preview.visible(previous_pid=crashed)
    evidence["recovered_pid"] = recovered["panel_pid"]
    evidence["normal_exit_after_recovery"] = normal_hide(preview.hide(), recovered["panel_pid"])


def activate_receiver(preview, pid):
    preview.desktop("activate", pid)
    return wait_for(preview.frontmost, lambda foreground: foreground == pid, 3, "test receiver foreground")


def enable_quartz(preview, evidence, status):
    if not status["hotkey_tap"]["enabled"]:
        evidence["enable"] = preview.cli("enable-hotkeys")
        return wait_for(
            preview.status,
            lambda status: status["hotkey_tap"]["enabled"],
            60,
            "Quartz event tap permission",
        )
    return status


def toggle_shortcut(status):
    tap = status["hotkey_tap"]
    require(tap["attached"] and tap["enabled"], f"Quartz event tap is unavailable: {tap}")
    binding = next((b for b in status["hotkeys"] if b["action"] == "toggleOverlay"), None)
    require(binding and binding["status"] == 0, f"Quartz toggle shortcut is unavailable: {binding}")
    return binding


def verify_layout_hotkeys(preview, evidence, receiver_pid, enable_hotkeys):
    hidden = preview.hide()
    if enable_hotkeys:
        hidden = enable_quartz(preview, evidence, hidden)
    tap = hidden["hotkey_tap"]
    evidence["event_tap"] = tap
    hotkey = toggle_shortcut(hidden)
    evidence["shortcut"] = hotkey
    before = preview.desktop("preflight")
    require(before["current_input"] and before["frontmost_pid"], "No initial input source or foreground PID")
    evidence["layouts"] = []
    enabled_for_test = []
    try:
        for layout in (ENGLISH, RUSSIAN):
            entry = {"source": layout}
            evidence["layouts"].append(entry)
            try:
                activate_receiver(preview, receiver_pid)
                if layout not in before["enabled_inputs"]:
                    preview.desktop("input-enable", layout)
                    enabled_for_test.append(layout)
                preview.set_input(layout)
                require(preview.frontmost() == receiver_pid, "Input source change moved focus off the test receiver")
                entry["foreground"] = receiver_pid
                code, modifiers = hotkey["key_code"], hotkey["modifiers"]
                entry["posted_show"] = preview.desktop("repeat-key", receiver_pid, modifiers, code)
                # Observe each transition independently before a request can wake the host.
                shown_pids = wait_for(preview.panel_pids, bool, 6, "Quartz shortcut launching a panel without IPC")
                entry["ps_shown_pids"] = sorted(shown_pids)
                panel = preview.visible()
                require(shown_pids == {panel["panel_pid"]}, "Host status and ps disagree about the panel PID")
                require(panel["revision"] == hidden["revision"] + 1, "A held shortcut changed visibility more than once")
                entry["frontmost_after_show"] = preview.frontmost()
                require(entry["frontmost_after_show"] == receiver_pid, "Toggle Show changed foreground")
                entry["posted_hide"] = preview.keys(receiver_pid, 0, modifiers, code)
                hidden_pids = wait_for(preview.panel_pids, lambda pids: not pids, 4,
                                       "Quartz shortcut reaping the panel without IPC")
                entry["ps_after_hide"] = sorted(hidden_pids)
                hidden = preview.hidden()
                require(hidden["revision"] == panel["revision"] + 1, "A shortcut changed visibility more than once")
                entry["frontmost_after_hide"] = preview.frontmost()
                require(entry["frontmost_after_hide"] == receiver_pid, "Toggle Hide changed foreground")
                entry["panel_exit"] = normal_hide(hidden, panel["panel_pid"])
            except CheckError as error:
                entry["error"] = str(error)
                entry["status_after_wait"] = preview.status()
                hidden = preview.hide()
    finally:
        try:
            preview.set_input(before["current_input"])
        finally:
            for layout in reversed(enabled_for_test):
                preview.desktop("input-disable", layout)
    failures = [f"{entry['source']} ({entry['error']})" for entry in evidence["layouts"] if "error" in entry]
    require(not failures, ", ".join(failures))


def verify_editor(preview, evidence, receiver_pid):
    before = preview.hide()
    evidence["initial_route"] = before["route"]
    require(before["route"] == "answer", "The Transcript click check requires the initial Answer route")
    activate_receiver(preview, receiver_pid)
    preview.set_input(ENGLISH)
    evidence["frontmost_before_show"] = preview.desktop("frontmost")
    require(evidence["frontmost_before_show"]["pid"] == receiver_pid, "Test receiver lost foreground before Show")
    preview.cli("show")
    panel = preview.visible()["panel_pid"]
    evidence["frontmost_after_show"] = preview.desktop("frontmost")
    require(evidence["frontmost_after_show"]["pid"] == receiver_pid, "Passive Show moved focus off the test receiver")
    evidence["transcript_click"] = preview.click(panel, "Transcript", 137, 182, aim_pointer=True)
    # Read the first click independently. The live panel publishes its route with the Hide snapshot.
    wait_for(lambda: preview.editor(panel), lambda editor: editor.get("present"), 3, "native panel readback")
    clicked = preview.hide()
    evidence["after_transcript_click"] = {"route": clicked["route"], "exit": normal_hide(clicked, panel)}
    preview.cli("show")
    panel = preview.visible(previous_pid=panel)["panel_pid"]
    require(preview.frontmost() == receiver_pid, "Reopening the panel moved focus off the test receiver")
    evidence["editor_click"] = preview.click(panel, "Question draft", 96, 81)
    evidence["editor_after_click"] = wait_for(
        lambda: preview.editor(panel), lambda s: s.get("focused"), 3, "native editor click focus"
    )
    evidence["frontmost_after_click"] = preview.desktop("frontmost")
    foreground = evidence["frontmost_after_click"]["pid"]
    require(foreground in (receiver_pid, panel), f"Focus left the dedicated test windows: {evidence['frontmost_after_click']}")
    text = DRAFT + "\nd" * 8
    selection = [len(text) - 1, 1]
    preview.keys(foreground, panel, 0, *DRAFT_KEYS)
    for _ in range(8):
        preview.keys(foreground, panel, 8, 36)  # Shift-Return inserts a newline.
        preview.keys(foreground, panel, 0, 2)
    preview.desktop("editor-select", panel, *selection)
    evidence["clicked_editor"] = wait_for(
        lambda: preview.editor(panel),
        lambda s: s.get("text") == text and s.get("selection") == selection,
        3,
        "fixture draft with native selection",
    )
    evidence["hide_click"] = preview.click(panel, "Hide", 670, 28, aim_pointer=True)
    hidden = preview.hidden()
    normal_hide(hidden, panel)
    wait_for(preview.frontmost, lambda pid: pid == receiver_pid, 2, "restored foreground after Hide")
    fields = ("draft_utf16_len", "selection", "route", "draft_scroll")
    evidence["saved"] = {key: hidden[key] for key in fields}
    require(
        hidden["draft_utf16_len"] == len(text) and hidden["selection"] == selection
        and hidden["route"] == clicked["route"] and hidden["draft_scroll"] > 0,
        "Hide failed to preserve the editor, native scroll, selection and active route",
    )
    preview.cli("show")
    reopened = preview.visible(previous_pid=panel)["panel_pid"]
    evidence["passive_readback"] = wait_for(
        lambda: preview.editor(reopened),
        lambda s: s.get("text") == text and s.get("selection") == selection,
        3,
        "passive readback of restored draft",
    )
    hidden_again = preview.hide()
    normal_hide(hidden_again, reopened)
    evidence["saved_after_reopen"] = {key: hidden_again[key] for key in fields}
    require(evidence["saved_after_reopen"] == evidence["saved"], "Reopened draft, scroll or route did not persist")

    preview.cli("focus-question")
    reopened = preview.visible(previous_pid=reopened)["panel_pid"]
    evidence["explicit_focus"] = wait_for(
        lambda: preview.editor(reopened),
        lambda s: s.get("focused") and s.get("text") == text and s.get("selection") == selection,
        3,
        "explicit focus and restored draft",
    )

    finder_pid = int(command("/usr/bin/pgrep", "-x", "Finder").splitlines()[0])
    preview.desktop("activate", finder_pid)
    wait_for(preview.frontmost, lambda p: p == finder_pid, 4, "explicit switch to Finder")
    normal_hide(preview.hide(), reopened)
    require(preview.frontmost() == finder_pid, "Hide undid the user's app switch")
    evidence["foreground_after_switch_and_hide"] = finder_pid
    require(clicked["route"] == "transcript", f"The first Transcript click left route {clicked['route']}")


def verify_session(preview, evidence, receiver_pid):
    preview.cli("show")
    old = preview.visible()["panel_pid"]
    preview.cli("start")
    initial = wait_for(preview.status, lambda s: s["session_status"] == "Running", 60, "session Running")
    evidence["started"] = initial
    evidence["active_visible_rss"] = preview.rss()
    session = initial["session_pid"]
    processes = evidence["active_visible_rss"]["processes"]
    worker_pids = [
        p["pid"] for p in processes if p["parent"] == session and Path(p["image"]) == preview.session_exe
        and "--coreml-worker" in command("/bin/ps", "-ww", "-p", str(p["pid"]), "-o", "command=").split()
    ]
    evidence["coreml_worker_pids"] = worker_pids
    require(len(worker_pids) == 1 and {preview.host, old, session} <= {p["pid"] for p in processes},
            "Active sample did not show the host, GPUI panel, session service and one Core ML worker")

    # The separate memory suite exercises the same local coordinator without typing into the desktop.
    if receiver_pid is None:
        preview.cli("ask", DRAFT)
        evidence["submission"] = "launcher command"
    else:
        previous_input = preview.desktop("preflight")["current_input"]
        require(previous_input, "No keyboard source for fixture input")
        try:
            preview.cli("focus-question")
            wait_for(lambda: preview.editor(old), lambda s: s.get("focused"), 3, "fixture editor focus")
            preview.set_input(ENGLISH)
            foreground = preview.frontmost()
            require(foreground in (receiver_pid, old), "Focus left the dedicated test windows")
            preview.keys(foreground, old, 1, 0)
            preview.keys(foreground, old, 0, *DRAFT_KEYS)
            preview.click(old, "Ask", 235, 142, aim_pointer=True)
            evidence["submission"] = "native editor and Ask click"
        except (CheckError, subprocess.TimeoutExpired) as error:
            evidence["native_submission_error"] = str(error)
            preview.cli("ask", DRAFT)
            evidence["submission"] = "launcher command"
        finally:
            preview.set_input(previous_input)

    in_progress = RESPONDING
    evidence["generation_before_hide"] = wait_for(
        preview.status, lambda s: s["generation_status"] in in_progress, 3, "fixture generation in progress"
    )["generation_status"]

    hidden = preview.hide()
    evidence["first_panel_exit"] = normal_hide(hidden, old)
    require(hidden["session_pid"] == initial["session_pid"], "Hide replaced or stopped the session service")
    evidence["at_hide"] = hidden
    require(hidden["generation_status"] in in_progress, "Fixture generation completed before the panel exited")
    progress = wait_for(
        preview.status,
        lambda s: s["session_status"] == "Running" and s["session_pid"] == hidden["session_pid"]
        and not s["visible"] and s["panel_pid"] is None
        and s["audio_seconds"] > hidden["audio_seconds"]
        and s["transcript_segments"] > hidden["transcript_segments"],
        30,
        "new transcript and audio throughput while the panel process is absent",
    )
    evidence["while_hidden"] = progress
    evidence["active_hidden_rss"] = preview.rss()
    complete = wait_for(
        preview.status,
        lambda s: s["generation_status"] == "Completed" and s["panel_pid"] is None,
        8,
        "generation completion while the panel process is absent",
    )
    evidence["generation_after_hide"] = complete["generation_status"]

    preview.cli("show")
    reopened = preview.visible(previous_pid=old)
    evidence["reopened"] = reopened
    require(reopened["session_pid"] == initial["session_pid"], "Show replaced the session service")
    require(reopened["transcript_segments"] >= progress["transcript_segments"], "Latest transcript did not survive Show")
    if receiver_pid is not None and "native_submission_error" not in evidence:
        evidence["reopened_editor"] = preview.editor(reopened["panel_pid"])
        require(evidence["reopened_editor"].get("text") == DRAFT, "Question draft did not survive session Hide")
    require("native_submission_error" not in evidence, evidence.get("native_submission_error"))


def verify_answer_scroll(preview, evidence):
    visible = preview.visible()
    require(visible["generation_status"] == "Completed", "A completed fixture answer is required for the GPUI scroll check")
    first = visible["panel_pid"]
    if visible["route"] != "answer":
        evidence["answer_click"] = preview.click(first, "Answer", 47, 182, aim_pointer=True)
        routed = preview.hide()
        normal_hide(routed, first)
        require(routed["route"] == "answer", "The Answer click did not change the route")
        preview.cli("show")
        first = preview.visible(previous_pid=first)["panel_pid"]
    evidence["scroll_event"] = preview.scroll(first)
    time.sleep(0.15)  # Allow the queued wheel event to reach the GPUI scroll state before Hide.
    hidden = preview.hide()
    normal_hide(hidden, first)
    evidence["saved_route"] = hidden["route"]
    evidence["saved_scroll"] = hidden["scroll"]
    require(hidden["route"] == "answer" and hidden["scroll"] < 0, "GPUI answer did not scroll before Hide")
    preview.cli("show")
    second = preview.visible(previous_pid=first)["panel_pid"]
    hidden = preview.hide()
    normal_hide(hidden, second)
    evidence["reopened_scroll"] = hidden["scroll"]
    require(hidden["route"] == "answer" and hidden["scroll"] == evidence["saved_scroll"],
            "GPUI answer scroll position was lost after Show")
    preview.cli("show")
    preview.visible(previous_pid=second)


def verify_desktop_scroll(preview, evidence, receiver_pid):
    require(preview.fixture is not None, "Answer-scroll verification requires the synthetic audio fixture")
    activate_receiver(preview, receiver_pid)
    preview.cli("show")
    preview.visible()
    preview.cli("start")
    try:
        wait_for(preview.status, lambda s: s["session_status"] == "Running", 60, "session for answer scroll")
        preview.cli("ask", DRAFT)
        wait_for(preview.status, lambda s: s["generation_status"] == "Completed", 12, "scroll fixture answer")
        verify_answer_scroll(preview, evidence)
    finally:
        stopped = end_session(preview)
        require(stopped["session_exit"] and stopped["session_exit"]["code"] == 0, "Scroll fixture did not end cleanly")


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
    require(output.is_absolute(), "Use an absolute output path for local fixture screenshots")
    private_directory_identity(output.parent)
    parent = output.parent.resolve(strict=True)
    outside_freely_profiles(fixture_login_home(), parent)
    require(not any(parent.iterdir()), "Use a fresh empty directory for local fixture screenshots")
    return parent / output.name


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


def surfaces(preview, menu_owner):
    pids = [info["pid"] for info in process_snapshot(preview.app)]
    require(preview.host in pids, "Missing Preview host while observing surfaces")
    return preview.desktop("surfaces", menu_owner or 0, *pids)


def require_hidden_surfaces(preview, evidence, status):
    require(not status["desired_visible"] and not status["visible"] and status["panel_pid"] is None,
            f"Privacy guard allowed a panel: {status}")
    evidence["panel_pids"] = sorted(preview.panel_pids())
    require(not evidence["panel_pids"], "ps found a GPUI helper under the privacy guard")
    evidence["surfaces"] = surfaces(preview, status["session_pid"])
    require(not evidence["surfaces"]["window_pids"] and evidence["surfaces"]["menu_items"] == 0,
            f"A Preview surface survived: {evidence['surfaces']}")


def verify_display_share(preview, evidence, receiver_pid, enable_hotkeys):
    initial = preview.status()
    require(not initial["display_share"]["active"], "End the existing display-sharing lock before this test")
    require(initial["session_pid"] is None, "The privacy test requires an idle Preview")
    if enable_hotkeys:
        enable_quartz(preview, evidence, initial)
    preview.cli("show")
    panel = preview.visible()
    preview.cli("start")
    initial = wait_for(preview.status, lambda s: s["session_status"] == "Running", 60, "privacy fixture session")
    session = initial["session_pid"]
    evidence["visible_surfaces"] = wait_for(
        lambda: surfaces(preview, session),
        lambda s: panel["panel_pid"] in s["window_pids"] and s["menu_items"] > 0,
        4,
        "visible panel and session menu-item baseline",
    )
    progress = RESPONDING
    preview.cli("ask", DRAFT)
    wait_for(preview.status, lambda s: s["generation_status"] in progress, 3, "privacy fixture generation")
    unlocked = False
    try:
        ready = preview.cli("begin-display-share", timeout=18)
        evidence["ready_status"] = ready["display_share"]
        require(ready["display_share"]["active"] and ready["display_share"]["ready"],
                f"Display share did not become ready: {ready['display_share']}")
        evidence["panel_exit"] = normal_hide(ready, panel["panel_pid"])
        require_hidden_surfaces(preview, evidence.setdefault("after_begin", {}), ready)
        require(ready["session_pid"] == session and ready["generation_status"] in progress,
                "Privacy mode did not preserve the active service and generation")
        evidence["background_progress"] = wait_for(
            preview.status,
            lambda s: s["session_pid"] == session and s["session_status"] == "Running"
            and s["panel_pid"] is None and s["audio_seconds"] > ready["audio_seconds"]
            and s["transcript_segments"] > ready["transcript_segments"]
            and s["generation_status"] == "Completed",
            30,
            "audio, transcript and completed generation while private",
        )
        attempts = evidence["while_locked"] = {}
        for action in ("show", "toggle", "focus-question"):
            require_hidden_surfaces(preview, attempts.setdefault(action, {}), preview.cli(action))
        hotkey = attempts["hotkey"] = {}
        try:
            shortcut = toggle_shortcut(preview.status())
            hotkey["posted"] = preview.keys(receiver_pid, 0, shortcut["modifiers"], shortcut["key_code"])
            require(not preview.panel_pids(), "ps found a panel after the shortcut while locked")
            require_hidden_surfaces(preview, hotkey, preview.status())
        except CheckError as error:
            hotkey["error"] = str(error)
        finder = reveal_in_finder(preview)
        attempts["finder"] = {"clicked": open_finder_item(preview, finder)}
        require_hidden_surfaces(preview, attempts["finder"], preview.status())

        status = preview.cli("end-display-share")
        require(not status["display_share"]["active"], "End did not release the active session lock")
        require_hidden_surfaces(preview, evidence.setdefault("after_end_with_session", {}), status)
        preview.cli("show")
        panel = preview.visible()
        evidence["menu_after_explicit_show"] = wait_for(
            lambda: surfaces(preview, session),
            lambda s: panel["panel_pid"] in s["window_pids"] and s["menu_items"] > 0,
            4, "the session menu item and panel after explicit Show",
        )
        ready = preview.cli("begin-display-share", timeout=18)
        require(ready["display_share"]["ready"], "Could not reapply the display-share lock")
        require_hidden_surfaces(preview, evidence.setdefault("before_restart", {}), ready)

        ended = end_session(preview)
        require(ended["session_exit"] and ended["session_exit"]["code"] == 0, "Privacy fixture did not end cleanly")
        old_host = preview.host
        preview.cleanup()
        finder = reveal_in_finder(preview)
        restarted = evidence["restart"] = {"previous_host": old_host, "finder_open": open_finder_item(preview, finder)}

        def find_restarted_host():
            require(not preview.panel_pids(), "A GPUI helper appeared during the guarded restart")
            return [
                info["pid"] for info in process_snapshot(preview.app)
                if info["pid"] != old_host and Path(info["image"]) == preview.host_exe
            ]

        hosts = wait_for(find_restarted_host, bool, 6, "new signed host after Finder cold launch")
        require(len(hosts) == 1, "Finder started more than one Preview host")
        preview.host = restarted["host"] = hosts[0]
        status = wait_for(
            lambda: preview.cli("status"), lambda s: s and s["host_pid"] == preview.host,
            4, "restart status",
        )
        restarted["display_share"] = status["display_share"]
        require(status["display_share"]["active"] and status["display_share"]["ready"],
                f"Display share lock did not survive host restart: {status['display_share']}")
        require_hidden_surfaces(preview, restarted, status)
        if "error" not in hotkey:
            shortcut = toggle_shortcut(status)
            restarted["hotkey"] = preview.keys(finder, 0, shortcut["modifiers"], shortcut["key_code"])
            require(not preview.panel_pids(), "ps found a panel after the shortcut on the restarted host")
            require_hidden_surfaces(preview, restarted, preview.status())

        status = preview.cli("end-display-share")
        unlocked = not status["display_share"]["active"]
        require(unlocked, f"End did not release display sharing: {status['display_share']}")
        require_hidden_surfaces(preview, evidence.setdefault("after_end", {}), status)
        for action in ("toggle", "focus-question"):
            require_hidden_surfaces(preview, evidence.setdefault("after_end_" + action, {}), preview.cli(action))
        preview.cli("show")
        panel = preview.visible()
        evidence["after_explicit_show"] = {"pid": panel["panel_pid"], "exit": normal_hide(preview.hide(), panel["panel_pid"])}
        require("error" not in hotkey, hotkey.get("error"))
    finally:
        if not unlocked:
            status = preview.cli("end-display-share")
            preview.host = status["host_pid"]


def rss_cycle(preview, evidence, index):
    visible = preview.visible()
    evidence.update(cycle=index, visible_rss=preview.rss(), show_revision=visible["revision"])
    request_at = time.monotonic()
    accepted = preview.cli("hide")
    accepted_at = time.monotonic()
    evidence.update(hide_revision=accepted["revision"], hide_request_ms=(accepted_at - request_at) * 1000)
    evidence["samples"] = []
    for offset in (2, 30):
        time.sleep(max(0, accepted_at + offset - time.monotonic()))
        sample_at = time.monotonic()
        sample = preview.rss()
        sample.update(
            target_seconds=offset,
            seconds_after_hide_acceptance=sample_at - accepted_at,
            sampling_ms=(time.monotonic() - sample_at) * 1000,
        )
        evidence["samples"].append(sample)
        if offset == 2:
            evidence["status_at_2s"] = preview.status()
    status = evidence["status_at_2s"]
    evidence["panel_exit"] = normal_hide(status, visible["panel_pid"])
    require(not status["visible"] and status["panel_pid"] is None and status["session_pid"] is None,
            "An idle Hide left a panel or session service running")
    for sample in evidence["samples"]:
        require(
            sample["total_kib"] <= RSS_LIMIT_KIB,
            f"Cycle {index} at +{sample['target_seconds']}s used {sample['total_mib']:.2f} MiB RSS",
        )
        require(
            [p["pid"] for p in sample["processes"]] == [preview.host],
            f"Cycle {index} had a surviving app helper at +{sample['target_seconds']}s",
        )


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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("app", type=Path, help="absolute or workspace-relative path to the packaged release")
    parser.add_argument("--output", required=True, type=Path, help="path to a new JSON results file")
    parser.add_argument("--fixture", type=Path, default=ROOT / ".cache/redesign-soak-corpus")
    parser.add_argument("--fixture-model-cache", type=Path, help="verified model cache outside the ordinary profile")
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
    if args.local_fixture_snapshots:
        if args.suite != "fixture-snapshots" or args.enable_hotkeys:
            parser.error("--local-fixture-snapshots requires fixture-snapshots without --enable-hotkeys")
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
    if args.suite == "fixture-snapshots":
        os.umask(0o077)
        try:
            fixture_models = args.fixture_model_cache.resolve() if args.fixture_model_cache else None
            fixture, fixture_images = fixture_snapshot_inputs(
                app, args.output.resolve(), fixture_models, local=args.local_fixture_snapshots,
            )
        except (CheckError, OSError, ValueError, subprocess.TimeoutExpired) as error:
            parser.error(str(error))
    probe = args.output.with_name(args.output.stem + "-desktop-probe")
    report = {
        "schema": 2,
        "app": str(app),
        "started_at": datetime.now(timezone.utc).isoformat(),
        "suite": args.suite,
        "fixture": str(fixture) if fixture else None,
        "checks": {},
        "manual_checks": {},
    }
    if args.local_fixture_snapshots:
        report["fixture_environment"] = "local"

    staging = tempfile.TemporaryDirectory(prefix=".freely-preview-report-", dir=args.output.parent)
    staged_report = Path(staging.name) / "report.json"

    def save():
        with tempfile.NamedTemporaryFile(mode="w", encoding="utf-8", dir=staging.name, delete=False) as temporary:
            temporary.write(json.dumps(report, indent=2, ensure_ascii=False) + "\n")
        os.replace(temporary.name, staged_report)

    def publish():
        try:
            os.link(staged_report, args.output)
        except OSError as error:
            print(f"Could not publish to the new results file: {error}", file=sys.stderr)
            return False
        finally:
            staging.cleanup()
        return True

    def check(name, test):
        entry = {"passed": False}
        report["checks"][name] = entry
        started = time.monotonic()
        try:
            test(entry)
            entry["passed"] = True
        except (CheckError, OSError, ValueError, subprocess.TimeoutExpired) as error:
            entry["error"] = str(error)
        entry["duration_seconds"] = time.monotonic() - started
        save()
        print(f"{name}: {'pass' if entry['passed'] else entry['error']}", flush=True)
        return entry["passed"]

    def prepare(evidence):
        evidence["sha256"] = package_evidence(app)
        evidence["os"] = command("/usr/bin/sw_vers", "-productVersion")
        if args.local_fixture_snapshots:
            help_text = command(executable(app), "--help")
            require(help_text.splitlines()[:1] == ["Freely Rust Preview"],
                    "The bundled launcher was not built for Freely Rust Preview")
        if fixture_images is None:
            compile_probe(probe)

    if not check("signed_package", prepare):
        publish()
        return 1
    preview = Preview(app, probe, fixture, fixture_models)
    receiver = None
    original_front = None
    original_input = None
    desktop_available = False
    local_runtime = None

    def restore_receiver():
        nonlocal receiver
        if receiver is None:
            return
        try:
            if original_front and preview.frontmost() == receiver.pid:
                preview.desktop("activate", original_front)
                wait_for(preview.frontmost, lambda pid: pid == original_front, 3, "original foreground")
        finally:
            receiver.terminate()
            receiver.wait(timeout=5)
            receiver = None

    def restore_desktop():
        try:
            if original_input and preview.desktop("preflight")["current_input"] != original_input:
                preview.set_input(original_input)
        finally:
            restore_receiver()

    def start_receiver(entry):
        nonlocal receiver
        receiver = subprocess.Popen([probe, "focus-receiver"], stdout=subprocess.DEVNULL)
        entry["active_pid"] = wait_for(
            preview.frontmost, lambda p: p == receiver.pid, 5, "focus verification window"
        )

    def with_receiver(test, evidence):
        if receiver is None or preview.frontmost() != receiver.pid:
            restore_receiver()
            start_receiver(evidence)
        test(preview, evidence, receiver.pid)

    def no_input(_e):
        raise CheckError("Desktop requires an unlocked console, Accessibility and input event access")

    def launch_preview(entry):
        nonlocal local_runtime
        evidence_id = secrets.token_hex(16) if fixture_images is not None else None
        if evidence_id is not None:
            entry["requested_fixture_run_id"] = evidence_id
        if args.local_fixture_snapshots:
            runtime = Path("/tmp") / f"freely-qa-{os.geteuid()}-{evidence_id}"
            runtime.mkdir(mode=0o700)
            local_runtime = (runtime, private_directory_identity(runtime))
            (runtime / "profile").mkdir(mode=0o700)
        preview.launch(evidence_id)
        entry["status"] = preview.visible()

    def remove_local_runtime(_entry):
        runtime, identity = local_runtime
        require(private_directory_identity(runtime) == identity, "The local Preview profile changed ownership")
        shutil.rmtree(runtime)

    try:
        if args.suite == "startup":
            check("launchservices_open_and_reopen", lambda e: verify_launchservices(preview, e))
            sample_path = args.output.with_name(args.output.stem + "-hidden-host-sample.txt")
            check("hidden_host_without_appkit", lambda e: verify_hidden_images(preview, e, sample_path))
        elif not check("launch", launch_preview):
            return 1

        if fixture_images is not None:
            check("native_fixture_windows", lambda e: verify_fixture_windows(
                preview, e, fixture_images, local=args.local_fixture_snapshots,
                hosted_timed_window=args.hosted_timed_window,
            ))

        if args.suite in ("all", "desktop", "privacy"):
            preflight = preview.desktop("preflight")
            report["desktop_preflight"] = preflight
            original_front = preflight["frontmost_pid"]
            original_input = preflight["current_input"]
            foreground = preview.desktop("frontmost")
            desktop_available = (foreground.get("bundle_id") != "com.apple.loginwindow"
                                 and preflight["accessibility"] and preflight["post_events"]
                                 and not preflight["secure_input"])
            if desktop_available:
                desktop_available = check("desktop_receiver", start_receiver)
                if not desktop_available:
                    restore_receiver()

        if args.suite in ("all", "desktop"):
            report["manual_checks"]["physical_japanese_ime"] = {
                "status": "unverified",
                "requires": "Physical kana and Return in the control NSTextView and Preview",
            }
            check("passive_show_and_100_updates", lambda e: with_receiver(
                lambda p, entry, _pid: verify_passive(p, entry), e
            ) if desktop_available else verify_passive(preview, e))
            desktop_checks = (
                ("finder_open_and_reopen", lambda e: verify_finder(preview, e)),
                ("english_and_russian_global_shortcut", lambda e: with_receiver(
                    lambda p, entry, pid: verify_layout_hotkeys(p, entry, pid, args.enable_hotkeys), e
                )),
                ("native_editor_and_focus_restore", lambda e: with_receiver(verify_editor, e)),
            )

            for name, test in desktop_checks:
                if name not in report["checks"]:
                    passed = check(name, test if desktop_available else no_input)
                    if passed and name == "english_and_russian_global_shortcut":
                        hotkey_sample = args.output.with_name(args.output.stem + "-after-hotkey-sample.txt")
                        check("hidden_host_without_appkit_after_hotkey",
                              lambda e: verify_hidden_images(preview, e, hotkey_sample))
            if args.suite == "desktop":
                check("gpui_answer_scroll_through_hide",
                      (lambda e: with_receiver(verify_desktop_scroll, e)) if desktop_available else no_input)

        if args.suite in ("all", "recovery"):
            check("rapid_visibility_timeout_and_crash_recovery", lambda e: verify_recovery(preview, e))

        if args.suite in ("all", "memory", "session"):
            check("active_session_through_hide", lambda e: with_receiver(verify_session, e)
                  if desktop_available else verify_session(preview, e, None))
            if desktop_available:
                check("gpui_answer_scroll_through_hide", lambda e: with_receiver(
                    lambda p, entry, _pid: verify_answer_scroll(p, entry), e
                ))

            def finish_session(entry):
                if not preview.status()["visible"]:
                    preview.cli("show")
                    preview.visible()
                entry["status"] = end_session(preview)
                require(
                    entry["status"]["session_exit"] and entry["status"]["session_exit"]["code"] == 0,
                    f"No normal session exit after End: {entry['status']['session_exit']}",
                )
                entry["rss_before_hide"] = preview.rss()
                require(
                    not any("FreelySession.app/" in p["image"] for p in entry["rss_before_hide"]["processes"]),
                    "The session executable or its model worker survived End",
                )

            check("end_reaps_session_and_stt", finish_session)
            # Desktop interaction is complete. The timed samples do not require a test window.
            if receiver:
                check("restore_before_rss", lambda _e: restore_desktop())
            if args.suite != "session":
                for index in range(1, CYCLES + 1):
                    if not preview.status()["visible"]:
                        preview.cli("show")
                    check(f"rss_cycle_{index:02d}", lambda e: rss_cycle(preview, e, index))
        if args.suite in ("all", "privacy"):
            report["manual_checks"]["display_share_recipient"] = {
                "status": "unverified",
                "requires": "Remote participant verifies no Freely window, menu icon or fixture text with the hotkey and host restart",
            }
            check("private_display_share_local",
                  (lambda e: with_receiver(
                      lambda p, entry, pid: verify_display_share(p, entry, pid, args.enable_hotkeys and args.suite == "privacy"),
                      e,
                  )) if desktop_available else no_input)
    except (CheckError, OSError, ValueError, subprocess.TimeoutExpired) as error:
        report["execution_error"] = str(error)
        print(f"execution_error: {error}", file=sys.stderr)
    finally:
        if original_input or receiver:
            check("restore_desktop", lambda _e: restore_desktop())
        cleaned = check("owned_process_cleanup", lambda _e: preview.cleanup())
        if local_runtime is not None and cleaned:
            check("private_profile_cleanup", remove_local_runtime)
        def unchanged(entry):
            entry["sha256"] = package_evidence(app)
            require(entry["sha256"] == report["checks"]["signed_package"]["sha256"],
                    "The signed executables changed during verification")
        check("same_signed_release", unchanged)
        report["passed"] = not report.get("execution_error") and all(item["passed"] for item in report["checks"].values())
        if args.suite == "all":
            report["acceptance_passed"] = report["passed"] and not report["manual_checks"]
        report["finished_at"] = datetime.now(timezone.utc).isoformat()
        save()
        published = publish()
    return 0 if published and report["passed"] else 1


if __name__ == "__main__":
    sys.exit(main())
