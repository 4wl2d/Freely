import unittest

from release_sbom import windows_runtime_entries


def windows_inventory(architecture):
    files = [
        "onnxruntime.dll", "onnxruntime_providers_shared.dll",
        "Resources/Licenses/ONNX-Runtime-LICENSE.txt",
        "Resources/Licenses/ONNX-Runtime-ThirdPartyNotices.txt",
        "msvcp140.dll", "msvcp140_1.dll", "vcruntime140.dll",
    ]
    if architecture == "x64":
        files.append("vcruntime140_1.dll")
    return {
        "schemaVersion": 1,
        "package": f"Freely-1.0.0-windows-{architecture}.msi",
        "architecture": architecture,
        "onnxRuntime": {"version": "1.32.0", "archiveSha256": "a" * 64},
        "visualCppRedistVersion": "14.52.37025",
        "files": [{"path": path} for path in files],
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
        inventory["files"].remove({"path": "vcruntime140_1.dll"})
        with self.assertRaisesRegex(ValueError, "missing bundled native runtime files"):
            windows_runtime_entries(inventory, inventory["package"], "x64")

    def test_an_unpinned_onnx_archive_is_rejected(self):
        inventory = windows_inventory("arm64")
        inventory["onnxRuntime"]["archiveSha256"] = ""
        with self.assertRaisesRegex(ValueError, "missing pinned native runtime metadata"):
            windows_runtime_entries(inventory, inventory["package"], "arm64")


if __name__ == "__main__":
    unittest.main()
