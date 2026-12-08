//! Agent avatars: a two-row pixel sprite and a five-cell face.

use protocol::Avatar;

pub(super) const FRAME_MS: u64 = 600;
pub(super) const SPRITE_WIDTH: usize = 10;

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
    // Only busy agents move, so idle ones need no timer.
    pub(super) const fn animated(self) -> bool {
        matches!(self, Self::Working | Self::Waiting)
    }

    const fn mark(self, beat: u64) -> char {
        match self {
            Self::Resting => ' ',
            Self::Sleeping => 'z',
            Self::Working => {
                if beat.is_multiple_of(2) {
                    '•'
                } else {
                    '·'
                }
            }
            Self::Waiting => '?',
            Self::Done => '✓',
            Self::Failed => '!',
        }
    }
}

struct Creature {
    pixels: [&'static str; 4],
    eyes: [usize; 2],
    face: [char; 3],
    ascii: [char; 3],
}

// Cat, bunny, bear, frog, owl, ghost, fox, robot.
const CREATURES: [Creature; Avatar::CREATURES as usize] = [
    Creature {
        pixels: ["#......#", "########", "########", ".##..##."],
        eyes: [2, 5],
        face: ['=', '.', '='],
        ascii: ['=', '.', '='],
    },
    Creature {
        pixels: [".##..##.", "########", "###..###", ".######."],
        eyes: [2, 5],
        face: ['(', 'x', ')'],
        ascii: ['(', 'x', ')'],
    },
    Creature {
        pixels: ["##....##", "########", "###..###", ".######."],
        eyes: [2, 5],
        face: ['ʕ', 'ᴥ', 'ʔ'],
        ascii: ['c', 'u', 'o'],
    },
    Creature {
        pixels: ["###..###", "########", "########", "##....##"],
        eyes: [1, 6],
        face: ['{', '‿', '}'],
        ascii: ['{', '_', '}'],
    },
    Creature {
        pixels: ["#.####.#", "########", "###..###", "..#..#.."],
        eyes: [2, 5],
        face: ['<', 'v', '>'],
        ascii: ['<', 'v', '>'],
    },
    Creature {
        pixels: ["..####..", ".######.", ".######.", ".#.##.#."],
        eyes: [2, 5],
        face: ['~', 'o', '~'],
        ascii: ['~', 'o', '~'],
    },
    Creature {
        pixels: ["##....##", "########", ".######.", "...##..."],
        eyes: [2, 5],
        face: ['>', 'ω', '<'],
        ascii: ['>', 'w', '<'],
    },
    Creature {
        pixels: ["...##...", "########", "########", "#.#..#.#"],
        eyes: [2, 5],
        face: ['[', '=', ']'],
        ascii: ['[', '=', ']'],
    },
];

fn creature(avatar: Avatar) -> &'static Creature {
    // A number from a newer build still draws something.
    &CREATURES[usize::from(avatar.creature % Avatar::CREATURES)]
}

fn blinking(avatar: Avatar, mood: Mood, beat: u64) -> bool {
    let offset = u64::from(avatar.creature) + u64::from(avatar.colour);
    mood.animated() && (beat + offset).is_multiple_of(5)
}

pub(super) fn sprite(avatar: Avatar, mood: Mood, beat: Option<u64>) -> [String; 2] {
    let creature = creature(avatar);
    let mut canvas = creature
        .pixels
        .map(|row| -> [bool; 8] { std::array::from_fn(|x| row.as_bytes()[x] == b'#') });
    let beat = beat.unwrap_or(1);
    let shut = matches!(mood, Mood::Sleeping) || blinking(avatar, mood, beat);
    for eye in creature.eyes {
        match avatar.face % Avatar::FACES {
            _ if shut => {}
            0 => canvas[1][eye] = false,
            1 => {
                canvas[1][eye] = false;
                canvas[2][eye] = false;
            }
            _ => {
                canvas[1][eye] = false;
                canvas[1][if eye < 4 { eye - 1 } else { eye + 1 }] = false;
            }
        }
    }
    let mut rows = [0, 1].map(|row| {
        (0..8)
            .map(|x| match (canvas[row * 2][x], canvas[row * 2 + 1][x]) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            })
            .collect::<String>()
    });
    rows[0].push(' ');
    rows[0].push(mood.mark(beat));
    rows[1].push_str("  ");
    rows
}

pub(super) fn face(avatar: Avatar, mood: Mood, beat: Option<u64>, unicode: bool) -> String {
    let creature = creature(avatar);
    let [left, mouth, right] = if unicode {
        creature.face
    } else {
        creature.ascii
    };
    let eye = match mood {
        _ if blinking(avatar, mood, beat.unwrap_or(1)) => '-',
        Mood::Sleeping => '-',
        Mood::Done => '^',
        Mood::Failed => 'x',
        Mood::Waiting => 'o',
        Mood::Resting | Mood::Working => {
            let open = if unicode {
                ['•', '°', 'o']
            } else {
                ['o', '\'', '*']
            };
            open[usize::from(avatar.face % Avatar::FACES)]
        }
    };
    format!("{left}{eye}{mouth}{eye}{right}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use unicode_segmentation::UnicodeSegmentation;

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
    fn every_creature_is_distinct_keeps_its_size_and_only_busy_ones_move() {
        let looks: HashSet<[String; 2]> = all().map(|a| sprite(a, Mood::Resting, None)).collect();
        assert_eq!(looks.len(), usize::from(Avatar::CREATURES * Avatar::FACES));
        let moods = [
            Mood::Resting,
            Mood::Sleeping,
            Mood::Working,
            Mood::Waiting,
            Mood::Done,
            Mood::Failed,
        ];
        for avatar in all() {
            for mood in moods {
                for row in sprite(avatar, mood, Some(0)) {
                    assert_eq!(row.chars().count(), SPRITE_WIDTH);
                }
                assert_eq!(face(avatar, mood, Some(3), true).graphemes(true).count(), 5);
                assert!(face(avatar, mood, Some(3), false).is_ascii());
                let frames: HashSet<_> = (0..10).map(|b| sprite(avatar, mood, Some(b))).collect();
                assert_eq!(frames.len() > 1, mood.animated(), "{mood:?}");
            }
        }
    }
}
