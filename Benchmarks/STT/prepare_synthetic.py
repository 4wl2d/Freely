#!/usr/bin/env python3
"""Generate noise controls and supplemental system-voice samples for one local run."""
import argparse
import hashlib
import json
import platform
import subprocess

from local_results import new_run

SEED = 20260907
RATE = 16_000
NOISE = [
    ("digital-silence", 0), ("quiet-white", .0003), ("moderate-noise-step", .00075),
    ("room-noise-step", .002), ("louder-room-noise-step", .01),
]
TEXTS = [
    ('kotlin-flow','In Kotlin, how should StateFlow differ from SharedFlow when a Jetpack Compose screen resumes after cancellation?'),
    ('build-and-api','Can Gradle run a test for CoroutineScope, MutableStateFlow, and a REST API that streams JSON with server sent events?'),
    ('macos-frameworks','Should SwiftUI use an actor to own ScreenCaptureKit, AVFoundation, URLSession, and Keychain state on macOS?'),
    ('negation-correction','Should we cancel the old coroutine before saving? I meant, should we not cancel it until the save has completed?'),
    ('followup','How should the repository cache that response? What changes if the screen is paused? And should it keep the previous value?'),
]


def write_json(path, data):
    with path.open("x", encoding="utf-8") as stream:
        print(json.dumps(data, indent=2), file=stream)


def record(fixtures, path, split, reference, **extra):
    with path.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    size = path.stat().st_size
    if not size or size % 4:
        raise ValueError(f"Invalid float32 audio for {path.name}")
    fixtures.append({
        "id": path.stem, "file": path.name, "duration": size / (RATE * 4),
        "sourceStart": sum(row["duration"] for row in fixtures),
        "split": split, "reference": reference, "words": [], "questions": [],
        **extra, "sha256": digest,
    })


def write_corpus(output, fixtures):
    write_json(output / "corpus.json", fixtures)
    with (output / "corpus.tsv").open("x", encoding="utf-8") as stream:
        for row in fixtures:
            print(row["id"], (output / row["file"]).resolve(), row["duration"], row["split"],
                  row["reference"], file=stream, sep="\t")
    for name in ("questions.tsv", "words.tsv"):
        (output / name).touch(exist_ok=False)


def noise_controls(directory):
    # The ordinary scorer test suite has no third-party Python dependencies.
    import numpy as np

    output = directory / "noise-corpus-v1"
    output.mkdir()
    rng = np.random.default_rng(SEED)
    fixtures = []
    for label, rms in NOISE:
        samples = rng.normal(0, rms, 30 * RATE).astype("<f4")
        samples[:2 * RATE] = 0
        path = output / f"{label}.f32"
        samples.tofile(path)
        record(fixtures, path, "synthetic-control", "", rmsAfterTwoSeconds=rms)
    write_corpus(output, fixtures)
    write_json(directory / "noise-fixture-manifest.json", {
        "version": 1, "seed": SEED, "sampleFormat": "monoFloat32littleEndian16000Hz",
        "purpose": "Synthetic VAD and noise controls. Exclude these from human accuracy results.",
        "fixtures": fixtures,
    })
    return fixtures


def speech_samples(directory, noise):
    output = directory / "synthetic-speech-v1"
    output.mkdir()
    spoken = []
    for label, text in TEXTS:
        aiff = output / f"{label}.aiff"
        pcm = output / f"{label}.f32"
        subprocess.run(["/usr/bin/say", "-v", "Samantha", "-r", "160", "-o", aiff, text], check=True)
        subprocess.run(["ffmpeg", "-v", "error", "-n", "-i", aiff, "-ac", "1", "-ar", str(RATE),
                        "-f", "f32le", pcm], check=True)
        record(spoken, pcm, "synthetic-regression", text)
    write_corpus(output, spoken)
    write_json(directory / "synthetic-fixture-manifest.json", {
        "version": 1,
        "purpose": "Supplemental regression only. Exclude it from natural-corpus ranking and human accuracy claims.",
        "voice": "Installed macOS Samantha en_US",
        "synthesis": "/usr/bin/say -v Samantha -r160, ffmpeg 16 kHz mono float32",
        "machineOS": f"macOS{platform.mac_ver()[0]}",
        "provenance": "Project-authored text and seeded controls. Keep generated audio and Apple voice assets local.",
        "noiseSeed": SEED, "noise": noise, "speech": spoken,
        "limitations": "Spoken corrections cannot guarantee a late ASR revision. Test follow-ups and generation ownership separately.",
    })


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--noise-only", action="store_true")
    args = parser.parse_args()
    output = new_run("synthetic")
    # run.sh reads this path to keep the inputs, decoder logs and summary together.
    print(output, flush=True)
    noise = noise_controls(output)
    if not args.noise_only:
        speech_samples(output, noise)


if __name__ == "__main__":
    main()
