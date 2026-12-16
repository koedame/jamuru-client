//! The sample format a device is opened in, and the conversion to and from the
//! `f32` the rest of the engine works in.
//!
//! A device that offers `f32` is opened in it and the callback sees the
//! device's buffer as is. A device that offers only integers (most cheap USB
//! audio interfaces, opened straight through ALSA's `hw:`) is opened in the
//! widest integer format it has, and each period is converted in the
//! callback, into and out of a scratch buffer that is sized once.

use cpal::{
    FromSample, InputCallbackInfo, OutputCallbackInfo, SampleFormat, SizedSample,
    SupportedStreamConfigRange,
};

/// The formats the engine converts, widest first. `f32` leads: it needs no
/// conversion at all.
const PREFERRED: [SampleFormat; 4] = [
    SampleFormat::F32,
    SampleFormat::I32,
    SampleFormat::I24,
    SampleFormat::I16,
];

/// The format to open a stream with `channels` channels at `rate` Hz in: the
/// first of [`PREFERRED`] that `offered` has for that shape. `None` when the
/// device offers none of them (or does not say what it offers); the caller
/// then asks for `f32` and leaves the device to refuse.
pub(crate) fn format_to_open(
    offered: impl IntoIterator<Item = SupportedStreamConfigRange>,
    channels: u16,
    rate: u32,
) -> Option<SampleFormat> {
    let formats: Vec<SampleFormat> = offered
        .into_iter()
        .filter(|config| {
            config.channels() == channels
                && config.min_sample_rate() <= rate
                && rate <= config.max_sample_rate()
        })
        .map(|config| config.sample_format())
        .collect();
    PREFERRED
        .into_iter()
        .find(|format| formats.contains(format))
}

/// One period a device delivered as `T`, as the `f32` the engine works in
fn to_f32<T>(data: &[T], scratch: &mut Vec<f32>)
where
    T: SizedSample,
    f32: FromSample<T>,
{
    scratch.clear();
    scratch.extend(data.iter().map(|sample| f32::from_sample_(*sample)));
}

/// One period of `f32` as the `T` a device takes. Anything past full scale is
/// held at it, as the device would clip it anyway.
fn from_f32<T>(scratch: &[f32], data: &mut [T])
where
    T: SizedSample + FromSample<f32>,
{
    for (out, sample) in data.iter_mut().zip(scratch) {
        *out = T::from_sample_(sample.clamp(-1.0, 1.0));
    }
}

/// An input callback for a device that delivers `T`: converts each period to
/// `f32` in a scratch buffer and hands that to `deliver`.
pub(crate) fn converting_input<T>(
    mut deliver: impl FnMut(&[f32]) + Send + 'static,
    scratch_samples: usize,
) -> impl FnMut(&[T], &InputCallbackInfo) + Send + 'static
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let mut scratch: Vec<f32> = Vec::with_capacity(scratch_samples);
    move |data: &[T], _| {
        to_f32(data, &mut scratch);
        deliver(&scratch);
    }
}

/// An output callback for a device that takes `T`: has `fill` write the period
/// as `f32` into a scratch buffer, then converts it into the device's.
pub(crate) fn converting_output<T>(
    mut fill: impl FnMut(&mut [f32]) + Send + 'static,
    scratch_samples: usize,
) -> impl FnMut(&mut [T], &OutputCallbackInfo) + Send + 'static
where
    T: SizedSample + FromSample<f32>,
{
    let mut scratch: Vec<f32> = Vec::with_capacity(scratch_samples);
    move |data: &mut [T], _| {
        scratch.clear();
        scratch.resize(data.len(), 0.0);
        fill(&mut scratch);
        from_f32(&scratch, data);
    }
}

