//! Instruments described by a table of parameters.
//!
//! Each [`NativeKind`] has a list of [`ParamSpec`]s: what a host needs to show
//! a control, check a value, save it and automate it. A sound is a [`Patch`],
//! one number per parameter in table order, so changing a playing instrument is
//! a copy of a fixed array and never allocates. Hosts save values by the
//! parameter's `id`, which stays the same when parameters are added.

mod clav;
mod factory;
mod keys;
mod organ;
mod prism;
mod svf;
mod tine;

pub(crate) use svf::{Mode, Svf, SvfCoefs};

use mm_midi::Instrument;

pub use factory::{factory_presets, ArpHint, FactoryPreset};
pub use prism::Prism;

/// Most parameters one instrument may have.
pub const MAX_PARAMS: usize = 128;

/// The values of an instrument's parameters, in the order of its [`params`].
/// Entries past the last parameter are unused.
pub type Patch = [f32; MAX_PARAMS];

/// How a control's travel maps to values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParamCurve {
    Linear,
    /// Equal ratios in equal travel; the minimum is above zero.
    Log,
    /// Fine near the minimum, as for envelope times.
    Cubic,
}

/// One parameter of an instrument.
#[derive(Clone, Copy, Debug)]
pub struct ParamSpec {
    /// Saved in projects and presets; never changes.
    pub id: &'static str,
    pub label: &'static str,
    /// The panel section it belongs to.
    pub group: &'static str,
    pub min: f32,
    pub max: f32,
    pub default: f32,
    pub curve: ParamCurve,
    pub unit: &'static str,
    /// Names of the values from `min` up. A parameter with names, or with
    /// `stepped` set, takes whole numbers only.
    pub choices: &'static [&'static str],
    pub stepped: bool,
}

impl ParamSpec {
    pub(crate) const fn new(
        id: &'static str,
        label: &'static str,
        group: &'static str,
        min: f32,
        max: f32,
        default: f32,
    ) -> Self {
        Self {
            id,
            label,
            group,
            min,
            max,
            default,
            curve: ParamCurve::Linear,
            unit: "",
            choices: &[],
            stepped: false,
        }
    }

    pub(crate) const fn choice(
        id: &'static str,
        label: &'static str,
        group: &'static str,
        choices: &'static [&'static str],
        default: usize,
    ) -> Self {
        let mut s = Self::new(
            id,
            label,
            group,
            0.0,
            (choices.len() - 1) as f32,
            default as f32,
        );
        s.choices = choices;
        s.stepped = true;
        s
    }

    pub(crate) const fn log(mut self) -> Self {
        self.curve = ParamCurve::Log;
        self
    }

    pub(crate) const fn cubic(mut self) -> Self {
        self.curve = ParamCurve::Cubic;
        self
    }

    pub(crate) const fn unit(mut self, unit: &'static str) -> Self {
        self.unit = unit;
        self
    }

    pub(crate) const fn whole(mut self) -> Self {
        self.stepped = true;
        self
    }

    /// `value` made legal: in range, whole where the parameter is stepped, and
    /// the default where it is not a number.
    pub fn clamp(&self, value: f32) -> f32 {
        if !value.is_finite() {
            return self.default;
        }
        let v = value.clamp(self.min, self.max);
        if self.stepped {
            v.round()
        } else {
            v
        }
    }
}

/// The instruments described this way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeKind {
    /// The wavetable and FM synthesizer.
    Prism,
    /// An electric piano of struck tines.
    TinePiano,
    /// A struck-string keyboard with pickups.
    Clav,
    /// A tonewheel organ with drawbars and a rotary speaker.
    Organ,
}

impl NativeKind {
    pub const ALL: [Self; 4] = [Self::Prism, Self::TinePiano, Self::Clav, Self::Organ];

    /// The parameters, in [`Patch`] order.
    pub fn params(self) -> &'static [ParamSpec] {
        match self {
            Self::Prism => prism::params(),
            Self::TinePiano => &tine::PARAMS,
            Self::Clav => &clav::PARAMS,
            Self::Organ => &organ::PARAMS,
        }
    }

    /// Where the parameter called `id` sits in a [`Patch`].
    pub fn index_of(self, id: &str) -> Option<usize> {
        self.params().iter().position(|p| p.id == id)
    }

    /// Every parameter at its default.
    pub fn defaults(self) -> Patch {
        let mut patch = [0.0; MAX_PARAMS];
        for (v, spec) in patch.iter_mut().zip(self.params()) {
            *v = spec.default;
        }
        patch
    }

    /// The defaults with `values` set, ignoring ids this instrument lacks.
    pub fn patch<'a>(self, values: impl IntoIterator<Item = (&'a str, f32)>) -> Patch {
        let mut patch = self.defaults();
        for (id, value) in values {
            if let Some(i) = self.index_of(id) {
                patch[i] = self.params()[i].clamp(value);
            }
        }
        patch
    }

    /// Build the instrument. Allocates, so not on the audio thread.
    pub fn build(self, patch: &Patch, sample_rate: u32) -> Box<dyn NativeInstrument> {
        match self {
            Self::Prism => Box::new(Prism::new(patch, sample_rate)),
            Self::TinePiano => Box::new(tine::TinePiano::new(patch, sample_rate)),
            Self::Clav => Box::new(clav::Clav::new(patch, sample_rate)),
            Self::Organ => Box::new(organ::Organ::new(patch, sample_rate)),
        }
    }
}

/// A playing instrument with a [`Patch`].
pub trait NativeInstrument: Instrument {
    /// Change the sound while it plays. Never allocates.
    fn set_patch(&mut self, patch: &Patch);

    /// The tempo, for whatever is synced to it. Never allocates.
    fn set_tempo(&mut self, _bpm: f32) {}

    /// Notes (or keys) still sounding.
    fn active_voices(&self) -> usize;
}
