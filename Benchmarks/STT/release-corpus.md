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
kb run project-script -- script-benchmarks-stt-prepare-release-ami \
  --data-dir /absolute/path/to/ami-inputs \
  --output /absolute/path/to/ami-en-questions.json \
  --review-output /absolute/path/to/ami-en-review.json
```

Use the generated timestamps with the named 16 kHz headset mixes. Record clean and noisy evaluation windows separately and identify the native timestamp and paint sources when reporting latency. The fixture verifies the provenance and timing bounds of positive references. Release scoring also requires explicit negative and ambiguous labels, the conversational Russian and mixed cohorts, and runs on the release candidates.

The optional review index binds both the audio and annotation hashes and contains no transcript text. Its 3,050 manual dialogue-act spans include 1,449 candidates for negative examples, such as backchannels and statements, and 431 candidates for ambiguous examples, such as fragments and acts marked Other. It also indexes 126 additional question-mark or elicitation spans for review, including short questions and requests without a question mark. Timed spans cover 75.58%–79.99% of each recording and 148 spans lack complete timing.

`listeningWindows` gives 115 contiguous windows covering all 6,784.991 seconds, including the shorter final window for each meeting. `uncoveredAudio` identifies 758 gaps totalling 1,483.811 seconds outside the union of timed acts from all channels. Listen to these gaps too. `questionAdjacencies` lists 122 publisher adjacency links from 82 pinned questions to timed dialogue acts on another speaker channel. The links provide context for review. The archive does not report addressees for these three meetings.

The private overlap index identifies 59 questions from 10 speakers with simultaneous word intervals on another channel. For 37 questions from nine speakers at least half a second of the question words overlaps. Merging 10 seconds of context on either side yields 45 non-overlapping listening windows and 3,278 complete timed word references across all channels. Review the 73 word intervals that cross window boundaries and determine the actual acoustic conditions and automatic-help eligibility by listening. The private, transcript-free index has SHA-256 `8d1300056808f70a25853cae93b4852e4e31deee28fa790bf936cb33eba623ca`.

Review the full audio without consulting candidate outputs. Establish whose questions warrant help in each replay. Confirm positive questions, record clear negatives and mark intervals with uncertain intent or addressees as ambiguous. Record the observed acoustic condition for each reviewed window. Act decisions, acoustic conditions and review completion start unset or false. Transfer the reviewed labels into the automatic-help replay plan and mark the negative review complete only after checking continuous coverage.

## Corpus coverage

| Track | Available reference | Required evidence |
| --- | --- | --- |
| EN2001a regression | The [original AMI manifest](corpus-manifest.json) pins one English meeting and the 300-second held-out split. | Keep the original AMI word profile and WER ≤24% gate. |
| English questions | 133 positive questions from 11 speakers and a timestamped review index with pinned recording and annotation hashes. | Verify short questions, indirect requests, negatives and ambiguous intervals through continuous review. |
| Russian read questions | 539 verified Common Voice test recordings and question prompts from 437 pseudonymous contributor codes. The manifest pins the audio, metadata and reference digests. | Replay for scripted Russian WER and record the observed acoustic conditions. |
| Russian conversations | WikiVoices provides a pool of freely licensed oral-history interviews. DataHive offers natural telephone speech, and RINCO provides timed question diagnostics. | Freeze at least 100 positive questions from at least 10 distinct speakers and label negative and ambiguous utterances. |
| Mixed conversations | WikiVoices provides a documented Russian–English switch in a continuous interview. RUEG supplies examples in elicited Russian narratives. CS-YODAS supplies a noncommercial collection of mined mixed-language samples. | Freeze a separate, appropriately licensed conversational track with question labels, word timings, and speaker IDs. Record language coverage within the track. |

Freeze recording and annotation digests, license and attribution, speaker and conversation IDs, and clean or noisy playback conditions before tuning. The single-voice synthetic fixture tests behavior on fixed input. Count distinct speakers using the human-annotated cohorts. Classify automatic assistance from actual start events by matching each event to at most one question in a fixed time window. Report true positives, false positives, false negatives and ambiguous cases separately by language. The release targets are at least 90% precision and 85% recall for English and Russian. Recognition of the last two question words is a transcript metric.

## Rebuild the Russian scripted cohort

Use the Russian test TSV and test audio TAR from the same pinned public mirror revision. The manifest records the archive and TSV hashes and the digest of the generated reference. The selector uses prompts ending in a question mark, sorts by clip filename, and maps publisher contributor codes to indices local to this cohort. Common Voice distributes its language datasets under CC0. Version 21.0 was released on March 14, 2025. [Pinned metadata and audio](release-russian-scripted-manifest.json) · [Mozilla license and access](https://common-voice.github.io/common-voice-docs/en/datasets/) · [Mozilla release history and TSV fields](https://github.com/common-voice/cv-dataset/blob/main/datasets/scripted-speech/README.md#release-summary)

```sh
kb run project-script -- script-benchmarks-stt-prepare-release-russian-scripted \
  --metadata /absolute/path/to/test.tsv \
  --output /absolute/path/to/ru-scripted-questions.json \
  --audio-archive /absolute/path/to/ru_test_0.tar \
  --clips-dir /absolute/path/to/new-clips-directory
