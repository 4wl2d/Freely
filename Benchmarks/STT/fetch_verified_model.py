#!/usr/bin/env python3
"""Download a pinned speech model and verify every byte before use."""
import argparse
import hashlib
import json
from pathlib import Path
import shutil
import tempfile
import urllib.request

BASE = Path(__file__).resolve().parent
DEFAULT_MANIFEST = BASE / "tdt-model-manifest.json"

def valid(path, entry):
    if not path.is_file() or path.stat().st_size != entry['size']:
        return False
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest() == entry['sha256']

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--manifest", type=Path, default=DEFAULT_MANIFEST)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    if args.output is None and args.manifest != DEFAULT_MANIFEST:
        parser.error("--output is required with a custom manifest")
    destination = args.output or BASE / ".cache/parakeet-tdt-0.6b-v3"
    manifest = json.loads(args.manifest.read_text(encoding="utf-8"))
    for entry in manifest['files']:
        relative = Path(entry['path'])
        if relative.anchor or not relative.parts or ".." in relative.parts:
            raise RuntimeError("Invalid model file path")
        path = destination / relative
        if valid(path, entry):
            continue
        path.parent.mkdir(parents=True, exist_ok=True)
        print('Fetching', entry['path'], entry['size'], 'bytes', flush=True)
        output = tempfile.NamedTemporaryFile(dir=path.parent, suffix=".partial", delete=False)
        temporary = Path(output.name)
        try:
            with output, urllib.request.urlopen(entry['url'], timeout=60) as response:
                shutil.copyfileobj(response, output)
            if not valid(temporary, entry):
                raise RuntimeError('Checksum or size mismatch: ' + entry['path'])
            temporary.replace(path)
        finally:
            temporary.unlink(missing_ok=True)
    print(f"Verified {len(manifest['files'])} files at {manifest['revision']}")

if __name__ == '__main__': main()
