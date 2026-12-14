#!/usr/bin/env python3
"""Record the resolved Rust release graph and the native package inventory."""

import argparse
import json
import os
import re
import subprocess
import tomllib
from datetime import UTC, datetime
from hashlib import sha256
from pathlib import Path

from release_artifacts import (
    PLATFORMS,
    VERSION,
    ReleaseFiles,
    check_macos_inventory,
    object_from,
    windows_component_hashes,
)


def output(*command, directory):
    return subprocess.check_output(command, cwd=directory, encoding="utf-8").strip()


def receipt_bytes(document):
    return (json.dumps(document, indent=2) + "\n").replace("\n", os.linesep).encode("utf-8")


def require_identical_receipt(path, contents):
    if path.is_symlink() or not path.is_file() or path.read_bytes() != contents:
        raise ValueError(f"Refusing to replace a different release receipt: {path}")


def publish_receipts(receipts):
    for path, contents in receipts:
        if os.path.lexists(path):
            require_identical_receipt(path, contents)
    for path, contents in receipts:
        try:
            output = path.open("xb")
        except FileExistsError:
            require_identical_receipt(path, contents)
            continue
        created = None
        try:
            with output:
                created = os.fstat(output.fileno())
                output.write(contents)
        except OSError as error:
            try:
                if created is not None and os.path.samestat(created, path.lstat()):
                    path.unlink()
            except FileNotFoundError:
                pass
            except OSError as cleanup:
                error.add_note(f"Could not clear the unfinished receipt: {cleanup}")
            raise


def cargo_graph(metadata, root_names):
    packages = {package["id"]: package for package in metadata["packages"]}
    nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
    roots = sorted(
        package_id
        for package_id in metadata["workspace_members"]
        if packages[package_id]["name"] in root_names
    )
    if {packages[package_id]["name"] for package_id in roots} != root_names:
        raise ValueError("A release package is absent from Cargo's workspace")

    selected, relationships, pending = set(), set(), list(roots)
    while pending:
        package_id = pending.pop()
        if package_id in selected:
            continue
        selected.add(package_id)
        for dependency in nodes[package_id]["deps"]:
            dependency_id = dependency["pkg"]
            for kind in dependency["dep_kinds"]:
                if kind["kind"] is None:
                    relationships.add((package_id, "DEPENDS_ON", dependency_id))
                elif kind["kind"] == "build":
                    relationships.add((dependency_id, "BUILD_DEPENDENCY_OF", package_id))
                else:
                    continue
                pending.append(dependency_id)
    return [packages[package_id] for package_id in sorted(selected)], sorted(relationships), roots


def spdx_id(package):
    source = package["source"] or "workspace"
    identity = f'{source}#{package["name"]}@{package["version"]}'.encode()
    return "SPDXRef-Cargo-" + sha256(identity).hexdigest()[:24]


def package_entry(package, lock_checksums):
    name, version, source = (package[key] for key in ("name", "version", "source"))
    declared = (package["license"] or "NOASSERTION").replace("/", " OR ")
    entry = {
        "SPDXID": spdx_id(package),
        "name": name,
        "versionInfo": version,
        "downloadLocation": "NOASSERTION",
        "filesAnalyzed": False,
        "licenseDeclared": declared,
        "licenseConcluded": "NOASSERTION",
        "copyrightText": "NOASSERTION",
    }
    checksum = lock_checksums.get((name, version, source))
    if checksum is not None:
        entry["checksums"] = [{"algorithm": "SHA256", "checksumValue": checksum}]
    if source == "registry+https://github.com/rust-lang/crates.io-index":
        entry["downloadLocation"] = f"https://static.crates.io/crates/{name}/{name}-{version}.crate"
    return entry


