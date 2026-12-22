use super::{clipboard::base64, pixel::Grid};
use ratatui::{
    style::{Color, Style},
    text::Span,
};
use std::{
    collections::VecDeque,
    hash::{DefaultHasher, Hash, Hasher},
};

const PLACEHOLDER: char = '\u{10EEEE}';
const PLACES: [char; 12] = [
    '\u{305}', '\u{30D}', '\u{30E}', '\u{310}', '\u{312}', '\u{33D}', '\u{33E}', '\u{33F}',
    '\u{346}', '\u{34A}', '\u{34B}', '\u{34C}',
];
const CELL: (u16, u16) = (8, 20);
const KEPT: usize = 64;
const CHUNK: usize = 4096;

#[derive(Debug, Default)]
pub(super) struct Images {
    sent: VecDeque<u32>,
    pending: String,
    cell: Option<(usize, usize)>,
}

pub(super) fn supported(env: impl Fn(&str) -> Option<String>) -> bool {
    env("TMUX").is_none()
        && env("TERM").is_some_and(|term| term == "xterm-ghostty" || term == "xterm-kitty")
}

impl Images {
    pub(super) fn measure(&mut self, window: Option<ratatui::backend::WindowSize>) {
        self.cell = window.and_then(|window| {
            let (cells, pixels) = (window.columns_rows, window.pixels);
            let cell = (
                pixels.width.checked_div(cells.width)?,
                pixels.height.checked_div(cells.height)?,
            );
            (cell.0 > 1 && cell.1 > 3).then(|| (cell.0.into(), cell.1.into()))
        });
    }

    pub(super) fn show(
        &mut self,
        grid: &Grid,
        tint: impl Fn(super::pixel::Ink) -> Option<Color>,
    ) -> Vec<Vec<Span<'static>>> {
        let width = grid.first().map_or(0, Vec::len);
        let columns = width.div_ceil(2).min(PLACES.len());
        let rows = grid.len().div_ceil(4).min(PLACES.len());
        let cell = self.cell.unwrap_or((CELL.0.into(), CELL.1.into()));
        let (wide, tall) = (columns * cell.0, rows * cell.1);
        let above = rows * 4 - grid.len().min(rows * 4);
        let mut pixels = vec![0u8; wide * tall * 4];
        for (number, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (x, y) = (number % wide * 2 / cell.0, number / wide * 4 / cell.1);
            let ink = y
                .checked_sub(above)
                .and_then(|y| grid.get(y))
                .and_then(|row| row.get(x));
            if let Some(Color::Rgb(r, g, b)) = ink.and_then(|ink| tint(*ink)) {
                pixel.copy_from_slice(&[r, g, b, 255]);
            }
        }
        let mut hasher = DefaultHasher::new();
        pixels.hash(&mut hasher);
        let id = (hasher.finish() % 0x00FF_FFFF) as u32 + 1;
        if !self.sent.contains(&id) {
            self.send(id, &pixels, (wide, tall), (columns, rows));
        }
        let [_, r, g, b] = id.to_be_bytes();
        let style = Style::new().fg(Color::Rgb(r, g, b));
        PLACES[..rows]
            .iter()
            .map(|row| {
                PLACES[..columns]
                    .iter()
                    .map(|column| {
                        Span::styled(String::from_iter([PLACEHOLDER, *row, *column]), style)
                    })
                    .collect()
            })
            .collect()
    }

    fn send(
        &mut self,
        id: u32,
        pixels: &[u8],
        (wide, tall): (usize, usize),
        (columns, rows): (usize, usize),
    ) {
        if self.sent.len() >= KEPT
            && let Some(old) = self.sent.pop_front()
        {
            self.pending
                .push_str(&format!("\x1b_Ga=d,d=I,i={old},q=2\x1b\\"));
        }
        self.sent.push_back(id);
        let data = base64(pixels);
        let mut rest = data.as_str();
        let mut head = format!("a=T,U=1,f=32,s={wide},v={tall},c={columns},r={rows},i={id},q=2,");
        while !rest.is_empty() {
            let (part, after) = rest.split_at(rest.len().min(CHUNK));
            let more = u8::from(!after.is_empty());
            self.pending
                .push_str(&format!("\x1b_G{head}m={more};{part}\x1b\\"));
            head.clear();
            rest = after;
        }
    }

    pub(super) fn take(&mut self) -> String {
        std::mem::take(&mut self.pending)
    }

    pub(super) fn forget(&mut self) {
        self.sent.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::{super::pixel::Ink, *};

    #[test]
    fn a_picture_is_half_as_tall_and_sent_once_per_look() {
        let mut images = Images::default();
        let grid = vec![vec![Ink::Coat; 19]; 18];
        let tint = |_| Some(Color::Rgb(1, 2, 3));
        let cells = images.show(&grid, tint);
        assert_eq!((cells.len(), cells[0].len()), (5, 10));
        assert!(
            images
                .take()
                .starts_with("\x1b_Ga=T,U=1,f=32,s=80,v=100,c=10,r=5,")
        );
        images.show(&grid, tint);
        assert_eq!(images.take(), "");
        images.forget();
        images.show(&grid, tint);
        assert!(!images.take().is_empty());
    }

    #[test]
    fn only_terminals_that_show_images_get_one() {
        let term = |term: &'static str, tmux: bool| {
            supported(move |name| match name {
                "TERM" => Some(term.to_owned()),
                "TMUX" => tmux.then(|| "x".to_owned()),
                _ => None,
            })
        };
        assert!(term("xterm-ghostty", false) && term("xterm-kitty", false));
        assert!(!term("xterm-256color", false) && !term("xterm-ghostty", true));
    }
}
