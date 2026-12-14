#!/usr/bin/env python3
"""Reference-word-aligned paced latency; no inference-dispatch clock substitution.

Exact matching blocks of at least two normalized words anchor partials to AMI's
manual word timings. Coverage is reported because ASR mistakes and ambiguous
single words cannot establish a reliable represented-speech timestamp.
"""
import argparse
import difflib
import json
import math
from collections import defaultdict
from pathlib import Path

from analyze import percentile, words
from replay_evidence import require
from text_metrics import AMI_WORD_PROFILE, WORD_NORMALIZATIONS

INPUT_FRAMES_PER_SECOND = 50
INPUT_SAMPLES_PER_FRAME = 320
MIN_PACED_INPUT_SPACING_SECONDS = .010
MAX_PACED_INPUT_LATENESS_SECONDS = .040
CLOCK_ROUNDING_TOLERANCE_SECONDS = 1e-8

def aligned_matches(reference, hypothesis, minimum_block=2):
    matcher = difflib.SequenceMatcher(a=reference, b=hypothesis, autojunk=False)
    return {i for block in matcher.get_matching_blocks() if block.size >= minimum_block
            for i in range(block.a, block.a + block.size)}

def planned_replays(manifest, fixtures, groups):
    if not isinstance(manifest, list) or not manifest:
        raise ValueError("Expected a nonempty list of planned replays")
    replays = []
    for item in manifest:
        require(isinstance(item, dict), "Each planned replay must specify a source and fixture")
        source, fixture = item.get('source'), item.get('fixture')
        if source not in ('localUser', 'systemAudio') or not isinstance(fixture, str) or fixture not in fixtures:
            raise ValueError(f"Unknown planned source or fixture: {source!r}, {fixture!r}")
        replays.append((source, fixture))
    if len(set(replays)) != len(replays):
        raise ValueError("Duplicate planned source and fixture")
    if unexpected := set(groups).difference(replays):
        raise ValueError(f"Unexpected partial sources or fixtures: {sorted(unexpected)}")
    return replays


def has_paced_replay_clock(rows):
    markers = [row for row in rows
               if row["event"] == "clock" and row.get("origin") == "before_paced_input"]
    if markers and (len(markers) != 1 or any(
        markers[0].get(key) != value
        for key, value in {"clock": "monotonic", "unit": "seconds", "sampleRate": 16000}.items()
    )):
        raise ValueError("Invalid paced replay clock marker")
    return bool(markers)


def observed_input_clocks(rows, *, enforce_pace=False):
    clocks = defaultdict(dict)
    for row in rows:
        if row["event"] != "input":
            continue
        group = row.get("source"), row.get("fixture")
        frame = row.get("frameIndex")
        elapsed = row.get("wallElapsed")
        if (group[0] not in ("localUser", "systemAudio") or not isinstance(group[1], str)
                or type(frame) is not int or frame < 1
                or row.get("endSample") != frame * INPUT_SAMPLES_PER_FRAME
                or row.get("fixtureEnd") != frame / INPUT_FRAMES_PER_SECOND
                or type(elapsed) not in (int, float) or not math.isfinite(elapsed) or elapsed < 0):
            raise ValueError(f"Invalid observed input clock row for {group!r}")
        clock = clocks[group]
        if enforce_pace:
            lateness = elapsed - frame / INPUT_FRAMES_PER_SECOND
            if not (-CLOCK_ROUNDING_TOLERANCE_SECONDS <= lateness
                    <= MAX_PACED_INPUT_LATENESS_SECONDS + CLOCK_ROUNDING_TOLERANCE_SECONDS):
                raise ValueError(f"Paced input exceeds its absolute cadence at {group!r} frame {frame}: {lateness:.6f} s")
            if frame != len(clock) + 1:
                raise ValueError(f"Paced input skipped an input frame at {group!r} frame {frame}")
        if clock:
            previous_frame = next(reversed(clock))
            if frame <= previous_frame or elapsed <= clock[previous_frame]:
                raise ValueError(f"Non-monotonic observed input clock for {group!r}")
            spacing = elapsed - clock[previous_frame]
            if enforce_pace and spacing < MIN_PACED_INPUT_SPACING_SECONDS - CLOCK_ROUNDING_TOLERANCE_SECONDS:
                raise ValueError(f"Paced input contains a catch-up burst at {group!r} frame {frame}")
        clock[frame] = elapsed
    return clocks


