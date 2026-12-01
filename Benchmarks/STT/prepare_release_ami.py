#!/usr/bin/env python3
"""Prepare a reference-only English meeting question cohort from pinned AMI assets."""
import argparse
import hashlib
import json
import math
from pathlib import Path
import re
import tempfile
import wave
from xml.etree import ElementTree as ET
from zipfile import ZipFile

MANIFEST = Path(__file__).with_name("release-ami-manifest.json")
NITE = "{http://nite.sourceforge.net/}"
HREF_IDS = re.compile(r"\bid\(([^)]+)\)")


def verify_asset(path, size, digests):
    if path.stat().st_size != size:
        raise ValueError(f"Unexpected file size for {path}")
    with path.open("rb") as source:
        if hashlib.file_digest(source, "sha256").hexdigest() not in digests:
            raise ValueError(f"SHA-256 mismatch for {path}")


def read_xml(archive, member):
    return ET.fromstring(archive.read(member))


def audio_duration(path):
    with wave.open(str(path), "rb") as audio:
        if (audio.getnchannels(), audio.getsampwidth(), audio.getframerate()) != (1, 2, 16000):
            raise ValueError(f"Unexpected AMI waveform format for {path}")
        return audio.getnframes() / audio.getframerate()


def question_times(tokens, minimum_words, duration):
    if not tokens or tokens[-1].get("punc") != "true" or tokens[-1].text != "?":
        return None
    words = [token for token in tokens if token.get("punc") != "true"]
    if len(words) < minimum_words or any(not token.get("starttime") or not token.get("endtime") for token in words):
        return None
    times = [(float(token.attrib["starttime"]), float(token.attrib["endtime"])) for token in words]
    if any(not (math.isfinite(start) and math.isfinite(end) and 0 <= start <= end <= duration)
           for start, end in times):
        return None
    start, end = min(start for start, _ in times), max(end for _, end in times)
    if end <= start:
        return None
    return start, end


def select_speaker_questions(archive, meeting, speaker, elicit_types, minimum_words, duration):
    agent = speaker.attrib["nxt_agent"]
    stem = f"{meeting}.{agent}"
    spans = read_xml(archive, f"dialogueActs/{stem}.dialog-act.xml")
    tokens = list(read_xml(archive, f"words/{stem}.words.xml"))
    positions = {token.attrib[NITE + "id"]: i for i, token in enumerate(tokens)}
    for act in spans.findall("dact"):
        aspect = act.find(f"{NITE}pointer[@role='da-aspect']")
        if aspect is None or aspect.get("href") not in elicit_types:
            continue
        children = act.findall(NITE + "child")
        if len(children) != 1:
            continue
        word_file, _, relative_href = children[0].attrib["href"].partition("#")
        ids = HREF_IDS.findall(relative_href)
        if word_file != f"{stem}.words.xml" or len(ids) not in (1, 2):
            raise ValueError(f"Unexpected word reference in {act.attrib[NITE + 'id']}")
        first, last = positions[ids[0]], positions[ids[-1]]
        utterance = [token for token in tokens[first:last + 1] if token.tag == "w"]
        times = question_times(utterance, minimum_words, duration)
        if times is None:
            continue
        yield {
            "id": act.attrib[NITE + "id"],
            "meeting": meeting,
            "speaker": speaker.attrib["global_name"],
            "channel": agent,
            "startSeconds": times[0],
            "endSeconds": times[1],
            "reference": " ".join(token.text or "" for token in utterance[:-1]) + "?",
            "dialogueAct": elicit_types[aspect.attrib["href"]],
        }


def build_cohort(manifest, data_dir):
    annotations = manifest["annotations"]
    archive_path = data_dir / annotations["file"]
    verify_asset(archive_path, annotations["bytes"], {variant["sha256"] for variant in annotations["variants"]})
    questions = []
    recordings = []
    with ZipFile(archive_path) as archive:
        meetings = {meeting.attrib["observation"]: meeting
                    for meeting in read_xml(archive, "corpusResources/meetings.xml")}
        ontology = read_xml(archive, "ontologies/da-types.xml")
        elicit_types = {
            f"da-types.xml#id({item.attrib[NITE + 'id']})": item.attrib["name"]
            for item in ontology.findall("./da-type[@name='elicit']/da-type")
        }
        for asset in manifest["recordings"]:
            path = data_dir / asset["file"]
            verify_asset(path, asset["bytes"], {asset["sha256"]})
            duration = audio_duration(path)
            meeting = asset["meeting"]
            selected = [
                question
                for speaker in meetings[meeting].findall("speaker")
                for question in select_speaker_questions(
                    archive, meeting, speaker, elicit_types, manifest["minimumTimedWords"], duration
                )
            ]
            if len(selected) != asset["questions"]:
                raise ValueError(f"{meeting} has {len(selected)} questions. Expected {asset['questions']}.")
            recordings.append({"meeting": meeting, "file": asset["file"], "durationSeconds": duration})
            questions.extend(selected)

    speakers = {question["speaker"] for question in questions}
    if len(questions) != len({question["id"] for question in questions}):
        raise ValueError("Duplicate question IDs in AMI reference")
    if len(questions) < manifest["minimumQuestions"]:
        raise ValueError("Fewer than the required AMI questions")
    if len(speakers) < manifest["minimumQuestionSpeakers"] or len(speakers) != manifest["expectedQuestionSpeakers"]:
        raise ValueError(f"Unexpected AMI question speaker count {len(speakers)}")
    questions.sort(key=lambda question: (question["meeting"], question["startSeconds"], question["id"]))
    return {
        "cohort": manifest["cohort"],
        "language": manifest["language"],
        "license": manifest["license"],
        "attribution": manifest["attribution"],
        "recordings": recordings,
        "questionSpeakers": len(speakers),
        "questionCount": len(questions),
        "questions": questions,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--data-dir", required=True, type=Path, help="Directory containing the pinned ZIP and WAVs")
    parser.add_argument("--output", required=True, type=Path, help="Local path for the generated reference JSON")
    args = parser.parse_args()
    try:
        manifest = json.loads(MANIFEST.read_text(encoding="utf-8"))
        if manifest["schemaVersion"] != 1:
            raise ValueError("Unsupported AMI cohort manifest version")
        cohort = build_cohort(manifest, args.data_dir)
        content = (json.dumps(cohort, ensure_ascii=False, indent=2) + "\n").encode("utf-8")
        if hashlib.sha256(content).hexdigest() != manifest["referenceSha256"]:
            raise ValueError("Generated reference differs from the pinned AMI cohort")
        args.output.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=args.output.parent) as staging:
            temporary = Path(staging) / "references.json"
            temporary.write_bytes(content)
            temporary.replace(args.output)
    except (KeyError, OSError, ValueError, wave.Error) as error:
        parser.exit(1, f"{error}\n")
    print(f"Prepared {cohort['questionCount']} AMI questions from {cohort['questionSpeakers']} speakers")


if __name__ == "__main__":
    main()
