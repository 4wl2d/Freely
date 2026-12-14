import hashlib
import json
import tempfile
import unittest
from pathlib import Path

from aligned_latency import measure
from analyze import edit_distance, percentile, summarize, words
from answer_latency import measure as measure_answer_latency
from automatic_help import measure as measure_automatic_help
from automatic_help import read_observed_traces
from corpus_review import listening_windows, write_output
from endpoint_analyze import score
from prepare_release_ami import uncovered_audio
from text_metrics import UNICODE_WORD_PROFILE, recognizes_tail, technical_tokens
from visibility_review import make_visibility


class AnswerLatencyTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        root = self.root = Path(directory.name)

        def save(name, data):
            raw = data if isinstance(data, bytes) else json.dumps(data).encode()
            (root / name).write_bytes(raw)
            return {'path': name, 'sha256': hashlib.sha256(raw).hexdigest()}

        clock = 'windows_qpc'
        timing = {
            'schemaVersion': 1, 'sessionId': 'session', 'traceComplete': True,
            'sessionStart': {'captureClockSeconds': 99},
            'sessionStop': {'captureClockSeconds': 102},
            'captureClockAnchor': {'clock': clock, 'hostBeforeNs': 10_000_000_000,
                                   'hostAfterNs': 10_000_000_000, 'captureClockSeconds': 100},
            'answerTiming': [
                {'generationId': 'answer', 'event': event, 'captureClockSeconds': captured}
                for event, captured in [('llm.provider_request_admitted', 100.1),
                                       ('llm.provider_first_text', 100.5),
                                       ('llm.first_text_published', 100.6)]
            ],
        }
        paint = b'\n'.join(json.dumps({
            'event': 'scene_painted', 'clock': clock, 'timestamp_ns': ns,
            'surface': 'answer', 'generation_id': 'answer', 'completed': completed,
        }).encode() for completed, ns in [(False, 10_700_000_000), (True, 11_000_000_000)]) + b'\n'
        recording = {
            'schemaVersion': 1, 'clock': clock, 'method': 'composed_desktop',
            'capture': save('synthetic-capture.bin', b'fixture recording'),
            'frames': [{'displayHostNs': ns} for ns in (10_600_000_000, 10_800_000_000, 11_200_000_000)],
        }
        review = {
            'schemaVersion': 1, 'sessionId': 'session', 'generationId': 'answer',
            'clock': clock, 'outcome': 'completed', 'profile': 'fixture-model',
            'questionEndHostNs': 10_000_000_000, 'firstVisibleFrameIndex': 1,
            'completedVisibleFrameIndex': 2, 'outputTokens': 64,
        }
        index = save('compositor.json', recording)
        visibility = make_visibility(recording, review, root / index['path'], index['sha256'])
        replay = {'id': 'first', 'session': save('session.json', timing),
                  'scene': save('scene.jsonl', paint), 'visibility': save('visible.json', visibility)}
        plan = {'schemaVersion': 1, 'fastProfile': 'fixture-model',
                'replays': [{'id': 'first', 'profile': 'fixture-model'}]}
        observations = {
            'schemaVersion': 1, 'candidateSha256': 'a' * 64,
            'host': {'platform': 'windows', 'architecture': 'arm64', 'osVersion': '25H2',
                     'cpu': 'fixture', 'memoryBytes': 16 * 1024**3},
            'replays': [replay],
        }
        self.save, self.plan, self.observations = save, plan, observations
        self.replay, self.visibility = replay, visibility
        self.timing, self.recording, self.review = timing, recording, review
        self.index = index

    def measure(self):
        self.replay['visibility'] = self.save('visible.json', self.visibility)
        return measure_answer_latency(self.plan, self.observations, self.root)

    def test_latency_is_measured_from_question_end_to_each_stage(self):
        measured = self.measure()
        self.assertTrue(measured['passed'])
        stages = measured['profiles']['fixture-model']['stages']
        self.assertEqual(stages['gpuiFirstPaint']['p95Seconds'], .7)
        self.assertEqual(stages['firstVisible']['plannedP95Seconds'], .8)
        self.assertEqual(stages['completedVisible']['plannedP95Seconds'], 1.2)

    def test_missing_replays_stay_in_the_denominator(self):
        self.plan['replays'].append({'id': 'absent', 'profile': 'fixture-model'})
        incomplete = self.measure()
        self.assertFalse(incomplete['passed'])
        self.assertEqual(incomplete['profiles']['fixture-model']['outcomes']['missing'], 1)

    def test_long_answer_does_not_qualify_for_fast_completion(self):
        self.visibility['outputTokens'] = 65
        self.assertEqual(self.measure()['gates'], {'firstVisible': True, 'completedVisible': False})

    def test_changed_compositor_timestamp_is_rejected(self):
        self.visibility['firstVisibleHostNs'] = 10_750_000_000
        with self.assertRaisesRegex(ValueError, 'does not match its compositor index'):
            self.measure()

    def test_visible_times_need_reviewed_compositor_frames(self):
        del self.visibility['compositorIndex']
        with self.assertRaisesRegex(ValueError, 'compositor index'):
            self.measure()

    def test_unobserved_frames_cannot_pass_the_gate(self):
        for key in ('firstVisibleHostNs', 'completedVisibleHostNs', 'firstVisibleFrameIndex',
                    'completedVisibleFrameIndex', 'compositorIndex'):
            del self.visibility[key]
        self.visibility['outcome'] = 'notVisible'
        self.assertFalse(self.measure()['passed'])

    def test_paint_must_follow_publication_within_clock_uncertainty(self):
        # Move publication after the claimed paint, keeping the compositor frame later still.
        self.timing['answerTiming'][-1]['captureClockSeconds'] = 100.75
        self.replay['session'] = self.save('session.json', self.timing)
        with self.assertRaisesRegex(ValueError, 'publication'):
            self.measure()

    def test_small_clock_uncertainty_allows_overlapping_publication_and_paint(self):
        self.timing['captureClockAnchor'].update(hostBeforeNs=9_999_999_900, hostAfterNs=10_000_000_100)
        self.timing['answerTiming'][-1]['captureClockSeconds'] = 100.70000005
        self.replay['session'] = self.save('session.json', self.timing)
        self.assertTrue(self.measure()['passed'])

    def test_window_readback_is_not_composed_desktop_evidence(self):
        self.visibility['method'] = 'window_readback'
        with self.assertRaisesRegex(ValueError, 'composed desktop'):
            self.measure()

    def test_replaced_scene_is_rejected(self):
        (self.root / 'scene.jsonl').write_bytes(b'changed')
        with self.assertRaisesRegex(ValueError, 'SHA-256 mismatch'):
            self.measure()

    def test_reversed_visible_frames_are_rejected(self):
        self.review['completedVisibleFrameIndex'] = 0
        with self.assertRaisesRegex(ValueError, 'completed visible frame'):
            make_visibility(self.recording, self.review, self.root / self.index['path'], self.index['sha256'])


