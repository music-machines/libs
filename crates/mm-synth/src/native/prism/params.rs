//! Prism's parameter table. The voice reads values by the indices here.

// Every slot is written out as slot times size, and arrays are walked side by side.
#![allow(clippy::identity_op, clippy::erasing_op)]

use super::wavetable::TABLE_NAMES;
use crate::native::ParamSpec;

/// Per oscillator, A then B.
pub(super) const OSC_PARAMS: usize = 13;
pub(super) const O_MODE: usize = 0;
pub(super) const O_TABLE: usize = 1;
pub(super) const O_POS: usize = 2;
pub(super) const O_RATIO: usize = 3;
pub(super) const O_INDEX: usize = 4;
pub(super) const O_FEEDBACK: usize = 5;
pub(super) const O_COARSE: usize = 6;
pub(super) const O_FINE: usize = 7;
pub(super) const O_LEVEL: usize = 8;
pub(super) const O_PAN: usize = 9;
pub(super) const O_UNISON: usize = 10;
pub(super) const O_DETUNE: usize = 11;
pub(super) const O_SPREAD: usize = 12;

pub(super) const CROSS_FM: usize = 2 * OSC_PARAMS;
pub(super) const SUB_LEVEL: usize = CROSS_FM + 1;
pub(super) const SUB_OCTAVE: usize = CROSS_FM + 2;
pub(super) const NOISE: usize = CROSS_FM + 3;

/// Per filter, 1 then 2.
pub(super) const FILTER: usize = NOISE + 1;
pub(super) const FILTER_PARAMS: usize = 6;
pub(super) const F_TYPE: usize = 0;
pub(super) const F_CUTOFF: usize = 1;
pub(super) const F_RES: usize = 2;
pub(super) const F_DRIVE: usize = 3;
pub(super) const F_ENV: usize = 4;
pub(super) const F_KEY: usize = 5;
pub(super) const ROUTING: usize = FILTER + 2 * FILTER_PARAMS;

/// Attack, decay, sustain, release.
pub(super) const AMP_ENV: usize = ROUTING + 1;
pub(super) const AMP_VEL: usize = AMP_ENV + 4;
pub(super) const MOD_ENV: usize = AMP_VEL + 1;

/// Per LFO.
pub(super) const LFO: usize = MOD_ENV + 4;
pub(super) const LFO_PARAMS: usize = 5;
pub(super) const L_SHAPE: usize = 0;
pub(super) const L_RATE: usize = 1;
pub(super) const L_SYNC: usize = 2;
pub(super) const L_RETRIG: usize = 3;
pub(super) const L_FADE: usize = 4;

/// Source, destination and amount for each slot of the modulation matrix.
pub(super) const MATRIX: usize = LFO + 2 * LFO_PARAMS;
pub(super) const SLOTS: usize = 8;
pub(super) const SLOT_PARAMS: usize = 3;

pub(super) const GAIN: usize = MATRIX + SLOTS * SLOT_PARAMS;
pub(super) const GLIDE: usize = GAIN + 1;
pub(super) const VOICE_MODE: usize = GAIN + 2;
pub(super) const BEND: usize = GAIN + 3;
const COUNT: usize = BEND + 1;

const SOURCES: &[&str] = &[
    "Off",
    "LFO 1",
    "LFO 2",
    "Mod env",
    "Amp env",
    "Velocity",
    "Key",
    "Mod wheel",
    "Pitch bend",
    "Random",
];
pub(super) const SOURCE_COUNT: usize = 10;
pub(super) const SOURCE_WHEEL: u8 = 7;

