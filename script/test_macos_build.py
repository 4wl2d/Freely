"""Exercise native build discovery in a child shell, without invoking Xcode or Cargo."""
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

BUNDLE = Path(__file__).resolve().parent / "rust_macos_bundle.sh"


@unittest.skipUnless(Path("/bin/bash").is_file(), "macOS bundle tools require Bash")
class MacBuildTools(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.path = self.root / "custom tools"
        self.cmake = self.executable(self.path / "cmake")

    @staticmethod
    def executable(path):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("#!/bin/sh\nexit 99\n", encoding="utf-8")
        path.chmod(0o700)
        return path

    def resolve(self, command="freely_macos_cmake", **env):
        return subprocess.run(
            ["/bin/bash", "-eu", "-c", 'PROJECT_ROOT="$PWD"; source "$1"; ' + command,
             "build-test", BUNDLE],
            cwd=self.root, env={"PATH": os.fspath(self.path), **env},
            capture_output=True, text=True, check=False, timeout=5,
        )

    def test_override_is_absolute_when_the_build_script_changes_directory(self):
        alternate = self.executable(self.root / "other kit/cmake")
        result = self.resolve(CMAKE="other kit/cmake")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(Path(result.stdout.strip()).is_absolute())
        self.assertTrue(Path(result.stdout.strip()).samefile(alternate))

    def test_broken_override_never_uses_a_different_compiler_tool(self):
        for invalid in ("absent", str(self.path), ":"):
            with self.subTest(override=invalid):
                result = self.resolve(CMAKE=invalid)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(result.stdout, "")

    def test_sdk_discovery_requires_a_single_installed_version(self):
        sdk = self.root / "Android SDK"
        first = self.executable(sdk / "cmake/3.22/bin/cmake")
        result = self.resolve("freely_macos_sdk_cmake", ANDROID_SDK_ROOT=sdk)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(Path(result.stdout.strip()), first)
        self.executable(sdk / "cmake/4.0/bin/cmake")
        ambiguous = self.resolve("freely_macos_sdk_cmake", ANDROID_HOME=sdk)
        self.assertNotEqual(ambiguous.returncode, 0)
        self.assertEqual(ambiguous.stdout, "")

    def test_path_search_preserves_spaces(self):
        result = self.resolve()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(Path(result.stdout.strip()), self.cmake)

    def test_audio_input_check_requires_both_the_application_and_the_capture_helper(self):
        # Isolate the two shell tools. No real signature or TCC domain changes.
        self.executable(self.path / "codesign").write_text(
            '#!/bin/sh\n[ "$1 $2 $3 $4" = "--display --entitlements - --xml" ] || exit 1\n'
            'case "$5" in\n'
            '  "Test App.app") echo "$APP_INPUT";;\n'
            '  "Test App.app/Contents/Helpers/FreelySession.app") echo "$SESSION_INPUT";;\n'
            '  *) exit 1;;\nesac\n')
        self.executable(self.path / "plutil").write_text(
            '#!/bin/sh\nread -r value && printf "%s" "$value"\n')
        for app, session in (("true", "true"), ("true", "false"), ("", "true"), ("false", "")):
            with self.subTest(app=app, session=session):
                result = self.resolve('verify_rust_macos_audio_input "Test App.app"',
                                      APP_INPUT=app, SESSION_INPUT=session)
                self.assertEqual(result.returncode == 0, app == session == "true", result.stderr)
                if result.returncode:
                    self.assertIn("Missing audio-input entitlement", result.stderr)

    def test_explicit_preview_destination_preserves_existing_bundles(self):
        output = self.root / "preview builds"
        bundle = output / "Freely Rust Preview.app"
        bundle.mkdir(parents=True)
        previous = bundle / "previous"
        previous.write_bytes(b"preserve")
        result = subprocess.run(
            ["/bin/bash", BUNDLE.with_name("package_rust_preview.sh"), "--output-dir", output.name],
            cwd=self.root, env={"PATH": "/usr/bin:/bin"},
            capture_output=True, text=True, check=False, timeout=5,
        )
        self.assertEqual(result.returncode, 1)
        self.assertIn("already exists", result.stderr)
        self.assertEqual(previous.read_bytes(), b"preserve")


if __name__ == "__main__":
    unittest.main()