```

The extractor verifies the 406,405,120-byte TAR and requires exactly one nonempty original MP3 for each of the 539 selected IDs. The output includes `clip-sha256.json` with individual byte counts and hashes. The two audio arguments are optional when rebuilding only the reference. These are community-validated readings of written prompts. Review acoustic conditions and time alignments separately before reporting an accuracy result. Keep the audio and generated files outside the checkout.

## Conversational and timed source checks

- **RINCO 0.1, CC BY 4.0.** A metadata-only census of all 101 `1-Questions` EAF files found 306 `Text` annotations. Of those, 253 end in a question mark and have increasing, nonnegative millisecond bounds. Each of the 101 EAFs has a same-stem WAV in the archive directory. In the performed studio dialogues, `ID` identifies the utterance and `Voice` gives a male or female category. The author guide describes a separate speaker code in the narration scheme. The released question annotations therefore cannot establish a distinct speaker count. The taxonomy marks rhetorical, quoted and examination questions for separate review. [Author archive and license](https://zenodo.org/records/8119302) · [Recording method](https://zenodo.org/records/8119370) · [Annotation guide](https://zenodo.org/records/8119302/files/help-markup-ru.pdf) · [Question taxonomy](https://zenodo.org/records/8119302/files/rubrikator-2011.pdf)
- **DataHive Russian Conversations, CC BY 4.0.** The publisher reports 20 unscripted calls and 17 distinct speakers, with a channel per interlocutor. The public sample still needs per-speaker attribution, timed orthographic transcripts, and human assistance labels. [Publisher dataset card](https://huggingface.co/datasets/datahiveai/russian-conversations-sample)
- **RUEG 1.0, CC0.** The Russian transcription manual shows timed English-origin insertions from bilingual speakers in elicited accident narratives. The study protocol and corpus preserve narrative and language information. A mixed meeting track still requires suitable conversational audio and human question labels. [Author deposit and license](https://zenodo.org/records/11234583) · [Russian transcription manual](https://korpling.german.hu-berlin.de/rueg-docs/latest/transcription/russian/README.html#10-spelling-for-russified-lexicals)
- **CS-YODAS, CC BY-NC 4.0.** The pinned Russian metadata contains 1,081 records, including 1,001 tagged with exactly Russian and English in either order. The language-selection pipeline provides candidate mixed excerpts. Product use requires compatible rights, stable speaker identification, and human transcript, timing, and question labels. [Pinned source metadata](https://huggingface.co/datasets/byan/cs-yodas/resolve/e51028041b403f63c99ac91a4af040e72d0cad0e/rus.jsonl) · [Dataset card](https://huggingface.co/datasets/byan/cs-yodas) · [Author methodology](https://aclanthology.org/2026.lrec-1.456/)

### Pinned sources for conversational annotation

The [candidate manifest](conversational-source-candidates.json) pins 12 Russian interviews from the MSU Library and Oral History Foundation with distinct interviewer labels and 12 different archive IDs. Each selected recording carries CC0. The Commons media metadata returned 111 unique files in the source category, 110 under CC0 and one under CC BY-SA 4.0. The manifest records the exact file-page revisions, byte sizes, and Commons-reported SHA-1 values. To inspect a pinned file page, append its `commonsPageRevision` to `https://commons.wikimedia.org/w/index.php?oldid=`. [Media collection](https://commons.wikimedia.org/wiki/Category:Oral_History_(videos)) · [Media metadata API](https://www.mediawiki.org/wiki/API:Imageinfo)

