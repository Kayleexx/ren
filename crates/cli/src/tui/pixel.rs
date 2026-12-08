//! Pixel art in half-block cells, two pixels tall and up to two colours each.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Ink {
    #[default]
    Empty,
    Coat,
    Shade,
    Light,
    Pink,
    Dark,
    Accent,
    White,
    Tear,
}

impl Ink {
    pub(super) const fn from_art(c: char) -> Self {
        match c {
            'o' => Self::Coat,
            's' => Self::Shade,
            'l' => Self::Light,
            'p' => Self::Pink,
            'd' => Self::Dark,
            'a' => Self::Accent,
            _ => Self::Empty,
        }
    }
}

pub(super) type Grid = Vec<Vec<Ink>>;

/// Each pixel doubled both ways, for large screens.
pub(super) fn doubled(grid: &Grid) -> Grid {
    grid.iter()
        .flat_map(|row| {
            let wide: Vec<Ink> = row.iter().flat_map(|ink| [*ink, *ink]).collect();
            [wide.clone(), wide]
        })
        .collect()
}
