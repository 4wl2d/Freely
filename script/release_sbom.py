#!/usr/bin/env python3
"""Record the resolved Rust release graph and the native package inventory."""

import argparse
from datetime import datetime, timezone
from hashlib import file_digest, sha256
import json
import os
from pathlib import Path
import re
import subprocess
import tomllib


PLATFORMS = {
    "aarch64-apple-darwin": "macos-arm64",
    "x86_64-pc-windows-msvc": "windows-x64",
    "aarch64-pc-windows-msvc": "windows-arm64",
}


def output(*command, directory):
    return subprocess.check_output(command, cwd=directory, encoding="utf-8").strip()


def digest(path):
    with path.open("rb") as contents:
        return file_digest(contents, "sha256").hexdigest()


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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", choices=PLATFORMS, required=True)
    parser.add_argument("--directory", type=Path, default=Path("dist"))
    parser.add_argument("--version", default="1.0.0")
    args = parser.parse_args()
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", args.version):
        parser.error("--version must be a numeric major.minor.patch version")
    root = Path(__file__).resolve().parents[1]
    platform = PLATFORMS[args.target]
    name = f"Freely-{args.version}-{platform}"
    destination = args.directory.resolve()

    extension = "dmg" if platform.startswith("macos") else "msi"
    installer = destination / f"{name}.{extension}"
    installer_hash = digest(installer)
    receipt = (destination / f"{installer.name}.sha256").read_text(encoding="utf-8-sig")
    if receipt.split()[0].lower() != installer_hash:
        raise ValueError("The installer SHA-256 does not match the packager's receipt")
    inventory_name = (
        f"{installer.name}.contents.sha256" if extension == "dmg" else f"{name}-components.json"
    )
    inventory = destination / inventory_name
    inventory_hash = digest(inventory)
    if output("git", "status", "--porcelain", directory=root):
        raise ValueError("Build the release provenance from a clean checkout")
    revision = output("git", "rev-parse", "HEAD", directory=root)
    tree = output("git", "rev-parse", "HEAD^{tree}", directory=root)
    timestamp = int(output("git", "show", "-s", "--format=%ct", revision, directory=root))

    roots = {"freely-desktop"}
    features = ["freely-desktop/whisper-local"]
    command = [
        "cargo", "metadata", "--locked", "--offline", "--format-version", "1",
        "--filter-platform", args.target,
    ]
    if extension == "dmg":
        roots.add("freely-mac-host")
        features.append("freely-mac-host/desktop-release")
    command.extend(("--features", ",".join(features)))
    metadata = json.loads(output(*command, directory=root))
    packages, edges, root_packages = cargo_graph(metadata, roots)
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
    document = {
        "spdxVersion": "SPDX-2.3",
        "dataLicense": "CC0-1.0",
        "SPDXID": "SPDXRef-DOCUMENT",
        "name": name,
        "documentNamespace": f"https://github.com/4wl2d/Freely/spdx/{revision}/{name}",
        "creationInfo": {
            "creators": ["Tool: Freely-release-sbom"],
            "created": datetime.fromtimestamp(timestamp, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        },
        "documentComment": (
            "Cargo runtime and build dependencies and vendored whisper.cpp for the declared target. "
            "Native libraries, bundled resources and their file hashes are recorded by the packager."
        ),
        "packages": [package_entry(package, checksums) for package in packages] + [whisper_native],
        "relationships": relationships,
    }
    sbom = destination / f"{name}.spdx.json"
    sbom_bytes = receipt_bytes(document)
    provenance = {
        "sourceRevision": revision,
        "sourceTree": tree,
        "target": args.target,
        "rustc": output("rustc", "--version", "--verbose", directory=root),
        "cargo": output("cargo", "--version", directory=root),
        "installer": {"filename": installer.name, "sha256": installer_hash},
        "inventory": {"filename": inventory.name, "sha256": inventory_hash},
        "sbom": {"filename": sbom.name, "sha256": sha256(sbom_bytes).hexdigest()},
    }
    publish_receipts((
        (sbom, sbom_bytes),
        (destination / f"{name}-provenance.json", receipt_bytes(provenance)),
    ))


if __name__ == "__main__":
    main()