class CorpusOutputTests(unittest.TestCase):
    def test_rebuilding_a_review_cannot_discard_completed_annotations(self):
        with tempfile.TemporaryDirectory() as directory:
            index = Path(directory) / "review.json"
            reviewed = b'{"reviewed": true}'
            index.write_bytes(reviewed)
            with self.assertRaises(FileExistsError):
                write_output(index, b'{"reviewed": false}')
            self.assertEqual(index.read_bytes(), reviewed)

    def test_rebuilding_an_identical_reference_is_idempotent(self):
        with tempfile.TemporaryDirectory() as directory:
            target = Path(directory) / "private" / "references.json"
            write_output(target, b'{"frozen": true}')
            original = target.stat()
            write_output(target, b'{"frozen": true}')
            self.assertEqual(target.stat().st_ino, original.st_ino)
            self.assertEqual(target.read_bytes(), b'{"frozen": true}')


class MeasurementTests(unittest.TestCase):
    def test_ami_review_keeps_uncovered_audio_in_the_listening_plan(self):
        spans = [
            {'startSeconds': 60, 'endSeconds': 80},
            {'startSeconds': None, 'endSeconds': None},
            {'startSeconds': 10, 'endSeconds': 70},
            {'startSeconds': 80, 'endSeconds': 100},
        ]
        duration = 120.0625
        self.assertEqual(uncovered_audio(spans, duration), [
            {'startSeconds': 0.0, 'endSeconds': 10},
            {'startSeconds': 100, 'endSeconds': duration},
        ])
        self.assertEqual(listening_windows(duration), [
            {'startSeconds': start, 'endSeconds': end, 'reviewed': False, 'acousticCondition': None}
            for start, end in [(0, 60), (60, 120), (120, duration)]
        ])

    def test_automatic_help_matches_at_most_once_and_tracks_ambiguous_events(self):
        references = {
            'schemaVersion': 1, 'maxDelaySeconds': 3, 'replays': [{
                'id': 'meeting', 'language': 'ru', 'durationSeconds': 40,
                'negativeReviewComplete': True,
                'questions': [
                    {'id': 'q1', 'speakerId': 's1', 'endSeconds': 10},
                    {'id': 'q2', 'speakerId': 's2', 'endSeconds': 12},
                    {'id': 'q3', 'speakerId': 's1', 'endSeconds': 20},
                ],
                'ambiguous': [{'startSeconds': 29, 'endSeconds': 30}],
            }],
        }
        observations = {
            'schemaVersion': 1, 'replays': [{
                'id': 'meeting', 'completed': True,
                'automaticHelp': [
                    {'id': 'duplicate', 'seconds': 15},
                    {'id': 'near-two', 'seconds': 12.5},
                    {'id': 'unrelated', 'seconds': 4},
                    {'id': 'unresolved', 'seconds': 32},
                    {'id': 'second', 'seconds': 14},
                ],
            }],
        }
        result = measure_automatic_help(references, observations)
        score = result['languages']['ru']
        self.assertEqual(score['truePositives'], 2)
        self.assertEqual(score['falsePositives'], 2)
        self.assertEqual(score['falseNegatives'], 1)
        self.assertEqual(score['ambiguousEvents'], 1)
        self.assertEqual(score['precision'], .5)
        self.assertAlmostEqual(score['recall'], 2 / 3)
        self.assertEqual(
            [match['questionId'] for match in result['replays'][0]['matches']],
            ['q1', 'q2'],
        )
        self.assertFalse(result['passed'])

    def test_automatic_help_gate_requires_both_languages_and_complete_runs(self):
        references = {'schemaVersion': 1, 'maxDelaySeconds': 1, 'replays': []}
        observations = {'schemaVersion': 1, 'replays': []}
        for language in ('en', 'ru'):
            references['replays'].append({
                'id': language, 'language': language, 'durationSeconds': 400,
                'negativeReviewComplete': True, 'ambiguous': [],
                'questions': [
                    {'id': str(n), 'speakerId': str(n % 10), 'endSeconds': n * 3}
                    for n in range(100)
                ],
            })
            observations['replays'].append({
                'id': language, 'completed': True,
                'automaticHelp': [{'id': str(n), 'seconds': n * 3 + .5} for n in range(100)],
            })
        self.assertTrue(measure_automatic_help(references, observations)['passed'])
        observations['replays'].pop()
        missing = measure_automatic_help(references, observations)
        self.assertFalse(missing['passed'])
        self.assertEqual(missing['languages']['ru']['falseNegatives'], 100)
        self.assertEqual(missing['languages']['ru']['incompleteReplays'], 1)
        self.assertIsNone(missing['languages']['ru']['precision'])

    def test_automatic_help_rejects_unplanned_replays(self):
        with self.assertRaisesRegex(ValueError, 'outside the frozen plan'):
            measure_automatic_help(
                {'schemaVersion': 1, 'maxDelaySeconds': 1, 'replays': [{'id': 'planned'}]},
                {'schemaVersion': 1, 'replays': [{'id': 'unexpected'}]},
            )

    def test_automatic_help_reads_checked_trace_with_fixture_clock_origin(self):
        references = {'schemaVersion': 1, 'replays': [
            {'id': 'planned', 'durationSeconds': 40},
        ]}
        trace = {
            'schemaVersion': 1, 'sessionId': 'actual-session', 'traceComplete': True,
            'sessionStart': {'captureClockSeconds': 1000},
            'sessionStop': {'captureClockSeconds': 1042},
            'automaticHelp': [{'generationId': 'answer', 'captureClockSeconds': 1011.5}],
            'answerTiming': [{
                'recordId': 3, 'generationId': 'answer',
                'event': 'llm.provider_request_admitted', 'captureClockSeconds': 1011.6,
            }],
        }
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            path = root / 'actual.json'
            trace_bytes = json.dumps(trace).encode('utf-8')
            path.write_bytes(trace_bytes)
            plan = {'schemaVersion': 1, 'replays': [{
                'id': 'planned', 'trace': path.name, 'fixtureCompleted': True,
                'fixtureStartCaptureClockSeconds': 1001,
                'sha256': hashlib.sha256(trace_bytes).hexdigest(),
            }]}
            observations, receipts = read_observed_traces(references, plan, root)
            self.assertEqual(observations['replays'][0]['automaticHelp'], [
                {'id': 'answer', 'seconds': 10.5},
            ])
            self.assertTrue(observations['replays'][0]['completed'])
            self.assertEqual(receipts[0]['sha256'], plan['replays'][0]['sha256'])
            plan['replays'][0]['fixtureCompleted'] = False
            incomplete, _ = read_observed_traces(references, plan, root)
            self.assertFalse(incomplete['replays'][0]['completed'])
            self.assertEqual(incomplete['replays'][0]['automaticHelp'], [])
            path.write_bytes(b'{}')
            with self.assertRaisesRegex(ValueError, 'SHA-256 mismatch'):
                read_observed_traces(references, plan, root)

    def test_word_error_rate_counts_insert_delete_and_substitute(self):
        self.assertEqual(edit_distance(['one', 'two', 'three'], ['one', 'four', 'five', 'six']), 3)
        self.assertEqual(words("API, don't pre-annotate."), ['api', "don't", 'pre', 'annotate'])

    def test_unicode_word_profile_keeps_both_scripts_and_composes_cyrillic_marks(self):
        self.assertEqual(
            words("Проверьте е\u0308лку, май, маи\u0306 и API_v2—don’t.", word_profile=UNICODE_WORD_PROFILE),
            ['проверьте', 'ёлку', 'май', 'май', 'и', 'api', 'v2', "don't"],
        )
        self.assertNotEqual(
            words('ёлка', word_profile=UNICODE_WORD_PROFILE),
            words('елка', word_profile=UNICODE_WORD_PROFILE),
        )

    def test_unicode_wer_counts_cyrillic_errors_and_detects_an_incorrect_mixed_question_tail(self):
        reference = 'Кто обновит API сегодня?'
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'run.jsonl'
            rows = [
                {'event': 'final', 'engine': 'test', 'source': 'localUser', 'completeFixture': True,
                 'reference': reference, 'text': 'Кто обновит API завтра?', 'duration': 1,
                 'sourceEnd': 1, 'windowStart': 0, 'reason': 'silence', 'decoded': True},
                {'event': 'questionFinal', 'source': 'localUser', 'recognizedTail': True,
                 'questionReference': reference, 'sourceEnd': 1, 'questionEnd': 1},
                {'event': 'end', 'engine': 'test', 'source': 'localUser', 'reference': reference,
                 'paced': False, 'audioSeconds': 1, 'frames20ms': 50, 'vadCPUSeconds': 0,
                 'annotatedQuestionCount': 1},
            ]
            path.write_text('\n'.join(json.dumps(row, ensure_ascii=False) for row in rows), encoding='utf-8')
            dense = summarize(path, word_profile=UNICODE_WORD_PROFILE)
            endpoint, = score(path, word_profile=UNICODE_WORD_PROFILE)
            for report in (dense, endpoint):
                self.assertEqual(report['metricVersion'], 3)
                self.assertEqual(report['referenceWords'], 4)
                self.assertEqual(report['wordErrors'], 1)
                self.assertEqual(report['WER'], .25)
            self.assertEqual(endpoint['questionTailsRecognized'], 0)
            self.assertEqual(summarize(path)['WER'], 0)
            self.assertEqual(score(path)[0]['WER'], 0)

    def test_late_revision_does_not_rewrite_first_correct_latency(self):
        corpus = [{'id': 'f', 'sourceStart': 100, 'words': [
            {'text': 'hello', 'end': 100.4}, {'text': 'world', 'end': 100.6}]}]
        rows = [{'event': 'partial', 'fixture': 'f', 'sourceEnd': end, 'fixtureEnd': end,
                 'wallElapsed': wall, 'text': text} for end, wall, text in [
                    (.8, 1.0, 'hello world'), (1., 1.2, 'hello there'), (1.2, 1.4, 'hello world')]]
        result = measure(rows, corpus)
        self.assertEqual(result['coverage'], 1)
        self.assertAlmostEqual(result['firstCorrectWordLatencyP50Seconds'], .4)
        self.assertAlmostEqual(result['firstCorrectWordLatencyP95Seconds'], .6)
        self.assertAlmostEqual(result['stableCorrectWordLatencyP50Seconds'], .8)
        self.assertAlmostEqual(result['stableCorrectWordLatencyP95Seconds'], 1.)

    def test_reference_future_words_do_not_hide_lookahead(self):
        corpus = [{'id': 'f', 'sourceStart': 0, 'words': [
            {'text': 'yes', 'end': 2}, {'text': 'please', 'end': 2.2}]}]
        rows = [{'event': 'partial', 'fixture': 'f', 'sourceEnd': 1, 'fixtureEnd': 1,
                 'wallElapsed': 1.1, 'text': 'yes please'}]
        result = measure(rows, corpus)
        self.assertEqual(result['matchedWords'], 0)
        self.assertIsNone(result['firstCorrectWordLatencyP50Seconds'])

    def test_release_latency_scores_cyrillic_and_keeps_missing_audio_in_denominator(self):
        corpus = [
            {'id': 'mixed', 'sourceStart': 100, 'duration': 1, 'words': [
                {'text': 'Проверь', 'end': 100.2}, {'text': 'API', 'end': 100.4},
                {'text': 'сегодня', 'end': 100.9}, {'text': 'обрезано', 'end': 101.1},
            ]},
            {'id': 'russian', 'sourceStart': 20, 'duration': 1, 'words': [
                {'text': 'Когда', 'end': 20.2}, {'text': 'встреча', 'end': 20.4},
            ]},
        ]
        rows = [
            {'event': 'partial', 'source': 'systemAudio', 'fixture': 'mixed',
             'sourceEnd': .2, 'fixtureEnd': .2, 'wallElapsed': .25, 'text': ''},
            {'event': 'partial', 'source': 'systemAudio', 'fixture': 'mixed',
             'sourceEnd': .6, 'fixtureEnd': .6, 'wallElapsed': .7, 'text': 'Проверь API'},
        ]
        expected = [{'source': 'systemAudio', 'fixture': 'mixed'},
                    {'source': 'localUser', 'fixture': 'russian'}]
        report = measure(rows, corpus, word_profile=UNICODE_WORD_PROFILE, expected_replays=expected)
        self.assertEqual(report['referenceWords'], 5)
        self.assertEqual(report['matchedWords'], 2)
        self.assertEqual(report['coverage'], .4)
        self.assertEqual(report['referenceWordsAfterLastPartial'], 3)
        self.assertEqual(report['replaysWithoutPartials'], 1)
        self.assertEqual(report['replaysWithoutMatchedWords'], 1)
        self.assertEqual(report['emptyPartials'], 1)
        self.assertAlmostEqual(report['firstCorrectWordLatencyP95Seconds'], .5)

    def test_release_latency_rejects_inputs_outside_the_planned_replays(self):
        corpus = [{'id': 'f', 'sourceStart': 0, 'duration': 1, 'words': []}]
        plan = {'source': 'localUser', 'fixture': 'f'}
        with self.assertRaisesRegex(ValueError, 'Duplicate planned'):
            measure([], corpus, expected_replays=[plan, plan])
        with self.assertRaisesRegex(ValueError, 'Unexpected partial'):
            measure([{'event': 'partial', 'source': 'systemAudio', 'fixture': 'f'}],
                    corpus, expected_replays=[plan])
        with self.assertRaisesRegex(ValueError, 'must identify its source'):
            measure([{'event': 'partial', 'fixture': 'f'}], corpus, expected_replays=[plan])

    def test_nearest_rank_small_sample(self):
        self.assertEqual(percentile([.1, .2, .9], .95), .9)

    def test_observed_input_clock_uses_exact_arrival_and_retains_missing_words(self):
        corpus = [
            {'id': 'remote', 'sourceStart': 100, 'duration': .1, 'words': [
                {'text': 'hello', 'end': 100.04}, {'text': 'there', 'end': 100.06},
                {'text': 'friend', 'end': 100.08},
            ]},
            {'id': 'local', 'sourceStart': 100, 'duration': .1, 'words': [
                {'text': 'welcome', 'end': 100.04},
            ]},
        ]
        plan = [
            {'source': 'systemAudio', 'fixture': 'remote'},
            {'source': 'localUser', 'fixture': 'local'},
        ]
        rows = [{
            'event': 'input', 'source': 'systemAudio', 'fixture': 'remote',
            'frameIndex': frame, 'endSample': frame * 320, 'fixtureEnd': frame / 50, 'wallElapsed': wall,
        } for frame, wall in [(2, .20), (3, .25), (5, .30)]]
        rows.append({
            'event': 'partial', 'source': 'systemAudio', 'fixture': 'remote',
            'sourceEnd': .10, 'fixtureEnd': .10, 'wallElapsed': .31, 'text': 'hello there friend',
        })
        report = measure(rows, corpus, expected_replays=plan, require_input_clock=True)
        self.assertEqual(report['referenceWords'], 4)
        self.assertEqual(report['observedInputFrames'], 3)
        self.assertEqual(report['missingInputClockReferenceWords'], 2)
        self.assertEqual(report['matchedWords'], 2)
        self.assertEqual(report['coverage'], .5)
        self.assertAlmostEqual(report['firstCorrectWordLatencyP50Seconds'], .06)
        self.assertAlmostEqual(report['firstCorrectWordLatencyP95Seconds'], .11)
        self.assertAlmostEqual(report['perFixture'][0]['firstCorrectWordLatencyP95Seconds'], .11)
        rows[-1].update(sourceEnd=.08, fixtureEnd=.08)
        missing = measure(rows, corpus, expected_replays=plan, require_input_clock=True)
        self.assertEqual(missing['referenceWords'], 4)
        self.assertEqual(missing['matchedWords'], 0)
        self.assertEqual(missing['partialsWithoutObservedInputClock'], 1)
        rows[-1].update(sourceEnd=.10, fixtureEnd=.10, wallElapsed=.29)
        with self.assertRaisesRegex(ValueError, 'precedes its audio frame'):
            measure(rows, corpus, expected_replays=plan, require_input_clock=True)
        rows[-1].update(sourceEnd=.5, fixtureEnd=.5, wallElapsed=.31)
        with self.assertRaisesRegex(ValueError, 'invalid input boundary'):
            measure(rows, corpus, expected_replays=plan, require_input_clock=True)

    def test_observed_input_clock_requires_a_plan_and_monotonic_frames(self):
        corpus = [{'id': 'remote', 'sourceStart': 0, 'duration': .1, 'words': []}]
        plan = [{'source': 'systemAudio', 'fixture': 'remote'}]
        rows = [{
            'event': 'input', 'source': 'systemAudio', 'fixture': 'remote',
            'frameIndex': frame, 'endSample': frame * 320, 'fixtureEnd': frame / 50, 'wallElapsed': wall,
        } for frame, wall in [(1, .03), (2, .02)]]
        with self.assertRaisesRegex(ValueError, 'explicit replay plan'):
            measure(rows, corpus, require_input_clock=True)
        with self.assertRaisesRegex(ValueError, 'Non-monotonic'):
            measure(rows, corpus, expected_replays=plan, require_input_clock=True)

    def test_paced_clock_rejects_drift_and_short_bursts_in_both_scorers(self):
        marker = {
            'event': 'clock', 'clock': 'monotonic', 'unit': 'seconds',
            'origin': 'before_paced_input', 'sampleRate': 16000,
        }
        plan = [{'source': 'systemAudio', 'fixture': 'remote'}]
        corpus = [{'id': 'remote', 'sourceStart': 0, 'duration': 300, 'words': []}]

        def tape(frames):
            return [marker, *[{
                'event': 'input', 'source': 'systemAudio', 'fixture': 'remote',
                'frameIndex': frame, 'endSample': frame * 320,
                'fixtureEnd': frame / 50, 'wallElapsed': wall,
            } for frame, wall in frames]]

        restored = tape([(1, .047), (2, .057), (3, .067), (4, .080)])
        report = measure(restored, corpus, expected_replays=plan, require_input_clock=True)
        self.assertEqual(report['observedInputFrames'], 4)
        with self.assertRaisesRegex(ValueError, 'requires --require-input-clock'):
            measure(restored, corpus, expected_replays=plan)

        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'input.jsonl'
            cases = [
                ([(12795, 360.25)], 'absolute cadence'),
                ([(1, .019)], 'absolute cadence'),
                ([(1, .045), (2, .050)], 'catch-up burst'),
                ([(1, .020), (3, .060)], 'skipped an input frame'),
            ]
            for frames, failure in cases:
                with self.subTest(frames=frames):
                    rows = tape(frames)
                    with self.assertRaisesRegex(ValueError, failure):
                        measure(rows, corpus, expected_replays=plan, require_input_clock=True)
                    path.write_text('\n'.join(map(json.dumps, rows)))
                    with self.assertRaisesRegex(ValueError, failure):
                        score(path)

    def test_endpoint_timing_requires_each_source_to_finish_its_paced_input(self):
        marker = {'event': 'clock', 'clock': 'monotonic', 'unit': 'seconds',
                  'origin': 'before_paced_input', 'sampleRate': 16000}

        def frame(source):
            return {'event': 'input', 'source': source, 'fixture': source,
                    'frameIndex': 1, 'endSample': 320, 'fixtureEnd': .02, 'wallElapsed': .021}

        def end(source):
            return {'event': 'end', 'engine': 'test', 'source': source, 'reference': '',
                    'paced': True, 'audioSeconds': .02, 'frames20ms': 1, 'vadCPUSeconds': 0,
                    'annotatedQuestionCount': 0}

        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'paced.jsonl'

            def scored(*events):
                path.write_text('\n'.join(map(json.dumps, [marker, *events])), encoding='utf-8')
                return score(path)

            local = frame('localUser')
            remote = frame('systemAudio')
            local_end = end('localUser')
            remote_end = end('systemAudio')
            self.assertEqual(len(scored(local, remote, local_end, remote_end)), 2)
            for events in (
                (local, remote, local_end),
                (local, local_end, remote_end),
                (local, remote, local_end, remote_end, local_end),
                (local, {**local_end, 'frames20ms': 2, 'audioSeconds': .04}),
            ):
                with self.subTest(events=events), self.assertRaisesRegex(ValueError, 'paced input'):
                    scored(*events)

    def test_technical_term_results_preserve_case_multiplicity_and_fixture_boundaries(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'technical.jsonl'
            rows = [
                {'event': 'final', 'engine': 'test', 'completeFixture': True,
                 'duration': 1, 'reference': reference, 'text': text}
                for reference, text in [('X_M_L_ XML API', 'XML xml api'), ('Java', 'API XML Java')]
            ]
            path.write_text('\n'.join(map(json.dumps, rows)), encoding='utf-8')
            report = summarize(path)
            self.assertEqual(report['technicalTermOccurrences'], 4)
            self.assertEqual(report['caseSensitiveTechnicalTermRecall'], .5)
            self.assertEqual(report['caseSensitiveTechnicalTermPrecision'], .5)

    def test_annotation_acronyms_preserve_case_and_compound_question_tails(self):
        self.assertEqual(technical_tokens('X_M_L_ and X. M. L. and xml'),['XML','and','XML','and','xml'])
        self.assertTrue(recognizes_tail('Some work is happening offline.','stuff that is happening off-line'))
        self.assertFalse(recognizes_tail('We should delete it','We should not delete the database'))

    def test_one_source_ending_does_not_mark_dual_run_complete(self):
        with tempfile.TemporaryDirectory() as directory:
            path=Path(directory)/'run.jsonl'
            rows=[{'event':'load','engine':'test','source':'localUser','seconds':0},
                  {'event':'load','engine':'test','source':'systemAudio','seconds':0},
                  {'event':'end','engine':'test','source':'localUser'}]
            path.write_text('\n'.join(map(json.dumps,rows)))
            self.assertFalse(summarize(path)['complete'])

if __name__ == '__main__': unittest.main()
