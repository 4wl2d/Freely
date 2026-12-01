# Freely 1.0 speech acceptance corpus

The English question cohort contains 133 annotated positive examples from 11 speakers across three AMI scenario meetings. Participants speak spontaneously while playing assigned meeting roles. The cohort uses different meetings and speakers from the frozen EN2001a WER regression. [AMI overview](https://groups.inf.ed.ac.uk/ami/corpus/)

| Meeting | Recording site | Questions | Question speakers |
| --- | --- | ---: | ---: |
| ES2004d | Edinburgh | 51 | 4 |
| IS1009d | Idiap | 37 | 3 |
| TS3003d | TNO | 45 | 4 |

The selector uses AMI's manually assigned elicitation dialogue acts and retains a span when its transcript ends in a question mark and contains at least three timed words. It derives speaker identities from AMI's corpus-wide identifiers. Selection uses the source annotations alone. The selected questions cover explicit elicitation in these scenarios. Short questions, indirect requests and ambiguous cases need additional labels before measuring automatic-help precision and recall on continuous audio. [AMI dialogue-act guidelines](https://groups.inf.ed.ac.uk/ami/corpus/Guidelines/dialogue_acts_manual_1.0.pdf) · [AMI recording metadata](https://groups.inf.ed.ac.uk/ami/corpus/signals.shtml)

## Rebuild the English references

Place the annotation ZIP and three WAV files named in [the pinned manifest](release-ami-manifest.json) in a local data directory. Either annotation archive in the manifest can be used. The manifest pins the input sizes and digests and the digest of the generated reference. Keep the downloaded audio and the generated text in a local cache or outside the checkout. AMI corpus and annotations are attributed to the AMI Consortium, University of Edinburgh and partner institutions under CC BY 4.0. [Publisher downloads and license](https://groups.inf.ed.ac.uk/ami/download/) · [FluidInference mirror](https://huggingface.co/datasets/FluidInference/ami-corpus-mirror)

```sh
kb run script-benchmarks-stt-run -- release-ami --data-dir /absolute/path/to/ami-inputs --output /absolute/path/to/ami-en-questions.json
```

Use the generated timestamps with the named 16 kHz headset mixes. Record clean and noisy evaluation windows separately and identify the native timestamp and paint sources when reporting latency. The fixture verifies the provenance and timing bounds of positive references. Release scoring also requires explicit negative and ambiguous labels, the Russian and mixed-conversation cohorts, and runs on the release candidates.

## Corpus coverage

| Track | Available reference | Required evidence |
| --- | --- | --- |
| EN2001a regression | The [original AMI manifest](corpus-manifest.json) pins one English meeting and the 300-second held-out split. | Keep the original AMI word profile and WER ≤24% gate. |
| English questions | 133 positive questions from 11 speakers with pinned recording and annotation hashes. | Add negative and ambiguous utterances from the continuous recordings, including short questions and indirect requests. |
| Russian questions | A human-annotated corpus with suitable distribution terms is still required. | Freeze at least 100 positive questions from at least 10 distinct speakers and label negative and ambiguous utterances. |
| Mixed conversations | A human-annotated conversational corpus with both languages is still required. | Freeze a separate mixed track with word timings and speaker IDs. Record language coverage within the track. |

Freeze recording and annotation digests, license and attribution, speaker and conversation IDs, and clean or noisy playback conditions before tuning. The single-voice synthetic fixture tests behavior on fixed input. Count distinct speakers using the human-annotated cohorts. Classify automatic assistance from actual start events by matching each event to at most one question in a fixed time window. Report true positives, false positives, false negatives and ambiguous cases separately by language. The release targets are at least 90% precision and 85% recall for English and Russian. Recognition of the last two question words is a transcript metric.

## Score new cohorts

Use the `unicode` word profile for WER on Russian and mixed input. It preserves Cyrillic and normalized Unicode spellings, including the distinction between е and ё. For the recommended engine, the new corpus targets are WER ≤20% on clean speech and ≤30% on noisy meetings.

```sh
kb run script-benchmarks-stt-analyze -- /absolute/path/to/samples.jsonl --word-profile unicode
kb run script-benchmarks-stt-aligned-latency -- /absolute/path/to/samples.jsonl /absolute/path/to/timed-fixtures.json --word-profile unicode --expected-replays /absolute/path/to/replay-plan.json
```

The replay plan is a JSON list of source and fixture pairs, for example `[{"source":"systemAudio","fixture":"meeting-01"}]`. Each referenced fixture supplies a fixed `duration`, `sourceStart`, and timed `words`. With the plan, words whose reference end falls inside a planned window stay in the coverage denominator when partials stop early or never appear. The report records matched and reference word counts, missing replays and empty partials. The historical AMI calculation retains its original defaults when no replay plan is supplied.

The aligned scorer computes latency from the recorded emission clock. For first-visible-word acceptance, feed observations captured when the partial is drawn and document that capture point separately from the backend event. The pinned AMI question JSON supplies question-level timing. Word-level latency uses individually timed reference words. Final text and answer paint require their own recorded events.