const DESTS: &[&str] = &[
    "Off",
    "Pitch",
    "A pitch",
    "B pitch",
    "A position",
    "B position",
    "A level",
    "B level",
    "A FM amount",
    "B FM amount",
    "Cutoff 1",
    "Cutoff 2",
    "Resonance 1",
    "Resonance 2",
    "Level",
    "Pan",
    "Detune",
    "Noise",
    "LFO 1 rate",
    "LFO 2 rate",
];
pub(super) const DEST_COUNT: usize = 20;
pub(super) const D_PITCH: usize = 1;
pub(super) const D_A_PITCH: usize = 2;
pub(super) const D_B_PITCH: usize = 3;
pub(super) const D_A_POS: usize = 4;
pub(super) const D_B_POS: usize = 5;
pub(super) const D_A_LEVEL: usize = 6;
pub(super) const D_B_LEVEL: usize = 7;
pub(super) const D_A_INDEX: usize = 8;
pub(super) const D_B_INDEX: usize = 9;
pub(super) const D_CUT1: usize = 10;
pub(super) const D_CUT2: usize = 11;
pub(super) const D_RES1: usize = 12;
pub(super) const D_RES2: usize = 13;
pub(super) const D_LEVEL: usize = 14;
pub(super) const D_PAN: usize = 15;
pub(super) const D_DETUNE: usize = 16;
pub(super) const D_NOISE: usize = 17;
pub(super) const D_LFO1_RATE: usize = 18;
pub(super) const D_LFO2_RATE: usize = 19;

const SYNC: &[&str] = &[
    "Off", "4/1", "2/1", "1/1", "1/2", "1/4", "1/8", "1/16", "1/4T", "1/8T", "1/4D", "1/8D",
];
/// Beats (quarter notes) in one cycle of each, 0 for the free rate.
pub(super) const SYNC_BEATS: [f32; 12] = [
    0.0,
    16.0,
    8.0,
    4.0,
    2.0,
    1.0,
    0.5,
    0.25,
    2.0 / 3.0,
    1.0 / 3.0,
    1.5,
    0.75,
];

const P: ParamSpec = ParamSpec::new("", "", "", 0.0, 1.0, 0.0);

