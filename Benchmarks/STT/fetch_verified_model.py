#!/usr/bin/env python3
"""Download a pinned speech model and verify every byte before use."""
import argparse
import hashlib
import http.client
import json
import re
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

BASE = Path(__file__).resolve().parent
DEFAULT_MANIFEST = BASE / "tdt-model-manifest.json"


def verified_digest(path, size, sha256, git_oid):
    if not path.is_file() or path.stat().st_size != size:
        return None
    with path.open("rb") as stream:
        if sha256 is not None:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
            return digest if digest == sha256 else None

        # Small non-LFS files use the Git blob ID. The receipt still needs SHA-256.
        sha = hashlib.sha256()
        git = hashlib.sha1(f"blob {size}\0".encode())
        while chunk := stream.read(1024 * 1024):
            sha.update(chunk)
            git.update(chunk)
        return sha.hexdigest() if git.hexdigest() == git_oid else None


def transient(error):
    if isinstance(error, urllib.error.HTTPError):
        error.close()
        # A response that names its own delay is left to the caller.
        return error.code in {408, 500, 502, 503, 504} and "Retry-After" not in error.headers
    if isinstance(error, urllib.error.URLError):
        error = error.reason
    return isinstance(error, (ConnectionError, TimeoutError, http.client.IncompleteRead))


def fetch_verified(root, relative, url, size, *, sha256=None, git_oid=None):
    """Reuse a verified file, or stage and validate a private replacement."""
    relative = Path(relative)
    path = root / relative
    if (relative.anchor or not relative.parts or ".." in relative.parts
            or not path.resolve().is_relative_to(root.resolve())):
        raise ValueError("Invalid model file path")
    pin, length = (sha256, 64) if sha256 is not None else (git_oid, 40)
    if not isinstance(pin, str) or not re.fullmatch(rf"[0-9a-f]{{{length}}}", pin):
        raise ValueError(f"Missing or invalid model digest for {relative}")
    if type(size) is not int or size < 0:
        raise ValueError(f"Invalid model file size for {relative}")

    digest = verified_digest(path, size, sha256, git_oid)
    if digest is not None:
        return digest
    path.parent.mkdir(parents=True, exist_ok=True)
    print("Fetching", relative, size, "bytes", flush=True)
    for delay in (1, 2):
        try:
            return download(path, relative, url, size, sha256, git_oid)
        except (OSError, http.client.IncompleteRead) as error:
            if not transient(error):
                raise
        print(f"Temporary download failure for {relative}. Retrying in {delay} s.", flush=True)
        time.sleep(delay)
    return download(path, relative, url, size, sha256, git_oid)


def download(path, relative, url, size, sha256, git_oid):
    temporary = None
    try:
        with (
            urllib.request.urlopen(url, timeout=60) as response,
            tempfile.NamedTemporaryFile(dir=path.parent, suffix=".partial", delete=False) as output,
        ):
            temporary = Path(output.name)
            remaining = size
            while chunk := response.read(min(1024 * 1024, remaining + 1)):
                remaining -= len(chunk)
                if remaining < 0:
                    raise RuntimeError(f"Download exceeds declared size for {relative}")
                output.write(chunk)
        if remaining:
            # A bounded read reports a dropped connection as an ordinary end.
            raise ConnectionError(f"Download ended {remaining} bytes early for {relative}")
        digest = verified_digest(temporary, size, sha256, git_oid)
        if digest is None:
            raise RuntimeError(f"Checksum or size mismatch: {relative}")
        temporary.replace(path)
        return digest
    finally:
        if temporary is not None:
            temporary.unlink(missing_ok=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--manifest", type=Path, default=DEFAULT_MANIFEST)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    if args.output is None and args.manifest != DEFAULT_MANIFEST:
        parser.error("--output is required with a custom manifest")
    destination = args.output or BASE / ".cache/parakeet-tdt-0.6b-v3"
    manifest = json.loads(args.manifest.read_text(encoding="utf-8"))
    for entry in manifest["files"]:
        fetch_verified(destination, entry["path"], entry["url"], entry["size"], sha256=entry["sha256"])
    print(f"Verified {len(manifest['files'])} files at {manifest['revision']}")


if __name__ == "__main__":
    main()
