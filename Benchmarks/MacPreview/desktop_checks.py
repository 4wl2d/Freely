"""Interactive checks for a dedicated, unlocked QA desktop."""
import os
import signal
import subprocess
import tempfile
import time
from pathlib import Path

from preview_runtime import (
    DRAFT,
    RESPONDING,
    CheckError,
    command,
    end_session,
    finalized_fixture,
    fixture_worker,
    normal_hide,
    process_snapshot,
    require,
    wait_for,
)

RSS_LIMIT_KIB = 30 * 1024
ENGLISH = "com.apple.keylayout.US"
RUSSIAN = "com.apple.keylayout.Russian"
DRAFT_KEYS = (2, 15, 0, 3, 17)


class DesktopSession:
    """Manage the focus receiver and restore only the state this suite changed."""

    def __init__(self, preview):
        self.preview = preview
        self.receiver = None
        self.original_front = None
        self.original_input = None
        self.available = False

    def preflight(self, report):
        state = self.preview.desktop("preflight")
        report["desktop_preflight"] = state
        self.original_front = state["frontmost_pid"]
        self.original_input = state["current_input"]
        foreground = self.preview.desktop("frontmost")
        return (foreground.get("bundle_id") != "com.apple.loginwindow"
                and state["accessibility"] and state["post_events"] and not state["secure_input"])

    def start_receiver(self, entry):
        self.receiver = subprocess.Popen([self.preview.probe, "focus-receiver"], stdout=subprocess.DEVNULL)
        entry["active_pid"] = wait_for(
            self.preview.frontmost, lambda pid: pid == self.receiver.pid, 5, "focus verification window"
        )

    def restore_receiver(self):
        if self.receiver is None:
            return
        try:
            if self.original_front and self.preview.frontmost() == self.receiver.pid:
                self.preview.desktop("activate", self.original_front)
                wait_for(self.preview.frontmost, lambda pid: pid == self.original_front, 3, "original foreground")
        finally:
            self.receiver.terminate()
            try:
                self.receiver.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.receiver.kill()
                self.receiver.wait(timeout=5)
            self.receiver = None

    def restore(self, _entry):
        try:
            if self.original_input and self.preview.desktop("preflight")["current_input"] != self.original_input:
                self.preview.set_input(self.original_input)
        finally:
            self.restore_receiver()

    def with_receiver(self, test, evidence):
        if self.receiver is None or self.preview.frontmost() != self.receiver.pid:
            self.restore_receiver()
            self.start_receiver(evidence)
        test(self.preview, evidence, self.receiver.pid)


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
    # sample(1) replaces its destination. Publish only a newly created file.
    with tempfile.TemporaryDirectory(dir=output.parent) as staging:
        sample = Path(staging) / "sample.txt"
        command("/usr/bin/sample", str(preview.host), "1", "50", "-file", sample, timeout=20)
        log = sample.read_text()
        os.link(sample, output)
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
    evidence["transcript_click"] = preview.click(panel, "Transcript", 131, 143, aim_pointer=True)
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
    evidence["hide_click"] = preview.click(panel, "Hide", 692, 28, aim_pointer=True)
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
    initial = finalized_fixture(preview) if preview.evidence_id else wait_for(
        preview.status, lambda s: s["session_status"] == "Running", 60, "session Running"
    )
    evidence["started"] = initial
    evidence["active_visible_rss"] = preview.rss()
    session = initial["session_pid"]
    processes = evidence["active_visible_rss"]["processes"]
    evidence["coreml_worker_pids"] = [fixture_worker(preview, session)]
    require({preview.host, old, session} <= {p["pid"] for p in processes},
            "Active sample did not show the host, GPUI panel and session service")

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
        evidence["answer_click"] = preview.click(first, "Answer", 47, 143, aim_pointer=True)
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


def repeat_fixture_session(preview, evidence):
    """Start and retire another model owner before sampling the hidden host."""
    preview.visible()
    preview.cli("start")
    running = wait_for(
        preview.status,
        lambda status: status["session_status"] == "Running" and status["session_pid"]
        and status["preview_evidence"]["capture_ready"] and status["transcript_segments"] >= 2,
        60, "fixture audio and transcript before End",
    )
    session = running["session_pid"]
    worker = fixture_worker(preview, session)
    stopped = end_session(preview)
    receipt = stopped["session_exit"]
    require(receipt and receipt["pid"] == session and receipt["code"] == 0,
            "End did not retire this session normally")
    require(not any(row["pid"] in (session, worker) for row in process_snapshot(preview.app)),
            "The session or worker survived End")
    evidence.update(session_pid=session, worker_pid=worker, audio_seconds=running["audio_seconds"],
                    transcript_segments=running["transcript_segments"], session_exit=receipt)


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
