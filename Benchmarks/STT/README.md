# Speech and desktop measurements

Start with the offline checks below from the repository root. They use synthetic data and do not open Freely, load model weights, capture audio or call a provider. Use Python 3.11 or later. On Apple Silicon with Xcode, the first command also builds the C voice activity detector for its two native tests.

```sh
bash Benchmarks/STT/run.sh test
python3 -m unittest discover -s Benchmarks/MacPreview -p 'test_*.py'
```

On other hosts, run `python3 -m unittest discover -s Benchmarks/STT -p 'test_*.py'`. The detector tests skip without the macOS library. The Preview test suite is specific to macOS.

## Pick the measurement

| Question | Start here | What the result covers |
| --- | --- | --- |
| Did a domain change affect transcript or question handling? | `./script/benchmark.sh --core` | Four hours of conversation events replayed at accelerated speed |
| Does the decoder sustain both audio sources? | [phase2_soak](../../crates/freely-desktop/src/tools/speech_replay/replay.rs) and [the memory procedure](../../docs/benchmarks.md#rust-core-ml-memory-measurement) | Paced fixture audio, queue loss, worker lifetime and memory |
| How accurate is a direct Core ML decode? | [spike_a_stt](../../crates/freely-desktop/src/tools/direct_stt/replay.rs), [analyze.py](analyze.py) and [endpoint_analyze.py](endpoint_analyze.py) | Dense calibration and held-out speech windows, including omitted speech |
| When does Freely accept a transcript revision? | [ami_product_timing](../../crates/freely-desktop/src/tools/ami_product/timing.rs) and [product_ami.py](product_ami.py) | From a paced input frame through the session coordinator on macOS |
| When can the user read it? | [transcript_latency.py](transcript_latency.py) and [answer_latency.py](answer_latency.py) | Timed input joined to a native session, GPUI paint and reviewed desktop frames |
| Did automatic help fire on the right questions? | [automatic_help.py](automatic_help.py) | Matches each admission to at most one labeled question on a frozen plan |

The standalone Swift package compares speech libraries. `swift build --package-path Benchmarks/STT --disable-automatic-resolution -c release` builds the comparison executable. The broader `run.sh build` also downloads Python and whisper.cpp dependencies. The Rust desktop and local scorer tests build independently of that package.

The comparison commands `synthetic`, `synthetic-test` and `dual` print a fresh
directory under `Benchmarks/STT/results/local/` for each run. The synthetic
directory contains the generated inputs and a manifest for the host that
created them. The two decoders in a dual run process the same recording
concurrently. Compare those runs with the checked-in summaries without
overwriting the original evidence.

## Edit and verify

- Change [text_metrics.py](text_metrics.py) when adjusting tokenization or technical-term scoring. Keep the historical AMI profile distinct from Unicode English, Russian and mixed-language scoring.
- Use [replay_evidence.py](replay_evidence.py) for shared host clocks, artifact hashes and planned percentiles. Keep missing measurements in the denominator. The [visibility review](visibility_review.py) command binds answer times to the selected compositor frames.
- Update [memory_gate.rs](../../crates/freely-desktop/src/tools/speech_replay/memory_gate.rs) and [the independent checker](verify_release_soak.py) together when changing the comparison schedule. Preserve separate results for the replay's own checks and the independent calculation.
- For synthetic macOS windows, [verify.py](../MacPreview/verify.py) selects the suite. [preview_runtime.py](../MacPreview/preview_runtime.py) owns process identity and commands, [desktop_checks.py](../MacPreview/desktop_checks.py) drives the interactive checks and [fixture_snapshots.py](../MacPreview/fixture_snapshots.py) records the owned Preview windows. Run interactive checks only on a dedicated QA desktop.
- Add a focused `test_*.py` next to the scorer or extend its existing tests. For the Rust component checks on macOS, use the [desktop prerequisites](../../CONTRIBUTING.md), then run the command below.

```sh
cargo test --locked -p freely-desktop --features ami-product-benchmark,whisper-local \
  --bin phase2_soak --bin spike_a_stt --bin ami_product_timing
```

Use `bash Benchmarks/STT/run.sh --help` to list commands. The wrapper changes into this directory, so use absolute paths for input and output files. Give each run a fresh private directory. Keep audio, hypotheses, reviewed labels, captures, credentials and model weights out of commits. See [corpus preparation and attribution](release-corpus.md) and [full measurement procedures](../../docs/benchmarks.md) before collecting evidence.
