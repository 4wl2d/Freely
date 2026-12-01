#!/usr/bin/env python3
"""Score automatic help admissions against frozen continuous-replay labels."""
import argparse
import hashlib
import json
import math
from pathlib import Path


LANGUAGES = ("en", "ru", "mixed")


def by_id(rows, description):
    if not isinstance(rows, list):
        raise ValueError(f"Expected a list of {description}")
    indexed = {}
    for row in rows:
        key = row.get("id") if isinstance(row, dict) else None
        if not isinstance(key, str) or not key or key in indexed:
            raise ValueError(f"Missing or duplicate ID in {description}")
        indexed[key] = row
    return indexed


def seconds(value, description, maximum=math.inf):
    if type(value) not in (int, float) or not math.isfinite(value) or not 0 <= value <= maximum:
        raise ValueError(f"Invalid timestamp for {description}")
    return value


def read_replays(document, description):
    if not isinstance(document, dict) or document.get("schemaVersion") != 1:
        raise ValueError(f"Unsupported schema for {description}")
    return by_id(document.get("replays"), description)


def read_labels(replay, maximum_delay):
    duration = seconds(replay.get("durationSeconds"), "replay duration")
    reviewed = replay.get("negativeReviewComplete")
    if duration <= 0 or type(reviewed) is not bool or not isinstance(replay.get("ambiguous"), list):
        raise ValueError("Each reference needs a positive duration, review status and ambiguous list")

    questions = []
    speakers = set()
    for key, question in by_id(replay.get("questions"), "questions").items():
        end = seconds(question.get("endSeconds"), "question end", duration)
        speaker = question.get("speakerId")
        if not isinstance(speaker, str) or not speaker or end + maximum_delay > duration:
            raise ValueError("Questions require a speaker and a complete response window")
        speakers.add(speaker)
        questions.append((end, key))

    ambiguous = []
    for interval in replay["ambiguous"]:
        if not isinstance(interval, dict):
            raise ValueError("Expected an ambiguous interval")
        end = seconds(interval.get("endSeconds"), "ambiguous interval end", duration)
        start = seconds(interval.get("startSeconds"), "ambiguous interval start", end)
        if start == end:
            raise ValueError("Ambiguous intervals must have positive duration")
        ambiguous.append((start, min(duration, end + maximum_delay)))
    return duration, reviewed, sorted(questions), speakers, ambiguous


def match_replay(questions, events, ambiguous, maximum_delay):
    matches = []
    false_positives = 0
    ambiguous_events = 0
    next_question = 0
    for observed, event_id in events:
        while next_question < len(questions) and questions[next_question][0] + maximum_delay < observed:
            next_question += 1
        if next_question < len(questions) and questions[next_question][0] <= observed:
            end, question_id = questions[next_question]
            matches.append({"eventId": event_id, "questionId": question_id, "delaySeconds": observed - end})
            next_question += 1
        elif any(start <= observed <= end for start, end in ambiguous):
            ambiguous_events += 1
        else:
            false_positives += 1
    return matches, false_positives, ambiguous_events


def measure(references, observations):
    expected = read_replays(references, "reference replays")
    observed = read_replays(observations, "observed replays")
    maximum_delay = seconds(references.get("maxDelaySeconds"), "maximum matching delay")
    if maximum_delay <= 0 or not expected:
        raise ValueError("References require a positive matching delay and at least one replay")
    if observed.keys() - expected.keys():
        raise ValueError("Observed replay outside the frozen plan")

    per_replay = []
    speaker_ids = {language: set() for language in LANGUAGES}
    for replay_id, replay in expected.items():
        language = replay.get("language")
        if language not in LANGUAGES:
            raise ValueError("Expected language en, ru or mixed")
        duration, reviewed, questions, speakers, ambiguous = read_labels(replay, maximum_delay)
        speaker_ids[language].update(speakers)
        run = observed.get(replay_id)
        events = []
        if run is not None:
            if type(run.get("completed")) is not bool:
                raise ValueError("Each observation requires a replay completion flag")
            for key, event in by_id(run.get("automaticHelp"), "automatic help events").items():
                events.append((seconds(event.get("seconds"), "automatic help event", duration), key))
        matches, false_positives, ambiguous_events = match_replay(
            questions, sorted(events), ambiguous, maximum_delay
        )
        per_replay.append({
            "id": replay_id,
            "language": language,
            "completed": run is not None and run["completed"],
            "negativeReviewComplete": reviewed,
            "truePositives": len(matches),
            "falsePositives": false_positives,
            "falseNegatives": len(questions) - len(matches),
            "ambiguousEvents": ambiguous_events,
            "matches": matches,
        })

    by_language = {}
    for language in LANGUAGES:
        replays = [replay for replay in per_replay if replay["language"] == language]
        totals = {key: sum(row[key] for row in replays) for key in (
            "truePositives", "falsePositives", "falseNegatives", "ambiguousEvents"
        )}
        true_positives = totals["truePositives"]
        expected_questions = true_positives + totals["falseNegatives"]
        classified_events = true_positives + totals["falsePositives"]
        incomplete = sum(not row["completed"] for row in replays)
        unreviewed = sum(not row["negativeReviewComplete"] for row in replays)
        speakers = len(speaker_ids[language])
        eligible = incomplete == 0 and unreviewed == 0 and expected_questions >= 100 and speakers >= 10
        by_language[language] = {
            **totals,
            "speakers": speakers,
            "referenceQuestions": expected_questions,
            "plannedReplays": len(replays),
            "incompleteReplays": incomplete,
            "unreviewedReplays": unreviewed,
            "precision": true_positives / classified_events if classified_events else None,
            "recall": true_positives / expected_questions if expected_questions else None,
            "eligible": eligible,
            "passed": eligible and classified_events > 0
            and true_positives * 100 >= classified_events * 90
            and true_positives * 100 >= expected_questions * 85,
        }
    return {
        "schemaVersion": 1,
        "maxDelaySeconds": maximum_delay,
        "languages": by_language,
        "replays": per_replay,
        "passed": by_language["en"]["passed"] and by_language["ru"]["passed"],
    }


