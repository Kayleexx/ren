//! Avatar art: nine by seven pixels, one colour each, eyes and mouths cut out.

pub(super) struct Creature {
    pub art: [&'static str; 7],
    // The upper pixel of each eye, as (x, y).
    pub eyes: [(usize, usize); 2],
    pub face: [char; 3],
    pub ascii: [char; 3],
}

const CAT: Creature = Creature {
    art: [
        "o.......o",
        "oo.....oo",
        "ooooooooo",
        "o.ooooo.o",
        "ooooooooo",
        "oo.ooo.oo",
        ".ooooooo.",
    ],
    eyes: [(1, 3), (7, 3)],
    face: ['=', '.', '='],
    ascii: ['=', '.', '='],
};

const BUNNY: Creature = Creature {
    art: [
        ".o.....o.",
        ".o.....o.",
        ".oo...oo.",
        ".ooooooo.",
        "oo.ooo.oo",
        "ooooooooo",
        ".ooooooo.",
    ],
    eyes: [(2, 4), (6, 4)],
    face: ['(', 'x', ')'],
    ascii: ['(', 'x', ')'],
};

const BEAR: Creature = Creature {
    art: [
        "oo.....oo",
        "ooooooooo",
        ".ooooooo.",
        "oo.ooo.oo",
        "ooooooooo",
        "ooo.o.ooo",
        ".ooooooo.",
    ],
    eyes: [(2, 3), (6, 3)],
    face: ['ʕ', 'ᴥ', 'ʔ'],
    ascii: ['c', 'u', 'o'],
};

const FROG: Creature = Creature {
    art: [
        ".oo...oo.",
        "oooo.oooo",
        "o.ooooo.o",
        "ooooooooo",
        "ooooooooo",
        "oo.....oo",
        ".ooooooo.",
    ],
    eyes: [(1, 2), (7, 2)],
    face: ['{', '‿', '}'],
    ascii: ['{', '_', '}'],
};

const OWL: Creature = Creature {
    art: [
        "o.......o",
        "ooooooooo",
        "oo.ooo.oo",
        "oo.ooo.oo",
        "oooo.oooo",
        ".ooooooo.",
        "..oo.oo..",
    ],
    eyes: [(2, 2), (6, 2)],
    face: ['<', 'v', '>'],
    ascii: ['<', 'v', '>'],
};

const GHOST: Creature = Creature {
    art: [
        "..ooooo..",
        ".ooooooo.",
        "ooooooooo",
        "oo.ooo.oo",
        "ooooooooo",
        "oooo.oooo",
        "oo.oo..oo",
    ],
    eyes: [(2, 3), (6, 3)],
    face: ['~', 'o', '~'],
    ascii: ['~', 'o', '~'],
};

const FOX: Creature = Creature {
    art: [
        "o.......o",
        "oo.....oo",
        "ooo...ooo",
        "ooooooooo",
        "o.ooooo.o",
        ".ooooooo.",
        "...ooo...",
    ],
    eyes: [(1, 4), (7, 4)],
    face: ['>', 'ω', '<'],
    ascii: ['>', 'w', '<'],
};

const AXOLOTL: Creature = Creature {
    art: [
        "o.......o",
        ".ooooooo.",
        "oo.ooo.oo",
        ".ooooooo.",
        "ooooooooo",
        ".ooo.ooo.",
        "..ooooo..",
    ],
    eyes: [(2, 2), (6, 2)],
    face: ['}', 'u', '{'],
    ascii: ['}', 'u', '{'],
};

// The position is stored with each agent: add creatures at the end only.
pub(super) const ALL: [&Creature; 8] = [&CAT, &BUNNY, &BEAR, &FROG, &OWL, &GHOST, &FOX, &AXOLOTL];
