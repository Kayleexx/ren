//! Pixel art in half-block cells, two pixels tall and up to two colours each.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Ink {
    #[default]
    Empty,
    Coat,
    Shade,
    Pink,
    Tear,
}

impl Ink {
    pub(super) const fn from_art(c: char) -> Self {
        match c {
            'o' => Self::Coat,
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
