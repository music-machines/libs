use std::fmt;

/// Tempo changes over a piece, for converting between ticks and frames.
///
/// Positions are computed with integer arithmetic from the start of the piece,
/// so there is no accumulated rounding error however long it runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TempoMap {
    ppq: u32,
    /// `(tick, microseconds per quarter note)`, sorted, the first at tick 0.
    changes: Vec<(u64, u32)>,
    /// `micros * ppq` elapsed at each change (the exact numerator of its time).
    elapsed: Vec<u128>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct TempoError;

impl fmt::Display for TempoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ticks per quarter note and tempo must be non-zero")
    }
}
impl std::error::Error for TempoError {}

impl TempoMap {
    /// A constant tempo in beats per minute.
    pub fn constant(ppq: u32, bpm: f64) -> Self {
        let mpq = (60_000_000.0 / bpm.max(1.0)).round() as u32;
        Self::from_changes(ppq, &[(0, mpq)]).expect("non-zero")
    }

    /// Build from `(tick, microseconds per quarter)` pairs in any order. A
    /// later pair at the same tick wins; 500 000 (120 bpm) applies until the
    /// first change.
    pub fn from_changes(ppq: u32, changes: &[(u64, u32)]) -> Result<Self, TempoError> {
        if ppq == 0 || changes.iter().any(|c| c.1 == 0) {
            return Err(TempoError);
        }
        let mut sorted: Vec<(u64, u32)> = Vec::with_capacity(changes.len() + 1);
        let mut input = changes.to_vec();
        input.sort_by_key(|c| c.0); // stable: later input wins ties below
        for c in input {
            match sorted.last_mut() {
                Some(last) if last.0 == c.0 => *last = c,
                _ => sorted.push(c),
            }
        }
        if sorted.first().is_none_or(|c| c.0 != 0) {
            sorted.insert(0, (0, 500_000));
        }
        let mut elapsed = Vec::with_capacity(sorted.len());
        let mut acc = 0u128;
        for (i, &(tick, mpq)) in sorted.iter().enumerate() {
            elapsed.push(acc);
            if let Some(&(next, _)) = sorted.get(i + 1) {
                acc += (next - tick) as u128 * mpq as u128;
            }
        }
        Ok(Self {
            ppq,
            changes: sorted,
            elapsed,
        })
    }

    pub fn ppq(&self) -> u32 {
        self.ppq
    }

    pub fn changes(&self) -> &[(u64, u32)] {
        &self.changes
    }

    /// Tempo in beats per minute at `tick`.
    pub fn bpm_at(&self, tick: u64) -> f64 {
        60_000_000.0 / self.changes[self.segment_of_tick(tick)].1 as f64
    }

    fn segment_of_tick(&self, tick: u64) -> usize {
        self.changes.partition_point(|c| c.0 <= tick) - 1
    }

    /// `micros * ppq` at `tick`.
    fn numerator(&self, tick: u64) -> u128 {
        let i = self.segment_of_tick(tick);
        let (start, mpq) = self.changes[i];
        self.elapsed[i] + (tick - start) as u128 * mpq as u128
    }

    /// Frame (at `sample_rate`) of `tick`, rounded to the nearest frame.
    pub fn tick_to_frame(&self, tick: u64, sample_rate: u32) -> u64 {
        let d = self.ppq as u128 * 1_000_000;
        ((self.numerator(tick) * sample_rate as u128 * 2 + d) / (2 * d)) as u64
    }

    /// The last tick whose frame is at or before `frame`.
    pub fn frame_to_tick(&self, frame: u64, sample_rate: u32) -> u64 {
        let d = self.ppq as u128 * 1_000_000;
        let n = frame as u128 * d / sample_rate as u128;
        let i = self.elapsed.partition_point(|&e| e <= n) - 1;
        let (start, mpq) = self.changes[i];
        let mut tick = start + ((n - self.elapsed[i]) / mpq as u128) as u64;
        while self.tick_to_frame(tick + 1, sample_rate) <= frame {
            tick += 1;
        }
        while tick > 0 && self.tick_to_frame(tick, sample_rate) > frame {
            tick -= 1;
        }
        tick
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_tempo() {
        let t = TempoMap::constant(480, 120.0);
        assert_eq!(t.tick_to_frame(480, 48_000), 24_000); // one beat = 0.5 s
        assert_eq!(t.tick_to_frame(0, 48_000), 0);
        assert_eq!(t.tick_to_frame(1, 48_000), 50);
        assert_eq!(t.bpm_at(0), 120.0);
        assert_eq!(t.frame_to_tick(24_000, 48_000), 480);
        assert_eq!(t.frame_to_tick(23_999, 48_000), 479);
    }

    #[test]
    fn tempo_changes_are_exact() {
        // 120 bpm for 2 beats, then 60 bpm.
        let t = TempoMap::from_changes(480, &[(960, 1_000_000), (0, 500_000)]).unwrap();
        assert_eq!(t.tick_to_frame(960, 48_000), 48_000);
        assert_eq!(t.tick_to_frame(1_440, 48_000), 48_000 + 48_000);
        assert_eq!(t.bpm_at(959), 120.0);
        assert_eq!(t.bpm_at(960), 60.0);
        // A very long piece does not drift: 1e9 ticks at 120 bpm.
        let long = TempoMap::constant(480, 120.0);
        assert_eq!(long.tick_to_frame(480_000_000, 48_000), 24_000 * 1_000_000);
    }

    #[test]
    fn default_before_first_change_and_validation() {
        let t = TempoMap::from_changes(96, &[(96, 250_000)]).unwrap();
        assert_eq!(t.bpm_at(0), 120.0);
        assert_eq!(t.bpm_at(96), 240.0);
        assert!(TempoMap::from_changes(0, &[]).is_err());
        assert!(TempoMap::from_changes(96, &[(0, 0)]).is_err());
    }

    #[test]
    fn frame_to_tick_round_trips() {
        let t =
            TempoMap::from_changes(480, &[(0, 500_000), (700, 333_333), (2_000, 900_000)]).unwrap();
        for tick in [0, 1, 699, 700, 701, 1_999, 2_000, 5_000] {
            let f = t.tick_to_frame(tick, 44_100);
            assert_eq!(t.frame_to_tick(f, 44_100), tick, "tick {tick}");
        }
    }
}
