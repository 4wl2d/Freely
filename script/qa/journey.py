"""Guest-only Freely journeys. Start with macos.py on the host."""

from __future__ import annotations

import contextlib
import json
import os
import selectors
import shutil
import signal
import subprocess
import sys
import time
import traceback
from pathlib import Path

SHARE = Path("/Volumes/My Shared Files/Input")
APP = Path.home() / "Freely.app"
LAUNCHER = APP / "Contents/MacOS/Freely"
PROFILE = Path.home() / "Library/Application Support/Freely/Desktop"
RESULTS = Path("/tmp/freely-results")
PROBE = RESULTS / "probe"
STATUS_FIELDS = ("host_pid", "panel_pid", "session_pid", "revision", "visible",
                 "desired_visible", "session_status", "transcript_segments",
                 "audio_seconds", "generation_status", "draft_utf16_len", "route")
# A request waits for its model under one of these. The second one replaces an
# answer whose transcript was corrected before the first words arrived.
AWAITING_MODEL = ("Waiting for response", "Selected conversation was corrected · answering again")


def require(condition, reason):
    if not condition:
        raise RuntimeError(reason)


def command(*args, timeout=15):
    result = subprocess.run([str(a) for a in args], capture_output=True, text=True, timeout=timeout)
    if result.returncode:
        raise RuntimeError(f"{Path(args[0]).name} exited {result.returncode}: {result.stderr[:350]}")
    return result.stdout


def wait(reason, predicate, timeout=12):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if value := predicate():
            return value
        time.sleep(.1)
    raise TimeoutError(reason)


def probe(*args):
    data = command(PROBE, *args)
    return json.loads(data) if data else None


def require_guest(token):
    require(sys.platform == "darwin" and command("/usr/sbin/sysctl", "-n", "hw.model").startswith("VirtualMac"),
            "This script is guest-only")
    require(len(token) >= 32 and (SHARE / "qa-token").read_text().strip() == token,
            "Test mount does not match this run")
    require(not APP.exists() and not PROFILE.exists(), "Test requires a fresh guest")
    os.environ["FREELY_QA_TOKEN"] = token


def status():
    return json.loads(command(LAUNCHER, "--status", timeout=5))


def wait_for_quit(pid):
    # An IPC connection accepted during teardown can see EOF before a
    # reply. Wait for the original PID to exit, then rule out a successor.
    require(type(pid) is int and pid > 1, "Expected an owned Freely host PID")

    def exited():
        try:
            os.kill(pid, 0)
        except ProcessLookupError:
            return True
        return False

    wait("Quit left a resident host", exited)
    require(status() is None, "Unexpected successor after Quit")


def visible_panel():
    state = status()
    require(not state or not state.get("panel_exit"), "Panel crashed at startup")
    return state if state and state["visible"] and state["panel_pid"] else None


def toggle_bindings(state):
    return [b for b in state["hotkeys"] if b["action"] == "toggleOverlay"]


def check_upgrade_bindings(before, after):
    require([b for b in before if b["action"] == "toggleOverlay"] == [
        dict(action="toggleOverlay", chord=dict(keyCode=49, modifiers=6))], "Missing 1.0.0 shortcut fixture")
    expected = [dict(b, chord={"keyCode": 42, "modifiers": 1}) if b["action"] == "toggleOverlay" else b
                for b in before]
    require(after == expected, "The saved toggle did not migrate or another binding changed")


def new_final(before, after):
    # One finalized line can replace an expired line without increasing
    # the ten-minute transcript count. A draft or a gap cannot pass.
    return (after["transcript_segments"] > 0
            and after.get("latest_final_start_seconds", -1) > before.get("latest_final_start_seconds", -1)
            and after["audio_seconds"] > before["audio_seconds"])


def capture(name, bounds=None):
    args = ["-x"]
    if bounds:
        region = ",".join(str(int(bounds[key])) for key in ("X", "Y", "Width", "Height"))
        args.append("-R" + region)
    command("/usr/sbin/screencapture", *args, RESULTS / (name + ".png"))


def settle_permission(kind):
    # macOS briefly ignores presses on a newly presented security dialog.
    # Match the exact guest prompt again and verify that it actually closed.
    wait("Missing guest permission dialog: " + kind,
         lambda: probe("permission", kind)["handled"])
    time.sleep(.75)
    wait("Permission prompt remained visible: " + kind,
         lambda: not probe("permission", kind)["handled"])


