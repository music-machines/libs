//! Keeping long samples ready for the voices playing them.
//!
//! A sampler holds the first second of a long sample in memory and reads the
//! rest from a [`StreamCache`]. It says where its voices are through a
//! [`VoiceFeed`]; [`VoiceStreams::service`], called from the disk reader,
//! brings in what they are about to play.

use std::ops::Range;
use std::sync::{Arc, Mutex, Weak};

use mm_core::VoiceFeed;

use crate::stream::{StreamCache, MAX_PAGES, PAGE_FRAMES};

/// The most frames read ahead for one voice, however fast it plays.
const MOST_AHEAD: u64 = MAX_PAGES as u64 / 8 * PAGE_FRAMES;

struct Player {
    /// Gone once the instrument is.
    feed: Weak<VoiceFeed>,
    /// By the feed's stream number.
    caches: Vec<Arc<StreamCache>>,
}

/// The samplers that are playing from disk. Clones share the same list.
#[derive(Clone, Default)]
pub struct VoiceStreams {
    players: Arc<Mutex<Vec<Player>>>,
}

impl VoiceStreams {
    /// Watch an instrument for as long as it holds `feed`.
    pub fn watch(&self, feed: &Arc<VoiceFeed>, caches: Vec<Arc<StreamCache>>) {
        let mut players = self.players.lock().unwrap_or_else(|e| e.into_inner());
        players.retain(|p| p.feed.strong_count() > 0);
        players.push(Player {
            feed: Arc::downgrade(feed),
            caches,
        });
    }

    /// Read in the next `ahead` output frames' worth of every voice. A read
    /// that fails leaves silence, which the cache counts as an underrun.
    pub fn service(&self, ahead: u64) {
        let mut wanted: Vec<(Arc<StreamCache>, Vec<Range<u64>>)> = Vec::new();
        {
            let mut players = self.players.lock().unwrap_or_else(|e| e.into_inner());
            players.retain(|p| p.feed.strong_count() > 0);
            for player in players.iter() {
                let Some(feed) = player.feed.upgrade() else {
                    continue;
                };
                for read in feed.reads() {
                    let Some(cache) = player.caches.get(read.stream) else {
                        continue;
                    };
                    let step = f64::from(read.step).clamp(0.0, 64.0);
                    let n = ((ahead as f64 * step) as u64).min(MOST_AHEAD);
                    let mut ranges = Vec::with_capacity(3);
                    let end = read.at.saturating_add(n);
                    // A crossfade near the loop's end reads from before its start.
                    if let Some((start, stop)) = read.loop_range {
                        if read.crossfade > 0 && end > stop.saturating_sub(read.crossfade) {
                            ranges.push(start.saturating_sub(read.crossfade)..start);
                        }
                    }
                    match read.loop_range {
                        Some((start, stop)) if end > stop && stop > start => {
                            ranges.push(read.at.min(stop)..stop);
                            ranges.push(start..start.saturating_add(end - stop).min(stop));
                        }
                        _ => ranges.push(read.at..end),
                    }
                    match wanted.iter_mut().find(|(c, _)| Arc::ptr_eq(c, cache)) {
                        Some((_, all)) => all.extend(ranges),
                        None => wanted.push((cache.clone(), ranges)),
                    }
                }
            }
        }
        for (cache, ranges) in wanted {
            let _ = cache.keep(&ranges);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::StreamWriter;
    use mm_core::{SampleSource, VoiceRead};
    use mm_testdir::TestDir;

    #[test]
    fn what_voices_are_about_to_play_is_read_in() {
        let dir = TestDir::new("mm-voices");
        let mut w = StreamWriter::create(dir.path(), 48_000).unwrap();
        let tone = vec![0.5; 40 * PAGE_FRAMES as usize];
        w.push(&tone, &tone).unwrap();
        let cache = Arc::new(StreamCache::new(Arc::new(w.finish().unwrap())));
        let streams = VoiceStreams::default();
        let feed = Arc::new(VoiceFeed::new(2));
        streams.watch(&feed, vec![cache.clone()]);
        feed.set(
            0,
            VoiceRead {
                stream: 0,
                at: 20 * PAGE_FRAMES - 10,
                step: 2.0,
                loop_range: Some((5 * PAGE_FRAMES, 20 * PAGE_FRAMES)),
                crossfade: 0,
            },
        );
        streams.service(PAGE_FRAMES);
        let heard = |at| {
            let (mut l, mut r) = ([0.0; 8], [0.0; 8]);
            cache.read(at, &mut l, &mut r);
            l[0]
        };
        assert_eq!(heard(20 * PAGE_FRAMES - 10), 0.5);
        // Round the loop.
        assert_eq!(heard(5 * PAGE_FRAMES), 0.5);
        assert_eq!(cache.underruns(), 0);
        assert_eq!(heard(30 * PAGE_FRAMES), 0.0);
        drop(feed);
        streams.service(PAGE_FRAMES);
        assert!(streams.players.lock().unwrap().is_empty());
    }
}
