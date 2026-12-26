use super::{kit, motion, theme::Theme};
use ratatui::text::{Line, Span};
use std::{
    collections::VecDeque,
    fs, io,
    time::{Duration, Instant},
};

pub(super) const EVERY: Duration = Duration::from_secs(2);
const HISTORY: usize = 56;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Reading {
    pub ticks: u64,
    pub rss_kb: u64,
    pub at: Instant,
}

#[derive(Debug)]
pub(super) struct Sampled {
    pub pid: u32,
    pub tui: Reading,
    pub daemon: Option<Reading>,
}

pub(super) fn read(process: Option<u32>) -> io::Result<Reading> {
    let name = process.map_or_else(|| "self".to_owned(), |pid| pid.to_string());
    let stat = fs::read_to_string(format!("/proc/{name}/stat"))?;
    let rss = fs::read_to_string(format!("/proc/{name}/statm"))?;
    parse(&stat, &rss, Instant::now())
}

fn parse(stat: &str, statm: &str, at: Instant) -> io::Result<Reading> {
    let bad = || io::Error::other("unreadable process counters");
    let fields: Vec<&str> = stat
        .rsplit_once(')')
        .ok_or_else(bad)?
        .1
        .split_whitespace()
        .collect();
    let tick = |index: usize| -> io::Result<u64> {
        fields
            .get(index)
            .and_then(|f| f.parse().ok())
            .ok_or_else(bad)
    };
    let pages: u64 = statm
        .split_whitespace()
        .nth(1)
        .and_then(|f| f.parse().ok())
        .ok_or_else(bad)?;
    Ok(Reading {
        ticks: tick(11)? + tick(12)?,
        rss_kb: pages * rustix::param::page_size() as u64 / 1024,
        at,
    })
}

fn cpu(before: &Reading, after: &Reading) -> f32 {
    let seconds = after.at.saturating_duration_since(before.at).as_secs_f32();
    if seconds <= 0.0 {
        return 0.0;
    }
    let ticks = after.ticks.saturating_sub(before.ticks) as f32;
    ticks / rustix::param::clock_ticks_per_second() as f32 / seconds * 100.0
}

#[derive(Debug, Default)]
pub(super) struct Usage {
    pub pid: Option<u32>,
    tui: Option<Reading>,
    daemon: Option<Reading>,
    tui_cpu: f32,
    daemon_cpu: Option<f32>,
    history: VecDeque<f32>,
    pub asked: bool,
    last: Option<Instant>,
}

impl Usage {
    pub(super) fn due(&self, now: Instant) -> Option<Duration> {
        if self.asked {
            return None;
        }
        let wait = self.last.map_or(Duration::ZERO, |at| {
            EVERY.saturating_sub(now.saturating_duration_since(at))
        });
        Some(wait)
    }

    pub(super) fn record(&mut self, sampled: Sampled) -> bool {
        let before = self.shown();
        self.asked = false;
        self.pid = Some(sampled.pid);
        self.last = Some(sampled.tui.at);
        if let Some(before) = self.tui {
            self.tui_cpu = cpu(&before, &sampled.tui);
            if self.history.len() == HISTORY {
                self.history.pop_front();
            }
            self.history.push_back(self.tui_cpu);
        }
        self.daemon_cpu = match (self.daemon, sampled.daemon) {
            (Some(before), Some(after)) => Some(cpu(&before, &after)),
            _ => None,
        };
        self.tui = Some(sampled.tui);
        self.daemon = sampled.daemon;
        self.shown() != before
    }

    fn shown(&self) -> (Vec<u32>, String) {
        let top = self.history.iter().copied().fold(1.0, f32::max);
        let graph = self
            .history
            .iter()
            .map(|s| (s / top * 16.0).ceil() as u32)
            .collect();
        let numbers = format!(
            "{:.1} {:?} {:?} {:?}",
            self.tui_cpu,
            self.daemon_cpu.map(|c| format!("{c:.1}")),
            self.tui.map(|r| r.rss_kb / 1024),
            self.daemon.map(|r| r.rss_kb / 1024),
        );
        (graph, numbers)
    }