class Journey:
    def __init__(self, config):
        self.config = config
        self.events = []
        self.host = self.panel = self.session = self.window = None
        self.russian = bool(config.get("locked_position") and config.get("language") == "ru")
        self.fixture = None
        self.llama = None

    @property
    def show(self):
        return "Показать Freely" if self.russian else "Show Freely"

    def record(self, stage, state=None, **detail):
        event = {"stage": stage, **detail}
        if state:
            event.update({k: state[k] for k in STATUS_FIELDS})
            if "latest_final_start_seconds" in state:
                event["latest_final_start_seconds"] = state["latest_final_start_seconds"]
        self.events.append(event)
        print(stage, flush=True)

    def current(self):
        state = status()
        require(state and state["host_pid"] == self.host, "The resident host changed")
        require(state["panel_pid"] == self.panel and not state["panel_exit"], "Panel exited or was replaced")
        require(state["session_pid"] == self.session, "Meeting owner changed")
        require(not state["error"], "Host reported an error")
        return state

    def frame(self, visible=True, *, transitioning=False):
        # The WindowServer list can lag AppKit's orderOut acknowledgement.
        # Only wait for the original window during a transition.
        deadline = time.monotonic() + (1 if transitioning else 0)
        while True:
            data = probe("windows")
            panels = [window for window in data["windows"] if window["pid"] == self.panel
                      and window["bounds"]["Height"] > 60 and window["layer"] == 3]
            if panels and self.window is not None:
                require(panels[0]["number"] == self.window, "The native panel window was replaced")
            if len(panels) > 1 or bool(panels) == visible or time.monotonic() >= deadline:
                break
            time.sleep(.05)
        require(len(panels) == int(visible), "Missing, duplicate or unexpectedly visible panel")
        if not visible:
            require(not any(w["bounds"]["Height"] > 60 for w in data["windows"]),
                    "An auxiliary window remained visible")
            return None
        if self.window is None:
            self.window = panels[0]["number"]
        return panels[0]["bounds"]

    def controls(self):
        return {n["id"]: n for n in probe("list", self.panel) if n["id"].startswith("freely-")}

    def control(self, name, timeout=12):
        return wait("Control not available: " + name, lambda: self.controls().get("freely-" + name), timeout)

    def actionable(self, name, failure, timeout=12):
        # A disabled control keeps its node with AXEnabled false, for
        # example a row while Freely saves a model. Wait until it can act.
        node = self.control(name, timeout)
        if node["enabled"]:
            return node
        def enabled():
            current = self.controls().get("freely-" + name)
            return current if current and current["enabled"] else None
        return wait(failure + name, enabled, timeout)

    def press(self, name):
        # At a compact display size the controls share the transcript's
        # scroll area. Opening a long transcript jumps to its latest line.
        # Only on-screen actions appear in the native accessibility tree.
        if name in ("quick-hint", "meeting-transcript-tab", "meeting-pause", "meeting-resume",
                    "focus-question", "meeting-end") and "freely-" + name not in self.controls():
            bounds = self.frame()
            probe("scroll-up", int(bounds["X"] + bounds["Width"] * .5),
                  int(bounds["Y"] + bounds["Height"] * .65))
            self.record("scroll-to-meeting-controls", control=name)
        node = self.actionable(name, "Disabled action: ")
        probe("press", self.panel, node["id"])
        time.sleep(.15)

    def click(self, name):
        node = self.actionable(name, "Disabled control: ")
        x, y, width, height = node["frame"]
        require(width > 0 and height > 0, "Missing rendered hit target")
        probe("click", x + width // 2, y + height // 2)
        time.sleep(.2)

    def screenshot(self, name):
        time.sleep(.15)
        capture(name, self.frame())

    def privacy(self, enabled):
        before = self.current()
        require(before["capture_privacy"] is not enabled, "Unexpected initial privacy state")
        bounds = self.frame()
        self.click("capture-privacy")
        wait("The host missed the privacy change", lambda: self.current()["capture_privacy"] is enabled)
        label = "Privacy on · Limited" if enabled else "Privacy off"
        wait("Missing privacy state", lambda: self.control("capture-privacy")["title"] == label)
        require("macOS" in self.control("capture-privacy")["help"],
                "The privacy button lost its accessible recording warning")
        after = self.current()
        require(after["visible"] and after["revision"] == before["revision"] and self.frame() == bounds,
                "Privacy changed the local window")
        require(after["session_status"] == before["session_status"] and after["route"] == before["route"]
                and after["draft_utf16_len"] == before["draft_utf16_len"], "Privacy changed the meeting")
        self.record("privacy-toggle", after, enabled=enabled)

    def privacy_sample(self, step):
        bounds = self.frame()
        x, y = int(bounds["X"]), int(bounds["Y"])
        outcome = probe("privacy-sample", x, y, x + int(bounds["Width"]) - 1,
                        y + int(bounds["Height"]) - 1, step, self.window)
        self.record("privacy-" + step, self.current(), **outcome)
        require(outcome["samples"] > 100, "Empty privacy sample")
        if step in ("during", "actions"):
            require(outcome["samples"] == outcome["underlay"], "Panel visible in the guest display capture")
        else:
            require(not outcome["underlay"] and outcome["directImage"], "Missing visible control capture")

    def menu(self, label):
        pid = self.session or self.panel
        entries = probe("menu", pid)
        require(any(n["role"] == "AXMenuItem" and n["title"] == label and n["enabled"]
                    for n in entries), "Menu command unavailable: " + label)
        probe("menu", pid, label)

    def shortcut_label(self, pid, conflict=False, chord="⌘\\"):
        if conflict:
            title = "Сочетание для показа окна уже занято" if self.russian else "Show shortcut is already in use"
        else:
            title = "Показать или скрыть" if self.russian else "Show or hide"
        label = title + " · " + chord
        wait("Missing menu shortcut label: " + label,
             lambda: any(n["role"] == "AXMenuItem" and n["title"] == label for n in probe("menu", pid)))
        return label

    def transition(self, visible, action, label):
        before = self.current()
        require(before["visible"] != visible, "Unexpected initial visibility")
        action()

        def settled():
            state = self.current()
            require(state["revision"] <= before["revision"] + 1, "Shortcut or command delivered twice")
            return state if (state["revision"] == before["revision"] + 1
                             and state["visible"] == state["desired_visible"] == visible) else None

        state = wait("No native transition after " + label, settled, timeout=5)
        frame = self.frame(visible, transitioning=True)
        require(settled(), "Visibility changed while waiting for WindowServer")
        self.record(label, state, window=self.window, bounds=frame)
        return state

    @contextlib.contextmanager
    def menu_identity(self):
        owner = self.session or self.panel
        # Retain the status item and Show command on both systems. Sequoia
        # also exposes a distinct window number for the menu bar item.
        with (subprocess.Popen([PROBE, "watch-menu", str(owner), self.show], stdin=subprocess.PIPE,
                               stdout=subprocess.PIPE) as observer, selectors.DefaultSelector() as selector):
            selector.register(observer.stdout, selectors.EVENT_READ)
            def checked_frame():
                observer.stdin.write(b"check\n")
                observer.stdin.flush()
                require(selector.select(5), "Menu observer timed out")
                line = observer.stdout.readline()
                require(line, "The original native menu item disappeared")
                frame = json.loads(line)
                require(len(frame) == 4 and all(v > 0 for v in frame[2:]), "Unexpected native menu frame")
                if self.config["macos"] == "15":
                    items = [w for w in probe("windows")["windows"] if w["layer"] == 25]
                    require(len(items) == 1 and items[0]["pid"] == owner, "Missing or duplicate Freely menu item")
                    return items[0]["number"]
                return frame
            try:
                yield checked_frame
            finally:
                observer.stdin.close()
                try:
                    observer.wait(timeout=2)
                except subprocess.TimeoutExpired:
                    observer.terminate()

    def ignored_shortcut(self, key):
        before = self.current()
        probe(key)
        time.sleep(.35)
        after = self.current()
        require(after["revision"] == before["revision"]
                and after["visible"] == after["desired_visible"] == before["visible"],
                f"Unexpected visibility change from {key}")
        self.frame(after["visible"])
        self.record("legacy-shortcut-ignored" if key == "legacy-toggle" else "default-shortcut-ignored", after)

    def cycles(self):
        probe("finder")
        wait("Finder never became active", lambda: probe("check")["front"] == "com.apple.finder")
        with self.menu_identity() as menu_item:
            self.shortcut_cycles(menu_item)
        require(probe("check")["front"] == "com.apple.finder", "Passive restore stole guest focus")

    def shortcut_cycles(self, menu_item):
        original = self.frame()
        item = menu_item()
        self.record("native-menu-item", owner=self.session or self.panel, identity=item,
                    method="retained-ax-items-and-window" if self.config["macos"] == "15" else "retained-ax-items")
        self.ignored_shortcut("legacy-toggle")
        hide = "Скрыть Freely" if self.russian else "Hide Freely"
        self.transition(False, lambda: self.menu(hide), "background-menu-hide")
        require(menu_item() == item, "Menu Hide removed the menu item")
        self.ignored_shortcut("legacy-toggle")
        self.transition(True, lambda: self.menu(self.show), "background-menu-show")
        require(menu_item() == item, "Menu Show replaced the menu item")
        self.transition(False, lambda: probe("modifier-first"), "modifier-first-hide")
        self.transition(True, lambda: probe("toggle"), "modifier-first-show")
        require(menu_item() == item, "Modifier release replaced the menu item")
        for index in range(self.config["cycles"]):
            self.transition(False, lambda: probe("toggle", "hold" if index == 0 else "tap"), "shortcut-hide")
            require(menu_item() == item, "Hide removed the menu item")
            self.transition(True, lambda: probe("toggle"), "shortcut-show")
            require(self.frame() == original, "Panel moved during a visibility cycle")
            require(menu_item() == item, "Show replaced the menu item")
        before = self.current()["revision"]
        probe("toggle", "burst")

        def settled():
            state = self.current()
            require(state["revision"] <= before + 8, "A rapid shortcut was delivered twice")
            return state if (state["revision"] == before + 8 and state["visible"]
                             and state["desired_visible"]) else None

        state = wait("Lost a shortcut in a burst of eight presses", settled, timeout=5)
        require(self.frame() == original and menu_item() == item,
                "Rapid presses changed the panel or menu item")
        self.record("rapid-shortcuts", state, presses=8, window=self.window, menu_identity=item)

    def drag(self, x, y, precise=False, source="grip"):
        bounds = self.frame()
        dx, dy = int(bounds["Width"] / 2), 24 if bounds["Height"] < 360 else 11
        if source == "strip":
            # A guest first-login notification can cover the middle of the
            # grip after snapping right. Grab the left end of the same strip.
            dx = 56
        elif source != "grip":
            # Drag the blank gap immediately before the first header action.
            controls = self.controls()
            left, top, _, height = controls.get("freely-capture-privacy", controls["freely-meeting-hide"])["frame"]
            dx = {"title": 34, "header": dx, "gap": int(left - bounds["X"] - 6)}[source]
            dy = int(top + height / 2 - bounds["Y"])
        probe("drag", int(bounds["X"]) + dx, int(bounds["Y"]) + dy,
              int(x) + dx, int(y) + dy, "option" if precise else "snap")
        return self.frame()

    def check_drag(self, frame, x, y, label):
        # WindowServer can still report an intermediate frame under load.
        # Observe the original gesture through mouse-up, never send a retry.
        deadline = time.monotonic() + 2
        while abs(frame["X"] - x) > 1 or abs(frame["Y"] - y) > 1:
            require(time.monotonic() < deadline, f"{label} expected ({x}, {y}), received {frame}")
            time.sleep(.1)
            frame = self.frame()
        return frame

    def guide_drag(self, page):
        left, top, _, _ = probe("windows")["work"]
        for source, offset in (("grip", 80), ("title", 150), ("header", 220), ("gap", 290)):
            x, y = left + offset, top + 40
            frame = self.check_drag(self.drag(x, y, source=source), x, y, f"{page} {source} drag")
            self.record("guide-drag", page=page, source=source, bounds=frame, expected=[x, y])

    def unlock_position(self):
        path = PROFILE / "settings.json"
        expected = json.loads(path.read_text())
        prefs = expected["preferences"]
        require(prefs["panel"]["positionLocked"] and not prefs["onboardingCompleted"],
                "Missing locked onboarding profile")
        before = self.frame()
        for source in ("grip", "title"):
            require(self.drag(60, 70, source=source) == before, "Locked panel moved")
        self.record("locked-panel-stationary", bounds=before)
        probe("actions")
        controls = self.controls()
        require("freely-welcome-local" in controls and "freely-action-selection" not in controls,
                "Actions displaced the guide")
        self.record("onboarding-actions-unavailable")
        if self.config.get("narrow"):
            require(before["Width"] == 520, "Saved minimum width was not restored")
            self.menu("Проверить обновления…" if self.russian else "Check for Updates…")
            failure = "Не удалось проверить обновления" if self.russian else "Could not check for updates"
            wait("Missing offline update result",
                 lambda: self.controls().get("freely-meeting-status", {}).get("status") == failure, timeout=18)
            self.screenshot("01-update-result")
            self.record("narrow-update-notice", bounds=self.frame())
        if self.config["scenario"] == "guide":
            self.guide_pages(locked=True)
        node = self.control("unlock-position", timeout=3)
        title = "Разблокировать положение" if self.russian else "Unlock position"
        require(node["role"] == "AXButton" and node["title"] == title and node["enabled"],
                "Missing localized Unlock position button")
        x, y, width, height = node["frame"]
        hide = self.control("meeting-hide")["frame"]
        require(width > 0 and height > 0 and before["X"] <= x and before["Y"] <= y
                and x + width <= hide[0] and hide[0] + hide[2] <= before["X"] + before["Width"]
                and abs(y - hide[1]) <= 1, "Unlock or Hide clipped or overlapping")
        if self.config["conflict"]:
            # Only the disposable guest writes here. A competing preferences
            # writer must leave the panel locked and the button available.
            import fcntl
            lock = PROFILE / ".settings.lock"
            lock.touch(mode=0o600, exist_ok=True)
            with lock.open("r+b") as writer:
                fcntl.flock(writer, fcntl.LOCK_EX | fcntl.LOCK_NB)
                self.press("unlock-position")
                error = "Не удалось сохранить" if self.russian else "Could not save"
                wait("Missing lock error", lambda: self.control("meeting-status")["status"].startswith(error))
                require(json.loads(path.read_text()) == expected and self.drag(60, 70) == before,
                        "A failed unlock changed the settings or allowed motion")
                self.control("unlock-position")
                self.record("lock-save-refused")
        if self.config.get("upgrade_from"):
            method = "keyboard"
            # The initial focus is in the body. Tab through the two languages
            # and Set up audio, then wrap around to the first header control.
            for _ in range(4):
                probe("tab")
            self.screenshot("01-unlock-focus")
            probe("enter" if self.config["macos"] == "15" else "space")
        elif self.config["macos"] == "15":
            method = "click"
            self.click("unlock-position")
        else:
            method = "AXPress"
            self.press("unlock-position")
        wait("Unlock button did not disappear", lambda: "freely-unlock-position" not in self.controls())
        prefs["panel"]["positionLocked"] = False
        require(json.loads(path.read_text()) == expected, "Unlock changed unrelated preferences")
        require(self.frame() == before, "Unlock moved the panel")
        self.record("onboarding-unlocked", button=node, hide=hide, method=method)
        self.screenshot("01-unlocked")
        if self.config["scenario"] == "guide":
            for _ in range(4):
                self.press("welcome-back")
            self.control("welcome-local")

    def guide_pages(self, locked):
        """Reach Review without starting capture, even when large text requires scrolling."""
        def visit(page):
            if locked:
                self.control("unlock-position")
                before = self.frame()
                require(self.drag(60, 70, source="title") == before, f"Locked {page} moved")
                self.record("locked-guide-page", page=page, bounds=before)
            else:
                require("freely-unlock-position" not in self.controls(), "Obsolete unlock button")
                self.guide_drag(page)
            self.screenshot(("locked-" if locked else "unlocked-") + page)

        def reveal(control):
            if "freely-" + control not in self.controls():
                bounds = self.frame()
                probe("scroll-down", int(bounds["X"] + bounds["Width"] / 2),
                      int(bounds["Y"] + bounds["Height"] / 2))
            self.control(control)

        self.press("welcome-local")
        self.control("welcome-back")
        visit("audio")
        reveal("all-system-audio")
        self.press("all-system-audio")
        self.press("welcome-audio-next")
        self.control("welcome-speech-next", timeout=30)
        visit("speech")
        reveal("welcome-models")
        self.press("welcome-models")
        visit("models")
        self.press("welcome-back")
        self.press("welcome-speech-next")
        self.control("setup-transcription-only")
        visit("answers")
        reveal("welcome-connect")
        self.press("welcome-connect")
        reveal("welcome-custom-server")
        visit("answer-connections")
        self.press("setup-transcription-only")
        self.control("preparation-start")
        visit("review")
        require(self.current()["session_pid"] is None, "Setup started a meeting")

    def alignment_guides(self, before, work):
        left, top, width, height = work
        compact = before["Height"] < 360
        grip = (int(before["Width"] / 2), 24 if compact else 11)
        x = int(left + round((width - before["Width"]) / 2))
        y = int(top + round((height - before["Height"]) / 2))
        front = probe("check")["front"]

        def observe():
            windows = [w for w in probe("windows")["windows"] if w["pid"] == self.panel and w["layer"] == 3]
            panel = next(w["bounds"] for w in windows if w["number"] == self.window)
            lines = [w["bounds"] for w in windows if w["number"] != self.window]
            return panel, sorted(lines, key=lambda rect: rect["Width"])

        def move(offset, expected_x, precise=False):
            probe("drag-move", x + grip[0] + offset, y + grip[1] + 4, "option" if precise else "snap")
            # A new overlay can enter the WindowServer list a frame after
            # the panel moves. Observe the original input without replaying it.
            deadline = time.monotonic() + 1
            while True:
                panel, lines = observe()
                if panel["X"] == expected_x and len(lines) == (0 if precise else 2):
                    return panel, lines
                require(time.monotonic() < deadline, f"Drag {offset} expected X={expected_x}, got {panel}, {lines}")
                time.sleep(.02)

        probe("drag-start", int(before["X"]) + grip[0], int(before["Y"]) + grip[1])
        try:
            require(observe() == (before, []), "Mouse-down alone showed guides or moved the panel")
            panel, lines = move(-5, x)
            require(abs(panel["X"] - x) <= 1 and abs(panel["Y"] - y) <= 1, "Missed center snap")
            require(len(lines) == 2, "Expected two alignment guides during drag")
            vertical, horizontal = lines
            require(vertical["Height"] == height and vertical["Y"] == top and vertical["Width"] <= 8
                    and abs(vertical["X"] + vertical["Width"] / 2 - (left + width / 2)) <= 1,
                    "Vertical guide missed the work area center")
            require(horizontal["Width"] == width and horizontal["X"] == left and horizontal["Height"] <= 8
                    and abs(horizontal["Y"] + horizontal["Height"] / 2 - (top + height / 2)) <= 1,
                    "Horizontal guide missed the work area center")
            mode = "compact" if compact else ("meeting" if self.session else "onboarding")
            capture("dragging-" + mode)
            require(move(9, x)[0] == panel, "Small movement broke the center snap")
            escaped, _ = move(11, x + 11)
            require(escaped["X"] == x + 11 and escaped["Y"] == panel["Y"], "Sticky center snap")
            free, bypass = move(5, x + 5, precise=True)
            require(not bypass and free["X"] == x + 5 and free["Y"] == y + 4, "Option retained a guide")
            restored = move(4, x)
            require(restored == (panel, lines), f"Guides changed after Option: {restored} vs {(panel, lines)}")
            # The other app still owns the keyboard. Modifier changes with
            # no mouse motion must preview exactly where mouse-up will land.
            try:
                probe("option-down")
                wait("Stationary Option did not release the snap",
                     lambda: observe() == ({**panel, "X": x + 4, "Y": y + 4}, []), timeout=1)
            finally:
                probe("option-up")
            wait("Stationary Option release did not restore the preview",
                 lambda: observe() == (panel, lines), timeout=1)
        finally:
            probe("drag-end", x + grip[0] + 4, y + grip[1] + 4)
        require(observe() == (panel, []), "Mouse-up changed the snap or left guides behind")
        require(probe("check")["front"] == front, "Dragging stole focus")
        self.record("alignment-guides", mode=mode, bounds=panel, guides=lines)

    def movement(self):
        before = self.frame()
        work = probe("windows")["work"]
        self.alignment_guides(before, work)
        left, top, width, height = work
        dx, dy = width - before["Width"], height - before["Height"]
        center = left + round(dx / 2)
        for x, y, snap_x, snap_y, precise in (
            (left + 81, top + 44, left + 81, top + 44, False),
            (left + 5, top + 4, left, top, False),
            (left + dx - 5, top + 4, left + dx, top, False),
            (left + 5, top + dy - 3, left, top + dy, False),
            (left + 4, top + 44, left, top + 44, False),
            (left + dx - 4, top + 44, left + dx, top + 44, False),
            (left + 81, top + 4, left + 81, top, False),
            (left + 81, top + dy - 4, left + 81, top + dy, False),
            (center - 5, top + 44, center, top + 44, False),
            (left + 81, top + round(dy / 2) - 5, left + 81, top + round(dy / 2), False),
            (center + 5, top + round(dy / 4) + 4, center, top + round(dy / 4), False),
            (center + 4, top + round(dy / 2) + 4, center, top + round(dy / 2), False),
            (center + 6, top + round(dy / 2) + 6, center + 6, top + round(dy / 2) + 6, True),
            (left + dx - 4, top + dy - 3, left + dx, top + dy, False),
            (center + 3, top + round(dy / 4) + 5, center, top + round(dy / 4), False),
        ):
            source = "strip" if self.frame()["X"] == left + dx else "grip"
            frame = self.check_drag(self.drag(x, y, precise, source=source), snap_x, snap_y, "Drag")
            self.record("precise-drag" if precise else "drag", bounds=frame, expected=[snap_x, snap_y])
        self.screenshot("positioned-" + ("compact" if before["Height"] < 360 else "expanded"))

    def previous_installation(self):
        command("/usr/bin/ditto", SHARE / "previous.app", APP)
        require(status() is None, "An existing host could invalidate the upgrade")
        shell = PROFILE / "Shell"
        shell.mkdir(parents=True, mode=0o700)
        (shell / "shell-state.json").write_text(json.dumps({"hotkeys_enabled": True, "display_share": "inactive"}))
        shutil.copyfile(SHARE / "settings.json", PROFILE / "settings.json")
        command("/usr/bin/open", "-n", APP)

        old = wait("1.0.0 panel did not open", visible_panel, timeout=30)
        require(old["session_pid"] is None and not old["error"], "Expected an idle 1.0.0 host")
        self.record("previous-launch", old, binding=toggle_bindings(old), tap=old["hotkey_tap"])
        require(toggle_bindings(old) == [dict(action="toggleOverlay", key_code=49, modifiers=6, status=-9868)]
                and old["hotkey_tap"] == dict(requested=True, attached=False, enabled=False,
                                              reason="post_event_access_required"),
                "The 1.0.0 host did not reproduce the unavailable keyboard permission")
        command(LAUNCHER, "--hide")

        def retired():
            state = status()
            require(state and state["host_pid"] == old["host_pid"] and state["session_pid"] is None,
                    "The 1.0.0 host changed or started a meeting")
            return state if not state["visible"] and state["panel_pid"] is None else None

        hidden = wait("1.0.0 Hide did not retire the original frontend", retired)
        require(hidden["panel_exit"]["pid"] == old["panel_pid"], "Missing original 1.0.0 frontend exit")
        self.record("previous-hide-retired-panel", hidden, exited=old["panel_pid"])
        command(LAUNCHER, "--quit")
        wait_for_quit(old["host_pid"])
        APP.rename(RESULTS / "retired-bundle")
        return old

    def shortcut_preferences(self):
        # Start each alternative with the same synthetic 1.0.0 profile.
        # No host, writer or meeting may be active when replacing it.
        for case in ("custom", "unbound", "opt-out", "toggle-opt-out", "internal-conflict"):
            require(status() is None, "A host is still running before the shortcut check")
            profile = json.loads((SHARE / "settings.json").read_text())
            bindings = profile["preferences"]["shortcuts"]
            toggle = next(b for b in bindings if b["action"] == "toggleOverlay")
            if case == "custom":
                toggle["chord"] = {"keyCode": 42, "modifiers": 9}
            elif case == "unbound":
                del toggle["chord"]
            elif case == "internal-conflict":
                hint = next(b for b in bindings if b["action"] == "answerNow")
                hint["chord"] = {"keyCode": 42, "modifiers": 1}
            enabled = case != "opt-out"
            shell = PROFILE / "Shell/shell-state.json"
            preferences = {"hotkeys_enabled": enabled, "display_share": "inactive"}
            if case == "toggle-opt-out":
                preferences["toggle_enabled"] = False
            shell.write_text(json.dumps(preferences))
            (PROFILE / "settings.json").write_text(json.dumps(profile))
            command("/usr/bin/open", "-n", APP)
            state = wait("No panel for " + case, visible_panel, timeout=30)
            require(state["host_pid"] != self.host and state["session_pid"] is None
                    and state["hotkey_tap"]["requested"] == enabled, "Wrong host or shortcut preference")
            self.host, self.panel, self.window = state["host_pid"], state["panel_pid"], None
            self.control("welcome-local")
            self.frame()
            current = toggle_bindings(state)
            if case == "custom":
                require(current == [dict(action="toggleOverlay", key_code=42, modifiers=9, status=0)],
                        "Custom binding did not register")
                self.shortcut_label(self.panel, chord="⇧⌘\\")
            elif case == "unbound":
                require(not current, "An unassigned toggle was populated")
            elif case in ("opt-out", "toggle-opt-out"):
                require(current and current[0]["status"] != 0, "Disabled shortcuts were enabled")
            else:
                require(current == [dict(action="toggleOverlay", key_code=42, modifiers=1, status=-9878)]
                        and any(b["action"] == "answerNow" and b["key_code"] == 42 and b["modifiers"] == 1
                                and b["status"] != -9878 for b in state["hotkeys"]),
                        "An existing custom Hint lost its shortcut")
                self.shortcut_label(self.panel, conflict=True)
            self.record("preference-" + case, state, binding=current)
            probe("finder")
            wait("Finder never became active", lambda: probe("check")["front"] == "com.apple.finder")
            def toggle_action(visible):
                if case == "custom":
                    probe("toggle", "custom")
                else:
                    self.menu(self.show if visible else "Hide Freely")
            self.transition(False, lambda: toggle_action(False), case + "-hide")
            self.ignored_shortcut("toggle")
            self.ignored_shortcut("legacy-toggle")
            self.transition(True, lambda: toggle_action(True), case + "-show")
            self.menu("Quit Freely")
            wait_for_quit(self.host)
            saved = json.loads((PROFILE / "settings.json").read_text())["preferences"]["shortcuts"]
            if case in ("custom", "unbound"):
                require(saved == bindings, "A saved custom or unassigned shortcut changed")
            else:
                check_upgrade_bindings(bindings, saved)
            require(json.loads(shell.read_text()) == preferences, "Shortcut preference was overwritten")
            self.record("quit")

    def launch(self):
        previous = self.previous_installation() if self.config.get("upgrade_from") else None
        command("/usr/bin/ditto", SHARE / "Freely.app", APP)
        if self.config["dark"]:
            # Ask the guest to apply the change. Modifying a preference alone
            # leaves the running WindowServer in its previous appearance.
            with subprocess.Popen([
                "/usr/bin/osascript", "-e", 'tell application "System Events" to tell appearance preferences',
                "-e", "set dark mode to true", "-e", "return dark mode", "-e", "end tell",
            ], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as request:
                try:
                    wait("No guest appearance response",
                         lambda: request.poll() is not None or probe("permission", "appearance")["handled"])
                    mode, _ = request.communicate(timeout=6)
                    require(request.returncode == 0 and mode.strip() == "true", "Guest did not switch to Dark Mode")
                finally:
                    if request.poll() is None:
                        request.terminate()
        if self.config.get("locked_position") and not previous:
            shell = PROFILE / "Shell"
            shell.mkdir(parents=True, mode=0o700)
            (shell / "shell-state.json").write_text(json.dumps({"hotkeys_enabled": True, "display_share": "inactive"}))
            shutil.copyfile(SHARE / "settings.json", PROFILE / "settings.json")
            if self.config["scenario"] == "guide":
                shutil.copytree(SHARE / "parakeet", PROFILE / "Models" / self.config["parakeet"])
        require(status() is None, "Unexpected existing host")
        with contextlib.ExitStack() as stack:
            if self.config["conflict"]:
                blocker = stack.enter_context(subprocess.Popen(
                    [PROBE, "hold-shortcut"], stdin=subprocess.PIPE, stdout=subprocess.PIPE))
                stack.callback(blocker.stdin.close)
                with selectors.DefaultSelector() as selector:
                    selector.register(blocker.stdout, selectors.EVENT_READ)
                    require(selector.select(10) and blocker.stdout.readline() == b"ready\n", "Could not reserve the shortcut")
            command("/usr/bin/open", "-n", APP)
            state = wait("Panel did not open", visible_panel, timeout=30)
            if self.config["conflict"]:
                require(toggle_bindings(state) == [dict(action="toggleOverlay", key_code=42, modifiers=1, status=-9878)],
                        "Freely claimed to own a reserved shortcut")
                self.record("shortcut-conflict", state, binding=toggle_bindings(state),
                            label=self.shortcut_label(state["panel_pid"], conflict=True))
                blocker.stdin.close()
                blocker.wait(timeout=5)
                def recovered():
                    after = status()
                    require(after["panel_pid"] == state["panel_pid"] and after["host_pid"] == state["host_pid"],
                            "Shortcut recovery replaced a process")
                    return after if any(b["action"] == "toggleOverlay" and b["status"] == 0
                                        for b in after["hotkeys"]) else None
                state = wait("Shortcut did not recover after release", recovered, timeout=20)
                self.record("shortcut-recovered", state)
        self.host, self.panel = state["host_pid"], state["panel_pid"]
        self.control("welcome-local")
        binding = toggle_bindings(state)
        version = command("/usr/bin/sw_vers", "-productVersion").strip()
        self.record("first-launch", state, binding=binding, os=version, tap=state["hotkey_tap"],
                    label=self.shortcut_label(self.panel))
        require(version.split(".")[0] == self.config["macos"], "Guest OS does not match the requested image")
        require(binding == [dict(action="toggleOverlay", key_code=42, modifiers=1, status=0)],
                "Missing native Command+backslash registration")
        if previous:
            require(self.host != previous["host_pid"] and self.panel != previous["panel_pid"]
                    and state["hotkey_tap"] == previous["hotkey_tap"],
                    "Upgrade reused a process or changed the optional keyboard permission")
            before = json.loads((SHARE / "settings.json").read_text())["preferences"]["shortcuts"]
            after = json.loads((PROFILE / "settings.json").read_text())["preferences"]["shortcuts"]
            check_upgrade_bindings(before, after)
            self.record("shortcut-upgrade", state, preserved=len(after) - 1)
        elif not self.config.get("locked_position"):
            require(not state["hotkey_tap"]["requested"], "First launch requested a keyboard tap")
            require(not (PROFILE / "settings.json").exists(), "First launch was not clean")
        self.screenshot("01-welcome")
        if self.config["dark"]:
            require(probe("welcome-background")["dark"], "The captured panel is not in Dark Mode")
            self.record("dark-panel")
        if self.config["scenario"] == "smoke":
            bounds = self.frame()
            x, y = int(bounds["X"]), int(bounds["Y"])
            left, top, _, height = self.control("welcome-local")["frame"]
            change = probe("welcome-transparency", x, y, x + int(bounds["Width"]) - 1,
                           y + int(bounds["Height"]) - 1, left + 12, top + height // 2)
            # Allow native materials to vary, but reject the old near-opaque
            # panel, an unpainted background or global alpha on the controls.
            require(.10 <= change["background"] <= .35 and change["button"] < .025,
                    f"Unexpected onboarding backdrop or button response: {change}")
            self.record("welcome-transparency", **change)
        if self.config["language"] == "ru":
            if not self.russian:
                self.press("welcome-russian")
                self.russian = True
                self.shortcut_label(self.panel)
            require("Добро пожаловать" in self.control("welcome-title")["title"], "Language did not change")
            self.screenshot("01-welcome-ru")
        probe("activate", self.panel)
        wait("Freely never became active", lambda: probe("check")["front"] == "local.freely.app.panel")
        if self.config.get("locked_position"):
            self.unlock_position()
        else:
            require("freely-unlock-position" not in self.controls(), "Unexpected lock on clean setup")
        self.guide_drag("welcome")
        positioned = self.frame()
        self.ignored_shortcut("legacy-toggle")
        self.transition(False, lambda: probe("toggle"), "foreground-shortcut-hide")
        self.transition(True, lambda: self.menu(self.show), "idle-menu-show")
        probe("finder")
        wait("Finder never became active", lambda: probe("check")["front"] == "com.apple.finder")
        self.transition(False, lambda: self.click("meeting-hide"), "idle-hide")
        self.transition(True, lambda: probe("toggle"), "background-shortcut-show")
        require(self.frame() == positioned, "Onboarding placement changed after Hide")
        require(probe("check")["front"] == "com.apple.finder", "Passive restore stole guest focus")
        self.cycles()
        self.movement()
        if self.config.get("locked_position"):
            self.reopen_guide()
        if self.config["scenario"] == "guide":
            self.guide_pages(locked=False)
        elif self.config["text_size"] == 200:
            self.press("welcome-local")
            self.control("welcome-back")
            self.guide_drag("audio")
            before = self.frame()
            self.screenshot("02-large-audio")
            center = (int(before["X"] + before["Width"] // 2), int(before["Y"] + before["Height"] // 2))
            probe("scroll-down", *center)
            self.click("all-system-audio")
            self.control("welcome-audio-next")
            # The selected source adds its disclosure above the picker.
            probe("scroll-down", *center)
            self.screenshot("02-large-sources")
            self.click("welcome-audio-next")
            self.control("local-speech-model-control")
            self.guide_drag("speech")
            self.screenshot("03-large-speech")
            probe("scroll-down", *center)
            self.control("welcome-models")
            self.screenshot("03-large-model-options")
            self.record("large-text-scroll-and-select")
            self.press("welcome-back")
            self.press("welcome-back")

    def reopen_guide(self):
        bounds = self.frame()
        self.menu("Завершить Freely" if self.russian else "Quit Freely")
        wait_for_quit(self.host)
        command("/usr/bin/open", "-n", APP)
        state = wait("Guide did not reopen", visible_panel, timeout=30)
        require(state["host_pid"] != self.host and state["panel_pid"] != self.panel,
                "Relaunch reused an earlier process")
        self.host, self.panel, self.window = state["host_pid"], state["panel_pid"], None
        self.control("welcome-local")
        require(self.frame() == bounds and "freely-unlock-position" not in self.controls(),
                "Guide lost the position or lock choice after relaunch")
        self.record("guide-relaunch", self.current(), bounds=bounds)
        self.screenshot("01-relaunched")

    def settings(self):
        # Use the actual AppKit status item and a second GPUI window. An
        # unsaved edit should survive a toggle from the native text editor.
        bounds = self.frame()
        x = int(bounds["X"] + bounds["Width"] / 2)
        y = int(bounds["Y"]) + 11

        def guide_windows():
            # AppKit may add a temporary, panel-sized window for its order-out
            # animation. Only the two thin strips are alignment guides.
            return [w for w in probe("windows")["windows"]
                    if w["pid"] == self.panel and w["layer"] == 3
                    and min(w["bounds"]["Width"], w["bounds"]["Height"]) <= 8]

        probe("drag-start", x, y)
        try:
            probe("drag-move", x + 40, y)
            wait("Missing guides before Settings", lambda: len(guide_windows()) == 2)
            self.menu("Settings…")
            self.control("panel-opacity-current")
            remaining = guide_windows()
            require(not remaining, f"Settings left alignment guides behind: {remaining}")
            self.record("settings-interrupted-drag")
        finally:
            probe("drag-end", x + 40, y)
        for index, percent in ((2, 100), (1, 85), (0, 76)):
            self.press(f"panel-opacity-{index}")
            wait("Opacity did not update", lambda: self.control("panel-opacity-current")["status"].endswith(f"{percent}%"))
            profile = json.loads((PROFILE / "settings.json").read_text())
            require(profile["preferences"]["overlay"]["opacity"] == percent / 100, "Opacity was not saved")
        self.record("backdrop-choices")
        self.press("settings-context-and-instructions")
        self.press("context-open")
        self.press("context-general")
        self.press("context-focus-instructions")
        probe("draft", self.panel)
        before = self.current()

        def settings_window():
            windows = [w for w in probe("windows")["windows"] if w["pid"] == self.panel and w["bounds"]["Height"] > 100]
            require(len(windows) == 1 and windows[0]["number"] != self.window, "Expected only the Settings window")
            return windows[0]

        editor = settings_window()
        self.transition(False, lambda: probe("toggle"), "settings-hide")
        probe("toggle")
        wait("Settings did not return", lambda: self.current()["visible"])
        require(self.current()["revision"] == before["revision"] + 2 and settings_window() == editor,
                "A replacement window displaced the editor")
        self.control("context-save")
        capture("settings-draft", editor["bounds"])
        self.record("settings-restored", self.current(), window=editor["number"])
        self.press("context-back")
        self.press("profiles-open")
        self.press("profile-new")
        self.control("profile-save")
        self.press("profile-import")
        wait("Profile import sheet did not open", lambda: probe("import-sheet", self.panel)["open"])
        capture("profile-import", editor["bounds"])
        hidden = self.transition(False, lambda: probe("toggle"), "import-sheet-hide")
        probe("toggle")
        wait("Profile editor did not return", lambda: self.current()["visible"])
        restored = self.current()
        require(restored["revision"] == hidden["revision"] + 1 and restored["desired_visible"]
                and settings_window() == editor, "Hide replaced the profile editor or toggled twice")
        require(self.control("profile-save")["enabled"] and not probe("import-sheet", self.panel)["open"],
                "Profile editor stayed locked after the chooser was dismissed")
        self.record("profile-draft-restored", restored, window=editor["number"])
        self.press("profile-close")
        self.press("settings-interface")
        self.press("close-appearance")
        self.control("welcome-local")
        self.frame()

    def passive(self):
        probe("finder")
        wait("Could not focus guest Finder", lambda: probe("check")["front"] == "com.apple.finder")
        self.transition(False, lambda: self.menu("Hide Freely"), "passive-hide")
        self.transition(True, lambda: command(LAUNCHER, "--probe-passive"), "passive-show")
        report = wait("No passive focus receipt", lambda: self.current()["passive"])
        require(report["updates"] == 100 and report["frontmost_unchanged"]
                and not report["app_became_active"] and not report["window_became_key"],
                "A passive update took focus")
        self.record("passive-updates", self.current(), updates=report["updates"])

    def sharing_lock(self):
        # A full-display privacy lock must still wait for actual helper exit.
        before = self.current()
        locked = json.loads(command(LAUNCHER, "--begin-display-share"))
        require(locked["display_share"]["ready"] and locked["panel_pid"] is None
                and locked["panel_exit"]["pid"] == self.panel and locked["panel_exit"]["acknowledged"]
                and not locked["panel_exit"]["forced"], "Privacy lock did not cleanly retire the panel")
        for action in ("--toggle", "--end-display-share", "--toggle"):
            state = json.loads(command(LAUNCHER, action))
            require(not state["visible"] and not state["panel_pid"], "Unexpected reveal during privacy lock")
            probe("toggle")
            locked = status()
            require(locked["host_pid"] == self.host and locked["revision"] == state["revision"]
                    and not locked["visible"] and not locked["panel_pid"], "Shortcut bypassed the privacy lock")
        command(LAUNCHER, "--show")
        wait("Explicit Show failed after privacy lock", lambda: status()["visible"])
        after = status()
        require(after["host_pid"] == before["host_pid"] and after["panel_pid"] != self.panel,
                "Privacy lock recovered the wrong process")
        self.record("privacy-lock-then-explicit-show", after)
        self.panel = after["panel_pid"]
        self.window = None
        self.frame()
        command(LAUNCHER, "--quit")
        wait_for_quit(self.host)
        self.record("quit")

    def prepare(self):
        self.click("welcome-local")
        self.control("microphone-off")
        self.guide_drag("audio")
        if self.config["microphone"]:
            mic = self.control("microphone-device-0")
            require("BlackHole" in mic["title"], "Unexpected guest microphone")
            self.press("microphone-device-0")
            self.press("meeting-audio-off")
        else:
            self.press("microphone-off")
            self.press("all-system-audio")
        self.control("welcome-audio-next")
        self.screenshot("02-audio")
        if self.config.get("parakeet"):
            shutil.copytree(SHARE / "parakeet", PROFILE / "Models" / self.config["parakeet"])
        self.press("welcome-audio-next")
        self.guide_drag("speech")
        if not self.config.get("parakeet"):
            self.control("local-speech-model-control")
            self.screenshot("03-model-required")
            require("freely-welcome-speech-next" not in self.controls(), "Missing model allowed progression")
            # Supply only the verified, public model bytes. The product must
            # discover and verify the model itself before exposing Continue.
            folder = PROFILE / "Models" / ("whisper-base-q5_1-" + self.config["whisper_revision"])
            folder.mkdir(parents=True)
            shutil.copyfile(SHARE / "ggml-base-q5_1.bin", folder / "ggml-base-q5_1.bin")
            self.press("welcome-models")
            self.control("local-speech-variant-1")
            self.guide_drag("models")
            self.press("local-speech-variant-1")
            self.press("welcome-back")
        self.control("welcome-speech-next", timeout=30)
        self.screenshot("03-model-verified")
        self.record("parakeet-verified" if self.config.get("parakeet") else "whisper-verified")
        self.press("welcome-speech-next")
        self.control("setup-transcription-only")
        self.guide_drag("answers")
        self.screenshot("04-optional-answers")

    def custom_answer(self, server, use_key):
        self.press("welcome-custom-server")
        self.press("custom-answer-api-key" if use_key else "custom-answer-no-key")
        self.press("custom-answer-address-field")
        probe("address", self.panel)
        if use_key:
            self.press("custom-answer-key-field")
            probe("bad-key", self.panel)
            self.press("custom-answer-models")
            wait("No credential rejection", lambda: server.rejections == 1)
            self.control("custom-status")
            self.control("custom-answer-models")
            require("freely-custom-answer-disconnect" not in self.controls(), "Rejected key was selected")
            self.screenshot("04-rejected")
            self.press("custom-answer-key-field")
            probe("fixture-key", self.panel)
        self.press("custom-answer-models")
        self.press("custom-answer-model-0")
        self.press("custom-answer-review")
        self.control("custom-answer-send-test")
        self.screenshot("04-custom-review")
        require(server.calls == 0, "A chat request preceded explicit approval")
        self.press("custom-answer-send-test")
        # A connection in use closes its editor.
        self.control("welcome-continue")
        require(server.calls == 1, "Expected one approved connection test")
        require(b"freely-guest-fixture" not in (PROFILE / "settings.json").read_bytes(),
                "Credential reached the preferences document")
        self.screenshot("04-provider-verified")
        self.record("custom-verified", key=use_key, rejections=server.rejections)
        self.press("welcome-continue")

    def connect(self, stack):
        kind = self.config["provider"]
        if kind == "none":
            self.press("setup-transcription-only")
            self.record("skipped-answers")
            return
        sys.path.insert(0, str(SHARE))
        from provider import local_provider
        self.press("welcome-connect")
        self.control("welcome-local-ai")
        self.guide_drag("answer-connections")
        if kind.startswith("custom-"):
            self.fixture = stack.enter_context(local_provider(kind, SHARE))
            self.custom_answer(self.fixture, kind == "custom-key")
            return
        self.press("welcome-local-ai")
        self.press("local-profile-" + {"ollama": "0", "fixture": "1", "lm-studio": "1", "llama-server": "2"}[kind])
        self.press("local-load")
        self.control("local-status")
        self.control("local-load")
        require("freely-local-model-0" not in self.controls(), "Offline endpoint returned models")
        self.screenshot("04-server-offline")
        server = stack.enter_context(local_provider(kind, SHARE))
        if kind == "fixture":
            self.fixture = server
        elif kind == "llama-server":
            self.llama = server
        self.press("local-load")
        self.press("local-model-0")
        self.press("local-verify")
        # A connection in use closes its editor.
        self.control("welcome-continue", timeout=90)
        self.screenshot("04-provider-verified")
        self.record("connected-after-retry", provider=kind)
        self.transition(False, lambda: self.press("meeting-hide"), "provider-hide")
        self.transition(True, lambda: self.menu(self.show), "provider-menu-show")
        self.press("welcome-continue")

    def start(self):
        self.control("preparation-start")
        self.guide_drag("review")
        self.screenshot("05-review")
        self.press("preparation-start")
        self.session = wait("Meeting helper did not launch", lambda: status()["session_pid"])
        deny = self.config["scenario"] == "deny-audio"
        command_name = "microphone" if self.config["microphone"] else "audio"
        if deny:
            command_name = "deny-" + command_name
        settle_permission(command_name)
        self.record("permission-denied" if deny else "permission-granted")
        if deny:
            self.synthetic_audio()
            self.screenshot("06-denied")
            self.press("meeting-expand")
            wait("No permission recovery text", lambda: "Privacy" in self.control("meeting-sources")["status"])
            self.screenshot("06-permission-help")
            state = status()
            require(state["audio_seconds"] == 0 and state["transcript_segments"] == 0,
                    "Unexpected audio after denying access")
            self.record("denied-no-capture", state)
            if self.config["microphone"]:
                self.control("meeting-retry-microphone")
                require(not json.loads((PROFILE / "settings.json").read_text())["preferences"]["onboardingCompleted"],
                        "A rejected first microphone start completed onboarding")
            self.session = state["session_pid"]
            return
        wait("Capture failed to start", lambda: self.current()["session_status"] == "Running", timeout=45)
        self.record("meeting-started", self.current(), label=self.shortcut_label(self.session))
        self.control("meeting-expand")
        self.screenshot("06-meeting")

    def synthetic_audio(self, sample=0):
        audio = RESULTS / "source.aiff"
        # Tart supplies a virtual null speaker, no microphone and no host
        # output stream. No sound or media generated here reaches the host.
        prefix = f"Minute {sample} of our discussion. " if sample else ""
        command("/usr/bin/say", "-v", "Samantha", "-o", audio,
                prefix + "What is the capital of France? Could you please summarize the meeting so far? "
                "We should send the report to the customer by Friday.")
        if self.config["microphone"]:
            probe("feed-microphone")
        else:
            command("/usr/bin/afplay", audio)

    def hidden_audio(self, before):
        minutes = self.config["hidden_minutes"]
        start = time.monotonic()
        with contextlib.ExitStack() as stack:
            if minutes:
                # Keep only the disposable guest awake for the timed samples.
                guard = stack.enter_context(subprocess.Popen(
                    ["/usr/bin/caffeinate", "-di", "-w", str(os.getpid())], stdin=subprocess.DEVNULL))
                stack.callback(guard.terminate)
            for minute in range(minutes + 1):
                time.sleep(max(0, start + 60 * minute - time.monotonic()))
                current = self.current()
                self.synthetic_audio(minute)
                def fresh_final():
                    state = self.current()
                    return state if new_final(current, state) else None

                hidden = wait("No new finalized speech while hidden", fresh_final, timeout=45)
                require(not hidden["visible"] and not hidden["desired_visible"]
                        and hidden["revision"] == before["revision"] and hidden["session_status"] == "Running"
                        and hidden["audio_seconds"] > current["audio_seconds"], "Hidden meeting lost audio or visibility")
                self.frame(False)
                self.record("hidden-transcription", hidden, minute=minute, elapsed=round(time.monotonic() - start, 2))

    def request_hint(self):
        if self.llama is None:
            self.press("quick-hint")
            return
        # A small model can finish before the next native key event. Gate
        # only the server child owned by this guest. Freely sends the real
        # request while visible and receives the actual model output hidden.
        require(self.llama.poll() is None, "The local model server stopped")
        self.llama.send_signal(signal.SIGSTOP)
        try:
            self.press("quick-hint")
            wait("No pending model request", lambda: self.current()["generation_status"] in AWAITING_MODEL)
            hidden = self.transition(False, lambda: probe("toggle"), "streaming-hide")
            require(hidden["generation_status"] in AWAITING_MODEL, "Pending answer was lost during Hide")
            return hidden
        finally:
            self.llama.send_signal(signal.SIGCONT)

    def transcribe(self):
        self.privacy_sample("before")
        self.privacy(True)
        self.privacy_sample("during")
        self.privacy(False)
        self.privacy_sample("after")
        self.press("meeting-pause")
        wait("Compact Pause did not apply", lambda: self.current()["session_status"] == "Paused")
        self.press("meeting-resume")
        wait("Compact Resume did not apply", lambda: self.current()["session_status"] == "Running")
        self.movement()
        self.privacy(True)
        before = self.transition(False, lambda: self.press("meeting-hide"), "meeting-hide")
        self.hidden_audio(before)
        self.transition(True, lambda: self.menu(self.show), "meeting-menu-show")
        require(self.current()["capture_privacy"], "Hide reset capture privacy")
        self.press("meeting-expand")
        self.click("open-actions")
        self.control("action-selection")
        self.privacy_sample("actions")
        probe("escape")
        self.privacy(False)
        self.press("meeting-collapse")
        self.cycles()
        self.press("meeting-expand")
        self.press("meeting-transcript-tab")
        self.screenshot("07-transcript")
        self.transition(False, lambda: self.menu("Hide Freely"), "meeting-menu-hide")
        self.transition(True, lambda: probe("toggle"), "meeting-shortcut-show")
        self.movement()
        if self.config["provider"] != "none":
            hidden_request = self.request_hint()
            if self.config["provider"] == "custom-key":
                # Some macOS versions ask separately for the item and its key.
                # Each exact dialog gets at most one Allow, never Always Allow.
                for kind in ("read", "access"):
                    outcome = wait("No resolution for the fixture's keychain prompt",
                                   lambda: "done" if self.fixture.first_delta.is_set()
                                   else probe("fixture-access", kind)["handled"])
                    if outcome == "done":
                        break
                    self.record("fixture-keychain-" + kind)
            if self.fixture:
                require(self.fixture.first_delta.wait(timeout=12), "No reply from the local fixture")
                wait("Freely did not receive the first answer delta",
                     lambda: self.current()["generation_status"] == "Streaming")
                self.privacy(True)
                self.privacy(False)
                require(self.current()["generation_status"] == "Streaming",
                        "Privacy interrupted the original streaming request")
                hidden_request = self.transition(False, lambda: probe("toggle"), "streaming-hide")
                require(hidden_request["generation_status"] == "Streaming", "Stream stopped during Hide")
                self.fixture.finish_answer.set()
            if hidden_request:
                wait("Answer stopped while hidden", lambda: self.current()["generation_status"] == "Completed", timeout=90)
                completed = self.current()
                require(not completed["visible"] and not completed["desired_visible"]
                        and completed["session_status"] == "Running" and completed["revision"] == hidden_request["revision"],
                        "Answer completion changed the hidden meeting")
                self.frame(False)
                self.record("hidden-answer", completed, provider=self.config["provider"])
                self.transition(True, lambda: self.menu(self.show), "streaming-show")
            wait("No completed answer", lambda: self.current()["generation_status"] == "Completed", timeout=90)
            self.record("meeting-answer", self.current())
            self.screenshot("08-answer")
            self.click("open-actions")
            self.control("action-selection")
            self.screenshot("08-actions")
            probe("escape")
            self.press("answer-freeze")
            self.press("answer-unfreeze")
            self.press("answer-copy")
            self.press("focus-question")
            probe("draft", self.panel)
            hidden = self.transition(False, lambda: probe("toggle"), "draft-hide")
            require(hidden["draft_utf16_len"] == len("Sample question"), "Question editor lost input")
            self.transition(True, lambda: probe("toggle"), "draft-show")
            self.screenshot("09-restored-draft")
        self.press("meeting-pause")
        wait("Pause was not applied", lambda: self.current()["session_status"] == "Paused")
        self.press("meeting-resume")
        wait("Resume was not applied", lambda: self.current()["session_status"] == "Running")
        self.record("continued-same-session", self.current())

    def meeting(self):
        with contextlib.ExitStack() as stack:
            self.prepare()
            self.connect(stack)
            self.start()
            if self.config["scenario"] != "deny-audio":
                self.transcribe()
            if self.session:
                self.press("meeting-end")
                self.screenshot("09-end-confirmation")
                self.press("end-cancel")
                self.current()
                self.press("meeting-end")
                # The End page suggests Transcript when there is one. Choose
                # Nothing so the outcome button ends without saving.
                self.press("end-keep-nothing")
                self.press("end-without-saving")
                wait("Meeting did not end", lambda: status()["session_pid"] is None)
                self.session = None
            state = self.current()
            require(not state["transcript_segments"] and not state["draft_utf16_len"]
                    and state.get("latest_final_start_seconds") is None,
                    "End retained meeting data")
            self.record("ended", state)
            self.screenshot("10-ended")

    def measure_idle(self):
        # Use the same guest clock and process inventory as the installed
        # benchmark. A one-cycle VM diagnostic has no release-gate verdict.
        sys.path.insert(0, str(SHARE))
        import measure_macos_hidden_idle as audit
        proof = audit.proof(audit.status(self.host), 0)
        require(proof and proof["panel_pid"] == self.panel, "Missing clean End and Hide acknowledgment")
        inventory = audit.ProcessInventory(APP)
        original = audit.identity(inventory.census(self.host))
        require(self.host in original and self.panel in original, "Missing hidden Freely process")
        anchor = proof["acknowledged_monotonic_ns"]
        for seconds in audit.OFFSETS:
            target = anchor + seconds * 1_000_000_000
            time.sleep(max(0, (target - audit.clock_ns()) / 1_000_000_000))
            start = audit.clock_ns()
            readings = inventory.census(self.host)
            finish = audit.clock_ns()
            require(original == audit.identity(readings), "Hidden process inventory changed")
            require(audit.proof(audit.status(self.host), 0) == proof, "Hidden receipt changed")
            require(all(item["rss_bytes"] > 0 for item in readings.values()), "Missing process RSS")
            # Virtual memory shared between processes can contribute to
            # multiple RSS readings. Report the OS footprint separately.
            for pid, entry in readings.items():
                usage = inventory.usage(pid)
                require(entry["start_abstime"] == usage.start_abstime, "Hidden process changed")
                entry["physical_footprint_bytes"] = usage.phys_footprint
            total = sum(item["rss_bytes"] for item in readings.values())
            self.record("guest-idle-sample", target_seconds=seconds, started_ns=start - anchor,
                        completed_ns=finish - anchor, processes=list(readings.values()), total_rss_bytes=total,
                        within_limit=total <= audit.LIMIT_BYTES, on_time=target <= start <= finish <= target + audit.LATENESS_NS)

    def close(self):
        self.transition(False, lambda: self.press("meeting-hide"), "final-hide")
        if self.config["idle_samples"]:
            self.measure_idle()
        self.menu("Завершить Freely" if self.russian else "Quit Freely")
        wait_for_quit(self.host)
        require(not probe("windows")["windows"], "Freely still has visible windows after Quit")
        self.record("quit")

    def set_position_lock(self, locked):
        probe("activate", self.panel)
        wait("Panel not active", lambda: probe("check")["front"] == "local.freely.app.panel")
        # App activation alone leaves the passive window without key focus.
        # Click the page's headline before sending Command+K.
        bounds = self.frame()
        probe("click", int(bounds["X"]) + 76, int(bounds["Y"]) + 74)
        probe("actions")
        self.control("action-selection")
        probe("position-action", self.panel)
        label = "Lock position" if locked else "Unlock position"
        wait("Position action not selected", lambda: self.control("action-selection")["status"].startswith(label))
        probe("enter")
        path = PROFILE / "settings.json"
        wait("Position command was not saved",
             lambda: json.loads(path.read_text())["preferences"]["panel"]["positionLocked"] == locked)
        self.record("position-command", locked=locked)

    def relaunch(self, bounds):
        settings = json.loads((PROFILE / "settings.json").read_text())
        require(settings["preferences"]["onboardingCompleted"], "Successful first meeting lost setup completion")
        if self.config["provider"] != "none":
            field = "customAnswer" if self.config["provider"].startswith("custom-") else "localAnswer"
            require(settings.get(field), "Selected provider was lost after Quit")

        command("/usr/bin/open", "-n", APP)
        state = wait("Relaunch failed", visible_panel, timeout=30)
        require(state["host_pid"] != self.host and state["panel_pid"] != self.panel,
                "Quit did not retire the old processes")
        self.host, self.panel, self.window = state["host_pid"], state["panel_pid"], None
        self.control("preparation-status")
        require("freely-welcome-local" not in self.controls(), "Completed onboarding reappeared")
        self.screenshot("11-next-launch")
        actual = self.frame()
        require(all(abs(actual[k] - value) <= 1 for k, value in bounds.items()),
                f"Saved placement changed after relaunch: {bounds} -> {actual}")
        self.record("next-launch", self.current(), bounds=actual)
        self.set_position_lock(True)
        require(self.drag(70, 80) == actual, "Explicit lock allowed a drag")
        probe("finder")
        self.transition(False, lambda: probe("toggle"), "next-launch-hide")
        self.transition(True, lambda: self.menu(self.show), "next-launch-show")
        require(self.frame() == actual, "Hide lost the locked placement")
        self.menu("Quit Freely")
        wait_for_quit(self.host)
        command("/usr/bin/open", "-n", APP)
        state = wait("Locked relaunch failed", visible_panel, timeout=30)
        require(state["host_pid"] != self.host and state["panel_pid"] != self.panel, "Old host or panel survived")
        self.host, self.panel, self.window = state["host_pid"], state["panel_pid"], None
        self.control("preparation-status")
        require("freely-unlock-position" not in self.controls(), "Guide control appeared after setup")
        require(self.frame() == actual and self.drag(70, 80, precise=True, source="title") == actual,
                "Relaunch or Option bypassed the position lock")
        self.record("deliberate-lock-restored", self.current(), bounds=actual)
        self.screenshot("12-locked")
        self.set_position_lock(False)
        moved = self.drag(70, 80, precise=True, source="title")
        require(moved["X"] == 70 and moved["Y"] == 80, "Actions did not restore movement")
        self.record("deliberate-unlock", self.current(), bounds=moved)
        self.menu("Quit Freely")
        wait_for_quit(self.host)
        self.record("quit")

    def vault_tests(self):
        for binary, case in (
            ("llm", "isolated_chatgpt_plan_keychain_roundtrip"),
            ("api", "isolated_native_api_key_vault_roundtrip"),
            ("llm", "isolated_subscription_keychain_rotates_native_token_set"),
        ):
            executable = RESULTS / binary
            if not executable.exists():
                shutil.copy2(SHARE / binary, executable)
            output = command(executable, "--ignored", case, "--test-threads=1")
            require("1 passed; 0 failed" in output and case in output, "Missing Keychain result")
            self.record("guest-keychain", case=case)


def main(token):
    require_guest(token)
    RESULTS.mkdir(mode=0o700)
    config = json.loads((SHARE / "config.json").read_text())
    journey = Journey(config)
    report = {"passed": False, "events": journey.events}
    try:
        if config["microphone"]:
            # Host stages exactly the pinned signed package. This command
            # only runs after the VM model, fresh login and nonce checks.
            installer = RESULTS / "loopback.pkg"
            shutil.copyfile(SHARE / "loopback.pkg", installer)
            command("/usr/bin/sudo", "-n", "/usr/sbin/installer", "-pkg", installer, "-target", "/", timeout=90)
            # The newly installed device appears only after the disposable
            # guest's audio service has reloaded its HAL plug-ins.
            command("/usr/bin/sudo", "-n", "/bin/launchctl", "kickstart", "-k", "system/com.apple.audio.coreaudiod")
            wait("Virtual microphone unavailable", lambda: "BlackHole 2ch" in
                 command("/usr/sbin/system_profiler", "SPAudioDataType"))
            journey.record("guest-virtual-microphone")
        command("/usr/bin/swiftc", SHARE / "FreelyProbe.swift", "-o", PROBE, timeout=120)
        probe("check")
        if (SHARE / "input-test").exists():
            shutil.copy2(SHARE / "input-test", RESULTS / "input-test")
            report_text = command(RESULTS / "input-test", "--input-smoke")
            require("Windowless AppKit input smoke passed" in report_text, "Missing input test result")
            journey.record("appkit-marked-text")
        # macOS 15 can show an additional screen-picker confirmation after
        # preflight succeeds. Settle that guest-only dialog before any drag.
        capture("desktop", {"X": 0, "Y": 0, "Width": 32, "Height": 32})
        settle_permission("frames")
        journey.record("guest-capture-permission")
        journey.launch()
        if config["scenario"] not in ("smoke", "guide"):
            journey.meeting()
        if config["scenario"] == "smoke" and config["language"] == "en" and config["text_size"] == 100:
            journey.settings()
            journey.passive()
            journey.sharing_lock()
            if config.get("upgrade_from"):
                journey.shortcut_preferences()
        else:
            bounds = journey.frame()
            journey.close()
            if config["scenario"] in ("meeting", "transcription-only"):
                journey.relaunch(bounds)
        if config["vault_tests"]:
            journey.vault_tests()
        report["passed"] = True
    except Exception:
        (RESULTS / "failure.txt").write_text(traceback.format_exc())
        with contextlib.suppress(Exception):
            capture("failure")
        with contextlib.suppress(Exception):
            current = status()
            if current:
                journey.record("failure", current)
        raise
    finally:
        (RESULTS / "result.json").write_text(json.dumps(report, indent=2))


if __name__ == "__main__":
    main(sys.argv[1])