def read_observed_traces(references, trace_plan, directory):
    expected = read_replays(references, "reference replays")
    planned = read_replays(trace_plan, "trace plan")
    if planned.keys() - expected.keys():
        raise ValueError("Observed trace outside the frozen plan")

    observations = []
    receipts = []
    sessions = set()
    for replay_id, receipt in planned.items():
        trace_path = receipt.get("trace")
        finished = receipt.get("fixtureCompleted")
        if not isinstance(trace_path, str) or not trace_path or type(finished) is not bool:
            raise ValueError("Trace plan entries require a path and fixture completion")
        path = directory / trace_path
        trace_bytes = path.read_bytes()
        digest = hashlib.sha256(trace_bytes).hexdigest()
        if digest != receipt.get("sha256"):
            raise ValueError(f"Trace SHA-256 mismatch for replay {replay_id}")
        trace = json.loads(trace_bytes)
        if not isinstance(trace, dict) or trace.get("schemaVersion") != 1:
            raise ValueError("Unsupported automatic-help trace schema")
        session_id = trace.get("sessionId")
        if not isinstance(session_id, str) or not session_id or session_id in sessions:
            raise ValueError("Each trace must identify a distinct recorded session")
        sessions.add(session_id)

        duration = seconds(expected[replay_id].get("durationSeconds"), "replay duration")
        fixture_start = seconds(receipt.get("fixtureStartCaptureClockSeconds"), "fixture start")
        events = []
        complete = trace.get("traceComplete") is True
        if complete and finished:
            start, stop = trace.get("sessionStart"), trace.get("sessionStop")
            if not isinstance(start, dict) or not isinstance(stop, dict):
                raise ValueError("Complete traces require session boundaries")
            session_start = seconds(start.get("captureClockSeconds"), "session start")
            session_stop = seconds(stop.get("captureClockSeconds"), "session stop")
            if not session_start <= fixture_start <= fixture_start + duration <= session_stop:
                raise ValueError("The retained session does not cover the planned fixture")
            admissions = trace.get("automaticHelp")
            if not isinstance(admissions, list):
                raise ValueError("Complete traces require an automatic-help event list")
            for event in admissions:
                if not isinstance(event, dict):
                    raise ValueError("Invalid automatic-help admission")
                captured = seconds(event.get("captureClockSeconds"), "admission capture time")
                elapsed = seconds(captured - fixture_start, "admission within the fixture", duration)
                events.append({"id": event.get("generationId"), "seconds": elapsed})
        receipts.append({"id": replay_id, "sha256": digest, "sessionId": session_id})
        observations.append({
            "id": replay_id,
            "completed": finished and complete,
            "automaticHelp": events,
        })
    return {"schemaVersion": 1, "replays": observations}, receipts


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--references", type=Path, required=True)
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--observations", type=Path)
    source.add_argument("--trace-plan", type=Path)
    args = parser.parse_args()
    try:
        references = json.loads(args.references.read_text(encoding="utf-8"))
        if args.trace_plan is not None:
            observations, receipts = read_observed_traces(
                references,
                json.loads(args.trace_plan.read_text(encoding="utf-8")),
                args.trace_plan.resolve().parent,
            )
            report = measure(references, observations)
            report["traceReceipts"] = receipts
        else:
            report = measure(references, json.loads(args.observations.read_text(encoding="utf-8")))
    except (OSError, ValueError) as error:
        parser.error(str(error))
    print(json.dumps(report, ensure_ascii=False, indent=2))
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
