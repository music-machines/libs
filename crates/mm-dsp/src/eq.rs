//! A channel equaliser: six bands in a fixed order, as on a mixing desk.

use crate::{Biquad, FilterKind};

pub const EQ_BANDS: usize = 6;

/// What each band is, low to high.
pub const EQ_KINDS: [FilterKind; EQ_BANDS] = [
    FilterKind::HighPass,
    FilterKind::LowShelf,
    FilterKind::Peak,
    FilterKind::Peak,
    FilterKind::HighShelf,
    FilterKind::LowPass,
];

/// One band's settings. `gain_db` does nothing to the pass filters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EqBand {
    pub on: bool,
    pub freq_hz: f32,
    pub q: f32,
    pub gain_db: f32,
}

/// A stereo equaliser. Holds everything inline, so it can be built and changed
/// on the audio thread.
#[derive(Clone, Copy, Debug)]
pub struct ChannelEq {
    sample_rate: f32,
    on: [bool; EQ_BANDS],
    filters: [[Biquad; 2]; EQ_BANDS],
}

fn design(band: &EqBand, kind: FilterKind, sample_rate: f32) -> Biquad {
    Biquad::new(kind, band.freq_hz, band.q, band.gain_db, sample_rate)
}

impl ChannelEq {
    pub fn new(bands: &[EqBand; EQ_BANDS], sample_rate: f32) -> Self {
        Self {
            sample_rate,
            on: std::array::from_fn(|i| bands[i].on),
            filters: std::array::from_fn(|i| [design(&bands[i], EQ_KINDS[i], sample_rate); 2]),
        }
    }

    /// Change the bands, keeping each filter's memory so that it does not
    /// click. A band being switched on starts from silence.
    pub fn set(&mut self, bands: &[EqBand; EQ_BANDS]) {
        for (i, band) in bands.iter().enumerate() {
            let to = design(band, EQ_KINDS[i], self.sample_rate);
            for f in &mut self.filters[i] {
                f.retune(&to);
                if band.on && !self.on[i] {
                    f.reset();
                }
            }
            self.on[i] = band.on;
        }
    }

    pub fn reset(&mut self) {
        self.filters.iter_mut().flatten().for_each(Biquad::reset);
    }

    /// The gain at `freq_hz` of every band that is on, together.
    pub fn response_db(&self, freq_hz: f32) -> f32 {
        (0..EQ_BANDS)
            .filter(|&i| self.on[i])
            .map(|i| self.filters[i][0].response_db(freq_hz, self.sample_rate))
            .sum()
    }

    #[inline]
    pub fn tick(&mut self, mut l: f32, mut r: f32) -> (f32, f32) {
        for (on, [fl, fr]) in self.on.iter().zip(&mut self.filters) {
            if *on {
                (l, r) = (fl.tick(l), fr.tick(r));
            }
        }
        (l, r)
    }
}