/// What a stream's format is called in the log
pub(crate) fn format_name(format: SampleFormat) -> &'static str {
    match format {
        SampleFormat::F32 => "f32",
        SampleFormat::I32 => "S32",
        SampleFormat::I24 => "S24",
        SampleFormat::I16 => "S16",
        _ => "other",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cpal::{SupportedBufferSize, I24};

    fn config(
        channels: u16,
        min: u32,
        max: u32,
        format: SampleFormat,
    ) -> SupportedStreamConfigRange {
        SupportedStreamConfigRange::new(channels, min, max, SupportedBufferSize::Unknown, format)
    }

    #[test]
    fn when_a_device_offers_f32_it_is_opened_in_f32() {
        let offered = [
            config(2, 8000, 96000, SampleFormat::I16),
            config(2, 8000, 96000, SampleFormat::F32),
        ];
        assert_eq!(format_to_open(offered, 2, 48000), Some(SampleFormat::F32));
    }

    #[test]
    fn when_a_device_offers_only_s16_it_is_opened_in_s16() {
        let offered = [config(2, 48000, 48000, SampleFormat::I16)];
        assert_eq!(format_to_open(offered, 2, 48000), Some(SampleFormat::I16));
    }

    #[test]
    fn when_a_device_offers_several_integer_formats_the_widest_is_opened() {
        let offered = [
            config(2, 48000, 48000, SampleFormat::I16),
            config(2, 48000, 48000, SampleFormat::I24),
        ];
        assert_eq!(format_to_open(offered, 2, 48000), Some(SampleFormat::I24));
        let offered = [
            config(2, 48000, 48000, SampleFormat::I16),
            config(2, 48000, 48000, SampleFormat::I32),
            config(2, 48000, 48000, SampleFormat::I24),
        ];
        assert_eq!(format_to_open(offered, 2, 48000), Some(SampleFormat::I32));
    }

    #[test]
    fn when_f32_is_offered_only_at_another_channel_count_the_format_of_this_one_is_opened() {
        let offered = [
            config(8, 48000, 48000, SampleFormat::F32),
            config(2, 48000, 48000, SampleFormat::I16),
        ];
        assert_eq!(format_to_open(offered, 2, 48000), Some(SampleFormat::I16));
    }

    #[test]
    fn when_f32_is_offered_only_at_another_rate_the_format_of_this_rate_is_opened() {
        let offered = [
            config(2, 96000, 96000, SampleFormat::F32),
            config(2, 48000, 48000, SampleFormat::I16),
        ];
        assert_eq!(format_to_open(offered, 2, 48000), Some(SampleFormat::I16));
    }

    #[test]
    fn when_a_device_says_nothing_or_offers_no_convertible_format_none_is_chosen() {
        assert_eq!(format_to_open([], 2, 48000), None);
        let offered = [config(2, 48000, 48000, SampleFormat::U8)];
        assert_eq!(format_to_open(offered, 2, 48000), None);
    }

    #[test]
    fn s16_input_reaches_the_engine_as_f32_in_the_same_order() {
        let mut scratch = Vec::new();
        to_f32::<i16>(&[0, i16::MIN, 16384, -16384], &mut scratch);
        assert_eq!(scratch, vec![0.0, -1.0, 0.5, -0.5]);
    }

    #[test]
    fn s16_input_at_the_positive_peak_is_within_one_step_of_full_scale() {
        let mut scratch = Vec::new();
        to_f32::<i16>(&[i16::MAX], &mut scratch);
        assert!((1.0 - scratch[0]).abs() <= 1.0 / 32768.0);
    }

    #[test]
    fn s24_and_s32_input_reach_the_engine_as_f32() {
        let mut scratch = Vec::new();
        to_f32::<i32>(&[i32::MIN, 0, 1 << 30], &mut scratch);
        assert_eq!(scratch, vec![-1.0, 0.0, 0.5]);
        to_f32::<I24>(
            &[I24::new(-(1 << 23)).unwrap(), I24::new(1 << 22).unwrap()],
            &mut scratch,
        );
        assert_eq!(scratch, vec![-1.0, 0.5]);
    }

    #[test]
    fn f32_output_reaches_an_s16_device_in_the_same_order() {
        let mut data = [1i16; 4];
        from_f32::<i16>(&[0.0, -1.0, 0.5, -0.5], &mut data);
        assert_eq!(data, [0, i16::MIN, 16384, -16384]);
    }

    #[test]
    fn output_past_full_scale_is_held_at_full_scale_not_wrapped() {
        let mut data = [0i16; 4];
        from_f32::<i16>(&[1.0, 1.5, -1.5, -1.0], &mut data);
        assert_eq!(data, [i16::MAX, i16::MAX, i16::MIN, i16::MIN]);
        let mut data = [0i32; 2];
        from_f32::<i32>(&[2.0, -2.0], &mut data);
        assert_eq!(data, [i32::MAX, i32::MIN]);
    }

    #[test]
    fn silence_stays_silence_in_every_converted_format() {
        let mut s16 = [7i16; 3];
        from_f32::<i16>(&[0.0; 3], &mut s16);
        let mut s32 = [7i32; 3];
        from_f32::<i32>(&[0.0; 3], &mut s32);
        let mut s24 = [I24::new(7).unwrap(); 3];
        from_f32::<I24>(&[0.0; 3], &mut s24);
        assert_eq!(s16, [0; 3]);
        assert_eq!(s32, [0; 3]);
        assert!(s24.iter().all(|sample| sample.inner() == 0));
    }

    #[test]
    fn a_converted_s16_period_comes_back_within_one_step() {
        let original: Vec<i16> = (-32768..=32767).step_by(257).collect();
        let mut scratch = Vec::new();
        to_f32(&original, &mut scratch);
        let mut back = vec![0i16; original.len()];
        from_f32(&scratch, &mut back);
        assert!(original.iter().zip(&back).all(|(a, b)| (a - b).abs() <= 1));
    }

    #[test]
    fn a_converting_callback_does_not_grow_its_scratch_after_the_first_period() {
        let mut scratch: Vec<f32> = Vec::with_capacity(128);
        let capacity = scratch.capacity();
        for _ in 0..4 {
            to_f32::<i16>(&[0i16; 128], &mut scratch);
        }
        assert_eq!(scratch.capacity(), capacity);
    }
}
