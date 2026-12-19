//! Audio kept on disk instead of in memory.
//!
//! A [`StreamFile`] is audio already decoded and at the engine's rate, in an
//! unnamed temporary file, with a small summary of its peaks. It can be read
//! directly, blocking on the disk, which suits offline renders. For live
//! playback it is wrapped in a [`StreamCache`], which holds a few pages of it
//! in memory: the audio thread reads those without locking, and a disk reader
//! keeps them filled ahead of the playhead with a [`Schedule`].

use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::ops::Range;
use std::path::Path;
use std::sync::atomic::{fence, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{Context, Result};
use mm_core::{AudioClip, SampleSource};

/// Frames summarised by one entry of the peaks.
const PEAK_FRAMES: u64 = 512;
/// Bytes of one stereo frame in the file.
const FRAME_BYTES: u64 = 8;
/// Bytes of one sample.
const SAMPLE_BYTES: u64 = 4;

/// Writes a [`StreamFile`] from its start to its end.
pub struct StreamWriter {
    file: BufWriter<File>,
    sample_rate: u32,
    frames: u64,
    peaks: Vec<(f32, f32)>,
}

impl StreamWriter {
    /// Start a file in `dir`, which is created if need be. The file has no
    /// name once this returns (on Unix), so nothing is left behind however
    /// the process ends.
    pub fn create(dir: &Path, sample_rate: u32) -> Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let path = dir.join(format!(
            ".mm-stream-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .with_context(|| format!("creating a cache file in {}", dir.display()))?;
        // Elsewhere an open file can't be removed, so it goes on a best effort.
        let _ = std::fs::remove_file(&path);
        Ok(Self {
            file: BufWriter::with_capacity(256 * 1024, file),
            sample_rate,
            frames: 0,
            peaks: Vec::new(),
        })
    }

    /// Append frames. `l` and `r` must be the same length.
    pub fn push(&mut self, l: &[f32], r: &[f32]) -> Result<()> {
        for (&l, &r) in l.iter().zip(r) {
            let v = (l + r) * 0.5;
            if self.frames.is_multiple_of(PEAK_FRAMES) {
                self.peaks.push((v, v));
            } else if let Some(p) = self.peaks.last_mut() {
                *p = (p.0.min(v), p.1.max(v));
            }
            let mut frame = [0u8; FRAME_BYTES as usize];
            frame[..4].copy_from_slice(&l.to_le_bytes());
            frame[4..].copy_from_slice(&r.to_le_bytes());
            self.file
                .write_all(&frame)
                .context("writing the audio cache file")?;
            self.frames += 1;
        }
        Ok(())
    }

    pub fn finish(self) -> Result<StreamFile> {
        let file = self
            .file
            .into_inner()
            .map_err(|e| e.into_error())
            .context("writing the audio cache file")?;
        Ok(StreamFile {
            file: Positional::new(file),
            data_at: 0,
            channels: 2,
            sample_rate: self.sample_rate,
            frames: self.frames,
            peaks: OnceLock::from(self.peaks),
        })
    }
}

/// A file read at given offsets from several threads.
struct Positional {
    #[cfg(unix)]
    file: File,
    #[cfg(not(unix))]
    file: Mutex<File>,
}

impl Positional {
    #[cfg(unix)]
    fn new(file: File) -> Self {
        Self { file }
    }

    #[cfg(unix)]
    fn read_exact_at(&self, buf: &mut [u8], at: u64) -> io::Result<()> {
        std::os::unix::fs::FileExt::read_exact_at(&self.file, buf, at)
    }

    #[cfg(not(unix))]
    fn new(file: File) -> Self {
        Self {
            file: Mutex::new(file),
        }
    }

    #[cfg(not(unix))]
    fn read_exact_at(&self, buf: &mut [u8], at: u64) -> io::Result<()> {
        use std::io::{Read, Seek, SeekFrom};
        let mut file = self.file.lock().unwrap_or_else(|e| e.into_inner());
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(buf)
    }
}

/// Decoded audio in a file. As a [`SampleSource`] it blocks on the disk, so it
/// is for offline rendering and must not be read on the audio thread.
pub struct StreamFile {
    file: Positional,
    /// Byte offset of the first frame.
    data_at: u64,
    /// 1 or 2; mono is read as both sides.
    channels: u16,
    sample_rate: u32,
    frames: u64,
    /// Made on first use for a file opened with [`StreamFile::open`].
    peaks: OnceLock<Vec<(f32, f32)>>,
}

impl std::fmt::Debug for StreamFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamFile")
            .field("sample_rate", &self.sample_rate)
            .field("frames", &self.frames)
            .finish()
    }
}

