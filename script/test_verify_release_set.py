import json
import subprocess
import sys
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory

from release_artifacts import PLATFORMS, digest
from release_sbom import publish_receipts
from verify_release_set import verify_set

TREE = "a" * 40
TEAM = "QA12345678"


class ReleaseReceiptPublicationTests(unittest.TestCase):
    @unittest.skipUnless(sys.platform == "darwin", "Uses macOS /bin/bash and BSD mv")
    def test_publish_disk_image_only_after_all_sidecars(self):
        helpers = Path(__file__).with_name("rust_macos_bundle.sh").resolve()
        command = """
            set -euo pipefail
            PROJECT_ROOT="$PWD"
            source "$1"
            publish_rust_macos_artifacts "$2" "$3" candidate.dmg inventory checksum notary
        """
        with TemporaryDirectory() as directory:
            output = Path(directory)
            stage = output / "staged files"
            stage.mkdir()

            def publish():
                return subprocess.run(
                    ["/bin/bash", "-c", command, "test", helpers, stage, output],
                    check=False, capture_output=True, text=True,
                )

            # A failed second move must roll back the first sidecar and leave the DMG staged.
            for name in ("candidate.dmg", "inventory", "notary"):
                (stage / name).write_bytes(b"fixture")
            self.assertNotEqual(publish().returncode, 0)
            self.assertEqual(list(output.iterdir()), [stage])

            # A file created by another writer must survive a failed publication.
            (stage / "checksum").write_bytes(b"fixture")
            (output / "checksum").write_bytes(b"original")
            self.assertNotEqual(publish().returncode, 0)
            self.assertEqual((output / "checksum").read_bytes(), b"original")
            self.assertFalse((output / "inventory").exists())
            self.assertFalse((output / "candidate.dmg").exists())

            (output / "checksum").unlink()
            result = publish()
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(list(stage.iterdir()), [])
            for name in ("candidate.dmg", "inventory", "checksum", "notary"):
                self.assertEqual((output / name).read_bytes(), b"fixture")

    def test_receipt_retry_never_replaces_different_bytes(self):
        with TemporaryDirectory() as directory:
            sbom = Path(directory) / "release.spdx.json"
            provenance = Path(directory) / "release-provenance.json"
            provenance.write_bytes(b"accepted provenance")
            with self.assertRaisesRegex(ValueError, "Refusing to replace"):
                publish_receipts(((sbom, b"new SBOM"), (provenance, b"changed")))
            self.assertFalse(sbom.exists())
            self.assertEqual(provenance.read_bytes(), b"accepted provenance")

            receipts = ((sbom, b"accepted SBOM"), (provenance, b"accepted provenance"))
            publish_receipts(receipts)
            publish_receipts(receipts)
            self.assertEqual(sbom.read_bytes(), b"accepted SBOM")
            self.assertEqual(provenance.read_bytes(), b"accepted provenance")


