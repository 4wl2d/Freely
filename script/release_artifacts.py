"""File names and receipt formats shared by the SBOM writer and offline audit."""

import json
import re
from dataclasses import dataclass
from hashlib import file_digest, sha256
from pathlib import Path

VERSION = "1.2.0"
PLATFORMS = {
    "aarch64-apple-darwin": "macos-arm64",
    "x86_64-pc-windows-msvc": "windows-x64",
    "aarch64-pc-windows-msvc": "windows-arm64",
}


def digest(path):
    with path.open("rb") as contents:
        return file_digest(contents, "sha256").hexdigest()


def require(condition, message):
    if not condition:
        raise ValueError(message)


def object_from(raw, description):
    def unique(pairs):
        result = dict(pairs)
        require(len(result) == len(pairs), f"Duplicate key in {description}")
        return result

    value = json.loads(raw, object_pairs_hook=unique)
    require(isinstance(value, dict), f"Expected an object in {description}")
    return value


def hex_value(value, lengths, description):
    require(
        isinstance(value, str) and len(value) in lengths
        and re.fullmatch(r"[0-9a-fA-F]+", value) is not None,
        f"Invalid {description}",
    )
    return value.lower()


def relative_component(path):
    return (
        isinstance(path, str)
        and all(part not in ("", ".", "..") for part in path.split("/"))
        and not any(char in "\\:" or ord(char) < 32 for char in path)
    )


def check_macos_inventory(raw_inventory):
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


def windows_component_hashes(inventory, installer_name, architecture):
    version = inventory.get("schemaVersion")
    require(
        type(version) is int and version == 1
        and inventory.get("package") == installer_name
        and inventory.get("architecture") == architecture,
        "Windows component inventory does not identify this package and architecture",
    )
    require(isinstance(inventory.get("files"), list), "Missing Windows component list")
    components = {}
    for item in inventory["files"]:
        require(isinstance(item, dict) and relative_component(item.get("path")), "Invalid Windows component path")
        key = item["path"].casefold()
        require(key not in components, "Duplicate Windows component path")
        components[key] = hex_value(item.get("sha256"), (64,), "Windows component SHA-256")
    require("freely-desktop.exe" in components, "Missing Windows executable inventory entry")
    return components


@dataclass(frozen=True)
class ReleaseFiles:
    """Paths within one candidate directory. The platform selects the inventory format."""

    target: str
    name: str
    installer: Path
    inventory: Path
    sbom: Path
    provenance: Path

    @classmethod
    def for_target(cls, directory, target, version=VERSION):
        require(re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version), "Expected a numeric major.minor.patch version")
        platform = PLATFORMS[target]
        name = f"Freely-{version}-{platform}"
        macos = platform == "macos-arm64"
        return cls(
            target=target,
            name=name,
            installer=directory / f"{name}.{'dmg' if macos else 'msi'}",
            inventory=directory / (f"{name}.dmg.contents.sha256" if macos else f"{name}-components.json"),
            sbom=directory / f"{name}.spdx.json",
            provenance=directory / f"{name}-provenance.json",
        )

    def verified_installer_hash(self):
        checksum = digest(self.installer)
        receipt = self.installer.with_name(f"{self.installer.name}.sha256")
        # Both native packagers write a lowercase digest, two spaces, the name and one LF.
        require(
            receipt.read_bytes() == f"{checksum}  {self.installer.name}\n".encode("ascii"),
            "Installer SHA-256 or canonical package receipt differs",
        )
        return checksum

    def artifact_records(self, installer_hash, inventory_bytes, sbom_bytes):
        """Bind provenance to the exact inventory and SBOM bytes parsed or written."""
        return {
            "installer": {"filename": self.installer.name, "sha256": installer_hash},
            "inventory": {"filename": self.inventory.name, "sha256": sha256(inventory_bytes).hexdigest()},
            "sbom": {"filename": self.sbom.name, "sha256": sha256(sbom_bytes).hexdigest()},
        }