const fn table() -> [ParamSpec; COUNT] {
    let mut t = [P; COUNT];
    t[O_MODE] = ParamSpec::choice("a_mode", "Type", "Oscillator A", &["Wavetable", "FM"], 0);
    t[O_TABLE] = ParamSpec::choice("a_table", "Table", "Oscillator A", TABLE_NAMES, 0);
    t[O_POS] = ParamSpec::new("a_position", "Position", "Oscillator A", 0.0, 1.0, 0.6667);
    t[O_RATIO] = ParamSpec::new("a_ratio", "FM ratio", "Oscillator A", 0.25, 16.0, 2.0).log();
    t[O_INDEX] = ParamSpec::new("a_fm", "FM amount", "Oscillator A", 0.0, 12.0, 2.0);
    t[O_FEEDBACK] = ParamSpec::new("a_feedback", "Feedback", "Oscillator A", 0.0, 1.0, 0.0);
    t[O_COARSE] = ParamSpec::new("a_coarse", "Coarse", "Oscillator A", -36.0, 36.0, 0.0)
        .unit("st")
        .whole();
    t[O_FINE] = ParamSpec::new("a_fine", "Fine", "Oscillator A", -100.0, 100.0, 0.0).unit("ct");
    t[O_LEVEL] = ParamSpec::new("a_level", "Level", "Oscillator A", 0.0, 1.0, 0.8);
    t[O_PAN] = ParamSpec::new("a_pan", "Pan", "Oscillator A", -1.0, 1.0, 0.0);
    t[O_UNISON] = ParamSpec::new("a_unison", "Unison", "Oscillator A", 1.0, 7.0, 1.0).whole();
    t[O_DETUNE] = ParamSpec::new("a_detune", "Detune", "Oscillator A", 0.0, 100.0, 15.0).unit("ct");
    t[O_SPREAD] = ParamSpec::new("a_spread", "Spread", "Oscillator A", 0.0, 1.0, 0.6);
    t[1 * OSC_PARAMS + O_MODE] =
        ParamSpec::choice("b_mode", "Type", "Oscillator B", &["Wavetable", "FM"], 0);
    t[1 * OSC_PARAMS + O_TABLE] =
        ParamSpec::choice("b_table", "Table", "Oscillator B", TABLE_NAMES, 0);
    t[1 * OSC_PARAMS + O_POS] =
        ParamSpec::new("b_position", "Position", "Oscillator B", 0.0, 1.0, 0.6667);
    t[1 * OSC_PARAMS + O_RATIO] =
        ParamSpec::new("b_ratio", "FM ratio", "Oscillator B", 0.25, 16.0, 2.0).log();
    t[1 * OSC_PARAMS + O_INDEX] =
        ParamSpec::new("b_fm", "FM amount", "Oscillator B", 0.0, 12.0, 2.0);
    t[1 * OSC_PARAMS + O_FEEDBACK] =
        ParamSpec::new("b_feedback", "Feedback", "Oscillator B", 0.0, 1.0, 0.0);
    t[1 * OSC_PARAMS + O_COARSE] =
        ParamSpec::new("b_coarse", "Coarse", "Oscillator B", -36.0, 36.0, 0.0)
            .unit("st")
            .whole();
    t[1 * OSC_PARAMS + O_FINE] =
        ParamSpec::new("b_fine", "Fine", "Oscillator B", -100.0, 100.0, 0.0).unit("ct");
    t[1 * OSC_PARAMS + O_LEVEL] = ParamSpec::new("b_level", "Level", "Oscillator B", 0.0, 1.0, 0.0);
    t[1 * OSC_PARAMS + O_PAN] = ParamSpec::new("b_pan", "Pan", "Oscillator B", -1.0, 1.0, 0.0);
    t[1 * OSC_PARAMS + O_UNISON] =
        ParamSpec::new("b_unison", "Unison", "Oscillator B", 1.0, 7.0, 1.0).whole();
    t[1 * OSC_PARAMS + O_DETUNE] =
        ParamSpec::new("b_detune", "Detune", "Oscillator B", 0.0, 100.0, 15.0).unit("ct");
    t[1 * OSC_PARAMS + O_SPREAD] =
        ParamSpec::new("b_spread", "Spread", "Oscillator B", 0.0, 1.0, 0.6);
    t[CROSS_FM] = ParamSpec::new("cross_fm", "B to A FM", "Mix", 0.0, 8.0, 0.0);
    t[SUB_LEVEL] = ParamSpec::new("sub_level", "Sub", "Mix", 0.0, 1.0, 0.0);
    t[SUB_OCTAVE] = ParamSpec::choice("sub_octave", "Sub octave", "Mix", &["-1", "-2"], 0);
    t[NOISE] = ParamSpec::new("noise", "Noise", "Mix", 0.0, 1.0, 0.0);
    t[FILTER + F_TYPE] = ParamSpec::choice(
        "filter1_type",
        "Type",
        "Filter 1",
        &[
            "Off", "Low 12", "Low 24", "High 12", "High 24", "Band", "Notch",
        ],
        2,
    );
    t[FILTER + F_CUTOFF] = ParamSpec::new(
        "filter1_cutoff",
        "Cutoff",
        "Filter 1",
        20.0,
        20000.0,
        8000.0,
    )
    .log()
    .unit("Hz");
    t[FILTER + F_RES] =
        ParamSpec::new("filter1_resonance", "Resonance", "Filter 1", 0.0, 1.0, 0.15);
    t[FILTER + F_DRIVE] = ParamSpec::new("filter1_drive", "Drive", "Filter 1", 0.0, 1.0, 0.0);
    t[FILTER + F_ENV] =
        ParamSpec::new("filter1_env", "Env amount", "Filter 1", -8.0, 8.0, 0.0).unit("oct");
    t[FILTER + F_KEY] = ParamSpec::new("filter1_key", "Key follow", "Filter 1", 0.0, 1.0, 0.3);
    t[FILTER + FILTER_PARAMS + F_TYPE] = ParamSpec::choice(
        "filter2_type",
        "Type",
        "Filter 2",
        &[
            "Off", "Low 12", "Low 24", "High 12", "High 24", "Band", "Notch",
        ],
        0,
    );
    t[FILTER + FILTER_PARAMS + F_CUTOFF] = ParamSpec::new(
        "filter2_cutoff",
        "Cutoff",
        "Filter 2",
        20.0,
        20000.0,
        8000.0,
    )
    .log()
    .unit("Hz");
    t[FILTER + FILTER_PARAMS + F_RES] =
        ParamSpec::new("filter2_resonance", "Resonance", "Filter 2", 0.0, 1.0, 0.15);
    t[FILTER + FILTER_PARAMS + F_DRIVE] =
        ParamSpec::new("filter2_drive", "Drive", "Filter 2", 0.0, 1.0, 0.0);
    t[FILTER + FILTER_PARAMS + F_ENV] =
        ParamSpec::new("filter2_env", "Env amount", "Filter 2", -8.0, 8.0, 0.0).unit("oct");
    t[FILTER + FILTER_PARAMS + F_KEY] =
        ParamSpec::new("filter2_key", "Key follow", "Filter 2", 0.0, 1.0, 0.3);
    t[ROUTING] = ParamSpec::choice(
        "filter_routing",
        "Routing",
        "Filter 2",
        &["Serial", "Parallel"],
        0,
    );
    t[AMP_ENV] = ParamSpec::new("amp_attack", "Attack", "Amp envelope", 0.0, 10.0, 0.005)
        .cubic()
        .unit("s");
    t[AMP_ENV + 1] = ParamSpec::new("amp_decay", "Decay", "Amp envelope", 0.0, 10.0, 0.2)
        .cubic()
        .unit("s");
    t[AMP_ENV + 2] = ParamSpec::new("amp_sustain", "Sustain", "Amp envelope", 0.0, 1.0, 0.7);
    t[AMP_ENV + 3] = ParamSpec::new("amp_release", "Release", "Amp envelope", 0.0, 10.0, 0.25)
        .cubic()
        .unit("s");
    t[MOD_ENV] = ParamSpec::new("mod_attack", "Attack", "Mod envelope", 0.0, 10.0, 0.005)
        .cubic()
        .unit("s");
    t[MOD_ENV + 1] = ParamSpec::new("mod_decay", "Decay", "Mod envelope", 0.0, 10.0, 0.3)
        .cubic()
        .unit("s");
    t[MOD_ENV + 2] = ParamSpec::new("mod_sustain", "Sustain", "Mod envelope", 0.0, 1.0, 0.3);
    t[MOD_ENV + 3] = ParamSpec::new("mod_release", "Release", "Mod envelope", 0.0, 10.0, 0.3)
        .cubic()
        .unit("s");
    t[AMP_VEL] = ParamSpec::new("amp_velocity", "Velocity", "Amp envelope", 0.0, 1.0, 0.7);
    t[LFO + L_SHAPE] = ParamSpec::choice(
        "lfo1_shape",
        "Shape",
        "LFO 1",
        &["Sine", "Triangle", "Saw", "Square", "Random"],
        0,
    );
    t[LFO + L_RATE] = ParamSpec::new("lfo1_rate", "Rate", "LFO 1", 0.02, 30.0, 5.0)
        .log()
        .unit("Hz");
    t[LFO + L_SYNC] = ParamSpec::choice("lfo1_sync", "Sync", "LFO 1", SYNC, 0);
    t[LFO + L_RETRIG] = ParamSpec::choice(
        "lfo1_retrigger",
        "Restart",
        "LFO 1",
        &["Free", "Each note"],
        0,
    );
    t[LFO + L_FADE] = ParamSpec::new("lfo1_fade", "Fade in", "LFO 1", 0.0, 5.0, 0.0)
        .cubic()
        .unit("s");
    t[LFO + LFO_PARAMS + L_SHAPE] = ParamSpec::choice(
        "lfo2_shape",
        "Shape",
        "LFO 2",
        &["Sine", "Triangle", "Saw", "Square", "Random"],
        0,
    );
    t[LFO + LFO_PARAMS + L_RATE] = ParamSpec::new("lfo2_rate", "Rate", "LFO 2", 0.02, 30.0, 0.5)
        .log()
        .unit("Hz");
    t[LFO + LFO_PARAMS + L_SYNC] = ParamSpec::choice("lfo2_sync", "Sync", "LFO 2", SYNC, 0);
    t[LFO + LFO_PARAMS + L_RETRIG] = ParamSpec::choice(
        "lfo2_retrigger",
        "Restart",
        "LFO 2",
        &["Free", "Each note"],
        0,
    );
    t[LFO + LFO_PARAMS + L_FADE] = ParamSpec::new("lfo2_fade", "Fade in", "LFO 2", 0.0, 5.0, 0.0)
        .cubic()
        .unit("s");
    t[MATRIX + 0 * SLOT_PARAMS] = ParamSpec::choice("mod1_source", "Source", "Matrix", SOURCES, 0);
    t[MATRIX + 0 * SLOT_PARAMS + 1] =
        ParamSpec::choice("mod1_dest", "Destination", "Matrix", DESTS, 0);
    t[MATRIX + 0 * SLOT_PARAMS + 2] =
        ParamSpec::new("mod1_amount", "Amount", "Matrix", -1.0, 1.0, 0.0);
    t[MATRIX + 1 * SLOT_PARAMS] = ParamSpec::choice("mod2_source", "Source", "Matrix", SOURCES, 0);
    t[MATRIX + 1 * SLOT_PARAMS + 1] =
        ParamSpec::choice("mod2_dest", "Destination", "Matrix", DESTS, 0);
    t[MATRIX + 1 * SLOT_PARAMS + 2] =
        ParamSpec::new("mod2_amount", "Amount", "Matrix", -1.0, 1.0, 0.0);
    t[MATRIX + 2 * SLOT_PARAMS] = ParamSpec::choice("mod3_source", "Source", "Matrix", SOURCES, 0);
    t[MATRIX + 2 * SLOT_PARAMS + 1] =
        ParamSpec::choice("mod3_dest", "Destination", "Matrix", DESTS, 0);
    t[MATRIX + 2 * SLOT_PARAMS + 2] =
        ParamSpec::new("mod3_amount", "Amount", "Matrix", -1.0, 1.0, 0.0);
    t[MATRIX + 3 * SLOT_PARAMS] = ParamSpec::choice("mod4_source", "Source", "Matrix", SOURCES, 0);
    t[MATRIX + 3 * SLOT_PARAMS + 1] =
        ParamSpec::choice("mod4_dest", "Destination", "Matrix", DESTS, 0);
    t[MATRIX + 3 * SLOT_PARAMS + 2] =
        ParamSpec::new("mod4_amount", "Amount", "Matrix", -1.0, 1.0, 0.0);
    t[MATRIX + 4 * SLOT_PARAMS] = ParamSpec::choice("mod5_source", "Source", "Matrix", SOURCES, 0);
    t[MATRIX + 4 * SLOT_PARAMS + 1] =
        ParamSpec::choice("mod5_dest", "Destination", "Matrix", DESTS, 0);
    t[MATRIX + 4 * SLOT_PARAMS + 2] =
        ParamSpec::new("mod5_amount", "Amount", "Matrix", -1.0, 1.0, 0.0);
    t[MATRIX + 5 * SLOT_PARAMS] = ParamSpec::choice("mod6_source", "Source", "Matrix", SOURCES, 0);
    t[MATRIX + 5 * SLOT_PARAMS + 1] =
        ParamSpec::choice("mod6_dest", "Destination", "Matrix", DESTS, 0);
    t[MATRIX + 5 * SLOT_PARAMS + 2] =
        ParamSpec::new("mod6_amount", "Amount", "Matrix", -1.0, 1.0, 0.0);
    t[MATRIX + 6 * SLOT_PARAMS] = ParamSpec::choice("mod7_source", "Source", "Matrix", SOURCES, 0);
    t[MATRIX + 6 * SLOT_PARAMS + 1] =
        ParamSpec::choice("mod7_dest", "Destination", "Matrix", DESTS, 0);
    t[MATRIX + 6 * SLOT_PARAMS + 2] =
        ParamSpec::new("mod7_amount", "Amount", "Matrix", -1.0, 1.0, 0.0);
    t[MATRIX + 7 * SLOT_PARAMS] = ParamSpec::choice("mod8_source", "Source", "Matrix", SOURCES, 0);
    t[MATRIX + 7 * SLOT_PARAMS + 1] =
        ParamSpec::choice("mod8_dest", "Destination", "Matrix", DESTS, 0);
    t[MATRIX + 7 * SLOT_PARAMS + 2] =
        ParamSpec::new("mod8_amount", "Amount", "Matrix", -1.0, 1.0, 0.0);
    t[GAIN] = ParamSpec::new("gain", "Volume", "Voice", 0.0, 1.0, 0.22);
    t[GLIDE] = ParamSpec::new("glide", "Glide", "Voice", 0.0, 2.0, 0.0)
        .cubic()
        .unit("s");
    t[VOICE_MODE] = ParamSpec::choice(
        "voice_mode",
        "Voices",
        "Voice",
        &["Poly", "Mono", "Legato"],
        0,
    );
    t[BEND] = ParamSpec::new("bend_range", "Bend range", "Voice", 0.0, 24.0, 2.0)
        .unit("st")
        .whole();
    t
}

static PARAMS: [ParamSpec; COUNT] = table();

pub(crate) fn params() -> &'static [ParamSpec] {
    &PARAMS
}