impl StreamFile {
    /// Read audio that is already in a file: `frames` frames of little-endian
    /// 32-bit floats, `channels` (1 or 2) of them interleaved, starting at
    /// byte `data_at`. The data of a float WAV file is like that, so such a
    /// file can be played without a copy.
    pub fn open(
        file: File,
        data_at: u64,
        channels: u16,
        sample_rate: u32,
        frames: u64,
    ) -> Result<Self> {
        anyhow::ensure!(
            (1..=2).contains(&channels),
            "can only read mono or stereo, not {channels} channels"
        );
        let end = frames
            .checked_mul(u64::from(channels) * SAMPLE_BYTES)
            .and_then(|bytes| bytes.checked_add(data_at));
        let size = file.metadata().context("reading an audio file")?.len();
        anyhow::ensure!(
            end.is_some_and(|end| end <= size),
            "the audio file is shorter than it says"
        );
        Ok(Self {
            file: Positional::new(file),
            data_at,
            channels,
            sample_rate,
            frames,
            peaks: OnceLock::new(),
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Read the frames starting at `start`, with silence past the end.
    pub fn read_at(&self, start: u64, l: &mut [f32], r: &mut [f32]) -> io::Result<()> {
        let inside = self.frames.saturating_sub(start).min(l.len() as u64) as usize;
        let frame = usize::from(self.channels) * SAMPLE_BYTES as usize;
        // The right side is the last sample of a frame: the only one, if mono.
        let right = frame - SAMPLE_BYTES as usize;
        let mut bytes = [0u8; 1024 * FRAME_BYTES as usize];
        let mut done = 0;
        while done < inside {
            let n = (inside - done).min(1024);
            let chunk = &mut bytes[..n * frame];
            self.file
                .read_exact_at(chunk, self.data_at + (start + done as u64) * frame as u64)?;
            let sample = |b: &[u8]| f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            for (i, bytes) in chunk.chunks_exact(frame).enumerate() {
                l[done + i] = sample(bytes);
                r[done + i] = sample(&bytes[right..]);
            }
            done += n;
        }
        l[inside..].fill(0.0);
        r[inside..].fill(0.0);
        Ok(())
    }

    /// The summary `min_max` draws long ranges from, read from the file if
    /// this did not write it.
    fn peaks(&self) -> Option<&[(f32, f32)]> {
        if let Some(peaks) = self.peaks.get() {
            return Some(peaks);
        }
        let mut peaks = Vec::new();
        let (mut l, mut r) = (
            vec![0.0; PAGE_FRAMES as usize],
            vec![0.0; PAGE_FRAMES as usize],
        );
        let mut at = 0;
        while at < self.frames {
            let n = (self.frames - at).min(PAGE_FRAMES) as usize;
            self.read_at(at, &mut l[..n], &mut r[..n]).ok()?;
            // A page is a whole number of summary entries.
            for (l, r) in l[..n]
                .chunks(PEAK_FRAMES as usize)
                .zip(r[..n].chunks(PEAK_FRAMES as usize))
            {
                peaks.push(
                    l.iter()
                        .zip(r)
                        .map(|(l, r)| (l + r) * 0.5)
                        .fold((f32::MAX, f32::MIN), |p, v| (p.0.min(v), p.1.max(v))),
                );
            }
            at += n as u64;
        }
        Some(self.peaks.get_or_init(|| peaks))
    }

    /// All of it, in memory: for work that needs the whole signal at once.
    pub fn load(&self) -> Result<AudioClip> {
        let frames = usize::try_from(self.frames)?;
        let (mut l, mut r) = (vec![0.0; frames], vec![0.0; frames]);
        self.read_at(0, &mut l, &mut r)
            .context("reading the audio cache file")?;
        Ok(AudioClip {
            sample_rate: self.sample_rate,
            l,
            r,
        })
    }

    /// The lowest and highest value of the two channels' average over
    /// `frames`, or `None` if that holds no audio. Short ranges are exact;
    /// long ones come from the summary, so they may take in up to 511 frames
    /// either side.
    pub fn min_max(&self, frames: Range<u64>) -> Option<(f32, f32)> {
        let (a, z) = (frames.start, frames.end.min(self.frames));
        if a >= z {
            return None;
        }
        let mut out = (f32::MAX, f32::MIN);
        if z - a <= 2 * PEAK_FRAMES {
            let n = (z - a) as usize;
            let (mut l, mut r) = ([0.0; 2 * PEAK_FRAMES as usize], [0.0; 1024]);
            self.read_at(a, &mut l[..n], &mut r[..n]).ok()?;
            for (l, r) in l[..n].iter().zip(&r[..n]) {
                let v = (l + r) * 0.5;
                out = (out.0.min(v), out.1.max(v));
            }
        } else {
            let peaks = self.peaks()?;
            for p in &peaks[(a / PEAK_FRAMES) as usize..=((z - 1) / PEAK_FRAMES) as usize] {
                out = (out.0.min(p.0), out.1.max(p.1));
            }
        }
        Some(out)
    }
}

impl SampleSource for StreamFile {
    fn frames(&self) -> u64 {
        self.frames
    }

    fn read(&self, start: u64, l: &mut [f32], r: &mut [f32]) {
        if self.read_at(start, l, r).is_err() {
            l.fill(0.0);
            r.fill(0.0);
        }
    }
}

/// Frames in one page of a [`StreamCache`].
pub const PAGE_FRAMES: u64 = 16 * 1024;
/// The most pages one cache holds: 16 MiB of audio.
pub const MAX_PAGES: usize = 128;

struct Slot {
    /// The page held plus one, or zero while empty or being filled.
    tag: AtomicU64,
    /// Left then right, as float bits. Allocated the first time the slot is used.
    data: OnceLock<Box<[AtomicU32]>>,
}

/// The pages of a [`StreamFile`] that are in memory.
///
/// [`SampleSource::read`] never blocks, locks or allocates: frames whose page
/// is not in memory come out silent and are counted as an underrun. Pages are
/// brought in by [`StreamCache::keep`], from any other thread.
pub struct StreamCache {
    file: Arc<StreamFile>,
    slots: Box<[Slot]>,
    underruns: AtomicU64,
    /// One filler at a time.
    filling: Mutex<()>,
}

impl StreamCache {
    pub fn new(file: Arc<StreamFile>) -> Self {
        Self {
            file,
            slots: (0..MAX_PAGES)
                .map(|_| Slot {
                    tag: AtomicU64::new(0),
                    data: OnceLock::new(),
                })
                .collect(),
            underruns: AtomicU64::new(0),
            filling: Mutex::new(()),
        }
    }

    pub fn file(&self) -> &Arc<StreamFile> {
        &self.file
    }

    /// Reads so far that wanted audio which was not in memory yet.
    pub fn underruns(&self) -> u64 {
        self.underruns.load(Ordering::Relaxed)
    }

    /// Bytes of audio buffers allocated so far.
    pub fn resident_bytes(&self) -> usize {
        let used = self.slots.iter().filter(|s| s.data.get().is_some()).count();
        used * PAGE_FRAMES as usize * FRAME_BYTES as usize
    }

    /// Make the pages under `ranges` (in frames of the file) resident,
    /// reading what is missing from the disk. Ranges come most urgent first;
    /// if they need more than [`MAX_PAGES`] pages, the later ones are left
    /// out. Pages outside them stay until their room is needed.
    pub fn keep(&self, ranges: &[Range<u64>]) -> io::Result<()> {
        let _one = self.filling.lock().unwrap_or_else(|e| e.into_inner());
        let mut wanted: Vec<u64> = Vec::new();
        for range in ranges {
            let end = range.end.min(self.file.frames);
            if range.start >= end {
                continue;
            }
            for page in range.start / PAGE_FRAMES..=(end - 1) / PAGE_FRAMES {
                if wanted.len() < MAX_PAGES && !wanted.contains(&page) {
                    wanted.push(page);
                }
            }
        }
        let mut l = vec![0.0; PAGE_FRAMES as usize];
        let mut r = vec![0.0; PAGE_FRAMES as usize];
        for &page in &wanted {
            let tag = |s: &Slot| s.tag.load(Ordering::Relaxed);
            if self.slots.iter().any(|s| tag(s) == page + 1) {
                continue;
            }
            // An allocated slot nobody wants, else a new one.
            let free = |s: &&Slot| tag(s) == 0 || !wanted.contains(&(tag(s) - 1));
            let slot = self
                .slots
                .iter()
                .filter(|s| s.data.get().is_some())
                .find(free)
                .or_else(|| self.slots.iter().find(free));
            let Some(slot) = slot else { break };
            self.file.read_at(page * PAGE_FRAMES, &mut l, &mut r)?;
            let data = slot.data.get_or_init(|| {
                (0..2 * PAGE_FRAMES as usize)
                    .map(|_| AtomicU32::new(0))
                    .collect()
            });
            slot.tag.store(0, Ordering::Relaxed);
            // A reader that sees any of the new samples must see the tag gone.
            fence(Ordering::Release);
            let (left, right) = data.split_at(PAGE_FRAMES as usize);
            for (to, from) in left.iter().zip(&l).chain(right.iter().zip(&r)) {
                to.store(from.to_bits(), Ordering::Relaxed);
            }
            slot.tag.store(page + 1, Ordering::Release);
        }
        Ok(())
    }

    /// Copy part of one page out, if it is resident and stays so throughout.
    fn copy(&self, page: u64, from: usize, l: &mut [f32], r: &mut [f32]) -> bool {
        for slot in self.slots.iter() {
            if slot.tag.load(Ordering::Acquire) != page + 1 {
                continue;
            }
            let Some(data) = slot.data.get() else {
                continue;
            };
            let right = from + PAGE_FRAMES as usize;
            for (to, s) in l.iter_mut().zip(&data[from..]) {
                *to = f32::from_bits(s.load(Ordering::Relaxed));
            }
            for (to, s) in r.iter_mut().zip(&data[right..]) {
                *to = f32::from_bits(s.load(Ordering::Relaxed));
            }
            fence(Ordering::Acquire);
            if slot.tag.load(Ordering::Relaxed) == page + 1 {
                return true;
            }
        }
        false
    }
}

impl SampleSource for StreamCache {
    fn frames(&self) -> u64 {
        self.file.frames
    }

    fn read(&self, start: u64, l: &mut [f32], r: &mut [f32]) {
        let inside = self.file.frames.saturating_sub(start).min(l.len() as u64) as usize;
        let mut done = 0;
        let mut missed = false;
        while done < inside {
            let at = start + done as u64;
            let (page, from) = (at / PAGE_FRAMES, (at % PAGE_FRAMES) as usize);
            let n = (inside - done).min(PAGE_FRAMES as usize - from);
            let (l, r) = (&mut l[done..done + n], &mut r[done..done + n]);
            if !self.copy(page, from, l, r) {
                l.fill(0.0);
                r.fill(0.0);
                missed = true;
            }
            done += n;
        }
        l[inside..].fill(0.0);
        r[inside..].fill(0.0);
        if missed {
            self.underruns.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// A stretch of a cached file placed on the timeline, in frames.
#[derive(Clone)]
pub struct Placement {
    pub cache: Arc<StreamCache>,
    /// Timeline frame where it starts.
    pub start: u64,
    pub len: u64,
    /// File frame that plays at `start`.
    pub offset: u64,
}

/// What a disk reader has to keep in memory for a timeline to play.
#[derive(Clone, Default)]
pub struct Schedule {
    placements: Vec<Placement>,
}

impl Schedule {
    pub fn new(placements: Vec<Placement>) -> Self {
        Self { placements }
    }

    pub fn is_empty(&self) -> bool {
        self.placements.is_empty()
    }

    /// Make resident whatever plays from `position` for the next `ahead`
    /// frames, the page before it, and, with a cycle range, the audio right
    /// after the jump back. Call it every few tens of milliseconds while
    /// playing, and once before starting or after a seek.
    pub fn service(&self, position: u64, ahead: u64, cycle: Option<Range<u64>>) -> io::Result<()> {
        let mut windows = Vec::with_capacity(3);
        windows.push(position..position.saturating_add(ahead));
        if let Some(cycle) = cycle.filter(|c| c.start < c.end) {
            windows.push(cycle.start..cycle.start.saturating_add(ahead).min(cycle.end));
        }
        windows.push(position.saturating_sub(PAGE_FRAMES)..position);
        let mut caches: Vec<(&Arc<StreamCache>, Vec<Range<u64>>)> = Vec::new();
        for window in &windows {
            for p in &self.placements {
                let (a, z) = (window.start.max(p.start), window.end.min(p.start + p.len));
                if a >= z {
                    continue;
                }
                let range = p.offset + (a - p.start)..p.offset + (z - p.start);
                match caches.iter_mut().find(|(c, _)| Arc::ptr_eq(c, &p.cache)) {
                    Some((_, ranges)) => ranges.push(range),
                    None => caches.push((&p.cache, vec![range])),
                }
            }
        }
        for (cache, ranges) in caches {
            cache.keep(&ranges)?;
        }
        Ok(())
    }

    /// Underruns so far, over every file in the schedule.
    pub fn underruns(&self) -> u64 {
        let mut seen: Vec<&Arc<StreamCache>> = Vec::new();
        for p in &self.placements {
            if !seen.iter().any(|c| Arc::ptr_eq(c, &p.cache)) {
                seen.push(&p.cache);
            }
        }
        seen.iter().map(|c| c.underruns()).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mm_testdir::TestDir;

    fn sample(i: u64) -> f32 {
        (i % 100_003) as f32 / 100_003.0
    }

    fn file(dir: &TestDir, frames: u64) -> Arc<StreamFile> {
        let mut w = StreamWriter::create(dir.path(), 48_000).unwrap();
        let mut at = 0;
        while at < frames {
            let n = (frames - at).min(5000);
            let l: Vec<f32> = (at..at + n).map(sample).collect();
            let r: Vec<f32> = l.iter().map(|v| v * 0.5).collect();
            w.push(&l, &r).unwrap();
            at += n;
        }
        Arc::new(w.finish().unwrap())
    }

    fn read(source: &dyn SampleSource, start: u64, n: usize) -> (Vec<f32>, Vec<f32>) {
        let (mut l, mut r) = (vec![9.0; n], vec![9.0; n]);
        source.read(start, &mut l, &mut r);
        (l, r)
    }

    #[test]
    fn what_is_written_is_read_back_with_silence_after_it() {
        let dir = TestDir::new("mm-stream");
        let f = file(&dir, 40_000);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        let (l, r) = read(&*f, 39_000, 2000);
        assert_eq!(l[0], sample(39_000));
        assert_eq!(r[999], sample(39_999) * 0.5);
        assert!(l[1000..].iter().chain(&r[1000..]).all(|&v| v == 0.0));
        assert_eq!(f.load().unwrap().frames(), 40_000);
    }

    #[test]
    fn peaks_cover_the_audio() {
        let dir = TestDir::new("mm-stream");
        let f = file(&dir, 40_000);
        let exact = f.min_max(100..200).unwrap();
        assert!((exact.0 - sample(100) * 0.75).abs() < 1e-6);
        assert!((exact.1 - sample(199) * 0.75).abs() < 1e-6);
        let wide = f.min_max(0..40_000).unwrap();
        assert_eq!(wide.0, 0.0);
        assert!((wide.1 - sample(39_999) * 0.75).abs() < 1e-6);
        assert_eq!(f.min_max(40_000..50_000), None);
    }

    #[test]
    fn audio_already_in_a_file_is_read_where_it_is() {
        let dir = TestDir::new("mm-stream");
        for channels in [1u16, 2] {
            let path = dir.join(format!("{channels}.raw"));
            let mut bytes = vec![7u8; 44];
            for i in 0..3_000 {
                bytes.extend(sample(i).to_le_bytes());
                if channels == 2 {
                    bytes.extend((-sample(i)).to_le_bytes());
                }
            }
            std::fs::write(&path, bytes).unwrap();
            let open =
                |frames| StreamFile::open(File::open(&path).unwrap(), 44, channels, 48_000, frames);
            assert!(open(3_001).is_err());
            let f = open(3_000).unwrap();
            let (l, r) = read(&f, 2_000, 1_100);
            let side = if channels == 2 { -1.0 } else { 1.0 };
            assert_eq!((l[0], r[0]), (sample(2_000), sample(2_000) * side));
            assert_eq!((l[999], l[1_000]), (sample(2_999), 0.0));
            let (lo, hi) = f.min_max(0..3_000).unwrap();
            let top = if channels == 2 { 0.0 } else { sample(2_999) };
            assert_eq!((lo, hi), (0.0, top));
        }
    }

    #[test]
    fn a_page_that_is_not_in_yet_is_silent_and_counted() {
        let dir = TestDir::new("mm-stream");
        let cache = StreamCache::new(file(&dir, 100_000));
        let (l, _) = read(&cache, 20_000, 512);
        assert!(l.iter().all(|&v| v == 0.0));
        assert_eq!(cache.underruns(), 1);
        cache.keep(std::slice::from_ref(&(20_000..20_512))).unwrap();
        assert_eq!(
            read(&cache, 20_000, 512),
            read(&**cache.file(), 20_000, 512)
        );
        assert_eq!(cache.underruns(), 1);
    }

    #[test]
    fn reads_across_pages_and_past_the_end() {
        let dir = TestDir::new("mm-stream");
        let cache = StreamCache::new(file(&dir, 40_000));
        cache.keep(std::slice::from_ref(&(0..40_000))).unwrap();
        for start in [0, PAGE_FRAMES - 7, 2 * PAGE_FRAMES - 1, 39_900] {
            assert_eq!(read(&cache, start, 512), read(&**cache.file(), start, 512));
        }
        assert_eq!(cache.underruns(), 0);
    }

    #[test]
    fn playing_through_a_long_file_keeps_memory_bounded() {
        let dir = TestDir::new("mm-stream");
        let frames = 400 * PAGE_FRAMES;
        let cache = Arc::new(StreamCache::new(file(&dir, frames)));
        let schedule = Schedule::new(vec![Placement {
            cache: cache.clone(),
            start: 1000,
            len: frames,
            offset: 0,
        }]);
        let mut at = 1000;
        while at < frames {
            schedule.service(at, 6 * PAGE_FRAMES, None).unwrap();
            let (l, _) = read(&*cache, at - 1000, 256);
            assert_eq!(l[0], sample(at - 1000));
            at += 2 * PAGE_FRAMES + 311;
        }
        assert_eq!(schedule.underruns(), 0);
        assert!(cache.resident_bytes() <= MAX_PAGES * PAGE_FRAMES as usize * 8);
    }

    #[test]
    fn a_cycle_has_its_start_ready_before_it_jumps() {
        let dir = TestDir::new("mm-stream");
        let cache = Arc::new(StreamCache::new(file(&dir, 100 * PAGE_FRAMES)));
        let schedule = Schedule::new(vec![Placement {
            cache: cache.clone(),
            start: 0,
            len: 100 * PAGE_FRAMES,
            offset: 0,
        }]);
        let cycle = 10 * PAGE_FRAMES..80 * PAGE_FRAMES;
        schedule
            .service(79 * PAGE_FRAMES, 2 * PAGE_FRAMES, Some(cycle.clone()))
            .unwrap();
        read(&*cache, cycle.start, 512);
        assert_eq!(cache.underruns(), 0);
    }

    #[test]
    fn a_reader_racing_the_filler_never_sees_torn_audio() {
        let dir = TestDir::new("mm-stream");
        let frames = 3 * MAX_PAGES as u64 * PAGE_FRAMES / 2;
        let cache = StreamCache::new(file(&dir, frames));
        let done = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let third = frames / 3;
                for turn in 0..9u64 {
                    let start = turn % 3 * third;
                    cache
                        .keep(std::slice::from_ref(&(start..start + third)))
                        .unwrap();
                }
                done.store(true, Ordering::Release);
            });
            let (mut l, mut r) = ([0.0f32; 128], [0.0f32; 128]);
            let mut at = 0;
            while !done.load(Ordering::Acquire) {
                // Within one page, so a read is all audio or all silence.
                let start = at % (frames / PAGE_FRAMES) * PAGE_FRAMES + 64;
                cache.read(start, &mut l, &mut r);
                let silent = l.iter().all(|&v| v == 0.0);
                let right = l
                    .iter()
                    .enumerate()
                    .all(|(i, &v)| v == sample(start + i as u64));
                assert!(silent || right, "torn read at {start}");
                at += 7;
            }
        });
    }
}
