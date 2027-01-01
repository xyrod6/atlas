# Third-party notices

Atlas downloads or bundles the following models and libraries, which keep their own licenses.

## Models

| | License | Notes |
|---|---|---|
| [Sleight-2B](https://huggingface.co/xyrod6/Sleight-2B) | [Apache-2.0](https://www.apache.org/licenses/LICENSE-2.0) | Fine-tuned from Qwen3.5-2B. Downloaded from `xyrod6/Sleight-2B-MLX`. |
| [Parakeet TDT 0.6B v3](https://huggingface.co/nvidia/parakeet-tdt-0.6b-v3) by NVIDIA | [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/) | Speech to text. Atlas downloads the version that the sherpa-onnx project converted to ONNX and quantised to 8 bits (`csukuangfj/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8`). NVIDIA does not endorse Atlas. |
| [Silero VAD](https://github.com/snakers4/silero-vad) | MIT | Speech detection. Bundled. |

## Built into the app

| | License |
|---|---|
| [sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx), with kaldi-native-fbank, kaldi-decoder, kaldifst, OpenFst, simple-sentencepiece and KISS FFT | Apache-2.0, BSD-3-Clause |
| [ONNX Runtime](https://github.com/microsoft/onnxruntime) | MIT |
| [Tauri](https://tauri.app) and the other Rust and JavaScript packages | Mostly MIT or Apache-2.0 |

The full list, with each package's copyright line and license text, is in `THIRD-PARTY-LICENSES.txt`. `scripts/licenses.sh` writes it, and the app carries it: *Settings › About*.

## Downloaded when you install the fast model

| | License |
|---|---|
| [uv](https://github.com/astral-sh/uv) | MIT or Apache-2.0 |
| [Python](https://www.python.org), from [python-build-standalone](https://github.com/astral-sh/python-build-standalone) | PSF-2.0 |
| [MLX](https://github.com/ml-explore/mlx) and [mlx-lm](https://github.com/ml-explore/mlx-lm) | MIT |
| [Transformers](https://github.com/huggingface/transformers) and [Tokenizers](https://github.com/huggingface/tokenizers) | Apache-2.0 |
| [NumPy](https://numpy.org) | BSD-3-Clause |

These and the packages they need are listed with their versions in `src-tauri/crates/install/assets/requirements.lock`.
