//! Agent avatars: expressions and motion over the art in `creatures`.

use super::{
    creatures::{ALL, Creature},
    pixel::{self, Grid, Ink},
};
use protocol::Avatar;

pub(super) const SMALL_WIDTH: usize = 9;
pub(super) const LARGE_WIDTH: usize = 2 * SMALL_WIDTH;
// Changes land on a shared grid so many avatars wake the screen together.
const BUSY_TICK: u64 = 100;
const CALM_TICK: u64 = 500;
const CELEBRATES_FOR: u64 = 3_000;
const CRIES_FOR: u64 = 4_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Mood {
    #[default]
    Resting,
    Sleeping,
    Working,
    Waiting,
    Done,
    Failed,
}

impl Mood {
    pub(super) const fn busy(self) -> bool {
        matches!(self, Self::Working | Self::Waiting)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Eyes {
    #[default]
    Open,
    Shut,
    Happy,
    Wide,
    Left,
    Right,
    Sad,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Look {
    eyes: Eyes,
    crouch: bool,
    // The creature's own gesture: an ear, a hem, a puff.
    gesture: bool,
    tear: u8,
    mark: char,
}

const fn look(eyes: Eyes, mark: char) -> Look {
    Look {
        eyes,
        crouch: false,
        gesture: false,
        tear: 0,
        mark,
    }
}

fn creature(avatar: Avatar) -> &'static Creature {
    // A number from a newer build still draws something.
    ALL[usize::from(avatar.creature) % ALL.len()]
}

// The look at `ms` and how long until it changes; `changed` is when this mood began.
fn at(avatar: Avatar, mood: Mood, ms: u64, changed: Option<u64>) -> (Look, Option<u64>) {
    let age = changed.map(|then| ms.saturating_sub(then));
    let hop = |l: Look| Look { crouch: true, ..l };
    let gesture = |l: Look| Look { gesture: true, ..l };
    // Personality: calm blinks, bouncy hops, curious looks about.
    let (tempo, habit) = match avatar.face % Avatar::FACES {
        0 => (140, look(Eyes::Shut, ' ')),
        1 => (80, hop(look(Eyes::Happy, ' '))),
        _ => (100, look(Eyes::Right, ' ')),
    };
    let open = look(Eyes::Open, ' ');
    let sad = look(Eyes::Sad, '!');
    let clip: Vec<(u64, Look)> = match mood {
        Mood::Resting => vec![
            (2_400, open),
            (200, look(Eyes::Shut, ' ')),
            (2_200, open),
            (600, habit),
            (1_800, open),
            (500, gesture(open)),
        ],
        Mood::Sleeping => vec![
            (2_000, look(Eyes::Shut, 'z')),
            (2_000, look(Eyes::Shut, ' ')),
        ],
        Mood::Working => vec![
            (600, look(Eyes::Left, '•')),
            (600, look(Eyes::Right, '·')),
            (500, gesture(look(Eyes::Open, '•'))),
            (200, look(Eyes::Shut, '·')),
            (
                400,
                Look {
                    mark: '•', ..habit
                },
            ),
        ],
        Mood::Waiting => vec![
            (900, look(Eyes::Open, '?')),
            (600, look(Eyes::Wide, ' ')),
            (900, look(Eyes::Open, '?')),
            (500, gesture(look(Eyes::Open, '?'))),
        ],
        Mood::Done if age.is_some_and(|age| age < CELEBRATES_FOR) => vec![
            (300, hop(look(Eyes::Happy, '✦'))),
            (300, look(Eyes::Happy, '✓')),
        ],
        Mood::Done => return (look(Eyes::Happy, '✓'), None),
        Mood::Failed if age.is_some_and(|age| age < CRIES_FOR) => {
            [1, 2, 3].map(|tear| (350, Look { tear, ..sad })).to_vec()
        }
        Mood::Failed => return (Look { tear: 1, ..sad }, None),
    };
    let tick = if mood.busy() { BUSY_TICK } else { CALM_TICK };
    let scaled = |length: u64| (length * tempo / 100).div_ceil(tick) * tick;
    let period: u64 = clip.iter().map(|(length, _)| scaled(*length)).sum();
    let offset = u64::from(avatar.creature) * 700 + u64::from(avatar.colour) * 300;
    let into = (ms + offset / tick * tick) % period;
    let mut end = 0;
    for (length, shown) in clip {
        end += scaled(length);
        if into < end {
            return (shown, Some(end - into));
        }
    }
    (open, Some(period - into))
}

fn dot(grid: &mut Grid, x: usize, y: usize, ink: Ink) {
    if let Some(cell) = grid.get_mut(y).and_then(|row| row.get_mut(x)) {
        *cell = ink;
    }
}

// Eyes are holes in the coat, so an expression moves, fills or lengthens them.
fn eyes(grid: &mut Grid, creature: &Creature, eyes: Eyes) {
    for (x, y) in creature.eyes {
        let tall = creature
            .art
            .get(y + 1)
            .and_then(|row| row.as_bytes().get(x))
            == Some(&b'.');
        let height = 1 + usize::from(tall);
        let inward = |to: usize| (1..SMALL_WIDTH - 1).contains(&to);
        let (to_x, to_y, to_height) = match eyes {
            Eyes::Open | Eyes::Sad => continue,
            Eyes::Shut => {
                for row in y..y + height {
                    dot(grid, x, row, Ink::Shade);
                }
                continue;
            }
            Eyes::Happy => (x, y - 1, height),
            Eyes::Wide => (x, y, 2),
            // Eyes by the edge stay put: moving them would notch the outline.
            Eyes::Left if inward(x - 1) && inward(x) => (x - 1, y, height),
            Eyes::Right if inward(x + 1) && inward(x) => (x + 1, y, height),
            Eyes::Left | Eyes::Right => continue,
        };
        for row in y..y + height {
            dot(grid, x, row, Ink::Coat);
        }
        for row in to_y..to_y + to_height {
            dot(grid, to_x, row, Ink::Empty);
        }
    }
}

// The ghost sways its hem; everyone else flicks an ear.
fn gesture(grid: &mut Grid, creature: u8) {
    if creature % Avatar::CREATURES == 5 {
        if let Some(hem) = grid.last_mut() {
            hem.rotate_right(1);
        }
        return;
    }
    for x in SMALL_WIDTH / 2 + 1..SMALL_WIDTH {
        dot(grid, x, 0, Ink::Empty);
    }
}

fn draw(avatar: Avatar, shown: Look, large: bool) -> Grid {
    let creature = creature(avatar);
    let mut grid: Grid = creature
        .art
        .iter()
        .map(|row| row.chars().map(Ink::from_art).collect())
        .collect();
    eyes(&mut grid, creature, shown.eyes);
    if shown.tear > 0 {
        let (x, y) = creature.eyes[0];
        dot(&mut grid, x, y + usize::from(shown.tear), Ink::Tear);
    }
    if shown.gesture {
        gesture(&mut grid, avatar.creature);
    }
    // One spare row, so a bob moves the creature without cutting it.
    let at = if shown.crouch { 0 } else { grid.len() };
    grid.insert(at, vec![Ink::Empty; SMALL_WIDTH]);
    if large { pixel::doubled(&grid) } else { grid }
}

#[derive(Debug)]
pub(super) struct Portrait {
    pub grid: Grid,
    pub mark: char,
    /// Milliseconds until it next looks different.
    pub due: Option<u64>,
}

fn still(mood: Mood) -> Look {
    match mood {
        Mood::Resting => look(Eyes::Open, ' '),
        Mood::Sleeping => look(Eyes::Shut, 'z'),
        Mood::Working => look(Eyes::Right, '•'),
        Mood::Waiting => look(Eyes::Wide, '?'),
        Mood::Done => look(Eyes::Happy, '✓'),
        Mood::Failed => Look {
            tear: 1,
            ..look(Eyes::Sad, '!')
        },
    }
}

/// `clock` is `None` when nothing may move.
pub(super) fn portrait(
    avatar: Avatar,
    mood: Mood,
    clock: Option<u64>,
    changed: Option<u64>,
    large: bool,
) -> Portrait {
    let (shown, due) = match clock {
        Some(ms) => at(avatar, mood, ms, changed),
        None => (still(mood), None),
    };
    Portrait {
        grid: draw(avatar, shown, large),
        mark: shown.mark,
        due,
    }
}

/// The five-cell face for single lines, and when it next changes. Only busy agents blink.
pub(super) fn face(
    avatar: Avatar,
    mood: Mood,
    clock: Option<u64>,
    unicode: bool,
) -> (String, Option<u64>) {
    let creature = creature(avatar);
    let [left, mouth, right] = if unicode {
        creature.face
    } else {
        creature.ascii
    };
    let (shown, due) = match clock.filter(|_| mood.busy()) {
        Some(ms) => at(avatar, mood, ms, None),
        None => (still(mood), None),
    };
    let eye = match shown.eyes {
        Eyes::Shut => '-',
        Eyes::Happy => '^',
        Eyes::Sad => 'x',
        Eyes::Wide => 'O',
        Eyes::Open | Eyes::Left | Eyes::Right => 'o',
    };
    (format!("{left}{eye}{mouth}{eye}{right}"), due)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    const MOODS: [Mood; 6] = [
        Mood::Resting,
        Mood::Sleeping,
        Mood::Working,
        Mood::Waiting,
        Mood::Done,
        Mood::Failed,
    ];

    fn all() -> impl Iterator<Item = Avatar> {
        (0..Avatar::CREATURES).flat_map(|creature| {
            (0..Avatar::FACES).map(move |face| Avatar {
                creature,
                colour: 0,
                face,
            })
        })
    }

    #[test]
    fn art_is_complete_and_keeps_its_size_through_every_expression() {
        assert_eq!(ALL.len(), usize::from(Avatar::CREATURES));
        for creature in ALL {
            assert!(creature.art.iter().all(|r| r.len() == SMALL_WIDTH));
            for (x, y) in creature.eyes {
                assert_eq!(creature.art[y].as_bytes()[x], b'.');
            }
        }
        for avatar in all() {
            for mood in MOODS {
                for ms in (0..12_000).step_by(300) {
                    for (large, width, height) in [(false, SMALL_WIDTH, 8), (true, LARGE_WIDTH, 16)]
                    {
                        let grid = portrait(avatar, mood, Some(ms), Some(0), large).grid;
                        assert_eq!(grid.len(), height);
                        assert!(grid.iter().all(|row| row.len() == width));
                    }
                }
                assert_eq!(face(avatar, mood, Some(7), false).0.len(), 5);
            }
        }
        let looks: HashSet<String> = all()
            .filter(|a| a.face == 0)
            .map(|a| format!("{:?}", portrait(a, Mood::Resting, None, None, false).grid))
            .collect();
        assert_eq!(looks.len(), usize::from(Avatar::CREATURES));
    }

    #[test]
    fn moods_move_in_their_own_ways_and_finishing_settles() {
        let cat = Avatar::default();
        let frames = |mood| -> HashSet<String> {
            (0..20_000)
                .step_by(100)
                .map(|ms| format!("{:?}", portrait(cat, mood, Some(ms), None, true).grid))
                .collect()
        };
        for mood in [Mood::Resting, Mood::Working, Mood::Waiting] {
            assert!(frames(mood).len() > 2, "{mood:?}");
        }
        for mood in [Mood::Done, Mood::Failed] {
            assert!(
                portrait(cat, mood, Some(100), Some(0), true).due.is_some(),
                "{mood:?}"
            );
            let settled = portrait(cat, mood, Some(60_000), Some(0), true);
            assert!(settled.due.is_none(), "{mood:?}");
        }
        assert!(portrait(cat, Mood::Working, None, None, true).due.is_none());
        let bouncy = Avatar { face: 1, ..cat };
        let due = |a, ms| portrait(a, Mood::Resting, Some(ms), None, true).due;
        assert!(
            (0..9_000)
                .step_by(100)
                .any(|ms| due(cat, ms) != due(bouncy, ms))
        );
    }
}
