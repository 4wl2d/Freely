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
