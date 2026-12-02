#!/usr/bin/env python3
"""Index pinned DataHive call metadata for continuous review without reading audio."""
import argparse
from decimal import Decimal
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import tempfile

from prepare_release_ami import encode_json, listening_windows


MANIFEST = Path(__file__).with_name("conversational-source-candidates.json")


def review_index(manifest, metadata):
    if manifest["schemaVersion"] != 1:
        raise ValueError("Unsupported conversation source manifest version")
    source = manifest["dataHiveRussian"]
    if len(metadata) != source["metadataBytes"] or hashlib.sha256(metadata).hexdigest() != source["metadataSha256"]:
        raise ValueError("DataHive JSONL differs from the pinned metadata")

    rows = [json.loads(line, parse_float=Decimal) for line in metadata.decode("utf-8").splitlines()]
    rows_by_name = {row["file_name"]: row for row in rows}
    if len(rows) != source["callCount"] or len(rows_by_name) != len(rows) or rows_by_name.keys() != source["media"].keys():
        raise ValueError("DataHive call rows differ from the pinned media inventory")
    media_directory = PurePosixPath(source["metadataPath"]).parent
    recordings = []
    total_duration = Decimal(0)
    for filename, pin in sorted(source["media"].items()):
        row = rows_by_name[filename]
        duration = row["duration_seconds"]
        if row["language"] != "ru" or row["languages"] != ["ru"] or duration <= 0:
            raise ValueError(f"Unexpected language or duration for {filename}")
        total_duration += duration
        call_id = PurePosixPath(filename).stem
        recordings.append({
            "id": call_id,
            "mediaPath": str(media_directory / filename),
            "publisherMediaBytes": pin["bytes"],
            "publisherMediaLfsSha256": pin["lfsSha256"],
            "publisherDurationSeconds": float(duration),
            "channels": [
                {
                    "id": f"{call_id}:{channel}",
                    "channel": channel,
                    "publisherRole": role,
                    "speakerId": None,
                }
                for channel, role in source["publisherChannelRoles"].items()
            ],
            "listeningWindows": listening_windows(float(duration)),
            "assistanceLabels": [],
        })
    if total_duration != source["totalDurationSeconds"]:
        raise ValueError("DataHive call durations differ from the pinned total")
    return {
        "schemaVersion": 1,
        "status": "unreviewed-source-candidates",
        "datasetUrl": source["datasetUrl"],
        "revision": source["revision"],
        "license": source["license"],
        "metadataSha256": source["metadataSha256"],
        "language": "ru",
        "recordings": recordings,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--metadata", required=True, type=Path, help="Pinned DataHive metadata.jsonl")
    parser.add_argument("--output", required=True, type=Path, help="New local JSON path for the review index")
    args = parser.parse_args()
    try:
        manifest = json.loads(MANIFEST.read_text(encoding="utf-8"), parse_float=Decimal)
        data = review_index(manifest, args.metadata.read_bytes())
        with tempfile.TemporaryDirectory(dir=args.output.parent) as staging:
            temporary = Path(staging) / "review.json"
            temporary.write_bytes(encode_json(data))
            os.link(temporary, args.output)
    except FileExistsError:
        parser.exit(1, f"Choose a new review index path: {args.output}\n")
    except (KeyError, OSError, ValueError) as error:
        parser.exit(1, f"{error}\n")
    print(f"Prepared an unreviewed index of {len(data['recordings'])} DataHive calls")


if __name__ == "__main__":
    main()
