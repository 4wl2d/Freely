"""Reproducible speech references and continuous listening indexes."""
import json
import math
import os
import tempfile
from pathlib import Path

LISTENING_WINDOW_SECONDS = 60


def listening_windows(duration):
    return [
        {
            "startSeconds": start,
            "endSeconds": min(start + LISTENING_WINDOW_SECONDS, duration),
            "reviewed": False,
            "acousticCondition": None,
        }
        for start in range(0, math.ceil(duration), LISTENING_WINDOW_SECONDS)
    ]


def encode_json(value):
    return (json.dumps(value, ensure_ascii=False, indent=2) + "\n").encode("utf-8")


def needs_output(path, content):
    """An exact rerun is safe. A reviewer may have added labels to any other file."""
    if not path.is_symlink():
        if not path.exists():
            return True
        if path.is_file() and path.stat().st_size == len(content) and path.read_bytes() == content:
            return False
    raise FileExistsError(f"Choose a new output path to preserve the existing file: {path}")


def write_output(path, content, *, require_new=False):
    if not require_new and not needs_output(path, content):
        return
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=path.parent) as staging:
        temporary = Path(staging) / "output.json"
        temporary.write_bytes(content)
        temporary.chmod(0o600)
        # A concurrent writer may have created the destination since preflight.
        os.link(temporary, path)
