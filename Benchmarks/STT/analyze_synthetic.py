#!/usr/bin/env python3
"""Score the system-voice regression separately from human speech and provider ranking."""
import argparse
import json
import re
from pathlib import Path

from analyze import edit_distance, words
from local_results import new_run

TERMS = [
    "Kotlin", "StateFlow", "SharedFlow", "Compose", "Gradle", "CoroutineScope", "MutableStateFlow",
    "REST", "API", "JSON", "SwiftUI", "ScreenCaptureKit", "AVFoundation", "URLSession", "Keychain", "macOS",
]


def count(text, term):
    return len(re.findall(r"(?<![A-Za-z0-9_])" + re.escape(term) + r"(?![A-Za-z0-9_])", text))


def summarize(path):
    with path.open(encoding="utf-8") as stream:
        rows = [json.loads(line) for line in stream]
    finals = [row for row in rows if row["event"] == "final"]
    reference = " ".join(row["reference"] for row in finals)
    hypothesis = " ".join(row["text"] for row in finals)
    reference_words = words(reference)
    if not reference_words:
        raise ValueError(f"No scored final transcript in {path.name}")
    expected = sum(count(reference, term) for term in TERMS)
    predicted = sum(count(hypothesis, term) for term in TERMS)
    correct = sum(min(count(reference, term), count(hypothesis, term)) for term in TERMS)
    return {
        "engine": rows[0]["engine"], "syntheticOnly": True, "excludedFromSelection": True,
        "voice": "macOS Samantha en_US", "audioSeconds": sum(row["duration"] for row in finals),
        "fixtures": len(finals), "referenceWords": len(reference_words),
        "WER": edit_distance(reference_words, words(hypothesis)) / len(reference_words),
        "caseSensitiveIdentifierRecall": correct / expected if expected else None,
        "caseSensitiveIdentifierPrecision": correct / predicted if predicted else None,
        "identifierReferenceOccurrences": expected, "identifiers": TERMS,
        "negationCorrectionContainsNot": any(
            "not" in words(row["text"]) for row in finals if row["fixture"] == "negation-correction"
        ),
        "perFixture": [
            {"id": row["fixture"], "reference": row["reference"], "hypothesis": row["text"]}
            for row in finals
        ],
        "limitations": (
            "System voices cannot establish human framework-name accuracy. Separate domain tests "
            "cover late ASR revisions and automatic generation after spoken corrections."
        ),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--directory", type=Path, help="Private input and output directory from prepare_synthetic.py")
    args = parser.parse_args()
    source = args.directory or Path(__file__).resolve().parent / "results"
    results = [summarize(source / f"{engine}-synthetic-regression.jsonl")
               for engine in ("fluid-tdt", "whisper-cpp")]
    destination = (args.directory or new_run("synthetic")) / "synthetic-regression-summary.json"
    with destination.open("x", encoding="utf-8") as stream:
        print(json.dumps(results, indent=2), file=stream)
    for row in results:
        print({key: value for key, value in row.items() if key not in {"identifiers", "perFixture", "limitations"}})
    print(destination)


if __name__ == "__main__":
    main()