The publisher PDFs for these 12 Russian interviews produced 467 interviewer turns containing a question mark, across 12 deduplicated publisher interviewer IDs. The private index stores page and line locators bound to PDF digests and the pinned recordings. Its starter queue takes the first ten turns per interviewer in PDF order. Use the continuous audio to time-align the candidates and label the surrounding negatives and ambiguous intervals. The release count uses those reviewed timings and labels. [Candidate counts and source digests](../results/wikivoices-russian-question-candidates-9da8336.json)

The first 20 minutes of archive recording 1465 produced 100 offline draft windows per Whisper profile. The strict matcher located three of the first ten PDF candidates with small and five with large-v3-turbo, including the same first three bounds. Context from neighboring speaker turns yielded ten provisional listening clips totaling 210 seconds. Eight have direct adjacent-word witnesses, and two use context. The private index and clips are listening cues for timestamping, checking speaker turns and labelling eligibility. [Audio and review-window receipt](../results/wikivoices-1465-russian-draft-windows.json)

Archive recording 1599 supplies a second interviewer. The same offline small-profile replay produced 100 draft windows in its first 20 minutes. Context-assisted review located ten provisional listening clips totaling 210 seconds, with five direct adjacent-word witnesses and five context cues. [Second recording and review-window receipt](../results/wikivoices-1599-russian-draft-windows.json)

The first 20 minutes of archive recording 1748 give a third interviewer and 100 nonempty offline Whisper Small windows. The ten frozen locators have machine-generated listening ranges covering 195 seconds. Eight have direct adjacent-word witnesses. Two use surrounding context. One locator contains two question marks and needs both possible boundaries checked during review. [Third recording and review-window receipt](../results/wikivoices-1748-russian-draft-windows.json)

Archive recording 1779 adds a fourth interviewer. The same 20-minute replay produced 100 nonempty draft windows. Nine of the ten frozen locators have machine-generated listening ranges covering 183 seconds. Seven have direct adjacent-word witnesses and two use context. The opening question remains unlocalized because the draft only locates the following guest response. [Fourth recording and review-window receipt](../results/wikivoices-1779-russian-draft-windows.json)

Archive recordings 1453 and 1669 add two interviewers and 18 listening ranges, with eight ranges from 1453 and ten from 1669. Each verified 20-minute clip produced 100 nonempty offline Whisper Small windows. [Fifth and sixth recording receipts](../results/wikivoices-1453-1669-russian-draft-windows.json)

Archive recordings 1819 and 1565 add listening cues for 17 locators. Each verified 20-minute clip produced 100 nonempty offline Whisper Small windows. Two locators in recording 1565 share a listening interval. [Seventh and eighth recording receipts](../results/wikivoices-1819-1565-russian-draft-windows.json)

Archive recordings 1677 and 1852 add listening cues for another nine locators. One cue in 1852 reaches the end of the frozen 1,200-second prefix and locates only the onset. Both verified inputs produced 100 nonempty offline Whisper Small windows each. [Ninth and tenth recording receipts](../results/wikivoices-1677-1852-russian-draft-windows.json)

The final two recordings, 1621 and 1629, add eight and three machine listening cues respectively. Both full media files matched the publisher SHA-1. Each 20-minute prefix produced 100 nonempty offline Whisper Small windows without errors. [Final recording and cumulative receipt](../results/wikivoices-1621-1629-russian-draft-windows.json)

The frozen private working cohort contains 120 distinct publisher question locators from 12 interviewers, with ten per interviewer in document order. The cohort was selected from PDF and publisher metadata before scoring. It binds each locator to its PDF digest and Commons media revision, byte size, and SHA-1. Offline drafts considered all 120 locators. The 94 machine listening cues include 60 direct word matches and 34 cues from neighboring turns. The other 26 have no cue in the frozen prefixes. Human review has yet to establish question timing, eligibility and negative examples. The private cohort SHA-256 is `7e7c1be0325bacba74b65131fcbaa776d9296b17c1fab270b3ed67ec7534b4e4`.

