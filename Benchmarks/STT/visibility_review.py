#!/usr/bin/env python3
"""Convert manually reviewed compositor frame indices into verified visibility times."""
import argparse
import hashlib
import json
from pathlib import Path

from answer_latency import compositor_times
from replay_evidence import verify_artifact


def make_visibility(recording, review, index_path, index_sha256):
    if not isinstance(review, dict) or review.get("schemaVersion") != 1:
        raise ValueError("Unsupported compositor review schema")
    if not all(isinstance(review.get(key), str) and review[key]
               for key in ("sessionId", "generationId", "profile")):
        raise ValueError("The review needs the observed session, generation and model profile")
    times = compositor_times(recording, review)
    capture = recording.get("capture")
    verify_artifact(index_path.parent, capture)
    return {
        "schemaVersion": 1,
        "method": "composed_desktop",
        **{key: review[key] for key in
           ("clock", "sessionId", "generationId", "profile", "outcome", "questionEndHostNs")},
        **{key: review[key] for key in
           ("firstVisibleFrameIndex", "completedVisibleFrameIndex", "outputTokens") if key in review},
        **times,
        "capture": {
            "path": str((index_path.parent / capture["path"]).resolve()),
            "sha256": capture["sha256"],
        },
        "compositorIndex": {"path": str(index_path), "sha256": index_sha256},
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--compositor-index", required=True, type=Path)
    parser.add_argument("--review", required=True, type=Path)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    try:
        index_path = args.compositor_index.resolve(strict=True)
        raw = index_path.read_bytes()
        result = make_visibility(
            json.loads(raw), json.loads(args.review.read_bytes()), index_path, hashlib.sha256(raw).hexdigest(),
        )
        if args.output is not None:
            with args.output.open("x", encoding="utf-8") as stream:
                json.dump(result, stream, ensure_ascii=False, indent=2)
                stream.write("\n")
    except (OSError, ValueError, KeyError, TypeError) as error:
        parser.error(str(error))
    if args.output is None:
        print(json.dumps(result, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
