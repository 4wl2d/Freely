#!/usr/bin/env python3
"""Match Freely 1.0.0 release packages to archived native checks."""

import argparse
from hashlib import sha256
import json
from pathlib import Path
import re

from release_sbom import PLATFORMS, digest


VERSION = "1.0.0"


def require(condition, message):
    if not condition:
        raise ValueError(message)


def hex_value(value, lengths, description):
    require(
        isinstance(value, str) and len(value) in lengths
        and re.fullmatch(r"[0-9a-fA-F]+", value) is not None,
        f"Invalid {description}",
    )
    return value.lower()


def object_from(raw, description):
    def unique(pairs):
        result = dict(pairs)
        require(len(result) == len(pairs), f"Duplicate key in {description}")
        return result

    value = json.loads(raw, object_pairs_hook=unique)
    require(isinstance(value, dict), f"Expected an object in {description}")
    return value


def relative_component(path):
    return (
        isinstance(path, str)
        and all(part not in ("", ".", "..") for part in path.split("/"))
        and not any(char in "\\:" or ord(char) < 32 for char in path)
    )


def verify_macos(directory, installer_name, package, raw_inventory, native_receipt, team):
    components = set()
    for line in raw_inventory.decode("utf-8").splitlines():
        component_hash, _, path = line.partition("  ")
        hex_value(component_hash, (64,), "macOS component SHA-256")
        require(
            relative_component(path) and path.startswith("Contents/") and path not in components,
            "Invalid or duplicate macOS component path",
        )
        components.add(path)
    require("Contents/MacOS/Freely" in components, "Missing macOS executable inventory entry")
    notary_path = directory / f"{installer_name}.notary.json"
    raw_notary = notary_path.read_bytes()
    notary = object_from(raw_notary, notary_path.name)
    require(notary.get("status") == "Accepted", "Apple notarization result must be Accepted")

    # The notary response is from before stapling. The native audit verifies
    # the final DMG bytes and installed app before recording candidate_verified.
    require(
        native_receipt.get("schema_version") == 2
        and native_receipt.get("candidate_verified") is True
        and native_receipt.get("expected_dmg_sha256") == package["installer"]["sha256"]
        and native_receipt.get("developer_team") == team,
        "macOS native candidate verification must match the final DMG SHA-256 and Developer ID team",
    )
    notary_hash = sha256(raw_notary).hexdigest()
    require(
        native_receipt.get("notary_response_sha256") == notary_hash,
        "The macOS notarization response SHA-256 must match the native candidate receipt",
    )
    return {"filename": notary_path.name, "sha256": notary_hash}


def verify_windows(platform, installer_name, package, raw_inventory, native_receipt, signer):
    inventory = object_from(raw_inventory, "Windows component inventory")
    architecture = platform.removeprefix("windows-")
    require(
        inventory.get("schemaVersion") == 1
        and inventory.get("package") == installer_name
        and inventory.get("architecture") == architecture,
        "Windows component inventory does not identify this package and architecture",
    )
    components = {}
    for item in inventory["files"]:
        path = item["path"]
        require(relative_component(path), "Invalid Windows component path")
        key = path.casefold()
        require(key not in components, "Duplicate Windows component path")
        components[key] = hex_value(item["sha256"], (64,), "Windows component SHA-256")
    require("freely-desktop.exe" in components, "Missing Windows executable inventory entry")

    os = native_receipt.get("os", {})
    build = str(os.get("build", ""))
    close = native_receipt.get("close", {})
    expected_integers = (
        (native_receipt.get("schemaVersion"), 1),
        (os.get("productType"), 1),
        (close.get("launchExitCode"), 0),
        (close.get("panelExitCode"), 0),
    )
    require(
        all(type(value) is int and value == expected for value, expected in expected_integers)
        and native_receipt.get("architecture") == architecture
        and native_receipt.get("standardInteractiveUser") is True
        and re.fullmatch(r"[0-9]+", build) is not None
        and int(build) >= 26200
        and close.get("remainingJobPids") == [],
        "Expected the successful standard launch receipt from the native Windows 11 client",
    )
    launch_observations = (
        native_receipt.get("nativeVisibleWindows"),
        native_receipt.get("launchPid"),
        native_receipt.get("panelPid"),
    )
    require(
        all(type(value) is int and value > 0 for value in launch_observations),
        "Windows native launch must report visible windows and both process IDs",
    )
    require(
        native_receipt.get("msiSha256") == package["installer"]["sha256"]
        and native_receipt.get("inventorySha256") == package["inventory"]["sha256"]
        and native_receipt.get("exeSha256") == components["freely-desktop.exe"],
        "Windows native receipt does not match the MSI, inventory and installed executable SHA-256",
    )

    signed = inventory.get("authenticode", {})
    require(
        signed.get("fileDigest") == signed.get("timestampDigest") == "SHA256",
        "Expected signed Windows inventory with SHA-256 file and timestamp digests",
    )
    for kind in ("installer", "executable"):
        packaged = signed.get(kind, {})
        observed = native_receipt.get("signatures", {}).get(kind, {})
        for field in ("signerCertificateThumbprint", "timestampCertificateThumbprint"):
            thumbprint = hex_value(packaged.get(field), (40,), f"packaged {kind} {field}")
            require(
                hex_value(observed.get(field), (40,), f"observed {kind} {field}") == thumbprint,
                f"Windows native {kind} certificate evidence differs from the inventory",
            )
            if field == "signerCertificateThumbprint":
                require(thumbprint == signer, f"Unexpected Windows {kind} signer")