Archive recording 1532 is a 74-minute, three-person interview whose speaker-labelled publisher transcript records a switch from English to Russian inside a turn. It is a candidate for mixed dialogue annotation. The recording carries CC0. Use the linked publisher transcript to locate passages, and produce independent time-aligned annotations from the licensed audio. The audio license applies to the Commons media file. The source does not establish mixed speech from ten speakers, 100 eligible questions, or word timing. [Licensed media](https://commons.wikimedia.org/wiki/File:John_Bowlt_Nicoletta_Misler_video.ogv) · [Publisher transcript, page 2](https://oralhistory.ru/talks/orh-1532.pdf#page=2)

The manifest pins 5,037 bytes of DataHive metadata and the publisher's LFS SHA-256 and byte count for each of the 20 MP3s. Every call is tagged Russian. Their published durations total 10,876.224 seconds. The publisher reports 17 unique speakers across the calls. The published rows contain no per-call speaker IDs, transcripts, or timings for utterances. [Publisher dataset card](https://huggingface.co/datasets/datahiveai/russian-conversations-sample) · [Pinned metadata and media tree](https://huggingface.co/datasets/datahiveai/russian-conversations-sample/tree/1d22534f5a9ef4a377bc42faeb456d456ce29850/preview)

```sh
kb run project-script -- script-benchmarks-stt-run datahive-review \
  --metadata /absolute/path/to/metadata.jsonl \
  --output /absolute/path/to/datahive-review.json
```

The command reads the pinned JSONL and creates a new review index without opening the MP3s. The index covers the published duration in 189 contiguous listening windows of up to 60 seconds. Call-local left and right channel IDs identify 40 review slots with the publisher's caller and callee roles. Each slot has an empty speaker ID. Establish identities across calls before counting distinct speakers. Listen to the verified audio to record actual durations, acoustic conditions, questions, and negative intervals. The unreviewed index carries no assistance labels.

Keep the recordings and working transcripts outside Git. Verify the selected media, compute SHA-256 for the original files and replay clips, then freeze speaker codes, word timings, and the continuously reviewed assistance labels. No question-speaker counts or assistance metrics are assigned to these candidates yet.

An 8.1-second RUEG diagnostic used the MP3 linked by the released annotation for `USbi74MR_isR`. Its final communication unit contains the English phrase “in the back”, transcribed in Cyrillic in the normalized tier. The packaged macOS Parakeet and Whisper base q5_1 workers both produced Russian text and lost the full English phrase. The excerpt is a single elicited retelling. Mixed dialogue with timed question labels and speaker coverage needs separate evaluation. [Artifact and hashes](../results/macos-packaged-rueg-switch.json)

A follow-up on `cdd5ff6` ran both packaged Whisper profiles against the same 539 read Russian questions. Base q5_1 had 1,005 errors over 3,302 reference words for 30.44% WER. Small q5_1 had 526 errors for 15.93% WER. Both processed all 539 clips without empty or failed responses. In the separate RUEG excerpt, both profiles missed the full annotated English phrase with automatic language selection and with the Russian hint. These results cover the pinned read corpus and one elicited retelling. [Paired run and hashes](../results/macos-packaged-whisper-ru-profiles-cdd5ff6.json)

The production installer on `52ec907` fetched and verified medium q5_0 and large-v3-turbo q5_0 in an empty temporary cache. The packaged macOS worker decoded the first three IDs from the pinned Russian Common Voice plan and the first three from the English AMI plan for each profile, with network access denied. All 12 responses contained text in the expected script. The fixture covers installation and offline decode. The full conversational accuracy and latency runs remain separate. [Model installation and worker receipts](../results/macos-packaged-whisper-large-profiles-52ec907.json)

Annotate conversational negatives from continuous windows with known coverage, such as ordinary statements and questions aimed at a different interlocutor. Review quotations, rhetorical questions, and uncertain intent as ambiguous intervals. A corpus question mark or speech-act category establishes a candidate utterance. Assistance labels require the surrounding interaction.

## Score new cohorts

Use the `unicode` word profile for WER on Russian and mixed input. It preserves Cyrillic and normalized Unicode spellings, including the distinction between е and ё. For the recommended engine, the new corpus targets are WER ≤20% on clean speech and ≤30% on noisy meetings.

```sh
kb run project-script -- script-benchmarks-stt-analyze /absolute/path/to/samples.jsonl --word-profile unicode
kb run project-script -- script-benchmarks-stt-aligned-latency /absolute/path/to/samples.jsonl /absolute/path/to/timed-fixtures.json --word-profile unicode --expected-replays /absolute/path/to/replay-plan.json
```

The replay plan is a JSON list of source and fixture pairs, for example `[{"source":"systemAudio","fixture":"meeting-01"}]`. Each referenced fixture supplies a fixed `duration`, `sourceStart`, and timed `words`. With the plan, words whose reference end falls inside a planned window stay in the coverage denominator when partials stop early or never appear. The report records matched and reference word counts, missing replays and empty partials. The historical AMI calculation retains its original defaults when no replay plan is supplied.

The aligned scorer computes latency from the recorded emission clock. For first-visible-word acceptance, feed observations captured when the partial is drawn and document that capture point separately from the backend event. The pinned AMI question JSON supplies question-level timing. Word-level latency uses individually timed reference words. Final text and answer paint require their own recorded events.

## Score automatic help

Freeze the replay IDs, labels and maximum matching delay before testing. Review the full replay for negative and ambiguous cases and include enough playback after the last question for its complete matching window. Store the corpus, annotation and observation receipts with the result.

```sh
kb run project-script -- script-benchmarks-stt-run automatic-help \
  --references /absolute/path/to/help-plan.json \
  --observations /absolute/path/to/help-observations.json
```

Both inputs are version 1 JSON objects with a `schemaVersion` of 1 and a `replays` array. The reference object also supplies `maxDelaySeconds`. Each reference replay has an `id`, `language` (`en`, `ru` or `mixed`), `durationSeconds`, a Boolean `negativeReviewComplete`, `questions` with `id`, `speakerId` and `endSeconds`, and an `ambiguous` list of `startSeconds` and `endSeconds` intervals. Each observation has the same replay `id`, a Boolean `completed`, and an `automaticHelp` list of opaque event `id` and elapsed `seconds`.

Start the fresh candidate with `FREELY_BENCHMARK_SCENE_DIR` set to an existing absolute directory. After End, keep `automatic-help-<pid>-<session-id>.json` alongside the fixture and the separate scene trace. The report contains the session's `llm.automatic_help_admitted` events under `automaticHelp`. They cover automatic answer admission and confirmation of a speculative answer. Each event carries `generationId`, `questionId`, `revision`, `recordId` and `captureClockSeconds`.

For the Windows direct-session QA fixture, also set `FREELY_SEPARATE_LOCAL_SESSION=0` before launch. Its recording covers the direct session.

Require `traceComplete: true` with retained `sessionStart` and `sessionStop` boundaries. Those boundaries establish that the diagnostic ring retained the entire session interval. They do not establish that the planned replay finished. Mark an observation `completed` only after verifying the expected replay and collecting a complete report. Treat a missing or incomplete report as an incomplete observation, even if no admissions appear.

Use each `generationId` as the opaque observation ID and subtract the observed start of the fixture input on the same process capture clock from its `captureClockSeconds`. If the fixture start is observed on the named host clock, `captureClockAnchor` brackets one reading of the process capture clock between `hostBeforeNs` and `hostAfterNs`. Translate from the bracket midpoint and retain its width as calibration uncertainty. The reported `sessionStart.captureClockSeconds` is the coordinator's session origin. Keep the independently observed fixture start and its uncertainty with the observations. Admission timing measures automatic invocation. Composed desktop frames supply visible-word and visible-answer latency.

To import the native traces directly, pass `--trace-plan` with a version 1 JSON object instead of `--observations`. Each entry in its `replays` array has the reference `id`, the `trace` file path relative to the plan, its `sha256`, the independently established `fixtureStartCaptureClockSeconds` and a Boolean `fixtureCompleted`. The scorer checks the trace digest, one distinct session per replay and coverage of the fixture by the retained session. Incomplete traces or playback keep the replay in the denominator. The report includes the verified trace digests and session IDs.

An event can match one positive question between its end and the pinned matching deadline. An unmatched event in an ambiguous interval, extended by the same delay, is reported separately. Other unmatched events count as false positives. Missing replays retain their questions as false negatives and fail the gate. The scorer requires completed, reviewed runs with at least 100 questions and 10 distinct speakers in each of English and Russian, at least 90% precision and at least 85% recall.
