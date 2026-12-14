#!/usr/bin/env python3
"""Score whole-source reference so VAD omissions remain word errors."""
import argparse
import json
from pathlib import Path

from aligned_latency import (
    INPUT_FRAMES_PER_SECOND,
    has_paced_replay_clock,
    observed_input_clocks,
)
from analyze import edit_distance, percentile
from text_metrics import (
    AMI_WORD_PROFILE,
    TECHNICAL_TERMS,
    WORD_NORMALIZATIONS,
    recognizes_tail,
    technical_term_counts,
    words,
)


def validate_paced_endings(rows, endings):
    """Only the native paced trace includes an input clock and exact frame totals."""
    clocks = observed_input_clocks(rows, enforce_pace=True)
    frames = {source: len(clock) for (source, _), clock in clocks.items()}
    if not frames or len(clocks) != len(frames):
        raise ValueError("Expected one paced input clock per source")
    for ending in endings:
        count = frames.pop(ending.get('source'), None)
        if (count is None or ending.get('paced') is not True
                or type(ending.get('frames20ms')) is not int or ending['frames20ms'] != count
                or ending.get('audioSeconds') != count / INPUT_FRAMES_PER_SECOND):
            raise ValueError("Source completion disagrees with its paced input clock")
    if frames:
        raise ValueError("Missing completion for a paced input source")


def score(path, *, word_profile=AMI_WORD_PROFILE):
    rows = [json.loads(line) for line in path.read_text(encoding='utf-8').splitlines()]
    endings = [row for row in rows if row['event'] == 'end']
    if has_paced_replay_clock(rows):
        validate_paced_endings(rows, endings)
    result = []
    for ending in endings:
        source = ending['source']
        own = [r for r in rows if r.get('source') == source]
        final = [r for r in own if r['event'] == 'final']
        partial = [r for r in own if r['event'] == 'partial']
        questions = [r for r in own if r['event'] == 'questionFinal']
        reference = ending['reference']
        hypothesis = ' '.join(r['text'] for r in final)
        reference_words = words(reference, word_profile=word_profile)
        hypothesis_words = words(hypothesis, word_profile=word_profile)
        errors = edit_distance(reference_words, hypothesis_words)
        expected, predicted, correct = technical_term_counts(reference, hypothesis, word_profile=word_profile)
        # Reconcile the bounded transcript across final windows (including empty
        # VAD windows), rather than assuming a question fits one ASR segment.
        for question in questions:
            prior=' '.join(r['text'] for r in final if r['sourceEnd'] < question['sourceEnd'] - .000001)
            question['recognizedTailRaw']=question['recognizedTail']
            covering=next((r for r in final if abs(r['sourceEnd']-question['sourceEnd'])<.000001),None)
            context=' '.join(prior.split()[-20:])+' '+(covering['text'] if covering else '')
            question['recognizedTail'] = bool(
                covering and covering['decoded'] and covering['text'].strip()
                and question['questionEnd'] >= covering['windowStart']
                and recognizes_tail(context, question['questionReference'], word_profile=word_profile)
            )
        recognized = [q for q in questions if q['recognizedTail']]
        delays = [q['delaySeconds'] for q in recognized if q['delaySeconds'] >= 0] if ending['paced'] else []
        utterance_delays = [r['finalizationFromReferenceSeconds'] for r in final if r['reason'] == 'silence' and r['decoded'] and r['text'].strip() and r.get('finalizationFromReferenceSeconds') is not None and r['finalizationFromReferenceSeconds'] >= 0] if ending['paced'] else []
        result.append({
            'engine': ending['engine'], 'source': source, 'input': str(path), 'paced': ending['paced'],
            'metricVersion': 2 if word_profile == AMI_WORD_PROFILE else 3,
            'audioSeconds': ending['audioSeconds'], 'frames20ms': ending['frames20ms'],
            'referenceWords': len(reference_words), 'wordErrors': errors,
            'WER': errors / len(reference_words) if reference_words else None,
            'technicalTerms': TECHNICAL_TERMS, 'technicalReferenceOccurrences': expected,
            'technicalRecall': correct / expected if expected else None,
            'technicalPrecision': correct / predicted if predicted else None,
            'technicalF1': 2*correct/(expected+predicted) if expected+predicted else None,
            'segments': len(final), 'silenceEndpoints': sum(r['reason']=='silence' for r in final),
            'maximumWindowEndpoints': sum(r['reason']=='maximumWindow' for r in final),
            'skippedShortWindows': sum(not r['decoded'] for r in final),
            'processingRTF': sum(r['inferenceSeconds'] for r in partial) / ending['audioSeconds'],
            'VADProcessingRTF': ending['vadCPUSeconds'] / ending['audioSeconds'],
            'maxBacklogSeconds': max((r['backlogSeconds'] for r in partial),default=0),
            'annotatedQuestions': ending['annotatedQuestionCount'], 'questionTailsRecognized': len(recognized),
            'questionTailRecall': len(recognized)/ending['annotatedQuestionCount'] if ending['annotatedQuestionCount'] else None,
            'questionFinalLatencyP50Seconds': percentile(delays,.5), 'questionFinalLatencyP95Seconds': percentile(delays,.95),
            'silenceFinalReferenceLatencyP50Seconds': percentile(utterance_delays,.5), 'silenceFinalReferenceLatencyP95Seconds': percentile(utterance_delays,.95),
            'questionSamples': questions,
            'limitations': 'Question recognition is an exact final two-word tail proxy, not semantic correctness. Whole-source WER counts VAD-omitted reference words. Paired headset reference targets its annotated speaker; audible bleed can inflate local-source WER. Unpaced runs have no valid wall-clock latency.'
        })
        if word_profile != AMI_WORD_PROFILE:
            result[-1]['normalization'] = WORD_NORMALIZATIONS[word_profile]
    return result

def main():
    p = argparse.ArgumentParser()
    p.add_argument('inputs', nargs='+', type=Path)
    p.add_argument('--word-profile', choices=WORD_NORMALIZATIONS, default=AMI_WORD_PROFILE,
                   help='Use unicode for Russian and mixed-language speech (default: %(default)s)')
    p.add_argument('--output', type=Path)
    args = p.parse_args()
    try:
        value = [row for path in args.inputs for row in score(path, word_profile=args.word_profile)]
        text = json.dumps(value, indent=2) + '\n'
        if args.output:
            args.output.write_text(text, encoding='utf-8')
        else:
            print(text, end='')
    except (KeyError, OSError, TypeError, ValueError) as error:
        p.error(str(error))

if __name__=='__main__':main()
