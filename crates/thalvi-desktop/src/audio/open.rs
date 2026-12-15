//! Opening a capture stream: the config it asks for, the callback it runs and why it did not open.

use std::sync::Arc;

use cpal::traits::DeviceTrait;
use cpal::{
    ErrorKind, FromSample, SampleFormat, SizedSample, Stream, StreamConfig, SupportedStreamConfig,
    SupportedStreamConfigRange,
};

use super::{AudioError, FORMATS, OPEN_TIMEOUT, PREFERRED_RATE, Sink};

pub(super) fn build_stream(
    device: &cpal::Device,
    chosen: &SupportedStreamConfig,
    sink: Sink,
) -> Result<Stream, cpal::Error> {
    let config: StreamConfig = chosen.config();
    let shared = Arc::clone(&sink.shared);
    let on_error = move |error| shared.report(error);
    match chosen.sample_format() {
        SampleFormat::F32 => build::<f32>(device, config, sink, on_error),
        SampleFormat::I16 => build::<i16>(device, config, sink, on_error),
        SampleFormat::I32 => build::<i32>(device, config, sink, on_error),
        SampleFormat::U16 => build::<u16>(device, config, sink, on_error),
        SampleFormat::F64 => build::<f64>(device, config, sink, on_error),
        other => Err(cpal::Error::with_message(
            ErrorKind::UnsupportedConfig,
            format!("microphone sample format {other} is not supported"),
        )),
    }
}

fn build<T>(
    device: &cpal::Device,
    config: StreamConfig,
    mut sink: Sink,
    on_error: impl FnMut(cpal::Error) + Send + 'static,
) -> Result<Stream, cpal::Error>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    device.build_input_stream(
        config,
        move |data: &[T], info| {
            let stamp = info.timestamp();
            sink.feed(data, stamp.callback, stamp.capture);
        },
        on_error,
        Some(OPEN_TIMEOUT),
    )
}

/// Picks the fewest channels at 48 kHz in a format we convert, else the device default.
pub(super) fn pick_config(
    ranges: Vec<SupportedStreamConfigRange>,
    default: SupportedStreamConfig,
) -> SupportedStreamConfig {
    ranges
        .into_iter()
        .filter_map(|range| range.try_with_sample_rate(PREFERRED_RATE))
        .filter_map(|config| {
            let rank = FORMATS.iter().position(|f| *f == config.sample_format())?;
            Some((config.channels(), rank, config))
        })
        .min_by_key(|(channels, rank, _)| (*channels, *rank))
        .map_or(default, |(_, _, config)| config)
}

/// Why a device did not open: the user's error, the step that failed and the backend's own words.
pub(super) struct StartFailure {
    pub(super) error: AudioError,
    pub(super) stage: &'static str,
    pub(super) cause: Option<cpal::Error>,
}

impl StartFailure {
    pub(super) fn at(stage: &'static str) -> impl FnOnce(cpal::Error) -> Self {
        move |cause| Self {
            error: AudioError::from_open(cause.clone()),
            stage,
            cause: Some(cause),
        }
    }
}

impl From<AudioError> for StartFailure {
    fn from(error: AudioError) -> Self {
        Self {
            error,
            stage: "find",
            cause: None,
        }
    }
}
