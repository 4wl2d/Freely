"""Test the isolation boundary and native acceptance assertions without starting a VM."""
import contextlib
import io
import json
import os
from pathlib import Path
import plistlib
import signal
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import Mock, call, patch

import measure_macos_hidden_idle as idle
from qa import journey, macos


class MacQaIsolation(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.app = self.root / "Freely.app"

    def options(self, *args):
        return macos.configuration(["--app", str(self.app), "--tart", sys.executable, *args])

    def test_boot_exposes_one_read_only_fixture_directory_and_no_host_devices(self):
        argv = macos.run_command("tart", "freely-test", self.root, 13)
        self.assertEqual(argv[:3], ["tart", "run", "freely-test"])
        self.assertEqual(argv[3:], [
            "--no-graphics", "--no-audio", "--no-clipboard", "--no-usb-accessories",
            "--net-fd", "13", f"--dir=Input:{self.root}:ro",
        ])

    def test_missing_image_does_not_trigger_an_implicit_download(self):
        with patch.dict(os.environ, FREELY_QA_TART_HOME=str(self.root / "private")):
            guest = macos.Guest(self.options(), self.root)
        guest.command = Mock(return_value=subprocess.CompletedProcess([], 0, stdout=b"[]"))
        with self.assertRaisesRegex(ValueError, "prepare"):
            guest.provision(False)
        guest.command.assert_called_once_with("list", "--format", "json", capture_output=True)
        self.assertEqual(guest.env["TART_NO_AUTO_PRUNE"], "1")

    def test_cached_image_must_match_the_selected_os_and_exact_digest(self):
        with patch.dict(os.environ, FREELY_QA_TART_HOME=str(self.root / "private")):
            guest = macos.Guest(self.options("--macos", "26"), self.root)
        inventory = [{"Name": macos.IMAGES["15"]}, {"Name": "ghcr.io/cirruslabs/macos-tahoe-base:latest"}]
        guest.command = Mock(return_value=subprocess.CompletedProcess([], 0, stdout=json.dumps(inventory)))
        with self.assertRaisesRegex(ValueError, "prepare"):
            guest.provision(False)
        inventory.append({"Name": macos.IMAGES["26"]})
        guest.command.return_value.stdout = json.dumps(inventory)
        guest.provision(False)
        guest.command.assert_called_with("clone", macos.IMAGES["26"], guest.name, timeout=3600)

    def test_guest_refuses_a_physical_mac_a_different_run_or_an_existing_profile(self):
        token = "a" * 64
        profile = self.root / "profile"
        with (patch.object(journey, "SHARE", self.root), patch.object(journey, "APP", self.app),
              patch.object(journey, "PROFILE", profile), patch.object(sys, "platform", "darwin"),
              patch.object(journey, "command", return_value="Mac15,3") as check,
              patch.dict(os.environ, FREELY_QA_TOKEN="uninitialized")):
            with self.assertRaisesRegex(RuntimeError, "guest-only"):
                journey.require_guest(token)
            check.assert_called_once_with("/usr/sbin/sysctl", "-n", "hw.model")
            check.return_value = "VirtualMac2,1"
            (self.root / "qa-token").write_text(token)
            with self.assertRaisesRegex(RuntimeError, "mount"):
                journey.require_guest("b" * 64)
            profile.mkdir()
            with self.assertRaisesRegex(RuntimeError, "fresh guest"):
                journey.require_guest(token)
            self.assertEqual(os.environ["FREELY_QA_TOKEN"], "uninitialized")
            profile.rmdir()
            journey.require_guest(token)
            self.assertEqual(os.environ["FREELY_QA_TOKEN"], token)

    def test_invalid_scenarios_stop_before_creating_the_vm(self):
        for args in (("--scenario", "meeting"), ("--cycles", "0"), ("--cycles", "101"),
                     ("--custom", "key"), ("--microphone", "installer"), ("--idle-samples",),
                     ("--upgrade-from", "old.app", "--text-size", "200"),
                     ("--scenario", "guide"), ("--scenario", "guide", "--whisper", "model"),
                     ("--scenario", "guide", "--parakeet", "model", "--microphone", "installer"),
                     ("--narrow", "--upgrade-from", "old.app"),
                     ("--hidden-minutes", "1"), ("--hidden-minutes", "-1"),
                     ("--scenario", "meeting", "--whisper", "model", "--llama", "server"),
                     ("--scenario", "meeting", "--whisper", "model", "--language", "ru")):
            with self.subTest(args=args), contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                self.options(*args)

    def test_upgrade_stages_only_signed_bundles_and_a_synthetic_profile(self):
        old = self.root / "previous/Freely.app"
        for app, version in ((old, "1.0.0"), (self.app, "1.2.0")):
            executable = app / "Contents/MacOS/Freely"
            executable.parent.mkdir(parents=True)
            executable.write_text(version)
            (app / "Contents/Info.plist").write_bytes(plistlib.dumps(
                {"CFBundleIdentifier": "local.freely.app", "CFBundleShortVersionString": version}))
        (old.parent / "private.json").write_text("private")
        stage = self.root / "test"
        stage.mkdir()
        with patch.object(subprocess, "run") as check:
            config = macos.stage(self.options("--upgrade-from", str(old), "--conflict"), stage, "a" * 64)
        self.assertEqual([c.args[0] for c in check.call_args_list], [
            ["/usr/bin/codesign", "--verify", "--deep", "--strict", app.resolve()] for app in (self.app, old)])
        self.assertTrue(all(c.kwargs["check"] for c in check.call_args_list))
        self.assertNotEqual(config["bundle"], config["upgrade_from"])
        self.assertFalse(list(stage.rglob("private.json")))
        self.assertNotIn(str(self.root), (stage / "config.json").read_text())
        prefs = json.loads((stage / "settings.json").read_text())["preferences"]
        self.assertTrue(config["locked_position"])
        self.assertTrue(prefs["panel"]["positionLocked"])
        self.assertFalse(prefs["onboardingCompleted"])
        self.assertFalse(prefs["audio"]["microphoneEnabled"] or prefs["audio"]["systemAudioEnabled"])
        self.assertEqual(prefs["shortcuts"][1], dict(action="toggleOverlay", chord=dict(keyCode=49, modifiers=6)))
        self.assertEqual(prefs["shortcuts"][-1], dict(action="togglePresentationUI"))
        with self.assertRaisesRegex(ValueError, "1.0.0"), patch.object(subprocess, "run") as check:
            macos.stage_bundle(self.app, self.root / "wrong.app", "1.0.0")
        check.assert_not_called()

    def test_current_locked_profile_keeps_the_guide_and_native_toggle(self):
        for args in (("--locked-position",), ("--text-size", "200", "--language", "ru"), ("--narrow",)):
            with (self.subTest(args=args), tempfile.TemporaryDirectory() as folder,
                  patch.object(macos, "stage_bundle", return_value={})):
                stage = Path(folder)
                config = macos.stage(self.options(*args), stage, "a" * 64)
                profile = json.loads((stage / "settings.json").read_text())
                prefs = profile["preferences"]
                self.assertTrue(config["locked_position"])
                self.assertNotIn("upgrade_from", config)
                self.assertFalse(prefs["onboardingCompleted"])
                self.assertTrue(prefs["panel"]["positionLocked"])
                frames = prefs["panel"]["geometries"]
                if "--narrow" in args:
                    self.assertTrue(config["narrow"])
                    self.assertEqual([(g["expanded"], g["width"]) for g in frames], [(True, 520)])
                else:
                    self.assertEqual(frames, [])
                self.assertEqual(profile["interfaceLanguage"], config["language"])
                self.assertEqual(profile.get("appearance", {}).get("textSizePercent", 100), config["text_size"])
                journey.check_upgrade_bindings(macos.upgrade_shortcuts(), prefs["shortcuts"])

    def test_untrusted_model_or_installer_is_rejected_before_boot(self):
        binary = self.app / "Contents/MacOS/Freely"
        binary.parent.mkdir(parents=True)
        binary.write_bytes(b"placeholder")
        wrong = self.root / "wrong"
        wrong.write_bytes(b"other bytes")
        for name in ("whisper", "microphone"):
            args = ["--scenario", "meeting", "--whisper", str(wrong)]
            if name == "microphone":
                args += ["--microphone", str(wrong)]
            stage = self.root / name
            stage.mkdir()
            with self.subTest(name=name), patch.object(subprocess, "run") as command:
                with self.assertRaisesRegex(ValueError, "BlackHole" if name == "microphone" else "Whisper"):
                    macos.stage(self.options(*args), stage, "a" * 64)
                command.assert_called_once_with(
                    ["/usr/bin/codesign", "--verify", "--deep", "--strict", self.app.resolve()], check=True)

    def test_collection_rejects_paths_and_executable_files(self):
        with patch.dict(os.environ, FREELY_QA_TART_HOME=str(self.root / "cache")):
            guest = macos.Guest(self.options(), self.root)
        files = b"../other.png\n.hidden/other.png\nprobe\nwrong.dmg\nfailure.txt\nresult.json\n01-welcome.png\n"
        guest.execute = Mock(return_value=subprocess.CompletedProcess([], 0, stdout=files))
        guest.collect()
        self.assertEqual(sorted(p.name for p in self.root.iterdir()),
                         ["01-welcome.png", "cache", "failure.txt", "result.json"])
        self.assertEqual(guest.execute.call_count, 4)

    def test_local_overview_only_links_known_evidence_and_labels_the_memory_measurement(self):
        config = {"scenario": "meeting", "cycles": 2, "provider": "fixture"}
        (self.root / "failure.png").touch()
        (self.root / "01-welcome.png").touch()
        (self.root / "failure.txt").write_text("private failure details")
        (self.root / "result.json").write_text(json.dumps({"passed": False, "events": [
            {"stage": "first-launch", "revision": 1, "panel_pid": 202},
            {"stage": "[private](example)", "revision": 4},
            {"stage": "guest-idle-sample", "total_rss_bytes": 45 * 1048576, "within_limit": False},
        ]}))
        macos.write_overview(self.root, config)
        text = (self.root / "overview.md").read_text()
        self.assertIn("Incomplete", text)
        self.assertIn("202", text)
        self.assertIn("Memory target exceeded", text)
        self.assertIn("45.0 MiB · above target", text)
        self.assertLess(text.index("(failure.png)"), text.index("(01-welcome.png)"))
        self.assertNotIn("private", text)

    def test_interrupted_receipt_still_links_screenshots_and_preserves_the_failure(self):
        (self.root / "result.json").write_text('{"passed":')
        (self.root / "failure.png").touch()
        macos.write_overview(self.root, {"scenario": "smoke", "cycles": 1, "provider": "none", "macos": "26"})
        summary = (self.root / "overview.md").read_text()
        self.assertIn("Incomplete", summary)
        self.assertIn("1 hide/show cycle per phase", summary)
        self.assertIn("(failure.png)", summary)
        self.assertEqual((self.root / "result.json").read_text(), '{"passed":')


class MacQaAcceptance(unittest.TestCase):
    def test_quit_checks_the_old_pid_before_reading_the_socket_and_rejects_a_successor(self):
        with (patch.object(journey.os, "kill", side_effect=[None, ProcessLookupError()]) as probe,
              patch.object(journey.time, "sleep"), patch.object(journey, "status", return_value=None) as status):
            journey.wait_for_quit(97)
            self.assertEqual(probe.call_args_list, [call(97, 0), call(97, 0)])
            status.assert_called_once()
            probe.side_effect = ProcessLookupError()
            status.return_value = {"host_pid": 98}
            with self.assertRaisesRegex(RuntimeError, "successor"):
                journey.wait_for_quit(97)

    def test_llama_request_resumes_the_owned_server_after_hide_even_on_failure(self):
        run = journey.Journey({"provider": "llama-server"})
        run.llama = Mock()
        run.llama.poll.return_value = None
        pending = {"generation_status": "Waiting for response"}
        with (patch.object(run, "current", return_value=pending), patch.object(run, "press") as press,
              patch.object(run, "transition", return_value=pending) as transition):
            self.assertEqual(run.request_hint(), pending)
            press.assert_called_once_with("quick-hint")
            self.assertEqual(run.llama.send_signal.call_args_list, [call(signal.SIGSTOP), call(signal.SIGCONT)])
            transition.side_effect = RuntimeError("hide failed")
            with self.assertRaisesRegex(RuntimeError, "hide failed"):
                run.request_hint()
            self.assertEqual(run.llama.send_signal.call_args_list[-2:], [call(signal.SIGSTOP), call(signal.SIGCONT)])

    def test_upgrade_requires_only_the_toggle_to_change(self):
        before = macos.upgrade_shortcuts()
        after = [dict(item) for item in before]
        after[1]["chord"] = {"keyCode": 42, "modifiers": 1}
        journey.check_upgrade_bindings(before, after)
        for wrong in (before, after[:-1], [dict(action="startStopSession"), *after[1:]],
                      [*after, dict(action="toggleOverlay")]):
            with self.subTest(bindings=wrong), self.assertRaisesRegex(RuntimeError, "migrate"):
                journey.check_upgrade_bindings(before, wrong)

    def test_legacy_press_must_leave_visibility_and_revision_unchanged(self):
        run = journey.Journey({})
        before = dict(visible=False, desired_visible=False, revision=4)
        with (patch.object(journey, "probe") as probe, patch.object(journey.time, "sleep"),
              patch.object(run, "current") as current, patch.object(run, "record"),
              patch.object(run, "frame") as frame):
            current.return_value = before
            run.ignored_shortcut("legacy-toggle")
            probe.assert_called_once_with("legacy-toggle")
            frame.assert_called_once_with(False)
            for change in (dict(visible=True), dict(desired_visible=True), dict(revision=6)):
                current.side_effect = [before, {**before, **change}]
                with self.subTest(change=change), self.assertRaisesRegex(RuntimeError, "legacy-toggle"):
                    run.ignored_shortcut("legacy-toggle")

    def test_offscreen_hint_scrolls_back_to_the_native_control_before_pressing(self):
        run = journey.Journey({})
        run.panel = 120
        button = {"id": "freely-quick-hint", "enabled": True}
        with (patch.object(run, "frame", return_value=dict(X=20, Y=10, Width=720, Height=520)),
              patch.object(run, "controls", side_effect=[{}, {button["id"]: button}]),
              patch.object(journey, "probe") as probe, patch.object(journey.time, "sleep"),
              contextlib.redirect_stdout(io.StringIO())):
            run.press("quick-hint")
        self.assertEqual([call.args for call in probe.call_args_list],
                         [("scroll-up", 380, 348), ("press", 120, "freely-quick-hint")])
        self.assertEqual(run.events[0]["stage"], "scroll-to-meeting-controls")

    def test_press_waits_for_a_dimmed_control_to_become_enabled(self):
        run = journey.Journey({})
        run.panel = 120
        row = {"id": "freely-local-speech-variant-1"}
        states = [{}, {row["id"]: dict(row, enabled=False)}, {row["id"]: dict(row, enabled=False)},
                  {}, {row["id"]: dict(row, enabled=True)}]
        with (patch.object(run, "controls", side_effect=states),
              patch.object(journey, "probe") as probe, patch.object(journey.time, "sleep"),
              contextlib.redirect_stdout(io.StringIO())):
            run.press("local-speech-variant-1")
        probe.assert_called_once_with("press", 120, row["id"])
        disabled = {row["id"]: dict(row, enabled=False)}
        with (patch.object(run, "controls", return_value=disabled),
              patch.object(journey, "probe") as probe, patch.object(journey.time, "sleep"),
              patch.object(journey.time, "monotonic", side_effect=[0, 0, 0, 13])):
            with self.assertRaisesRegex(TimeoutError, "Disabled action: local-speech-variant-1"):
                run.press("local-speech-variant-1")
        probe.assert_not_called()

    def test_transcription_must_advance_even_if_an_old_line_expires(self):
        before = dict(transcript_segments=10, latest_final_start_seconds=540, audio_seconds=90)
        self.assertTrue(journey.new_final(before, dict(
            transcript_segments=10, latest_final_start_seconds=600, audio_seconds=100)))
        self.assertTrue(journey.new_final(dict(transcript_segments=0, audio_seconds=0), dict(
            transcript_segments=1, latest_final_start_seconds=0, audio_seconds=1)))
        for change in (dict(transcript_segments=11, audio_seconds=100),
                       dict(latest_final_start_seconds=600),
                       dict(transcript_segments=0, latest_final_start_seconds=600, audio_seconds=100)):
            with self.subTest(change=change):
                self.assertFalse(journey.new_final(before, {**before, **change}))

    def test_missing_or_replaced_session_or_panel_cannot_pass(self):
        run = journey.Journey({})
        run.host, run.panel, run.session = 101, 102, 103
        state = dict(host_pid=101, panel_pid=102, session_pid=103, panel_exit=None, error=None)
        with patch.object(journey, "status", return_value=state) as status:
            self.assertEqual(run.current(), state)
            for change in (dict(host_pid=104), dict(panel_pid=104), dict(session_pid=None),
                           dict(panel_exit={"code": 0}), dict(error="failure")):
                status.return_value = {**state, **change}
                with self.subTest(change=change), self.assertRaises(RuntimeError):
                    run.current()

    def test_only_one_native_panel_with_a_stable_window_number_is_accepted(self):
        run = journey.Journey({})
        run.panel = 102
        window = dict(pid=102, number=12, layer=3, bounds={"Height": 520})
        with patch.object(journey, "probe", return_value={"windows": [window]}) as probe:
            self.assertEqual(run.frame(), window["bounds"])
            for windows in ([], [window, window], [{**window, "number": 13}]):
                probe.return_value = {"windows": windows}
                with self.subTest(windows=windows), self.assertRaises(RuntimeError):
                    run.frame()
            probe.return_value = {"windows": [{**window, "layer": 0}]}
            with self.assertRaises(RuntimeError):
                run.frame(False)

    def test_drag_waits_for_the_final_frame_without_a_second_gesture(self):
        run = journey.Journey({})
        intermediate, final = dict(X=178, Y=70), dict(X=200, Y=70)
        with (patch.object(run, "frame", return_value=final) as frame,
              patch.object(run, "drag") as drag, patch.object(journey.time, "sleep")):
            self.assertEqual(run.check_drag(intermediate, 200, 70, "title"), final)
            frame.assert_called_once()
            with (patch.object(journey.time, "monotonic", side_effect=[0, 3]),
                  self.assertRaisesRegex(RuntimeError, "title expected")):
                run.check_drag(intermediate, 200, 70, "title")
            drag.assert_not_called()

    def test_transition_can_wait_for_the_same_window_but_never_a_replacement(self):
        run = journey.Journey({})
        run.panel, run.window = 102, 12
        window = dict(pid=102, number=12, layer=3, bounds={"Height": 520})
        with (patch.object(journey.time, "sleep"), patch.object(journey, "probe") as probe):
            probe.side_effect = [{"windows": [window]}, {"windows": []}]
            self.assertIsNone(run.frame(False, transitioning=True))
            probe.side_effect = [{"windows": []}, {"windows": [window]}]
            self.assertEqual(run.frame(True, transitioning=True), window["bounds"])
            for windows in ([window, window], [{**window, "number": 13}]):
                probe.side_effect = [{"windows": windows}, {"windows": []}]
                with self.assertRaises(RuntimeError):
                    run.frame(False, transitioning=True)

    def test_idle_receipt_requires_the_same_retained_panel_and_a_clean_session_exit(self):
        receipt = dict(end_generation=1, acknowledged_monotonic_ns=99, panel_pid=102,
                       session_pid=103, hide_revision=4)
        state = dict(hidden_idle=receipt, visible=False, desired_visible=False, panel_pid=102,
                     session_pid=None, revision=4, display_share=dict(active=False, reason=None),
                     session_exit=dict(pid=103, code=0))
        self.assertEqual(idle.proof(state, 0), receipt)
        self.assertIsNone(idle.proof(state, 1))
        for change in (dict(panel_pid=None), dict(panel_pid=104), dict(visible=True),
                       dict(session_exit=dict(pid=103, code=1)), dict(session_pid=103), dict(revision=5)):
            with self.subTest(change=change), self.assertRaises(idle.AuditError):
                idle.proof({**state, **change}, 0)


if __name__ == "__main__":
    unittest.main()
