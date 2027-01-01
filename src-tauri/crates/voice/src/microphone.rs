//! The microphone of this Mac, at 16 kHz and in one channel, and whether Atlas may use it.

use std::any::Any;

use block2::RcBlock;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use objc2::runtime::Bool;
use objc2_av_foundation::{AVAuthorizationStatus, AVCaptureDevice, AVMediaTypeAudio};

use crate::resample::Resampler;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permission {
    Granted,
    Denied,
    /// The person has not been asked yet.
    Undetermined,
}

/// Whether Atlas may use the microphone. Asks nobody and opens nothing.
pub fn permission() -> Permission {
    // SAFETY: a constant of the system, and a call that only reads.
    let status = unsafe {
        AVMediaTypeAudio.map(|audio| AVCaptureDevice::authorizationStatusForMediaType(audio))
    };
    match status {
        Some(AVAuthorizationStatus::Authorized) => Permission::Granted,
        Some(AVAuthorizationStatus::NotDetermined) => Permission::Undetermined,
        _ => Permission::Denied,
    }
}

/// Lets macOS ask the person, which it does only the first time. `answer` is called on a thread of the system. The
/// program needs an `NSMicrophoneUsageDescription`, without one macOS ends it here.
pub fn request_permission(answer: impl Fn(Permission) + Send + 'static) {
    let told = RcBlock::new(move |_granted: Bool| answer(permission()));
    // SAFETY: a constant of the system; the block is copied by the call and may run on any thread (`Send`).
    unsafe {
        if let Some(audio) = AVMediaTypeAudio {
            AVCaptureDevice::requestAccessForMediaType_completionHandler(audio, &told);
        }
    }
}

/// What an open microphone hands over.
pub enum Sound {
    /// 16 kHz, one channel.
    Samples(Vec<f32>),
    /// The device is gone; nothing more comes.
    Lost,
}

pub enum Refusal {
    Permission,
    /// No device, or it does not start.
    Device(String),
}

/// Where the sound comes from: the microphone, or a made-up one in the tests.
pub trait Source {
    /// Opens it. It is open for as long as what comes back is kept. `hand_over` is called on a thread for sound and must
    /// not block.
    fn open(
        &mut self,
        hand_over: Box<dyn Fn(Sound) + Send + Sync>,
    ) -> Result<Box<dyn Any + Send>, Refusal>;
}

/// The input device that is chosen in the system settings.
pub struct Microphone;

impl Source for Microphone {
    fn open(
        &mut self,
        hand_over: Box<dyn Fn(Sound) + Send + Sync>,
    ) -> Result<Box<dyn Any + Send>, Refusal> {
        // Without it macOS would hand over silence and say nothing.
        if permission() != Permission::Granted {
            return Err(Refusal::Permission);
        }
        let device = cpal::default_host()
            .default_input_device()
            .ok_or_else(|| Refusal::Device("there is none".into()))?;
        let config = device
            .default_input_config()
            .map_err(|e| Refusal::Device(e.to_string()))?;
        let channels = usize::from(config.channels()).max(1);
        let mut resampler =
            Resampler::new(config.sample_rate() as usize).map_err(Refusal::Device)?;
        let hand_over = std::sync::Arc::new(hand_over);
        let gone = hand_over.clone();
        let stream = device
            .build_input_stream(
                &config.into(),
                move |data: &[f32], _: &cpal::InputCallbackInfo| {
                    let samples = resampler.push(&one_channel(data, channels));
                    if !samples.is_empty() {
                        hand_over(Sound::Samples(samples));
                    }
                },
                move |error| {
                    // A hiccup of the sound system is not the end of the device.
                    if matches!(
                        error,
                        cpal::StreamError::DeviceNotAvailable
                            | cpal::StreamError::StreamInvalidated
                    ) {
                        gone(Sound::Lost);
                    }
                },
                None,
            )
            .map_err(|e| Refusal::Device(e.to_string()))?;
        stream.play().map_err(|e| Refusal::Device(e.to_string()))?;
        Ok(Box::new(stream))
    }
}

/// The mean of the channels.
fn one_channel(data: &[f32], channels: usize) -> Vec<f32> {
    data.chunks_exact(channels)
        .map(|frame| frame.iter().sum::<f32>() / channels as f32)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channels_are_averaged_and_half_a_frame_is_dropped() {
        assert_eq!(one_channel(&[0.5, 0.1], 1), [0.5, 0.1]);
        assert_eq!(one_channel(&[1.0, 0.0, 0.5, 0.5, 9.0], 2), [0.5, 0.5]);
    }

    /// Reads the system's own record; no microphone is opened and nobody is asked.
    #[test]
    fn the_permission_can_be_read() {
        let _ = permission();
    }
}