def measure(rows, corpus, *, word_profile=AMI_WORD_PROFILE, expected_replays=None, require_input_clock=False,
            minimum_block=2, observe_first_match=None):
    fixtures = {r['id']: r for r in corpus}
    strict = expected_replays is not None
    paced = has_paced_replay_clock(rows)
    if paced and not require_input_clock:
        raise ValueError("Paced benchmark requires --require-input-clock")
    if require_input_clock and not strict:
        raise ValueError("Observed input clock requires an explicit replay plan")
    clocks = observed_input_clocks(rows, enforce_pace=paced) if require_input_clock else {}
    groups = defaultdict(list)
    for row in rows:
        if row['event'] == 'partial':
            if strict and 'source' not in row:
                raise ValueError("A planned replay partial must identify its source")
            if require_input_clock and (
                not isinstance(row.get('fixture'), str)
                or any(
                    type(row.get(field)) not in (int, float) or not math.isfinite(row[field]) or row[field] < 0
                    for field in ('wallElapsed', 'fixtureEnd', 'sourceEnd')
                )
            ):
                raise ValueError("Observed backend partial has no valid clock or fixture")
            groups[(row.get('source', 'systemAudio'), row['fixture'])].append(row)
    if strict and len(fixtures) != len(corpus):
        raise ValueError("Duplicate corpus fixture IDs")
    replays = planned_replays(expected_replays, fixtures, set(groups) | set(clocks)) if strict else groups
    first_latencies, stable_latencies = [], []
    eligible_count = 0
    negative_samples = 0
    missing_input_words = 0
    missing_hypothesis_clocks = 0
    per_fixture = []
    for source, identity in replays:
        fixture = fixtures[identity]
        expanded = [(token, word['end'] - fixture['sourceStart'])
                    for word in fixture['words']
                    for token in words(word['text'], word_profile=word_profile)]
        partials = groups.get((source, identity), [])
        partials.sort(key=lambda r: r['wallElapsed' if require_input_clock else 'fixtureEnd'])
        end_of_last_partial = partials[-1]['fixtureEnd'] if partials else 0
        if strict:
            duration = fixture['duration']
            if not math.isfinite(duration) or duration <= 0:
                raise ValueError(f"Invalid duration for fixture {identity!r}")
            # Reference word ends beyond the fixture window are unavailable.
            eligible = [(i, token, end) for i, (token, end) in enumerate(expanded)
                        if 0 < end <= duration]
        else:
            eligible = [(i, token, end) for i, (token, end) in enumerate(expanded)
                        if end <= end_of_last_partial]
        observed_word_ends = {}
        if require_input_clock:
            clock = clocks.get((source, identity), {})
            if clock and max(clock) / INPUT_FRAMES_PER_SECOND > duration:
                raise ValueError(f"Observed input extends beyond fixture {identity!r}")
            for index, _, end in eligible:
                frame = max(1, math.ceil(end * INPUT_FRAMES_PER_SECOND - 1e-8))
                if frame in clock:
                    observed_word_ends[index] = clock[frame]
            missing_input_words += len(eligible) - len(observed_word_ends)
        first, stable = {}, {}
        audio_offset = partials[0]['sourceEnd'] - partials[0]['fixtureEnd'] if partials else 0
        eligible_count += len(eligible)
        empty_partials = 0
        for row in partials:
            hypothesis = words(row['text'], word_profile=word_profile)
            empty_partials += not hypothesis
            if require_input_clock:
                audio_frame = row['fixtureEnd'] * INPUT_FRAMES_PER_SECOND
                frame = round(audio_frame)
                if frame < 1 or abs(audio_frame - frame) > 1e-8 or row['fixtureEnd'] > duration:
                    raise ValueError(f"Observed backend partial has an invalid input boundary in {identity!r}")
                if frame not in clock:
                    missing_hypothesis_clocks += 1
                    continue
                if clock[frame] > row['wallElapsed']:
                    raise ValueError(f"Observed backend partial precedes its audio frame in {identity!r}")
            available = [(i, token, end) for i, token, end in eligible if end <= row['fixtureEnd']]
            matches = aligned_matches([token for _, token, _ in available], hypothesis, minimum_block)
            indices = {available[i][0] for i in matches}
            for index, token, end in available:
                if index in indices:
                    if require_input_clock and index not in observed_word_ends:
                        continue
                    audio_time = observed_word_ends.get(index, audio_offset + end)
                    latency = row['wallElapsed'] - audio_time
                    if latency < -0.001:
                        negative_samples += 1
                        continue
                    if index not in first:
                        first[index] = latency
                        if observe_first_match is not None:
                            observe_first_match(source, identity, index, end, audio_time, row)
                    stable.setdefault(index, latency)
                else:
                    stable.pop(index, None)
        first_latencies.extend(first.values())
        stable_latencies.extend(stable.values())
        fixture_report = {'source': source, 'fixture': identity, 'referenceWords': len(eligible),
                          'firstMatchedWords': len(first), 'finalStableMatchedWords': len(stable)}
        if strict:
            fixture_report.update(
                partials=len(partials), emptyPartials=empty_partials,
                referenceWordsAfterLastPartial=sum(end > end_of_last_partial for _, _, end in eligible),
            )
        if require_input_clock:
            fixture_report.update(
                observedInputFrames=len(clock),
                missingInputClockReferenceWords=len(eligible) - len(observed_word_ends),
                firstCorrectWordLatencyP95Seconds=percentile(list(first.values()), .95),
            )
        per_fixture.append(fixture_report)
    result = {
        'method': f'AMI manual word-end timestamps; exact normalized matching blocks >={minimum_block} words within available audio; paced monotonic emission clock. Includes cadence and processing. Repeated words may align ambiguously.',
        'referenceWords': eligible_count, 'matchedWords': len(first_latencies),
        'coverage': len(first_latencies) / eligible_count if eligible_count else None,
        'firstCorrectWordLatencyP50Seconds': percentile(first_latencies, .5),
        'firstCorrectWordLatencyP95Seconds': percentile(first_latencies, .95),
        'stableCorrectWordLatencyP50Seconds': percentile(stable_latencies, .5),
        'stableCorrectWordLatencyP95Seconds': percentile(stable_latencies, .95),
        'negativeSamplesRejected': negative_samples,
        'notMeasured': 'Remote utterance-end to application final event. Fixed 15-second window flushes do not test the application VAD finalization policy.',
        'perFixture': per_fixture,
    }
    if strict or word_profile != AMI_WORD_PROFILE:
        result['method'] = (
            f'Reference word-end timestamps and exact normalized matching blocks >={minimum_block} words '
            'within available audio. Uses the recorded paced emission clock. Repeated words '
            'may align ambiguously.'
        )
        result['wordProfile'] = word_profile
        result['normalization'] = WORD_NORMALIZATIONS[word_profile]
    if strict:
        result.update(
            plannedReplays=len(per_fixture),
            replaysWithoutPartials=sum(item['partials'] == 0 for item in per_fixture),
            replaysWithoutMatchedWords=sum(item['firstMatchedWords'] == 0 for item in per_fixture),
            emptyPartials=sum(item['emptyPartials'] for item in per_fixture),
            referenceWordsAfterLastPartial=sum(item['referenceWordsAfterLastPartial'] for item in per_fixture),
        )
    if require_input_clock:
        result.update(
            method=(
                "Reference word-end timestamps aligned to exact matching blocks of at least two words. "
                "Latency uses the observed arrival of each word-ending 20 ms input frame and "
                "observed backend hypothesis publication on the same monotonic clock."
            ),
            observedInputFrames=sum(len(clock) for clock in clocks.values()),
            missingInputClockReferenceWords=missing_input_words,
            partialsWithoutObservedInputClock=missing_hypothesis_clocks,
            notMeasured="Application state publication and compositor visibility. Use the endpoint scorer for window final timing.",
        )
    return result

def main():
    p = argparse.ArgumentParser()
    p.add_argument('samples', type=Path)
    p.add_argument('corpus', type=Path)
    p.add_argument('--word-profile', choices=WORD_NORMALIZATIONS, default=AMI_WORD_PROFILE)
    p.add_argument('--expected-replays', type=Path,
                   help='JSON list of planned source/fixture pairs. Count the full fixture even without partials.')
    p.add_argument('--require-input-clock', action='store_true',
                   help='Require observed input frames for latency samples and report missing clocks')
    p.add_argument('--output', type=Path)
    args = p.parse_args()
    try:
        result = measure(
            [json.loads(line) for line in args.samples.read_text(encoding='utf-8').splitlines() if line.strip()],
            json.loads(args.corpus.read_text(encoding='utf-8')),
            word_profile=args.word_profile,
            expected_replays=json.loads(args.expected_replays.read_text(encoding='utf-8'))
            if args.expected_replays else None,
            require_input_clock=args.require_input_clock,
        )
    except ValueError as error:
        p.error(str(error))
    text = json.dumps(result, indent=2) + '\n'
    if args.output: args.output.write_text(text, encoding='utf-8')
    else: print(text, end='')

if __name__ == '__main__': main()
