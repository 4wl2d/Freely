# Third-party code and model notices

The Rust desktop builds use system frameworks and the dependencies recorded in Cargo.lock and their package inventories. Model weights are distributed separately. Code licenses do not automatically cover model weights.

## Earlier Swift preview

These notices cover the original FluidAudio integration. The desktop application runs Parakeet through Core ML or ONNX Runtime directly.

| Component | Pinned version/revision | License and attribution | Distribution |
| --- | --- | --- | --- |
| FluidAudio | 0.15.6 / 4dbf4f9f9a5ff3a53ade848d7ba4e3df13db859b | Apache-2.0; FluidInference and contributors | Linked native Swift implementation. Full license bundled in Resources/Licenses. |
| NemoTextProcessing / text-processing-rs | 0.3.0 / 27d75c401c225771fc16053dc551a887c2fbfc50 | Apache-2.0; Copyright 2026 FluidInference; derived NVIDIA NeMo Text Processing | Upstream FluidAudio transitive binary; full upstream license/NOTICE and dependency notice bundled. |
| NVIDIA NeMo text-processing grammar data | 1f1263579fe57ba7ed783cad3dddee710fcc5064 (upstream declaration) | Apache-2.0; NVIDIA CORPORATION & AFFILIATES | Embedded in NemoTextProcessing dependency; no extra runtime download. |
| rustfst, flate2 and Rust transitive dependencies | as built by text-processing-rs 0.3.0 | MIT/Apache-2.0 per pinned upstream notice | Transitive static dependency; see bundled notices. |
| fastcluster | version embedded by FluidAudio 0.15.6 | BSD-style license; Daniel Müllner / Google | Upstream C++ wrapper compiled with FluidAudio; license bundled. |
| VBx-derived clustering implementation | as embedded by FluidAudio 0.15.6 | Upstream bundled license | Not used by the meeting pipeline; notice retained for linked dependency completeness. |

## Desktop dependencies and models

| Component | Pinned version/revision | License and attribution | Distribution |
| --- | --- | --- | --- |
| NVIDIA Parakeet TDT 0.6B v3, FluidInference Core ML conversion | HF 7dd20fe6b1797d35f5e3307e8b1732d9a178edfe | CC BY 4.0; NVIDIA and FluidInference | 483,105,645 bytes across 21 verified files downloaded into Application Support, excluded from app bundle/Git. |
| NVIDIA Parakeet TDT 0.6B v3, sherpa-onnx INT8 export | [Windows manifest](crates/freely-platform-win/models/parakeet-v3-sherpa-onnx-int8.json) · `ed5d745623472f97cfc2e6c2916ee248798fc5a8` | [CC BY 4.0](https://huggingface.co/csukuangfj/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8) · NVIDIA and the sherpa-onnx contributors | Windows model download |
| NeMo 128-bin preprocessor, ONNX-ASR export | [Windows manifest](crates/freely-platform-win/models/nemo128-onnx.json) · `8f23f0c03c8761650bdb5b40aaf3e40d2c15f1ce` | [MIT](https://github.com/istupakov/onnx-asr/blob/main/LICENSE) · Ilya Stupakov | Separate Windows preprocessor download |
| Whisper multilingual weights in whisper.cpp format | [Model catalog](crates/freely-stt/models/whisper-cpu.json) · `5359861c739e955e79d9a303bcbc70fb988958b1` | [MIT](https://huggingface.co/ggerganov/whisper.cpp) · OpenAI and the whisper.cpp contributors | Optional verified CPU model download on both platforms |
| whisper-rs and whisper-rs-sys | 0.16.0 and 0.15.0 | Unlicense | Rust bindings linked into Freely. Full license bundled in `Resources/Licenses/Whisper-LICENSES.txt`. |
| whisper.cpp and ggml CPU | whisper.cpp 1.8.3 bundled by whisper-rs-sys 0.15.0 | MIT; the ggml authors | Native implementation linked into Freely. Full license bundled in `Resources/Licenses/Whisper-LICENSES.txt`. |
| AccessKit and Windows UI Automation adapter | 0.25.2, consumer 0.39.3, Windows adapter 0.35.3 | MIT; the AccessKit authors | Linked into Freely on Windows. The upstream MIT license is bundled in `Resources/Licenses/AccessKit-MIT.txt`. |
| ONNX Runtime | Pinned Microsoft.ML.OnnxRuntime NuGet version and archive SHA-256 in the Windows component inventory | MIT; Microsoft Corporation | Windows app-local runtime DLLs. License and third-party notices bundled as `Resources/Licenses/ONNX-Runtime-LICENSE.txt` and `ONNX-Runtime-ThirdPartyNotices.txt`. [NuGet package](https://www.nuget.org/packages/microsoft.ml.onnxruntime/) |
| Microsoft Visual C++ Runtime | Visual Studio redistributable version recorded in the Windows component inventory | [Microsoft Visual Studio redistribution terms](https://learn.microsoft.com/en-us/cpp/windows/redistributing-visual-cpp-files) | Windows app-local runtime DLLs from the Visual Studio REDIST directory. |

The TDT manifest is [Resources/Models/macos-parakeet-v3.json](Resources/Models/macos-parakeet-v3.json). Actual encoder metadata reports mixed Float16/6-bit palettization under FluidAudio's `.int8` selector; the model is not uniformly INT8. Source and license: [pinned model card](https://huggingface.co/FluidInference/parakeet-tdt-0.6b-v3-coreml/blob/7dd20fe6b1797d35f5e3307e8b1732d9a178edfe/README.md), [CC BY 4.0 legal code](https://creativecommons.org/licenses/by/4.0/legalcode).

## Comparison benchmarks

The [standalone speech package](Benchmarks/STT/Package.resolved) currently pins FluidAudio 0.18.6, WhisperKit 1.1.1 and swift-argument-parser 1.8.2. These libraries are used to compare recognition backends. The earlier evaluations used WhisperKit 1.1.0 (MIT), whisper.cpp 1.9.3 (MIT), parakeet-mlx 0.5.2 (Apache-2.0), MLX and their evaluation weights. [Candidate versions and model licenses](Benchmarks/STT/candidate-versions.json) record the historical inputs. EOU weights use NVIDIA Open Model License and do not inherit the TDT license.

The natural benchmark corpus is AMI EN2001a, attributed to the AMI Consortium, University of Edinburgh and partner institutions, licensed CC BY 4.0. Manual annotations 1.6.2 and exact audio hashes are pinned in the corpus manifests. Downloaded audio and generated derivatives are kept outside Git; the shipped app contains no meeting recordings. See [AMI download and license](https://groups.inf.ed.ac.uk/ami/download/).

The placeholder application icon is an original simple vector drawing generated by `script/generate_icon.swift`. The original application source is licensed under [Apache-2.0](LICENSE), selected by the repository owner for publication. Third-party code, models and benchmark data retain the licenses listed above.