    pub(super) fn failed(&mut self, now: Instant) {
        self.asked = false;
        self.last = Some(now);
        self.tui = None;
        self.daemon = None;
        self.daemon_cpu = None;
    }

    pub(super) fn forget(&mut self) {
        self.tui = None;
        self.daemon = None;
        self.daemon_cpu = None;
        self.history.clear();
        self.last = None;
    }

    pub(super) fn lines(&self, theme: &Theme, width: usize, rows: usize) -> Vec<Line<'static>> {
        let (Some(tui), true) = (self.tui, self.last.is_some()) else {
            return Vec::new();
        };
        let megabytes = |kb: u64| format!("{:.0} MB", kb as f64 / 1024.0);
        let percent = |cpu: f32| format!("cpu {cpu:.1}%");
        let latest = (!self.history.is_empty()).then_some(self.tui_cpu);
        let aside = latest.map_or_else(|| "cpu -".to_owned(), percent);
        let mut lines = vec![kit::heading(theme, "RUNTIME", &aside, width)];
        if self.history.len() > 1 {
            let samples: Vec<f32> = self.history.iter().copied().collect();
            let cells = width.min(HISTORY / 2);
            lines.extend(
                motion::graph(theme.glyphs, &samples, cells, rows)
                    .into_iter()
                    .map(|row| Line::styled(row, theme.accent)),
            );
        }
        let mut memory = vec![
            Span::styled("ren ", theme.muted),
            Span::raw(megabytes(tui.rss_kb)),
        ];
        if let Some(daemon) = self.daemon {
            memory.push(Span::styled("   background ", theme.muted));
            memory.push(Span::raw(megabytes(daemon.rss_kb)));
        }
        lines.push(Line::from(memory));
        lines.push(Line::default());
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: u64, ticks: u64, rss_kb: u64, base: Instant) -> Reading {
        Reading {
            ticks,
            rss_kb,
            at: base + Duration::from_secs(seconds),
        }
    }

    #[test]
    fn counters_parse_even_when_the_command_name_has_spaces_and_parentheses()
    -> Result<(), io::Error> {
        let stat = "12 (a b) c) S 1 2 3 4 5 6 7 8 9 10 40 25 0 0 20 0 1 0 100 1 2";
        let found = parse(stat, "1000 250 10 1 0 5 0", Instant::now())?;
        assert_eq!(found.ticks, 65);
        assert_eq!(found.rss_kb, 250 * rustix::param::page_size() as u64 / 1024);
        assert!(parse("garbage", "1 2", Instant::now()).is_err());
        assert!(parse(stat, "1", Instant::now()).is_err());
        Ok(())
    }

    #[test]
    fn cpu_is_the_share_of_one_core_over_the_interval() {
        let base = Instant::now();
        let per_second = rustix::param::clock_ticks_per_second();
        let share = cpu(&at(0, 0, 1, base), &at(2, per_second, 1, base));
        assert!((share - 50.0).abs() < 0.01, "{share}");
        assert_eq!(cpu(&at(1, 5, 1, base), &at(1, 9, 1, base)), 0.0);
    }

    #[test]
    fn history_is_bounded_and_forgetting_restarts_the_clock() {
        let base = Instant::now();
        let mut usage = Usage::default();
        for second in 0..100 {
            usage.record(Sampled {
                pid: 7,
                tui: at(second * 2, second, 100, base),
                daemon: None,
            });
        }
        assert_eq!(usage.history.len(), HISTORY);
        usage.forget();
        assert!(usage.history.is_empty() && usage.due(base) == Some(Duration::ZERO));
    }

    #[test]
    fn a_request_in_flight_is_not_asked_again() {
        let mut usage = Usage::default();
        assert_eq!(usage.due(Instant::now()), Some(Duration::ZERO));
        usage.asked = true;
        assert_eq!(usage.due(Instant::now()), None);
    }
}
