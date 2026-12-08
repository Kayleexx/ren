//! Agent avatars: expressions and motion over the art in `creatures`.

use super::{
    creatures::{ALL, Creature, Sprite},
    pixel::{Grid, Ink},
};
use protocol::Avatar;

pub(super) const SMALL_WIDTH: usize = 13;
pub(super) const LARGE_WIDTH: usize = 23;
// Terminal rows; a pixel is half a cell, so close to square.
pub(super) const SMALL_ROWS: usize = 5;
pub(super) const LARGE_ROWS: usize = 9;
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
pub(super) enum Eyes {
    #[default]
    Open,
    Shut,
    Happy,
    Wide,
    Left,
    Right,
    Sad,
}

// How the body sits in its canvas. The feet stay put except in a hop.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Body {
    #[default]
    Still,
    Hop,
    Stretch,
    Squash,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Look {
    eyes: Eyes,
    body: Body,
    // The creature's own gesture: an ear, a wing, a beak.
    gesture: bool,
    tear: u8,
    mark: char,
}

const fn look(eyes: Eyes, mark: char) -> Look {
    Look {
        eyes,
        body: Body::Still,
        gesture: false,
        tear: 0,
        mark,
    }
}

const fn posed(body: Body, eyes: Eyes, mark: char) -> Look {
    Look {
        body,
        ..look(eyes, mark)
    }
}

fn creature(avatar: Avatar) -> &'static Creature {
    // A number from a newer build still draws something.
    ALL[usize::from(avatar.creature) % ALL.len()]
}

// A hello when someone picks the agent: shorter than two seconds and never looped.
fn greeting(age: u64) -> Option<(Look, u64)> {
    let wave = Look {
        gesture: true,
        ..look(Eyes::Happy, '♥')
    };
    let mut end = 0;
    for (length, shown) in [
        (200, posed(Body::Hop, Eyes::Happy, '✦')),
        (200, posed(Body::Squash, Eyes::Happy, '✦')),
        (300, posed(Body::Hop, Eyes::Wide, '♥')),
        (300, posed(Body::Stretch, Eyes::Happy, '♥')),
        (600, wave),
    ] {
        end += length;
        if age < end {
            return Some((shown, end - age));
        }
    }
    None
}

