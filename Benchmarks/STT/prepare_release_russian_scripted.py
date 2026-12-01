#!/usr/bin/env python3
"""Build local Russian read-question references from pinned Common Voice metadata."""
import argparse
import csv
import hashlib
import io
import json
from pathlib import Path
import tempfile


MANIFEST = Path(__file__).with_name("release-russian-scripted-manifest.json")


def references(manifest, metadata):
    if manifest["schemaVersion"] != 1:
        raise ValueError("Unsupported Russian question manifest version")
    asset = manifest["metadata"]
    if len(metadata) != asset["bytes"] or hashlib.sha256(metadata).hexdigest() != asset["sha256"]:
        raise ValueError("Russian test TSV differs from the pinned metadata")
    reader = csv.DictReader(io.StringIO(metadata.decode("utf-8-sig"), newline=""), delimiter="\t")
    required = {"client_id", "path", "sentence_id", "sentence", "locale"}
    if not required.issubset(reader.fieldnames or []):
        raise ValueError("Missing Common Voice columns for the Russian cohort")

    selected = []
    for row in reader:
        prompt = row["sentence"].strip()
        if row["locale"] == manifest["language"] and row["path"] and row["client_id"] and prompt.endswith("?"):
            selected.append((row["path"], row["client_id"], row["sentence_id"], prompt))
    selected.sort()
    contributors = {}
    questions = []
    for clip, contributor, sentence, prompt in selected:
        # Each index is local to this pinned cohort.
        speaker = contributors.setdefault(contributor, len(contributors) + 1)
        questions.append({
            "id": clip, "speaker": f"cv-ru-{speaker:04}", "sentenceId": sentence, "reference": prompt,
        })

    if not (
        len(questions) == manifest["expectedQuestions"]
        == len({question["id"] for question in questions})
        == len({question["sentenceId"] for question in questions})
        and len(contributors) == manifest["expectedContributors"]
    ):
        raise ValueError("Russian scripted question coverage differs from the pinned manifest")
    return {
        "cohort": manifest["cohort"],
        "language": manifest["language"],
        "release": manifest["release"],
        "split": manifest["split"],
        "license": manifest["license"],
        "attribution": manifest["attribution"],
        "questionLabels": "Scripted prompt punctuation",
        "questionCount": len(questions),
        "questionSpeakers": len(contributors),
        "questions": questions,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--metadata", required=True, type=Path, help="Pinned Russian Common Voice test TSV")
    parser.add_argument("--output", required=True, type=Path, help="Path for the generated local reference JSON")
    args = parser.parse_args()
    try:
        if args.output.resolve() == args.metadata.resolve():
            raise ValueError("Choose an output path separate from the Common Voice input")
        manifest = json.loads(MANIFEST.read_text(encoding="utf-8"))
        cohort = references(manifest, args.metadata.read_bytes())
        data = (json.dumps(cohort, ensure_ascii=False, indent=2) + "\n").encode("utf-8")
        if hashlib.sha256(data).hexdigest() != manifest["referenceSha256"]:
            raise ValueError("Generated reference differs from the pinned Russian question cohort")
        args.output.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=args.output.parent) as directory:
            temporary = Path(directory) / "references.json"
            temporary.write_bytes(data)
            temporary.replace(args.output)
    except (OSError, ValueError) as error:
        parser.error(str(error))
    print(f"Wrote {cohort['questionCount']} read questions from {cohort['questionSpeakers']} contributor codes")


if __name__ == "__main__":
    main()
