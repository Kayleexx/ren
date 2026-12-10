use super::theme::Glyphs;
use std::time::{Duration, Instant};

pub(super) const TICK: Duration = Duration::from_millis(120);

const SPIN: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const PLAIN: [&str; 4] = ["|", "/", "-", "\\"];

pub(super) fn frame(now: Instant, epoch: Instant) -> u64 {
    (now.saturating_duration_since(epoch).as_millis() / TICK.as_millis()) as u64
}

pub(super) fn spinner(g: &Glyphs, frame: u64, offset: usize, still: bool) -> &'static str {
    if still {
        return g.online;
    }
    let step = frame as usize + offset * 3;
    if g.unicode() {
        SPIN[step % SPIN.len()]
    } else {
        PLAIN[step % PLAIN.len()]
    }
}

const LEFT: [u32; 4] = [0x40, 0x04, 0x02, 0x01];
const RIGHT: [u32; 4] = [0x80, 0x20, 0x10, 0x08];

fn column(height: u32, bits: [u32; 4]) -> u32 {
    bits.iter().take(height as usize).sum()
}

pub(super) fn graph(g: &Glyphs, samples: &[f32], cells: usize, rows: usize) -> Vec<String> {
    if rows < 2 || !g.unicode() {
        return vec![trace(g, samples, cells)];
    }
    let take = samples.len().min(cells * 2);
    let recent = &samples[samples.len() - take..];
    let top = recent.iter().copied().fold(1.0, f32::max);
    let levels = (rows * 4) as f32;
    let mut heights = vec![0u32; cells * 2 - take];
    heights.extend(
        recent
            .iter()
            .map(|s| (s / top * levels).ceil().clamp(1.0, levels) as u32),
    );
    (0..rows)
        .map(|row| {
            let floor = ((rows - 1 - row) * 4) as u32;
            heights
                .chunks(2)
                .map(|pair| {
                    let within = |h: u32| h.saturating_sub(floor).min(4);
                    let dots = column(within(pair[0]), LEFT)
                        + pair.get(1).map_or(0, |h| column(within(*h), RIGHT));
                    char::from_u32(0x2800 + dots).unwrap_or(' ')
                })
                .collect()
        })
        .collect()
}

pub(super) fn trace(g: &Glyphs, samples: &[f32], cells: usize) -> String {
    if !g.unicode() {
        return samples
            .iter()
            .rev()
            .take(cells)
            .rev()
            .map(|s| g.level(*s))
            .collect();
    }
    let take = samples.len().min(cells * 2);
    let recent = &samples[samples.len() - take..];
    recent
        .chunks(2)
        .map(|pair| {
            let height = |s: f32| (s / 100.0 * 4.0).ceil().clamp(1.0, 4.0) as u32;
            let left = column(height(pair[0]), LEFT);
            let right = pair.get(1).map_or(0, |s| column(height(*s), RIGHT));
            char::from_u32(0x2800 + left + right).unwrap_or(' ')
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::{prefs::ThemeName, theme::Theme};

    fn glyphs(locale: &'static str) -> &'static Glyphs {
        Theme::detect(ThemeName::Midnight, true, |name| {
            (name == "LANG").then(|| locale.to_owned())
        })
        .glyphs
    }

    #[test]
    fn helpers_are_a_wave_and_stillness_is_a_held_mark() {
        let g = glyphs("en_US.UTF-8");
        assert_ne!(spinner(g, 3, 0, false), spinner(g, 3, 1, false));
        assert_eq!(spinner(g, 3, 0, true), g.online);
        assert_eq!(spinner(glyphs("C"), 1, 0, false), "/");
    }

    #[test]
    fn a_graph_keeps_its_size_and_scales_to_the_highest_sample() {
        let g = glyphs("en_US.UTF-8");
        let drawn = graph(g, &[0.0, 0.5, 8.0], 6, 4);
        assert_eq!(drawn.len(), 4);
        assert!(drawn.iter().all(|row| row.chars().count() == 6));
        assert_eq!(drawn[0].chars().last(), Some('\u{28b8}'));
        assert_eq!(graph(g, &[3.0, 4.0], 6, 1).len(), 1);
        assert_eq!(graph(glyphs("C"), &[3.0, 4.0], 6, 4).len(), 1);
    }

    #[test]
    fn a_trace_packs_two_samples_per_cell_and_stays_inside_the_braille_block() {
        let g = glyphs("en_US.UTF-8");
        let drawn = trace(g, &[0.0, 100.0, 50.0, 25.0, 100.0], 2);
        assert_eq!(drawn.chars().count(), 2);
        assert!(
            drawn
                .chars()
                .all(|c| ('\u{2800}'..='\u{28ff}').contains(&c))
        );
        assert_eq!(trace(g, &[], 5), "");
        assert_eq!(trace(glyphs("C"), &[100.0; 9], 4).chars().count(), 4);
    }
}
