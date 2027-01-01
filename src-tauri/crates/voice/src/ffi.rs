//! The part of the C interface of sherpa-onnx 1.13.8 (`sherpa-onnx/c-api/c-api.h`, Apache-2.0) that is used here. The
//! layout of the settings has to be that of the linked version; `layout_is_that_of_the_header` pins it.
//!
//! A setting that is null or zero means its default. Everything not used here is therefore only room that stays zero.

use std::ffi::{c_char, c_float, c_int};
use std::marker::{PhantomData, PhantomPinned};

/// Something the library owns.
#[repr(C)]
pub struct Opaque<T> {
    _data: [u8; 0],
    _what: PhantomData<(T, *mut u8, PhantomPinned)>,
}
pub struct IsRecognizer;
pub struct IsStream;
pub struct IsDetector;

#[repr(C)]
pub struct RecognizerConfig {
    pub sample_rate: c_int,
    pub feature_dim: c_int,
    pub encoder: *const c_char,
    pub decoder: *const c_char,
    pub joiner: *const c_char,
    /// Settings of other kinds of models.
    _other_models: [u64; 9],
    pub tokens: *const c_char,
    pub num_threads: c_int,
    pub debug: c_int,
    pub provider: *const c_char,
    pub model_type: *const c_char,
    /// Settings of other kinds of models, and the language model.
    _more_models: [u64; 49],
    pub decoding_method: *const c_char,
    /// Settings of beam search, and replacement rules.
    _rules: [u64; 9],
}

#[repr(C)]
pub struct SileroConfig {
    pub model: *const c_char,
    pub threshold: c_float,
    pub min_silence_duration: c_float,
    pub min_speech_duration: c_float,
    pub window_size: c_int,
    pub max_speech_duration: c_float,
}

#[repr(C)]
pub struct DetectorConfig {
    pub silero: SileroConfig,
    pub sample_rate: c_int,
    pub num_threads: c_int,
    pub provider: *const c_char,
    pub debug: c_int,
    /// Settings of another kind of model.
    _ten: [u64; 4],
}

/// The beginning of a result; the library makes it and takes it back, so the rest need not be known.
#[repr(C)]
pub struct RecognizerResult {
    pub text: *const c_char,
}

extern "C" {
    pub fn SherpaOnnxCreateOfflineRecognizer(
        config: *const RecognizerConfig,
    ) -> *const Opaque<IsRecognizer>;
    pub fn SherpaOnnxDestroyOfflineRecognizer(recognizer: *const Opaque<IsRecognizer>);
    pub fn SherpaOnnxCreateOfflineStream(
        recognizer: *const Opaque<IsRecognizer>,
    ) -> *const Opaque<IsStream>;
    pub fn SherpaOnnxDestroyOfflineStream(stream: *const Opaque<IsStream>);
    pub fn SherpaOnnxAcceptWaveformOffline(
        stream: *const Opaque<IsStream>,
        sample_rate: c_int,
        samples: *const c_float,
        n: c_int,
    );
    pub fn SherpaOnnxDecodeOfflineStream(
        recognizer: *const Opaque<IsRecognizer>,
        stream: *const Opaque<IsStream>,
    );
    pub fn SherpaOnnxGetOfflineStreamResult(
        stream: *const Opaque<IsStream>,
    ) -> *const RecognizerResult;
    pub fn SherpaOnnxDestroyOfflineRecognizerResult(result: *const RecognizerResult);

    pub fn SherpaOnnxCreateVoiceActivityDetector(
        config: *const DetectorConfig,
        buffer_size_in_seconds: c_float,
    ) -> *const Opaque<IsDetector>;
    pub fn SherpaOnnxDestroyVoiceActivityDetector(detector: *const Opaque<IsDetector>);
    pub fn SherpaOnnxVoiceActivityDetectorAcceptWaveform(
        detector: *const Opaque<IsDetector>,
        samples: *const c_float,
        n: c_int,
    );
    pub fn SherpaOnnxVoiceActivityDetectorDetected(detector: *const Opaque<IsDetector>) -> c_int;
    pub fn SherpaOnnxVoiceActivityDetectorClear(detector: *const Opaque<IsDetector>);
    pub fn SherpaOnnxVoiceActivityDetectorReset(detector: *const Opaque<IsDetector>);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    /// The numbers are `sizeof` and `offsetof` of the structs in the C header of 1.13.8 (arm64).
    #[test]
    fn layout_is_that_of_the_header() {
        assert_eq!(size_of::<RecognizerConfig>(), 608);
        assert_eq!(offset_of!(RecognizerConfig, encoder), 8);
        assert_eq!(offset_of!(RecognizerConfig, tokens), 8 + 96);
        assert_eq!(offset_of!(RecognizerConfig, num_threads), 8 + 104);
        assert_eq!(offset_of!(RecognizerConfig, provider), 8 + 112);
        assert_eq!(offset_of!(RecognizerConfig, model_type), 8 + 120);
        assert_eq!(offset_of!(RecognizerConfig, decoding_method), 528);

        assert_eq!(size_of::<DetectorConfig>(), 88);
        assert_eq!(offset_of!(DetectorConfig, sample_rate), 32);
        assert_eq!(offset_of!(DetectorConfig, provider), 40);
        assert_eq!(offset_of!(DetectorConfig, debug), 48);
        assert_eq!(offset_of!(DetectorConfig, _ten), 56);
    }
}