def whisper_native_entry(packages):
    bindings = [package for package in packages if package["name"] == "whisper-rs-sys"]
    if len(bindings) != 1:
        raise ValueError("Expected one statically linked whisper-rs-sys dependency")
    bindings = bindings[0]
    project = Path(bindings["manifest_path"]).parent / "whisper.cpp" / "CMakeLists.txt"
    version = re.search(
        r'^project\("whisper\.cpp" VERSION ([0-9]+\.[0-9]+\.[0-9]+)\)',
        project.read_text(encoding="utf-8"),
        re.MULTILINE,
    )
    if version is None:
        raise ValueError("Could not determine the vendored whisper.cpp version")
    return spdx_id(bindings), {
        "SPDXID": "SPDXRef-Native-whisper-cpp",
        "name": "whisper.cpp with ggml",
        "versionInfo": version[1],
        "downloadLocation": package_entry(bindings, {})["downloadLocation"],
        "sourceInfo": f"Vendored by whisper-rs-sys {bindings['version']}",
        "filesAnalyzed": False,
        "licenseDeclared": "MIT",
        "licenseConcluded": "MIT",
        "copyrightText": "Copyright (c) 2023-2024 The ggml authors",
    }


def windows_runtime_entries(inventory, installer_name, architecture):
    paths = windows_component_hashes(inventory, installer_name, architecture)
    onnx = inventory.get("onnxRuntime", {})
    if not isinstance(onnx, dict) or not onnx:
        raise ValueError("The Windows inventory is missing ONNX Runtime metadata")
    onnx_version = onnx.get("version", "")
    archive_hash = onnx.get("archiveSha256", "")
    crt_version = inventory.get("visualCppRedistVersion", "")
    if (not all(isinstance(value, str) for value in (onnx_version, archive_hash, crt_version))
            or not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", onnx_version)
            or not re.fullmatch(r"[0-9a-fA-F]{64}", archive_hash)
            or not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", crt_version)):
        raise ValueError("The Windows inventory is missing pinned native runtime metadata")

    required = {
        "onnxruntime.dll", "onnxruntime_providers_shared.dll",
        "Resources/Licenses/ONNX-Runtime-LICENSE.txt",
        "Resources/Licenses/ONNX-Runtime-ThirdPartyNotices.txt",
        "msvcp140.dll", "msvcp140_1.dll", "vcruntime140.dll",
    }
    if architecture == "x64":
        required.add("vcruntime140_1.dll")
    if not all(path.casefold() in paths for path in required):
        raise ValueError("The Windows inventory is missing bundled native runtime files")

    common = {
        "supplier": "Organization: Microsoft",
        "filesAnalyzed": False,
        "licenseConcluded": "NOASSERTION",
        "copyrightText": "NOASSERTION",
    }
    nuget = "microsoft.ml.onnxruntime"
    return [
        {
            **common,
            "SPDXID": "SPDXRef-Native-onnx-runtime",
            "name": "ONNX Runtime",
            "versionInfo": onnx_version,
            "downloadLocation": f"https://api.nuget.org/v3-flatcontainer/{nuget}/{onnx_version}/{nuget}.{onnx_version}.nupkg",
            "checksums": [{"algorithm": "SHA256", "checksumValue": archive_hash.lower()}],
            "licenseDeclared": "MIT",
            "sourceInfo": "DLLs and third-party notices supplied by the pinned Microsoft NuGet archive.",
        },
        {
            **common,
            "SPDXID": "SPDXRef-Native-visual-cpp-runtime",
            "name": "Microsoft Visual C++ Runtime (app-local CRT)",
            "versionInfo": crt_version,
            "downloadLocation": "NOASSERTION",
            "licenseDeclared": "NOASSERTION",
            "licenseComments": "See the Microsoft Visual Studio terms for app-local Visual C++ redistribution: "
                               "https://learn.microsoft.com/en-us/cpp/windows/redistributing-visual-cpp-files",
            "sourceInfo": "DLLs supplied by the build host's Visual Studio app-local redistributable directory.",
        },
    ]


def release_graph(root, target):
    """Select the actual release binaries' dependencies, excluding test-only edges."""
    roots = {"freely-desktop"}
    features = ["freely-desktop/whisper-local"]
    if PLATFORMS[target] == "macos-arm64":
        roots.add("freely-mac-host")
        features.append("freely-mac-host/desktop-release")
    metadata = output(
        "cargo", "metadata", "--locked", "--offline", "--format-version", "1",
        "--filter-platform", target, "--features", ",".join(features), directory=root,
    )
    return cargo_graph(json.loads(metadata), roots)


def bundled_runtimes(files, inventory_bytes):
    platform = PLATFORMS[files.target]
    if platform == "macos-arm64":
        check_macos_inventory(inventory_bytes)
        return []
    return windows_runtime_entries(
        object_from(inventory_bytes, files.inventory.name), files.installer.name,
        platform.removeprefix("windows-"),
    )


def spdx_document(root, files, runtimes, revision, timestamp):
    packages, edges, root_packages = release_graph(root, files.target)
    lock = tomllib.loads((root / "Cargo.lock").read_text(encoding="utf-8"))
    checksums = {
        (package["name"], package["version"], package.get("source")): package["checksum"]
        for package in lock["package"]
        if "checksum" in package
    }
    ids = {package["id"]: spdx_id(package) for package in packages}
    relationships = [
        {"spdxElementId": "SPDXRef-DOCUMENT", "relationshipType": "DESCRIBES",
         "relatedSpdxElement": ids[package_id]}
        for package_id in root_packages
    ]
    relationships.extend(
        {"spdxElementId": ids[source], "relationshipType": kind, "relatedSpdxElement": ids[target]}
        for source, kind, target in edges
    )
    whisper_bindings_id, whisper_native = whisper_native_entry(packages)
    relationships.append(
        {"spdxElementId": whisper_bindings_id, "relationshipType": "CONTAINS",
         "relatedSpdxElement": whisper_native["SPDXID"]}
    )
    native_packages = [whisper_native]
    comment = (
        "Cargo runtime and build dependencies and vendored whisper.cpp for the declared target. "
        "Native libraries, bundled resources and their file hashes are recorded by the packager."
    )
    if runtimes:
        native_packages.extend(runtimes)
        relationships.extend(
            {"spdxElementId": ids[package_id], "relationshipType": "DEPENDS_ON",
             "relatedSpdxElement": runtime["SPDXID"]}
            for package_id in root_packages for runtime in runtimes
        )
        comment += " Included Windows runtimes use versions recorded by the MSI packager."
    return {
        "spdxVersion": "SPDX-2.3",
        "dataLicense": "CC0-1.0",
        "SPDXID": "SPDXRef-DOCUMENT",
        "name": files.name,
        "documentNamespace": f"https://github.com/4wl2d/Freely/spdx/{revision}/{files.name}",
        "creationInfo": {
            "creators": ["Tool: Freely-release-sbom"],
            "created": datetime.fromtimestamp(timestamp, UTC).strftime("%Y-%m-%dT%H:%M:%SZ"),
        },
        "documentComment": comment,
        "packages": [package_entry(package, checksums) for package in packages] + native_packages,
        "relationships": relationships,
    }


def write_receipts(root, files):
    installer_hash = files.verified_installer_hash()
    inventory_bytes = files.inventory.read_bytes()
    runtimes = bundled_runtimes(files, inventory_bytes)
    if output("git", "status", "--porcelain", directory=root):
        raise ValueError("Build the release provenance from a clean checkout")
    revision = output("git", "rev-parse", "HEAD", directory=root)
    tree = output("git", "rev-parse", "HEAD^{tree}", directory=root)
    timestamp = int(output("git", "show", "-s", "--format=%ct", revision, directory=root))
    sbom_bytes = receipt_bytes(spdx_document(root, files, runtimes, revision, timestamp))
    provenance = {
        "sourceRevision": revision,
        "sourceTree": tree,
        "target": files.target,
        "rustc": output("rustc", "--version", "--verbose", directory=root),
        "cargo": output("cargo", "--version", directory=root),
        **files.artifact_records(installer_hash, inventory_bytes, sbom_bytes),
    }
    publish_receipts(((files.sbom, sbom_bytes), (files.provenance, receipt_bytes(provenance))))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", choices=PLATFORMS, required=True)
    parser.add_argument("--directory", type=Path, default=Path("dist"))
    parser.add_argument("--version", default=VERSION)
    args = parser.parse_args()
    try:
        files = ReleaseFiles.for_target(args.directory.resolve(), args.target, args.version)
        write_receipts(Path(__file__).resolve().parents[1], files)
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    main()