class VerifyReleaseSetTests(unittest.TestCase):
    def setUp(self):
        temporary = TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.directory = Path(temporary.name)
        self.receipts = {}
        self.signers = {
            "macos-arm64": TEAM, "windows-x64": "B" * 40, "windows-arm64": "C" * 40,
        }
        for number, (target, platform) in enumerate(PLATFORMS.items(), start=1):
            self.write_package(target, platform, str(number) * 40)

    def write_json(self, name, value):
        path = self.directory / name
        path.write_text(json.dumps(value), encoding="utf-8")
        return path

    def read_json(self, name):
        return json.loads((self.directory / name).read_bytes())

    def write_package(self, target, platform, revision):
        stem = f"Freely-1.1.0-{platform}"
        macos = platform == "macos-arm64"
        name = f"{stem}.{'dmg' if macos else 'msi'}"
        installer = self.directory / name
        installer.write_bytes(f"Synthetic installer fixture for {platform}".encode())
        installer_hash = digest(installer)
        (self.directory / f"{name}.sha256").write_bytes(f"{installer_hash}  {name}\n".encode("ascii"))
        if macos:
            inventory = self.directory / f"{name}.contents.sha256"
            inventory.write_text("d" * 64 + "  Contents/MacOS/Freely\n", encoding="utf-8")
            notary = self.write_json(f"{name}.notary.json", {
                "createdDate": "2026-12-02T12:00:00.000Z",
                "id": "9c5e37de-dc7d-4206-aba5-67a69e5f6a62",
                "message": "Processing complete",
                "name": name,
                "status": "Accepted",
            })
            # A later memory threshold failure does not erase a completed native signature check.
            native = {
                "schema_version": 2, "candidate_verified": True, "passed": False,
                "expected_dmg_sha256": installer_hash, "developer_team": TEAM,
                "notary_response_sha256": digest(notary),
            }
        else:
            architecture = platform.removeprefix("windows-")
            exe_hash = "e" * 64
            certificate = {
                "signerCertificateThumbprint": self.signers[platform],
                "timestampCertificateThumbprint": "F" * 40,
            }
            signatures = {"installer": certificate, "executable": certificate}
            inventory = self.write_json(f"{stem}-components.json", {
                "schemaVersion": 1, "architecture": architecture, "package": name,
                "files": [{"path": "freely-desktop.exe", "sha256": exe_hash}],
                "authenticode": {"fileDigest": "SHA256", "timestampDigest": "SHA256", **signatures},
            })
            native = {
                "schemaVersion": 1, "architecture": architecture, "standardInteractiveUser": True,
                "os": {"productType": 1, "build": "26200"}, "msiSha256": installer_hash,
                "inventorySha256": digest(inventory), "exeSha256": exe_hash, "signatures": signatures,
                "launchPid": 101, "panelPid": 101 if architecture == "arm64" else 102,
                "nativeVisibleWindows": 1,
                "close": {"launchExitCode": 0, "panelExitCode": 0, "remainingJobPids": []},
            }
        self.receipts[platform] = self.write_json(f"{platform}-native.json", native)
        sbom = self.write_json(f"{stem}.spdx.json", {
            "spdxVersion": "SPDX-2.3", "SPDXID": "SPDXRef-DOCUMENT", "dataLicense": "CC0-1.0",
            "name": stem, "documentNamespace": f"https://github.com/4wl2d/Freely/spdx/{revision}/{stem}",
            "packages": [{"SPDXID": "SPDXRef-Fixture"}],
            "relationships": [{"spdxElementId": "SPDXRef-DOCUMENT", "relationshipType": "DESCRIBES",
                               "relatedSpdxElement": "SPDXRef-Fixture"}],
        })
        self.write_json(f"{stem}-provenance.json", {
            "sourceTree": TREE, "sourceRevision": revision, "target": target,
            "rustc": "fixture rustc", "cargo": "fixture cargo",
            **{role: {"filename": path.name, "sha256": digest(path)} for role, path in (
                ("installer", installer), ("inventory", inventory), ("sbom", sbom),
            )},
        })

    def verify(self):
        return verify_set(self.directory, TREE, self.receipts, self.signers)

    def test_same_tree_accepts_matching_archived_evidence(self):
        result = self.verify()
        self.assertEqual(result["sourceTree"], TREE)
        self.assertEqual([item["target"] for item in result["packages"]], list(PLATFORMS))
        self.assertEqual(result["packages"][0]["nativeReceiptSha256"], digest(self.receipts["macos-arm64"]))
        notary = self.directory / "Freely-1.1.0-macos-arm64.dmg.notary.json"
        self.assertEqual(result["packages"][0]["notary"], {
            "filename": notary.name, "sha256": digest(notary),
        })

    def test_rejects_same_size_accepted_notary_response_from_another_submission(self):
        name = "Freely-1.1.0-macos-arm64.dmg.notary.json"
        original = (self.directory / name).read_bytes()
        response = self.read_json(name)
        response["id"] = "f5eac659-3256-42a7-af47-57834bb67c48"
        replacement = self.write_json(name, response).read_bytes()
        self.assertNotEqual(replacement, original)
        self.assertEqual(len(replacement), len(original))
        with self.assertRaisesRegex(ValueError, "macOS notarization response SHA-256"):
            self.verify()

    def test_apple_response_alone_does_not_bind_final_bytes(self):
        receipt = self.read_json("macos-arm64-native.json")
        receipt["candidate_verified"] = False
        self.write_json("macos-arm64-native.json", receipt)
        with self.assertRaisesRegex(ValueError, "macOS native candidate verification"):
            self.verify()

    def test_mismatched_windows_inventory_and_server_are_rejected(self):
        receipt = self.read_json("windows-x64-native.json")
        self.write_json("windows-x64-native.json", {**receipt, "inventorySha256": "0" * 64})
        with self.assertRaisesRegex(ValueError, "MSI, inventory and installed executable"):
            self.verify()
        receipt["os"]["productType"] = 3
        self.write_json("windows-x64-native.json", receipt)
        with self.assertRaisesRegex(ValueError, "native Windows 11 client"):
            self.verify()

    def test_windows_requires_positive_native_visibility_and_process_ids(self):
        name = "windows-x64-native.json"
        receipt = self.read_json(name)
        for field, invalid in (
            ("nativeVisibleWindows", 0), ("nativeVisibleWindows", True),
            ("launchPid", 0), ("panelPid", -1),
        ):
            with self.subTest(field=field, invalid=invalid):
                self.write_json(name, {**receipt, field: invalid})
                with self.assertRaisesRegex(ValueError, "windows and both process IDs"):
                    self.verify()

        for field in ("nativeVisibleWindows", "launchPid", "panelPid"):
            with self.subTest(missing=field):
                self.write_json(name, {key: value for key, value in receipt.items() if key != field})
                with self.assertRaisesRegex(ValueError, "windows and both process IDs"):
                    self.verify()

    def test_windows_close_exit_codes_must_be_integers(self):
        name = "windows-x64-native.json"
        receipt = self.read_json(name)
        receipt["close"]["launchExitCode"] = False
        self.write_json(name, receipt)
        with self.assertRaisesRegex(ValueError, "native Windows 11 client"):
            self.verify()

    def test_unsigned_windows_inventory_is_rejected_even_if_hashes_match(self):
        stem = "Freely-1.1.0-windows-arm64"
        inventory_name = f"{stem}-components.json"
        inventory = self.read_json(inventory_name)
        del inventory["authenticode"]
        inventory_hash = digest(self.write_json(inventory_name, inventory))
        provenance_name = f"{stem}-provenance.json"
        provenance = self.read_json(provenance_name)
        provenance["inventory"]["sha256"] = inventory_hash
        self.write_json(provenance_name, provenance)
        receipt = self.read_json("windows-arm64-native.json")
        self.write_json("windows-arm64-native.json", {**receipt, "inventorySha256": inventory_hash})
        with self.assertRaisesRegex(ValueError, "Expected signed Windows inventory"):
            self.verify()

    def test_tree_receipt_and_sbom_must_match(self):
        path = self.directory / "Freely-1.1.0-windows-arm64-provenance.json"
        provenance = self.read_json(path.name)
        self.write_json(path.name, {**provenance, "sourceTree": "b" * 40})
        with self.assertRaisesRegex(ValueError, "expected Git tree"):
            self.verify()
        self.write_json(path.name, provenance)
        sbom = self.directory / "Freely-1.1.0-windows-arm64.spdx.json"
        sbom.write_text("{}", encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "Provenance sbom filename or SHA-256"):
            self.verify()
        receipt = self.directory / "Freely-1.1.0-macos-arm64.dmg.sha256"
        receipt.write_bytes(receipt.read_bytes().replace(b"macos-arm64.dmg", b"other.dmg"))
        with self.assertRaisesRegex(ValueError, "canonical package receipt differs"):
            self.verify()

    def run_cli(self, directory, *options):
        return subprocess.run([
            sys.executable, str(Path(__file__).with_name("verify_release_set.py")),
            "--directory", str(directory), "--tree", TREE,
            "--macos-team", TEAM, "--macos-receipt", str(directory / "macos-arm64-native.json"),
            *options,
        ], check=False, capture_output=True, text=True)

    def test_cli_verifies_macos_only_archive_and_binds_notary_response(self):
        directory = self.directory / "macos-only"
        directory.mkdir()
        for path in self.directory.glob("*macos-arm64*"):
            (directory / path.name).write_bytes(path.read_bytes())

        result = self.run_cli(directory, "--macos-only")
        self.assertEqual(result.returncode, 0, result.stderr)
        report = json.loads(result.stdout)
        self.assertEqual(report["sourceTree"], TREE)
        self.assertEqual([item["target"] for item in report["packages"]], ["aarch64-apple-darwin"])
        self.assertEqual(report["packages"][0], self.verify()["packages"][0])

        receipt = directory / "macos-arm64-native.json"
        native = json.loads(receipt.read_bytes())
        native["notary_response_sha256"] = "0" * 64
        receipt.write_text(json.dumps(native), encoding="utf-8")
        result = self.run_cli(directory, "--macos-only")
        self.assertEqual(result.returncode, 2)
        self.assertIn("macOS notarization response SHA-256", result.stderr)
        self.assertEqual(result.stdout, "")

    def test_cli_requires_explicit_macos_only_mode_and_rejects_windows_options(self):
        result = self.run_cli(self.directory)
        self.assertEqual(result.returncode, 2)
        self.assertIn("the following arguments are required: --windows-x64-signer", result.stderr)

        for option, value in (
            ("--windows-x64-signer", self.signers["windows-x64"]),
            ("--windows-arm64-receipt", str(self.receipts["windows-arm64"])),
        ):
            with self.subTest(option=option):
                result = self.run_cli(self.directory, "--macos-only", option, value)
                self.assertEqual(result.returncode, 2)
                self.assertIn("--macos-only cannot be combined with Windows", result.stderr)

    def test_cli_preserves_existing_output(self):
        output = self.directory / "audit.json"
        output.write_bytes(b"keep this report")
        result = self.run_cli(
            self.directory,
            "--windows-x64-signer", self.signers["windows-x64"],
            "--windows-x64-receipt", str(self.receipts["windows-x64"]),
            "--windows-arm64-signer", self.signers["windows-arm64"],
            "--windows-arm64-receipt", str(self.receipts["windows-arm64"]),
            "--output", str(output),
        )
        self.assertEqual(result.returncode, 2)
        self.assertIn(output.name, result.stderr)
        self.assertEqual(output.read_bytes(), b"keep this report")


if __name__ == "__main__":
    unittest.main()
