//! Speech to text: Parakeet, run by sherpa-onnx on the processor of this Mac.

use std::ffi::{CStr, CString};
use std::path::Path;
use std::ptr;

use crate::{ffi, model, SAMPLE_RATE};

pub trait Recognize {
    /// The words in `clip`, or nothing when there are none.
    fn words(&mut self, clip: &[f32]) -> Result<String, String>;
}

/// Quiet put before and after a clip (0.5 s): of a clip that begins or ends close to the speech the model loses words.
const PAD_SAMPLES: usize = SAMPLE_RATE / 2;
/// The first run is the slowest; this much quiet takes it at the start.
const WARM_UP_SAMPLES: usize = SAMPLE_RATE;

pub struct Parakeet {
    recognizer: *const ffi::Opaque<ffi::IsRecognizer>,
}

// SAFETY: the library allows a recognizer to be used from any thread, one call at a time; `&mut self` sees to that.
unsafe impl Send for Parakeet {}

impl Parakeet {
    /// Loads the model (about 1.1 GB of memory, a second or two). The files have to be those of `model::FILES`: the
    /// library ends the process on a damaged one, so whoever downloads them checks their fingerprints.
    pub fn load(dir: &Path) -> Result<Self, String> {
        let path = |name: &str| -> Result<CString, String> {
            let path = dir.join(name);
            let size = std::fs::metadata(&path).map(|m| m.len()).ok();
            if size != model::FILES.iter().find(|f| f.name == name).map(|f| f.size) {
                return Err(format!("{name} is missing or not complete"));
            }
            c_string(&path)
        };
        let (encoder, decoder) = (path(model::ENCODER)?, path(model::DECODER)?);
        let (joiner, tokens) = (path(model::JOINER)?, path(model::TOKENS)?);
        // SAFETY: a null pointer and a zero are valid values of every field and mean its default.
        let mut config: ffi::RecognizerConfig = unsafe { std::mem::zeroed() };
        config.sample_rate = SAMPLE_RATE as i32;
        config.encoder = encoder.as_ptr();
        config.decoder = decoder.as_ptr();
        config.joiner = joiner.as_ptr();
        config.tokens = tokens.as_ptr();
        config.num_threads = threads();
        config.provider = c"cpu".as_ptr();
        config.model_type = c"nemo_transducer".as_ptr();
        config.decoding_method = c"greedy_search".as_ptr();
        // SAFETY: the strings live until after the call, which copies them.
        let recognizer = unsafe { ffi::SherpaOnnxCreateOfflineRecognizer(&config) };
        if recognizer.is_null() {
            return Err("the speech model does not load".into());
        }
        let mut loaded = Self { recognizer };
        loaded.run(&vec![0.0; WARM_UP_SAMPLES])?;
        Ok(loaded)
    }

    fn run(&mut self, samples: &[f32]) -> Result<String, String> {
        let count = i32::try_from(samples.len()).map_err(|_| "the clip is too long")?;
        // SAFETY: the recognizer is alive, every pointer is checked before it is used, what is made is destroyed, and the
        // text is copied before its result goes.
        unsafe {
            let stream = ffi::SherpaOnnxCreateOfflineStream(self.recognizer);
            if stream.is_null() {
                return Err("the speech model does not start".into());
            }
            let rate = SAMPLE_RATE as i32;
            ffi::SherpaOnnxAcceptWaveformOffline(stream, rate, samples.as_ptr(), count);
            ffi::SherpaOnnxDecodeOfflineStream(self.recognizer, stream);
            let result = ffi::SherpaOnnxGetOfflineStreamResult(stream);
            let text = match result.as_ref().map(|r| r.text) {
                Some(text) if !text.is_null() => {
                    Ok(CStr::from_ptr(text).to_string_lossy().trim().to_string())
                }
                _ => Err("the speech model gave no answer".to_string()),
            };
            if !result.is_null() {
                ffi::SherpaOnnxDestroyOfflineRecognizerResult(result);
            }
            ffi::SherpaOnnxDestroyOfflineStream(stream);
            text
        }
    }
}

impl Recognize for Parakeet {
    fn words(&mut self, clip: &[f32]) -> Result<String, String> {
        let mut padded = vec![0.0; clip.len() + 2 * PAD_SAMPLES];
        padded[PAD_SAMPLES..][..clip.len()].copy_from_slice(clip);
        self.run(&padded)
    }
}

impl Drop for Parakeet {
    fn drop(&mut self) {
        // SAFETY: made by the library, destroyed once, no stream of it is left.
        unsafe { ffi::SherpaOnnxDestroyOfflineRecognizer(self.recognizer) }
    }
}

/// One thread for each fast core: the slow ones hold the others up.
fn threads() -> i32 {
    let mut cores: i32 = 0;
    let mut size = size_of::<i32>();
    // SAFETY: the name ends in a null, and the answer is an `int` that is written into `cores`.
    let found = unsafe {
        libc::sysctlbyname(
            c"hw.perflevel0.physicalcpu".as_ptr(),
            (&raw mut cores).cast(),
            &mut size,
            ptr::null_mut(),
            0,
        )
    };
    if found == 0 {
        cores.clamp(2, 8)
    } else {
        4
    }
}

pub(crate) fn c_string(path: &Path) -> Result<CString, String> {
    use std::os::unix::ffi::OsStrExt;
    CString::new(path.as_os_str().as_bytes())
        .map_err(|_| "the folder has an impossible name".into())
}
