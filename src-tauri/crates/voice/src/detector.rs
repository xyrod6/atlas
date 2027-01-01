//! Speech or not, 32 ms at a time: Silero VAD v5 (see `models/README.md`), run by sherpa-onnx.

use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::recognizer::c_string;
use crate::{ffi, SAMPLE_RATE, WINDOW};

pub trait Detect {
    /// Whether somebody speaks in this window of `WINDOW` samples, the next one of the sound heard so far.
    fn speech(&mut self, window: &[f32]) -> bool;
    /// What comes next has nothing to do with what was heard before.
    fn reset(&mut self);
}

impl Detect for Box<dyn Detect> {
    fn speech(&mut self, window: &[f32]) -> bool {
        (**self).speech(window)
    }
    fn reset(&mut self) {
        (**self).reset();
    }
}

const MODEL: &[u8] = include_bytes!("../models/silero_vad.onnx");
/// Speech begins above this probability, and goes on as long as it stays above this less 0.15: a word that trails off
/// is not cut.
const THRESHOLD: f32 = 0.5;
/// The model wants the end of the window before in front of each one.
const CONTEXT: usize = 64;
/// Without some quiet before it, the model misses most of a word that begins at once.
const WARM_UP: usize = 10 * WINDOW;

pub struct Silero {
    detector: *const ffi::Opaque<ffi::IsDetector>,
}

// SAFETY: the library allows a detector to be used from any thread, one call at a time; `&mut self` sees to that.
unsafe impl Send for Silero {}

impl Silero {
    pub fn load() -> Result<Self, String> {
        // The library reads the model from a file only.
        let file = ModelFile::write().map_err(|e| format!("no room for a small file: {e}"))?;
        let model = c_string(&file.0)?;
        // SAFETY: a null pointer and a zero are valid values of every field and mean its default.
        let mut config: ffi::DetectorConfig = unsafe { std::mem::zeroed() };
        config.silero.model = model.as_ptr();
        config.silero.threshold = THRESHOLD;
        config.silero.window_size = WINDOW as i32;
        // The library's own cutting into utterances is not used: each window is asked for by itself. Less than a sample,
        // because zero would mean the default of half a second.
        config.silero.min_silence_duration = 1e-5;
        config.silero.min_speech_duration = 1e-5;
        config.silero.max_speech_duration = 3_600.0;
        config.sample_rate = SAMPLE_RATE as i32;
        config.num_threads = 1;
        config.provider = c"cpu".as_ptr();
        // SAFETY: the string lives until after the call, which copies it.
        let detector = unsafe { ffi::SherpaOnnxCreateVoiceActivityDetector(&config, 60.0) };
        if detector.is_null() {
            return Err("the speech detection does not load".into());
        }
        let mut loaded = Self { detector };
        loaded.reset();
        Ok(loaded)
    }

    fn accept(&mut self, samples: &[f32]) {
        // SAFETY: the detector is alive, and the samples outlive the call.
        unsafe {
            ffi::SherpaOnnxVoiceActivityDetectorAcceptWaveform(
                self.detector,
                samples.as_ptr(),
                samples.len() as i32,
            );
        }
    }
}

impl Detect for Silero {
    fn speech(&mut self, window: &[f32]) -> bool {
        debug_assert_eq!(window.len(), WINDOW);
        self.accept(window);
        // SAFETY: the detector is alive. The utterances it cuts out are thrown away.
        unsafe {
            ffi::SherpaOnnxVoiceActivityDetectorClear(self.detector);
            ffi::SherpaOnnxVoiceActivityDetectorDetected(self.detector) != 0
        }
    }

    fn reset(&mut self) {
        // SAFETY: the detector is alive.
        unsafe { ffi::SherpaOnnxVoiceActivityDetectorReset(self.detector) };
        self.accept(&[0.0; CONTEXT + WARM_UP]);
    }
}

impl Drop for Silero {
    fn drop(&mut self) {
        // SAFETY: made by the library and destroyed once.
        unsafe { ffi::SherpaOnnxDestroyVoiceActivityDetector(self.detector) }
    }
}

/// The model in a file of the user's own temporary folder, for as long as it takes to read it.
struct ModelFile(PathBuf);

impl ModelFile {
    fn write() -> std::io::Result<Self> {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let name = format!("atlas-speech-{}-{count}.onnx", std::process::id());
        let path = std::env::temp_dir().join(name);
        // One that an earlier process of the same number left behind.
        let _ = fs::remove_file(&path);
        // Nobody else's file, and no link to one.
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        let written = Self(path);
        file.write_all(MODEL)?;
        Ok(written)
    }
}

impl Drop for ModelFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
