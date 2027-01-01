//! What has to be downloaded before Atlas can hear, and whom it is from.

/// One file of the speech model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModelFile {
    pub name: &'static str,
    pub size: u64,
    /// SHA-256 in lower-case hex.
    pub sha256: &'static str,
}

/// The Hugging Face repository of the model.
pub const REPO: &str = "csukuangfj/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8";
/// The commit of the repository the files are taken from. Later ones hold another encoder, which was not tried here.
pub const REVISION: &str = "ed5d745623472f97cfc2e6c2916ee248798fc5a8";

pub(crate) const ENCODER: &str = "encoder.int8.onnx";
pub(crate) const DECODER: &str = "decoder.int8.onnx";
pub(crate) const JOINER: &str = "joiner.int8.onnx";
pub(crate) const TOKENS: &str = "tokens.txt";

/// Every file, the small ones first. Nothing else of the repository is needed.
pub const FILES: [ModelFile; 4] = [
    ModelFile {
        name: TOKENS,
        size: 93_939,
        sha256: "d58544679ea4bc6ac563d1f545eb7d474bd6cfa467f0a6e2c1dc1c7d37e3c35d",
    },
    ModelFile {
        name: JOINER,
        size: 6_355_277,
        sha256: "cbd02f3696e9944970111fb439d9c3fd365a80374565f13f2b9c7007d253fc98",
    },
    ModelFile {
        name: DECODER,
        size: 11_845_274,
        sha256: "0222a86147299d4dee90edf95b6d13827edb42ad8b7c9cf0b2582f030937c0b5",
    },
    ModelFile {
        name: ENCODER,
        size: 652_282_294,
        sha256: "1afbe69c1ffdabee94755f42e4daf1d93549131a3da11356bda84fcef0f2c479",
    },
];

/// Something by others that is in Atlas or is downloaded by it, for the About page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Credit {
    pub name: &'static str,
    pub licence: &'static str,
    pub url: &'static str,
    /// What the licence wants said.
    pub text: &'static str,
}

/// The model's comes first: CC BY 4.0 wants its author, its licence and the changes to be named where people see it.
pub const CREDITS: [Credit; 4] = [
    Credit {
        name: "Parakeet TDT 0.6B v3",
        licence: "CC BY 4.0",
        url: "https://huggingface.co/nvidia/parakeet-tdt-0.6b-v3",
        text: "Speech recognition uses Parakeet TDT 0.6B v3 by NVIDIA, licensed under CC BY 4.0 \
               (https://creativecommons.org/licenses/by/4.0/). The sherpa-onnx project converted it to ONNX and \
               quantised it to 8 bits. NVIDIA does not endorse Atlas.",
    },
    Credit {
        name: "Silero VAD v5",
        licence: "MIT",
        url: "https://github.com/snakers4/silero-vad",
        text: "Copyright (c) 2020-present Silero Team",
    },
    Credit {
        name: "sherpa-onnx 1.13.8",
        licence: "Apache-2.0",
        url: "https://github.com/k2-fsa/sherpa-onnx",
        text: "Copyright (c) Xiaomi Corporation and the sherpa-onnx authors. Contains kaldi-native-fbank, \
               kaldi-decoder, kaldifst, OpenFst and simple-sentencepiece (Apache-2.0) and KISS FFT (BSD-3-Clause, \
               Copyright (c) 2003-2010 Mark Borgerding).",
    },
    Credit {
        name: "ONNX Runtime",
        licence: "MIT",
        url: "https://github.com/microsoft/onnxruntime",
        text: "Copyright (c) Microsoft Corporation",
    },
];

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    #[test]
    fn every_file_is_pinned() {
        assert_eq!(REVISION.len(), 40);
        for file in FILES {
            assert!(file.size > 0, "{}", file.name);
            assert_eq!(file.sha256.len(), 64, "{}", file.name);
            let hex = |c: char| c.is_ascii_digit() || ('a'..='f').contains(&c);
            assert!(file.sha256.chars().all(hex), "{}", file.name);
            assert!(!file.name.contains('/'), "{}", file.name);
        }
        assert_eq!(FILES.iter().map(|f| f.size).sum::<u64>(), 670_576_784);
    }

    #[test]
    #[ignore = "needs the speech model: ATLAS_SPEECH_MODEL names its folder"]
    fn the_model_that_is_tested_is_the_pinned_one() {
        for file in FILES {
            let mut hash = Sha256::new();
            let path = crate::tests::model_dir().join(file.name);
            std::io::copy(&mut std::fs::File::open(path).unwrap(), &mut hash).unwrap();
            let found: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
            assert_eq!(found, file.sha256, "{}", file.name);
        }
    }
}
