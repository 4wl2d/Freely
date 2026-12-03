#!/usr/bin/env python3
"""Build Russian read-question references and extract the matching Common Voice clips."""
import argparse
import csv
import hashlib
import io
import json
import os
from pathlib import Path
import re
import tarfile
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


def extract_audio(manifest, cohort, archive_path, clips_dir):
    if clips_dir.exists() or clips_dir.is_symlink():
        raise ValueError("Choose a new directory for the verified Common Voice clips")
    selected = {question["id"] for question in cohort["questions"]}
    if any(re.fullmatch(r"common_voice_ru_[0-9]+\.mp3", clip) is None for clip in selected):
        raise ValueError("Unexpected Common Voice test clip ID")
    asset = manifest["audioArchive"]
    with archive_path.open("rb") as audio:
        if os.fstat(audio.fileno()).st_size != asset["bytes"]:
            raise ValueError("Russian test audio archive size differs from the pinned archive")
        digest = hashlib.file_digest(audio, "sha256").hexdigest()
        if digest != asset["sha256"]:
            raise ValueError("Russian test audio archive SHA-256 differs from the pinned archive")
        audio.seek(0)
        clips_dir.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=clips_dir.parent) as directory:
            staged = Path(directory) / "clips"
            staged.mkdir()
            receipts = {}
            with tarfile.open(fileobj=audio, mode="r:") as archive:
                for member in archive:
                    clip = member.name
                    if clip not in selected:
                        continue
                    if not member.isfile() or member.size <= 0 or clip in receipts:
                        raise ValueError(f"Invalid or duplicate test clip {clip}")
                    with archive.extractfile(member) as source:
                        data = source.read()
                    if len(data) != member.size:
                        raise ValueError(f"Incomplete test clip {clip}")
                    (staged / clip).write_bytes(data)
                    receipts[clip] = {
                        "id": clip,
                        "bytes": len(data),
                        "sha256": hashlib.sha256(data).hexdigest(),
                    }
            if receipts.keys() != selected:
                raise ValueError(f"Missing {len(selected - receipts.keys())} pinned test clips")
            receipt = {
                "schemaVersion": 1,
                "cohort": cohort["cohort"],
                "referenceSha256": manifest["referenceSha256"],
                "audioArchiveSha256": digest,
                "clips": [receipts[clip] for clip in sorted(receipts)],
            }
            (staged / "clip-sha256.json").write_text(json.dumps(receipt, indent=2) + "\n", encoding="utf-8")
            staged.rename(clips_dir)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--metadata", required=True, type=Path, help="Pinned Russian Common Voice test TSV")
    parser.add_argument("--output", required=True, type=Path, help="Path for the generated local reference JSON")
    parser.add_argument("--audio-archive", type=Path, help="Pinned Russian Common Voice test TAR")
    parser.add_argument("--clips-dir", type=Path, help="New directory for original MP3 clips and SHA-256 receipt")
    args = parser.parse_args()
    try:
        if args.output.resolve() == args.metadata.resolve():
            raise ValueError("Choose an output path separate from the Common Voice input")
        if (args.audio_archive is None) != (args.clips_dir is None):
            raise ValueError("Specify --audio-archive and --clips-dir together")
        manifest = json.loads(MANIFEST.read_text(encoding="utf-8"))
        cohort = references(manifest, args.metadata.read_bytes())
        data = (json.dumps(cohort, ensure_ascii=False, indent=2) + "\n").encode("utf-8")
        if hashlib.sha256(data).hexdigest() != manifest["referenceSha256"]:
            raise ValueError("Generated reference differs from the pinned Russian question cohort")
        if args.audio_archive is not None:
            if args.output.resolve() == args.audio_archive.resolve():
                raise ValueError("Choose an output path separate from the Common Voice audio archive")
            if args.output.resolve().is_relative_to(args.clips_dir.resolve()):
                raise ValueError("Choose a reference output path outside the clips directory")
            extract_audio(manifest, cohort, args.audio_archive, args.clips_dir)
        args.output.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=args.output.parent) as directory:
            temporary = Path(directory) / "references.json"
            temporary.write_bytes(data)
            temporary.replace(args.output)
    except (OSError, ValueError, tarfile.TarError) as error:
        parser.error(str(error))
    print(f"Wrote {cohort['questionCount']} read questions from {cohort['questionSpeakers']} contributor codes")


if __name__ == "__main__":
    main()
