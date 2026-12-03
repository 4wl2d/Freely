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
LISTENING_WINDOW_SECONDS = 60


def verify_asset(path, size, digests):
    if path.stat().st_size != size:
        raise ValueError(f"Unexpected file size for {path}")
    with path.open("rb") as source:
        digest = hashlib.file_digest(source, "sha256").hexdigest()
    if digest not in digests:
        raise ValueError(f"SHA-256 mismatch for {path}")
    return digest


def read_xml(archive, member):
    return ET.fromstring(archive.read(member))


def audio_duration(path):
    with wave.open(str(path), "rb") as audio:
        if (audio.getnchannels(), audio.getsampwidth(), audio.getframerate()) != (1, 2, 16000):
            raise ValueError(f"Unexpected AMI waveform format for {path}")
        return audio.getnframes() / audio.getframerate()


def word_times(words, minimum_words, duration):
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


def speaker_utterances(archive, stem):
    spans = read_xml(archive, f"dialogueActs/{stem}.dialog-act.xml")
    tokens = list(read_xml(archive, f"words/{stem}.words.xml"))
    positions = {token.attrib[NITE + "id"]: i for i, token in enumerate(tokens)}
    for act in spans.findall("dact"):
        children = act.findall(NITE + "child")
        if len(children) != 1:
            yield act, []
            continue
        word_file, _, relative_href = children[0].attrib["href"].partition("#")
        ids = HREF_IDS.findall(relative_href)
        if word_file != f"{stem}.words.xml" or len(ids) not in (1, 2):
            raise ValueError(f"Unexpected word reference in {act.attrib[NITE + 'id']}")
        first, last = positions[ids[0]], positions[ids[-1]]
        yield act, [token for token in tokens[first:last + 1] if token.tag == "w"]


def select_speaker_questions(archive, meeting, speaker, elicit_types, minimum_words, duration):
    channel = speaker.attrib["nxt_agent"]
    for act, utterance in speaker_utterances(archive, f"{meeting}.{channel}"):
        aspect = act.find(f"{NITE}pointer[@role='da-aspect']")
        if aspect is None or aspect.get("href") not in elicit_types:
            continue
        if not utterance or utterance[-1].get("punc") != "true" or utterance[-1].text != "?":
            continue
        words = [token for token in utterance if token.get("punc") != "true"]
        times = word_times(words, minimum_words, duration)
        if times is None:
            continue
        yield {
            "id": act.attrib[NITE + "id"],
            "meeting": meeting,
            "speaker": speaker.attrib["global_name"],
            "channel": channel,
            "startSeconds": times[0],
            "endSeconds": times[1],
            "reference": " ".join(token.text or "" for token in utterance[:-1]) + "?",
            "dialogueAct": elicit_types[aspect.attrib["href"]],
        }


def review_spans(archive, meeting, speakers, duration, dialogue_types, question_ids):
    spans = []
    for speaker in speakers:
        channel = speaker.attrib["nxt_agent"]
        for act, utterance in speaker_utterances(archive, f"{meeting}.{channel}"):
            act_id = act.attrib[NITE + "id"]
            aspect = act.find(f"{NITE}pointer[@role='da-aspect']")
            kind = dialogue_types.get(aspect.get("href")) if aspect is not None else None
            has_question_mark = any(token.get("punc") == "true" and token.text == "?" for token in utterance)
            if act_id in question_ids:
                queue = "pinned-question"
            elif has_question_mark or kind is not None and kind.startswith("el."):
                queue = "question-candidate"
            elif kind in ("bck", "stl", "inf"):
                queue = "negative-candidate"
            elif kind in (None, "fra", "oth"):
                queue = "ambiguous-candidate"
            else:
                queue = "context"
            words = [token for token in utterance if token.get("punc") != "true"]
            start, end = word_times(words, 1, duration) or (None, None)
            spans.append({
                "id": act_id,
                "channel": channel,
                "startSeconds": start,
                "endSeconds": end,
                "dialogueAct": kind,
                "questionMark": has_question_mark,
                "queue": queue,
                "decision": None,
            })
    return sorted(spans, key=lambda span: (
        span["startSeconds"] if span["startSeconds"] is not None else math.inf,
        span["id"],
    ))


def uncovered_audio(spans, duration):
    """Complement the union of valid act spans across all channels."""
    covered_until = 0.0
    gaps = []
    intervals = sorted(
        (span["startSeconds"], span["endSeconds"])
        for span in spans if span["startSeconds"] is not None
    )
    for start, end in intervals:
        if start > covered_until:
            gaps.append({"startSeconds": covered_until, "endSeconds": start})
        covered_until = max(covered_until, end)
    if covered_until < duration:
        gaps.append({"startSeconds": covered_until, "endSeconds": duration})
    return gaps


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


