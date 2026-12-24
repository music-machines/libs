//! The timers and file descriptors a plugin asks its host to watch, mostly for
//! its window. The main thread asks what is due every few milliseconds, then
//! calls the plugin with nothing locked.

use std::os::fd::RawFd;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// A plugin that asks for more of either is not given them.
const MAX: usize = 256;
/// The shortest timer period given.
const FASTEST: Duration = Duration::from_millis(10);

struct Timer<K> {
    key: K,
    period: Duration,
    next: Instant,
}

struct Watched<K> {
    key: K,
    fd: RawFd,
    events: i16,
}

struct State<K> {
    timers: Vec<Timer<K>>,
    fds: Vec<Watched<K>>,
}

pub(crate) struct RunLoop<K> {
    state: Mutex<State<K>>,
}

/// What a plugin should be called about.
pub(crate) enum Due<K> {
    Timer(K),
    /// With `poll`'s `revents`.
    Fd(K, RawFd, i16),
}

impl<K: Copy> RunLoop<K> {
    pub const fn new() -> Self {
        Self {
            state: Mutex::new(State {
                timers: Vec::new(),
                fds: Vec::new(),
            }),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State<K>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn add_timer(&self, key: K, period: Duration) -> bool {
        let timers = &mut self.state().timers;
        if timers.len() >= MAX {
            return false;
        }
        let period = period.max(FASTEST);
        timers.push(Timer {
            key,
            period,
            next: Instant::now() + period,
        });
        true
    }

    /// Whether any was removed.
    pub fn remove_timers(&self, which: impl Fn(&K) -> bool) -> bool {
        let timers = &mut self.state().timers;
        let before = timers.len();
        timers.retain(|t| !which(&t.key));
        timers.len() < before
    }

    /// Watch `fd` for `events`, as `poll` names them.
    pub fn add_fd(&self, key: K, fd: RawFd, events: i16) -> bool {
        let fds = &mut self.state().fds;
        if fds.len() >= MAX || fd < 0 {
            return false;
        }
        fds.retain(|w| w.fd != fd);
        fds.push(Watched { key, fd, events });
        true
    }

    /// Whether any was removed.
    pub fn remove_fds(&self, which: impl Fn(&K, RawFd) -> bool) -> bool {
        let fds = &mut self.state().fds;
        let before = fds.len();
        fds.retain(|w| !which(&w.key, w.fd));
        fds.len() < before
    }

    /// The timers that have come round and the descriptors with something to
    /// say. Does not wait.
    pub fn due(&self) -> Vec<Due<K>> {
        let mut state = self.state();
        let now = Instant::now();
        let mut due = Vec::new();
        for t in &mut state.timers {
            if t.next <= now {
                // A late timer fires once, not once for each period missed.
                t.next = now + t.period;
                due.push(Due::Timer(t.key));
            }
        }
        if state.fds.is_empty() {
            return due;
        }
        let mut polled: Vec<libc::pollfd> = state
            .fds
            .iter()
            .map(|w| libc::pollfd {
                fd: w.fd,
                events: w.events,
                revents: 0,
            })
            .collect();
        // SAFETY: the array and its length match.
        let ready = unsafe { libc::poll(polled.as_mut_ptr(), polled.len() as libc::nfds_t, 0) };
        if ready > 0 {
            for (watched, p) in state.fds.iter().zip(&polled) {
                if p.revents != 0 && p.revents & libc::POLLNVAL == 0 {
                    due.push(Due::Fd(watched.key, watched.fd, p.revents));
                }
            }
        }
        due
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::fd::AsRawFd;

    #[test]
    fn timers_come_round_and_descriptors_are_noticed() {
        let run = RunLoop::<u32>::new();
        assert!(run.add_timer(1, Duration::ZERO));
        assert!(run.due().is_empty(), "not yet");
        std::thread::sleep(FASTEST * 3);
        assert!(matches!(run.due()[..], [Due::Timer(1)]), "once");
        assert!(run.remove_timers(|k| *k == 1));

        let (mut write, read) = std::os::unix::net::UnixStream::pair().unwrap();
        assert!(run.add_fd(2, read.as_raw_fd(), libc::POLLIN));
        assert!(run.due().is_empty());
        write.write_all(b"x").unwrap();
        assert!(matches!(run.due()[..], [Due::Fd(2, ..)]));
        assert!(run.remove_fds(|_, fd| fd == read.as_raw_fd()));
        assert!(run.due().is_empty());
    }
}