def verify_package(directory, target, expected_tree, native_path, signer):
    platform = PLATFORMS[target]
    stem = f"Freely-{VERSION}-{platform}"
    macos = platform == "macos-arm64"
    installer_name = f"{stem}.{'dmg' if macos else 'msi'}"
    inventory_name = f"{installer_name}.contents.sha256" if macos else f"{stem}-components.json"
    sbom_name = f"{stem}.spdx.json"

    installer_hash = digest(directory / installer_name)
    require(
        (directory / f"{installer_name}.sha256").read_bytes()
        == f"{installer_hash}  {installer_name}\n".encode("ascii"),
        "Installer SHA-256 or canonical package receipt differs",
    )
    raw_inventory = (directory / inventory_name).read_bytes()
    raw_sbom = (directory / sbom_name).read_bytes()
    provenance_name = f"{stem}-provenance.json"
    raw_provenance = (directory / provenance_name).read_bytes()
    provenance = object_from(raw_provenance, provenance_name)
    revision = hex_value(provenance.get("sourceRevision"), (len(expected_tree),), "source revision")
    require(
        provenance.get("sourceTree") == expected_tree
        and provenance.get("target") == target,
        "Provenance does not identify the expected Git tree and native target",
    )
    require(
        all(isinstance(provenance.get(tool), str) and provenance[tool].strip()
            for tool in ("rustc", "cargo")),
        "Provenance is missing the Rust toolchain record",
    )
    artifacts = {
        "installer": {"filename": installer_name, "sha256": installer_hash},
        "inventory": {"filename": inventory_name, "sha256": sha256(raw_inventory).hexdigest()},
        "sbom": {"filename": sbom_name, "sha256": sha256(raw_sbom).hexdigest()},
    }
    for role, artifact in artifacts.items():
        require(provenance.get(role) == artifact, f"Provenance {role} filename or SHA-256 differs")
    spdx = object_from(raw_sbom, sbom_name)
    require(
        spdx.get("spdxVersion") == "SPDX-2.3"
        and spdx.get("SPDXID") == "SPDXRef-DOCUMENT"
        and spdx.get("dataLicense") == "CC0-1.0"
        and spdx.get("name") == stem
        and spdx.get("documentNamespace") == f"https://github.com/4wl2d/Freely/spdx/{revision}/{stem}"
        and isinstance(spdx.get("packages"), list) and spdx["packages"]
        and isinstance(spdx.get("relationships"), list) and spdx["relationships"],
        "SPDX document does not identify the package and source revision",
    )
    raw_native = native_path.read_bytes()
    native = object_from(raw_native, native_path.name)
    if macos:
        artifacts["notary"] = verify_macos(directory, installer_name, artifacts, raw_inventory, native, signer)
    else:
        verify_windows(platform, installer_name, artifacts, raw_inventory, native, signer)
    return {
        "target": target,
        "sourceRevision": revision,
        **artifacts,
        "provenanceSha256": sha256(raw_provenance).hexdigest(),
        "nativeReceiptSha256": sha256(raw_native).hexdigest(),
    }


def verify_set(directory, expected_tree, native_receipts, signers, *, macos_only=False):
    expected_tree = hex_value(expected_tree, (40, 64), "expected Git tree")
    packages = []
    for target, platform in PLATFORMS.items():
        if macos_only and platform != "macos-arm64":
            continue
        try:
            signer = signers[platform]
            if platform == "macos-arm64":
                require(re.fullmatch(r"[A-Z0-9]{10}", signer) is not None, "Invalid Developer ID team")
            else:
                signer = hex_value(signer, (40,), "expected Windows signer thumbprint")
            packages.append(verify_package(directory, target, expected_tree, native_receipts[platform], signer))
        except (OSError, ValueError, KeyError, TypeError, AttributeError) as error:
            raise ValueError(f"{platform}: {error}") from error
    return {
        "version": VERSION,
        "sourceTree": expected_tree,
        "check": "offline artifact and archived native receipt consistency",
        "packages": packages,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--directory", type=Path, default=Path("dist"))
    parser.add_argument("--tree", required=True, help="accepted Git tree")
    parser.add_argument("--macos-team", required=True, help="expected Developer ID team")
    parser.add_argument("--macos-receipt", required=True, type=Path, help="native macOS hidden-idle report")
    parser.add_argument("--macos-only", action="store_true", help="audit a macOS-only release")
    for architecture in ("x64", "arm64"):
        parser.add_argument(f"--windows-{architecture}-signer", help="expected signing thumbprint")
        parser.add_argument(f"--windows-{architecture}-receipt", type=Path,
                            help="native Windows standard launch report")
    parser.add_argument("--output", type=Path, help="new optional audit report path")
    args = parser.parse_args()
    windows_options = {
        "--windows-x64-signer": args.windows_x64_signer,
        "--windows-x64-receipt": args.windows_x64_receipt,
        "--windows-arm64-signer": args.windows_arm64_signer,
        "--windows-arm64-receipt": args.windows_arm64_receipt,
    }
    if args.macos_only:
        if any(value is not None for value in windows_options.values()):
            parser.error("--macos-only cannot be combined with Windows signer or receipt options")
    else:
        missing_options = [option for option, value in windows_options.items() if value is None]
        if missing_options:
            parser.error("the following arguments are required: " + ", ".join(missing_options))
    try:
        report = verify_set(args.directory, args.tree, {
            "macos-arm64": args.macos_receipt,
            "windows-x64": args.windows_x64_receipt,
            "windows-arm64": args.windows_arm64_receipt,
        }, {
            "macos-arm64": args.macos_team,
            "windows-x64": args.windows_x64_signer,
            "windows-arm64": args.windows_arm64_signer,
        }, macos_only=args.macos_only)
        payload = json.dumps(report, indent=2) + "\n"
        if args.output is None:
            print(payload, end="")
        else:
            with args.output.open("x", encoding="utf-8") as stream:
                stream.write(payload)
    except (OSError, ValueError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    main()