def question_adjacencies(archive, meeting, spans, question_ids, adjacency_types):
    """Provide publisher-linked context across speakers for the pinned questions."""
    by_id = {span["id"]: span for span in spans}
    pairs = read_xml(archive, f"dialogueActs/{meeting}.adjacency-pairs.xml")
    links = []
    for pair in pairs.findall("adjacency-pair"):
        pointers = {
            pointer.attrib["role"]: pointer.attrib["href"]
            for pointer in pair.findall(NITE + "pointer")
        }
        source_ref = HREF_IDS.search(pointers.get("source", ""))
        target_ref = HREF_IDS.search(pointers.get("target", ""))
        if source_ref is None or target_ref is None or source_ref[1] not in question_ids:
            continue
        source, target = by_id[source_ref[1]], by_id.get(target_ref[1])
        kind = adjacency_types.get(pointers.get("type"))
        if (target is None or kind is None or target["startSeconds"] is None
                or source["channel"] == target["channel"]):
            continue
        links.append({
            "questionId": source["id"],
            "targetActId": target["id"],
            "pairId": pair.attrib[NITE + "id"],
            "sourceRelation": kind,
        })
    return sorted(links, key=lambda link: (link["questionId"], link["targetActId"], link["pairId"]))


def build_cohort(manifest, data_dir, include_review):
    annotations = manifest["annotations"]
    archive_path = data_dir / annotations["file"]
    archive_digest = verify_asset(
        archive_path, annotations["bytes"], {variant["sha256"] for variant in annotations["variants"]}
    )
    questions = []
    recordings = []
    review_recordings = []
    with ZipFile(archive_path) as archive:
        meetings = {meeting.attrib["observation"]: meeting
                    for meeting in read_xml(archive, "corpusResources/meetings.xml")}
        ontology = read_xml(archive, "ontologies/da-types.xml")
        elicit_types = {
            f"da-types.xml#id({item.attrib[NITE + 'id']})": item.attrib["name"]
            for item in ontology.findall("./da-type[@name='elicit']/da-type")
        }
        dialogue_types = {
            f"da-types.xml#id({item.attrib[NITE + 'id']})": item.attrib["name"]
            for item in ontology.findall("./da-type/da-type")
        }
        adjacency_types = {
            f"ap-types.xml#id({item.attrib[NITE + 'id']})": item.attrib["name"]
            for item in read_xml(archive, "ontologies/ap-types.xml").iter("ap-type")
        } if include_review else {}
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
            if include_review:
                question_ids = {question["id"] for question in selected}
                spans = review_spans(
                    archive, meeting, meetings[meeting].findall("speaker"), duration,
                    dialogue_types, question_ids,
                )
                review_recordings.append({
                    **recordings[-1],
                    "audioSha256": asset["sha256"],
                    "negativeReviewComplete": False,
                    "listeningWindows": listening_windows(duration),
                    "uncoveredAudio": uncovered_audio(spans, duration),
                    "spans": spans,
                    "questionAdjacencies": question_adjacencies(
                        archive, meeting, spans, question_ids, adjacency_types,
                    ),
                })

    speakers = {question["speaker"] for question in questions}
    if len(questions) != len({question["id"] for question in questions}):
        raise ValueError("Duplicate question IDs in AMI reference")
    if len(questions) < manifest["minimumQuestions"]:
        raise ValueError("Fewer than the required AMI questions")
    if len(speakers) < manifest["minimumQuestionSpeakers"] or len(speakers) != manifest["expectedQuestionSpeakers"]:
        raise ValueError(f"Unexpected AMI question speaker count {len(speakers)}")
    questions.sort(key=lambda question: (question["meeting"], question["startSeconds"], question["id"]))
    cohort = {
        "cohort": manifest["cohort"],
        "language": manifest["language"],
        "license": manifest["license"],
        "attribution": manifest["attribution"],
        "recordings": recordings,
        "questionSpeakers": len(speakers),
        "questionCount": len(questions),
        "questions": questions,
    }
    review = {
        "reviewSchemaVersion": 1,
        "cohort": manifest["cohort"],
        "referenceSha256": manifest["referenceSha256"],
        "annotationSha256": archive_digest,
        "license": manifest["license"],
        "attribution": manifest["attribution"],
        "recordings": review_recordings,
    }
    return cohort, review


def encode_json(value):
    return (json.dumps(value, ensure_ascii=False, indent=2) + "\n").encode("utf-8")


def write_output(path, content):
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=path.parent) as staging:
        temporary = Path(staging) / "output.json"
        temporary.write_bytes(content)
        temporary.replace(path)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--data-dir", required=True, type=Path, help="Directory containing the pinned ZIP and WAVs")
    parser.add_argument("--output", required=True, type=Path, help="Local path for the generated reference JSON")
    parser.add_argument("--review-output", type=Path, help="Write an unreviewed dialogue index for continuous listening")
    args = parser.parse_args()
    try:
        manifest = json.loads(MANIFEST.read_text(encoding="utf-8"))
        if manifest["schemaVersion"] != 1:
            raise ValueError("Unsupported AMI cohort manifest version")
        if args.review_output is not None and args.review_output.resolve() == args.output.resolve():
            raise ValueError("Use separate paths for the pinned references and the review index")
        cohort, review = build_cohort(manifest, args.data_dir, args.review_output is not None)
        content = encode_json(cohort)
        if hashlib.sha256(content).hexdigest() != manifest["referenceSha256"]:
            raise ValueError("Generated reference differs from the pinned AMI cohort")
        write_output(args.output, content)
        if args.review_output is not None:
            write_output(args.review_output, encode_json(review))
    except (KeyError, OSError, ValueError, wave.Error) as error:
        parser.exit(1, f"{error}\n")
    print(f"Prepared {cohort['questionCount']} AMI questions from {cohort['questionSpeakers']} speakers")


if __name__ == "__main__":
    main()
