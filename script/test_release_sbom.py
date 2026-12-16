import unittest
from pathlib import Path
from tempfile import TemporaryDirectory

from release_artifacts import ReleaseFiles, digest
from release_sbom import bundled_runtimes, windows_runtime_entries, write_receipts


class PackageInputsTests(unittest.TestCase):
    def test_generator_rejects_invalid_receipts_before_reading_the_checkout(self):
        with TemporaryDirectory() as directory:
            installer = Path(directory) / "Freely-1.1.1-macos-arm64.dmg"
            installer.write_bytes(b"DMG fixture")
            receipt = installer.with_suffix(".dmg.sha256")
            installer.with_suffix(".dmg.contents.sha256").write_bytes(b"")
            checksum = digest(installer)
            target = "aarch64-apple-darwin"
            files = ReleaseFiles.for_target(Path(directory), target)
            for contents in ("", checksum, f"{checksum}  another.dmg\n", f"{checksum}  {installer.name}\nextra"):
                with self.subTest(contents=contents):
                    receipt.write_bytes(contents.encode())
                    with self.assertRaisesRegex(ValueError, "canonical package receipt"):
                        write_receipts(Path(directory), files)
                    self.assertFalse(files.sbom.exists())
                    self.assertFalse(files.provenance.exists())

    def test_macos_component_inventory_must_identify_the_launcher_once(self):
        files = ReleaseFiles.for_target(Path("dist"), "aarch64-apple-darwin")
        line = b"a" * 64 + b"  Contents/MacOS/Freely\n"
        self.assertEqual(bundled_runtimes(files, line), [])
        for invalid in (b"", line * 2, line.replace(b"MacOS", b".."), line.replace(b"Freely", b"Other")):
            with self.subTest(inventory=invalid), self.assertRaises(ValueError):
                bundled_runtimes(files, invalid)


def windows_inventory(architecture):
    files = [
        "freely-desktop.exe", "onnxruntime.dll", "onnxruntime_providers_shared.dll",
        "Resources/Licenses/ONNX-Runtime-LICENSE.txt",
        "Resources/Licenses/ONNX-Runtime-ThirdPartyNotices.txt",
        "msvcp140.dll", "msvcp140_1.dll", "vcruntime140.dll",
    ]
    if architecture == "x64":
        files.append("vcruntime140_1.dll")
    return {
        "schemaVersion": 1,
        "package": f"Freely-1.1.1-windows-{architecture}.msi",
        "architecture": architecture,
        "onnxRuntime": {"version": "1.32.0", "archiveSha256": "a" * 64},
        "visualCppRedistVersion": "14.52.37025",
        "files": [{"path": path, "sha256": "d" * 64} for path in files],
    }


class WindowsNativeRuntimeTests(unittest.TestCase):
    def test_bundled_runtime_entries_use_the_packagers_archive_and_crt_versions(self):
        for architecture in ("arm64", "x64"):
            with self.subTest(architecture=architecture):
                inventory = windows_inventory(architecture)
                onnx, crt = windows_runtime_entries(inventory, inventory["package"], architecture)
                self.assertEqual(onnx["versionInfo"], "1.32.0")
                self.assertEqual(onnx["licenseDeclared"], "MIT")
                self.assertEqual(onnx["checksums"], [{"algorithm": "SHA256", "checksumValue": "a" * 64}])
                self.assertEqual(crt["versionInfo"], "14.52.37025")
                self.assertEqual(crt["licenseDeclared"], "NOASSERTION")

    def test_missing_x64_runtime_file_refuses_to_describe_an_incomplete_msi(self):
        inventory = windows_inventory("x64")
        inventory["files"].remove({"path": "vcruntime140_1.dll", "sha256": "d" * 64})
        with self.assertRaisesRegex(ValueError, "missing bundled native runtime files"):
            windows_runtime_entries(inventory, inventory["package"], "x64")

    def test_an_unpinned_onnx_archive_is_rejected(self):
        inventory = windows_inventory("arm64")
        inventory["onnxRuntime"]["archiveSha256"] = ""
        with self.assertRaisesRegex(ValueError, "missing pinned native runtime metadata"):
            windows_runtime_entries(inventory, inventory["package"], "arm64")

    def test_schema_version_requires_a_json_integer(self):
        for version in (True, 1.0, "1"):
            with self.subTest(version=version):
                inventory = windows_inventory("x64")
                inventory["schemaVersion"] = version
                with self.assertRaisesRegex(ValueError, "identify"):
                    windows_runtime_entries(inventory, inventory["package"], "x64")

    def test_duplicate_or_unhashed_components_cannot_enter_the_sbom(self):
        for item in ({"path": "OnnxRuntime.dll", "sha256": "d" * 64}, {"path": "extra.dll"}):
            with self.subTest(item=item):
                inventory = windows_inventory("x64")
                inventory["files"].append(item)
                with self.assertRaisesRegex(ValueError, "Windows component"):
                    windows_runtime_entries(inventory, inventory["package"], "x64")


if __name__ == "__main__":
    unittest.main()