// The look at `ms` and how long until it changes; `changed` is when this mood began.
fn at(avatar: Avatar, mood: Mood, ms: u64, changed: Option<u64>) -> (Look, Option<u64>) {
    let age = changed.map(|then| ms.saturating_sub(then));
    let gesture = |l: Look| Look { gesture: true, ..l };
    // Personality: calm blinks, bouncy hops, curious looks about.
    let (tempo, habit) = match avatar.face % Avatar::FACES {
        0 => (140, look(Eyes::Shut, ' ')),
        1 => (80, posed(Body::Hop, Eyes::Happy, ' ')),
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
            (2_000, open),
            (500, posed(Body::Stretch, Eyes::Shut, ' ')),
        ],
        Mood::Sleeping => vec![
            (2_000, posed(Body::Squash, Eyes::Shut, 'z')),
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
            (600, posed(Body::Stretch, Eyes::Wide, ' ')),
            (900, look(Eyes::Open, '?')),
            (500, gesture(look(Eyes::Open, '?'))),
        ],
        Mood::Done if age.is_some_and(|age| age < CELEBRATES_FOR) => vec![
            (300, posed(Body::Hop, Eyes::Happy, '✦')),
            (300, posed(Body::Squash, Eyes::Happy, '✓')),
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

pub(super) fn dot(grid: &mut Grid, x: usize, y: usize, ink: Ink) {
    if let Some(cell) = grid.get_mut(y).and_then(|row| row.get_mut(x)) {
        *cell = ink;
    }
}

pub(super) fn assemble(creature: &Creature, sprite: &Sprite, gesture: bool) -> Grid {
    sprite
        .art
        .iter()
        .enumerate()
        .map(|(y, row)| {
            let moved = sprite
                .gesture
                .iter()
                .find(|(at, _)| gesture && *at == y)
                .map(|(_, moved)| *moved);
            let right = moved.unwrap_or(row);
            let left = if creature.one_sided { row } else { right };
            left.chars()
                .chain(right.chars().rev().skip(1))
                .map(Ink::from_art)
                .collect()
        })
        .collect()
}

// Pixels of one eye, counted from its outer edge so both mirror each other.
fn shape(eyes: Eyes, size: usize) -> Vec<(usize, isize)> {
    let rows =
        |from: isize, to: isize| (from..to).flat_map(move |y| (0..size).map(move |x| (x, y)));
    let full = size as isize;
    match eyes {
        Eyes::Open | Eyes::Left | Eyes::Right => rows(0, full).collect(),
        Eyes::Wide => rows(-1, full).collect(),
        Eyes::Shut => rows(full - 1, full).collect(),
        // A raised line when small, an arch when there is room for one.
        Eyes::Happy if size < 3 => rows(0, 1).collect(),
        Eyes::Happy => vec![(1, 0), (0, 1), (2, 1)],
        Eyes::Sad => (0..size).map(|y| (size - 1 - y, y as isize)).collect(),
    }
}

pub(super) fn stamp(grid: &mut Grid, sprite: &Sprite, eyes: Eyes, size: usize) {
    let (x, y) = sprite.eye;
    let width = grid.first().map_or(0, Vec::len);
    let aside: isize = match eyes {
        Eyes::Left => -1,
        Eyes::Right => 1,
        _ => 0,
    };
    for (outer, mirrored) in [(x, false), (width.saturating_sub(x + size), true)] {
        let left = outer.saturating_add_signed(aside);
        // On a dark patch a closed eye is a light line, or it would vanish.
        let patched = grid.get(y).and_then(|row| row.get(left)) == Some(&Ink::Shade);
        let closed = matches!(eyes, Eyes::Shut | Eyes::Happy | Eyes::Sad);
        let ink = if patched && closed {
            Ink::White
        } else {
            Ink::Dark
        };
        for (dx, dy) in shape(eyes, size) {
            let dx = if mirrored { size - 1 - dx } else { dx };
            dot(grid, left + dx, y.saturating_add_signed(dy), ink);
        }
        // The same glint on both, as from one lamp.
        let open = matches!(eyes, Eyes::Open | Eyes::Left | Eyes::Right | Eyes::Wide);
        if (size > 2 || patched) && open {
            let top = y - usize::from(eyes == Eyes::Wide);
            dot(grid, left, top, Ink::White);
        }
    }
}

fn draw(avatar: Avatar, shown: Look, large: bool) -> Grid {
    let creature = creature(avatar);
    let (sprite, size) = if large {
        (&creature.large, 3)
    } else {
        (&creature.small, 2)
    };
    let mut grid = assemble(creature, sprite, shown.gesture);
    stamp(&mut grid, sprite, shown.eyes, size);
    if shown.tear > 0 {
        let (x, y) = sprite.eye;
        dot(
            &mut grid,
            x,
            y + size - 1 + usize::from(shown.tear),
            Ink::Tear,
        );
    }
    // One spare row above, so a hop or stretch is never cut off.
    let blank = vec![Ink::Empty; grid.first().map_or(0, Vec::len)];
    let waist = sprite.eye.1.saturating_sub(2);
    match shown.body {
        Body::Still => grid.insert(0, blank),
        Body::Hop => grid.push(blank),
        Body::Stretch => grid.insert(waist, grid[waist].clone()),
        Body::Squash => {
            grid.remove(waist);
            grid.splice(0..0, [blank.clone(), blank]);
        }
    }
    grid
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
    greeted: Option<u64>,
    large: bool,
) -> Portrait {
    let (shown, due) = match clock {
        Some(ms) => match greeted.and_then(|then| greeting(ms.saturating_sub(then))) {
            Some((shown, due)) => (shown, Some(due)),
            None => at(avatar, mood, ms, changed),
        },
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
    const EYES: [Eyes; 7] = [
        Eyes::Open,
        Eyes::Shut,
        Eyes::Happy,
        Eyes::Wide,
        Eyes::Left,
        Eyes::Right,
        Eyes::Sad,
    ];

    fn all() -> impl Iterator<Item = Avatar> {
        (0..Avatar::CREATURES).map(|creature| Avatar {
            creature,
            ..Avatar::default()
        })
    }

    #[test]
    fn art_is_complete_and_every_eye_stays_on_the_face() {
        assert_eq!(ALL.len(), usize::from(Avatar::CREATURES));
        for creature in ALL {
            for (sprite, size, width) in [
                (&creature.small, 2, SMALL_WIDTH),
                (&creature.large, 3, LARGE_WIDTH),
            ] {
                let half = width / 2 + 1;
                let patches = sprite.gesture.iter().map(|(_, row)| row);
                assert!(sprite.art.iter().chain(patches).all(|r| r.len() == half));
                assert!(sprite.gesture.iter().all(|(y, row)| sprite.art[*y] != *row));
                for gesture in [false, true] {
                    let bare = assemble(creature, sprite, gesture);
                    for eyes in EYES {
                        let mut faced = bare.clone();
                        stamp(&mut faced, sprite, eyes, size);
                        for (before, after) in bare.iter().zip(&faced) {
                            for (before, after) in before.iter().zip(after) {
                                assert!(before == after || *before != Ink::Empty, "{eyes:?}");
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn every_frame_keeps_its_size_and_every_creature_its_own_shape() {
        for avatar in all() {
            for mood in MOODS {
                for ms in (0..14_000).step_by(300) {
                    for (large, width, rows) in [
                        (false, SMALL_WIDTH, SMALL_ROWS),
                        (true, LARGE_WIDTH, LARGE_ROWS),
                    ] {
                        for greeted in [None, Some(0)] {
                            let grid =
                                portrait(avatar, mood, Some(ms), Some(0), greeted, large).grid;
                            assert_eq!(grid.len(), rows * 2);
                            assert!(grid.iter().all(|row| row.len() == width));
                        }
                    }
                }
                assert_eq!(face(avatar, mood, Some(7), false).0.len(), 5);
            }
            for large in [false, true] {
                let shown = |eyes| draw(avatar, look(eyes, ' '), large);
                for eyes in &EYES[1..] {
                    assert_ne!(shown(*eyes), shown(Eyes::Open), "{avatar:?} {eyes:?}");
                }
                let gesture = Look {
                    gesture: true,
                    ..look(Eyes::Open, ' ')
                };
                assert_ne!(draw(avatar, gesture, large), shown(Eyes::Open));
            }
        }
        for large in [false, true] {
            let shapes: HashSet<String> = all()
                .map(|a| format!("{:?}", draw(a, look(Eyes::Open, ' '), large)))
                .collect();
            assert_eq!(shapes.len(), usize::from(Avatar::CREATURES));
        }
    }

    #[test]
    fn moods_move_in_their_own_ways_and_reactions_end() {
        let cat = Avatar::default();
        let shown =
            |mood, ms, changed, greeted| portrait(cat, mood, Some(ms), changed, greeted, true);
        let frames = |mood| -> HashSet<String> {
            (0..20_000)
                .step_by(100)
                .map(|ms| format!("{:?}", shown(mood, ms, None, None).grid))
                .collect()
        };
        for mood in [Mood::Resting, Mood::Working, Mood::Waiting] {
            assert!(frames(mood).len() > 2, "{mood:?}");
        }
        for mood in [Mood::Done, Mood::Failed] {
            assert!(shown(mood, 100, Some(0), None).due.is_some(), "{mood:?}");
            assert!(shown(mood, 60_000, Some(0), None).due.is_none(), "{mood:?}");
        }
        assert_ne!(
            shown(Mood::Resting, 0, None, Some(0)).grid,
            shown(Mood::Resting, 0, None, None).grid
        );
        let over = shown(Mood::Resting, 5_000, None, Some(0));
        assert_eq!(over.grid, shown(Mood::Resting, 5_000, None, None).grid);
        assert!(
            portrait(cat, Mood::Working, None, None, Some(0), true)
                .due
                .is_none()
        );
        let bouncy = Avatar { face: 1, ..cat };
        let due = |a, ms| portrait(a, Mood::Resting, Some(ms), None, None, true).due;
        assert!(
            (0..9_000)
                .step_by(100)
                .any(|ms| due(cat, ms) != due(bouncy, ms))
        );
    }
}
