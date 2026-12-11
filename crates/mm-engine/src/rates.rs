//! Choosing and reporting device sample rates.

use anyhow::{anyhow, Result};
use cpal::traits::{DeviceTrait, HostTrait};

use crate::pick_host;

/// A span of sample rates a device accepts with a given channel count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SampleRateRange {
    pub channels: u16,
    pub min: u32,
    pub max: u32,
}

const COMMON_RATES: [u32; 11] = [
    8_000, 11_025, 16_000, 22_050, 32_000, 44_100, 48_000, 88_200, 96_000, 176_400, 192_000,
];

/// The usual rates (44.1, 48, 96 kHz and so on) that fall inside any range.
pub fn common_rates(ranges: &[SampleRateRange]) -> Vec<u32> {
    COMMON_RATES
        .into_iter()
        .filter(|&r| ranges.iter().any(|g| (g.min..=g.max).contains(&r)))
        .collect()
}

/// Index of the range to use for `rate`, preferring one with `channels`.
pub fn pick_range(ranges: &[SampleRateRange], channels: u16, rate: u32) -> Option<usize> {
    let fits = |g: &SampleRateRange| (g.min..=g.max).contains(&rate);
    ranges
        .iter()
        .position(|g| fits(g) && g.channels == channels)
        .or_else(|| ranges.iter().position(fits))
}

pub(crate) fn no_such_rate(what: &str, rate: u32, ranges: &[SampleRateRange]) -> anyhow::Error {
    let have = common_rates(ranges);
    anyhow!("{what} does not support {rate} Hz (common rates it does support: {have:?})")
}

fn ranges_of(it: impl Iterator<Item = cpal::SupportedStreamConfigRange>) -> Vec<SampleRateRange> {
    it.filter(|c| c.sample_format() == cpal::SampleFormat::F32)
        .map(|c| SampleRateRange {
            channels: c.channels(),
            min: c.min_sample_rate().0,
            max: c.max_sample_rate().0,
        })
        .collect()
}

pub(crate) fn output_ranges(device: &cpal::Device) -> Result<Vec<SampleRateRange>> {
    Ok(ranges_of(device.supported_output_configs()?))
}

pub(crate) fn input_ranges(device: &cpal::Device) -> Result<Vec<SampleRateRange>> {
    Ok(ranges_of(device.supported_input_configs()?))
}

/// Sample rates the default output device of `host` supports with `f32` samples.
pub fn output_sample_rates(host: Option<&str>) -> Result<Vec<SampleRateRange>> {
    let host = pick_host(host)?;
    let device = host
        .default_output_device()
        .ok_or_else(|| anyhow!("no default output device on {:?}", host.id()))?;
    output_ranges(&device)
}

/// Sample rates a named input device (or the host default) supports with `f32`
/// samples.
pub fn input_sample_rates(
    host: Option<&str>,
    device: Option<&str>,
) -> Result<Vec<SampleRateRange>> {
    let host = pick_host(host)?;
    let device = crate::input::find_input_device(&host, device)?;
    input_ranges(&device)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(channels: u16, min: u32, max: u32) -> SampleRateRange {
        SampleRateRange { channels, min, max }
    }

    #[test]
    fn common_rates_inside_ranges() {
        assert_eq!(common_rates(&[r(2, 44_100, 48_000)]), [44_100, 48_000]);
        assert_eq!(
            common_rates(&[r(2, 8_000, 8_000), r(1, 96_000, 192_000)]),
            [8_000, 96_000, 176_400, 192_000]
        );
        assert!(common_rates(&[]).is_empty());
    }

    #[test]
    fn pick_prefers_matching_channels() {
        let ranges = [r(1, 8_000, 96_000), r(2, 44_100, 48_000)];
        assert_eq!(pick_range(&ranges, 2, 48_000), Some(1));
        assert_eq!(pick_range(&ranges, 2, 96_000), Some(0)); // only the mono range
        assert_eq!(pick_range(&ranges, 2, 192_000), None);
    }

    #[test]
    fn error_names_supported_rates() {
        let e = no_such_rate("device", 22_050, &[r(2, 44_100, 48_000)]).to_string();
        assert!(e.contains("22050") && e.contains("44100"), "{e}");
    }
}
