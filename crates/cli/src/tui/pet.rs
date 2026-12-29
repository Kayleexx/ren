//! Ren's moods and sprites. Poses follow real events; time only plays them out.

use super::{
    avatar, creatures,
    pixel::{Grid, Ink},
};

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const SLEEP_AFTER: u64 = 90_000;
/// Yawns and slow blinks start this long before sleep.
const DROWSY: u64 = 20_000;
const SAID_FOR: u64 = 4_000;
/// How often a cat frozen by low memory asks to be looked at again.
const STRAINED_RECHECK: u64 = 30_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Eyes {
    #[default]
    Open,
    Shut,
    Asleep,
    Left,
    Right,
    Wide,
    Puzzled,
    Happy,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Pose {
    pub eyes: Eyes,
    pub ear_down: bool,
    pub lifted: bool,
    /// -1 leans the head left, 1 right.
    pub tilt: i8,
    pub blush: bool,
    /// Quarter turns of a roll.
    pub turn: u8,
    /// Which step of the rising hearts is shown; 0 is none.
    pub hearts: u8,
    pub stretched: bool,
    /// 0 is hidden; 1 and 2 are the two ends of a wag.
    pub tail: u8,
    pub mark: Option<&'static str>,
    /// Rows not yet assembled, from the top.
    pub unbuilt: u8,
}

/// A short reaction to something that just happened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Act {
    Wake,
    Bounce,
    Curious,
    Happy,
    Hop,
    Blush,
    Love,
    Tilt,
    Roll,
    Yawn,
    Surprise,
    /// Lasts until the user does something.
    Confused,
}

const GREETINGS: [(Act, &str); 7] = [
    (Act::Hop, "boing!"),
    (Act::Blush, "hehe."),
    (Act::Love, "purr."),
    (Act::Tilt, "hm?"),
    (Act::Roll, "wheee!"),
    (Act::Yawn, "mmmh."),
    (Act::Surprise, "oh!"),
];
const COOLDOWN: u64 = 100;

/// What is true right now.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Facts {
    pub lost: bool,
    pub working: bool,
    pub listening: bool,
    /// Working for a while with nothing back from the model yet.
    pub slow: bool,
}

#[derive(Debug)]
pub(super) struct Pet {
    /// Set by the event loop before each update and draw.
    pub now: Instant,
    /// Reduced motion: moods show as still pictures and no timer runs.
    pub still: bool,
    /// The machine is short of memory, so nothing decorative moves.
    pub strained: bool,
    said: Option<(String, Instant)>,
    greeted: Option<(usize, Instant)>,
    greeting: Option<(Act, Instant)>,
    act: Option<(Act, Instant)>,
    active: Instant,
    born: Instant,
    seed: u64,
    /// Counts interruptions, so each quiet spell fidgets differently.
    stir: u64,
}

const fn eyes(eyes: Eyes) -> Pose {
    Pose {
        eyes,
        ear_down: false,
        lifted: false,
        tilt: 0,
        blush: false,
        turn: 0,
        hearts: 0,
        stretched: false,
        tail: 0,
        mark: None,
        unbuilt: 0,
    }
}

const OPEN: Pose = eyes(Eyes::Open);
const SHUT: Pose = eyes(Eyes::Shut);
const UP: Pose = Pose {
    lifted: true,
    ..OPEN
};
const TILTED: Pose = Pose { tilt: -1, ..OPEN };
const CURIOUS: Pose = eyes(Eyes::Wide);
const LEFT: Pose = eyes(Eyes::Left);
const RIGHT: Pose = eyes(Eyes::Right);
const CONFUSED: Pose = Pose {
    mark: Some("?"),
    ..eyes(Eyes::Puzzled)
};
const STRETCH: Pose = Pose {
    stretched: true,
    ..SHUT
};
const WAG_OUT: Pose = Pose { tail: 1, ..OPEN };
const WAG_IN: Pose = Pose { tail: 2, ..OPEN };
const SPARKLE: Pose = Pose {
    mark: Some("✦"),
    ..UP
};
const STARTLED: Pose = Pose {
    mark: Some("!"),
    lifted: true,
    ..eyes(Eyes::Wide)
};
const GASP: Pose = Pose {
    mark: Some("!"),
    ..eyes(Eyes::Wide)
};
const BUILDING: Pose = Pose {
    unbuilt: 3,
    ..STRETCH
};
const BUILT: Pose = Pose {
    unbuilt: 2,
    ..STRETCH
};
const GLAD: Pose = eyes(Eyes::Happy);
const LEAP: Pose = Pose {
    lifted: true,
    ..GLAD
};
const SHY: Pose = Pose {
    blush: true,
    ..OPEN
};
const BLUSHING: Pose = Pose {
    blush: true,
    ..GLAD
};
const LOVE_LOW: Pose = Pose {
    hearts: 1,
    ..BLUSHING
};
const LOVE_MID: Pose = Pose {
    hearts: 2,
    ..BLUSHING
};
const LOVE_HIGH: Pose = Pose {
    hearts: 3,
    ..BLUSHING
};
const PONDER: Pose = Pose {
    tilt: -1,
    mark: Some("?"),
    ..eyes(Eyes::Wide)
};
const PONDER_RIGHT: Pose = Pose { tilt: 1, ..PONDER };
const ROLL_SIDE: Pose = Pose { turn: 1, ..GLAD };
const ROLL_OVER: Pose = Pose { turn: 2, ..GLAD };
const ROLL_BACK: Pose = Pose { turn: 3, ..GLAD };

const fn asleep(mark: &'static str) -> Pose {
    Pose {
        mark: Some(mark),
        ..eyes(Eyes::Asleep)
    }
}

const EAR: Pose = Pose {
    ear_down: true,
    ..OPEN
};
const PEEK: Pose = eyes(Eyes::Puzzled);
const YAWN: Pose = Pose {
    mark: Some("o"),
    ..STRETCH
};
const DOZING: Pose = asleep("z");
const DREAMING: Pose = asleep("zz");

/// Frames as `(milliseconds, pose)`, played back to back.
type Clip = &'static [(u64, Pose)];

/// Something done now and then: one clip in each slot of time, at a random point in it.
struct Habit {
    slot: u64,
    clips: &'static [Clip],
}

const BLINK: Clip = &[(160, SHUT)];
const DOUBLE_BLINK: Clip = &[(140, SHUT), (180, OPEN), (140, SHUT)];
const LOOK: Clip = &[(800, LEFT), (250, OPEN), (800, RIGHT)];
const EARS: Clip = &[(180, EAR), (160, OPEN), (180, EAR)];
const HOP: Clip = &[(180, UP), (160, OPEN), (160, UP)];
const STRETCHING: Clip = &[(300, SHUT), (900, STRETCH), (200, SHUT)];
const WAG: Clip = &[(220, WAG_OUT), (220, WAG_IN), (220, WAG_OUT), (220, WAG_IN)];

/// Short slots and mostly whole-body moves: long pauses between blinks read as frozen.
const IDLE: Habit = Habit {
    slot: 2_800,
    clips: &[HOP, LOOK, EARS, BLINK, WAG, STRETCHING, DOUBLE_BLINK],
};
const SLEEPY: Habit = Habit {
    slot: 5_000,
    clips: &[
        &[(900, SHUT)],
        &[(1_200, YAWN), (500, SHUT)],
        &[(600, SHUT), (700, OPEN), (900, SHUT)],
    ],
};
/// Rare on purpose: a sleeping cat should cost next to nothing.
const ASLEEP: Habit = Habit {
    slot: 20_000,
    clips: &[
        &[(1_500, DREAMING), (1_500, DOZING), (1_500, DREAMING)],
        &[(250, PEEK), (900, DOZING), (400, PEEK)],
        &[(1_500, DREAMING)],
        &[
            (700, STRETCH),
            (600, OPEN),
            (700, LEFT),
            (700, RIGHT),
            (400, SHUT),
        ],
    ],
};
/// Something waits for the user: it cocks its head now and then, and comes straight back.
const LISTENING: Habit = Habit {
    slot: 2_800,
    clips: &[&[(900, TILTED)], BLINK, LOOK, EARS],
};
const BUSY: Habit = Habit {
    slot: 3_500,
    clips: &[BLINK, LOOK, BLINK, HOP, EARS],
};
const PUZZLING: Habit = Habit {
    slot: 6_000,
    clips: &[BLINK, LOOK, DOUBLE_BLINK],
};

/// The frame showing `at` milliseconds into a clip, and how long it has left.
fn playing(clip: Clip, at: u64) -> Option<(Pose, u64)> {
    let mut end = 0;
    clip.iter().find_map(|&(length, pose)| {
        end += length;
        (at < end).then(|| (pose, end - at))
    })
}

fn length(clip: Clip) -> u64 {
    clip.iter().map(|(length, _)| length).sum()
}

/// SplitMix64: enough variety for a cat, and repeatable from its seed.
fn mix(value: u64) -> u64 {
    let mut z = value.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

fn reaction(act: Act) -> Clip {
    match act {
        Act::Wake => &[(70, BUILDING), (70, BUILT), (600, STRETCH), (200, SHUT)],
        Act::Bounce => &[(180, UP), (140, OPEN), (180, UP)],
        Act::Curious => &[(500, CURIOUS), (500, LEFT), (500, RIGHT)],
        Act::Hop => &[
            (200, LEAP),
            (160, GLAD),
            (200, LEAP),
            (160, GLAD),
            (200, LEAP),
            (500, BLUSHING),
        ],
        Act::Blush => &[(250, SHY), (1_100, BLUSHING), (300, SHY)],
        Act::Love => &[
            (260, LOVE_LOW),
            (260, LOVE_MID),
            (260, LOVE_HIGH),
            (260, LOVE_LOW),
            (260, LOVE_MID),
            (260, LOVE_HIGH),
        ],
        Act::Tilt => &[(700, PONDER), (150, OPEN), (700, PONDER_RIGHT)],
        Act::Roll => &[
            (170, ROLL_SIDE),
            (170, ROLL_OVER),
            (170, ROLL_BACK),
            (130, GLAD),
            (170, ROLL_SIDE),
            (170, ROLL_OVER),
            (170, ROLL_BACK),
            (450, BLUSHING),
        ],
        Act::Yawn => &[(300, SHUT), (1_000, YAWN), (200, SHUT), (250, OPEN)],
        Act::Surprise => &[(450, STARTLED), (200, GASP), (200, STARTLED), (500, GASP)],
        Act::Happy => &[(220, SPARKLE), (160, OPEN), (220, SPARKLE), (600, SHUT)],
        Act::Confused => &[],
    }
}

fn since(now: Instant, then: Instant) -> u64 {
    u64::try_from(now.saturating_duration_since(then).as_millis()).unwrap_or(u64::MAX)
}

impl Pet {
    pub(super) fn new(still: bool) -> Self {
        // A clock before 1970 only costs the cat its variety.
        let clock = SystemTime::now().duration_since(UNIX_EPOCH);
        let seed = clock.map_or(0, |t| t.as_secs() ^ u64::from(t.subsec_nanos()));
        Self::seeded(still, seed)
    }

    pub(super) fn watched(&self) -> u64 {
        since(self.now, self.born) / 1000
    }

    fn seeded(still: bool, seed: u64) -> Self {
        let now = Instant::now();
        Self {
            now,
            still,
            strained: false,
            said: None,
            greeted: None,
            greeting: None,
            // Arriving counts as the user coming back.
            act: Some((Act::Wake, now)),
            active: now,
            born: now,
            seed,
            stir: 0,
        }
    }

    fn frozen(&self) -> bool {
        self.still || self.strained
    }

    pub(super) fn say(&mut self, line: impl Into<String>) {
        self.said = Some((line.into(), self.now));
    }

    /// The speech bubble, while it lasts.
    pub(super) fn says(&self) -> Option<&str> {
        let (line, at) = self.said.as_ref()?;
        (since(self.now, *at) < SAID_FOR).then_some(line.as_str())
    }

    // Dropped while one is playing, so rapid clicks never queue.
    pub(super) fn greet(&mut self) {
        if self.greeted.is_some_and(|(_, until)| self.now < until) {
            return;
        }
        let last = self.greeted.map(|(index, _)| index);
        self.stir += 1;
        let count = GREETINGS.len() as u64;
        let mut index = (mix(self.seed ^ mix(self.stir)) % count) as usize;
        if Some(index) == last {
            index = (index + 1) % GREETINGS.len();
        }
        let (act, line) = GREETINGS[index];
        self.greeting = Some((act, self.now));
        // Whatever was playing is over: afterwards Ren shows what is true now.
        self.act = None;
        self.active = self.now;
        self.say(line);
        let busy = Duration::from_millis(length(reaction(act)) + COOLDOWN);
        self.greeted = Some((index, self.now + busy));
    }

    /// Nobody has done anything for long enough that Ren has fallen asleep.
    pub(super) fn dozing(&self) -> bool {
        since(self.now, self.active) >= SLEEP_AFTER
    }

    pub(super) fn unmet(&self) -> bool {
        self.greeted.is_none()
    }

    pub(super) fn clock(&self) -> Option<u64> {
        (!self.frozen()).then(|| since(self.now, self.born))
    }

    pub(super) fn react(&mut self, act: Act) {
        self.act = Some((act, self.now));
        self.active = self.now;
        self.stir += 1;
    }

    /// The user pressed something: wake if asleep and stop being puzzled.
    pub(super) fn touch(&mut self) {
        if since(self.now, self.active) >= SLEEP_AFTER {
            self.react(Act::Wake);
        } else if matches!(self.act, Some((Act::Confused, _))) {
            self.act = None;
        }
        self.active = self.now;
        self.stir += 1;
    }

    /// The pose to draw and when it next changes by itself.
    pub(super) fn frame(&self, facts: Facts) -> (Pose, Option<Duration>) {
        let (pose, wait) = self.timed(facts);
        let greeting = self
            .greeting
            .is_some_and(|(act, at)| since(self.now, at) < length(reaction(act)));
        if greeting && self.frozen() {
            return (pose, wait.map(Duration::from_millis));
        }
        if self.still {
            return (pose, None);
        }
        if self.strained {
            return (pose, Some(Duration::from_millis(STRAINED_RECHECK)));
        }
        let bubble = self
            .said
            .as_ref()
            .and_then(|(_, at)| SAID_FOR.checked_sub(since(self.now, *at)))
            .filter(|left| *left > 0);
        let wait = [wait, bubble].into_iter().flatten().min();
        (pose, wait.map(Duration::from_millis))
    }

    fn timed(&self, facts: Facts) -> (Pose, Option<u64>) {
        // The user asked for this, so it comes before moods and habits.
        if let Some((act, at)) = self.greeting {
            let clip = reaction(act);
            if let Some((pose, wait)) = playing(clip, since(self.now, at)) {
                if !self.frozen() {
                    return (pose, Some(wait));
                }
                // Without motion: its most telling picture, held for as long.
                let held = clip.iter().max_by_key(|(length, _)| *length);
                let left = length(clip) - since(self.now, at);
                return (held.map_or(pose, |(_, held)| *held), Some(left));
            }
        }
        let idle = since(self.now, self.active);
        if facts.lost || matches!(self.act, Some((Act::Confused, _))) {
            if self.frozen() {
                return (CONFUSED, None);
            }
            // Only the eyes move: the question mark never leaves.
            let (pose, wait) = self.habit(&PUZZLING, idle);
            let eyes = pose.map_or(CONFUSED.eyes, |p| p.eyes);
            return (Pose { eyes, ..CONFUSED }, Some(wait));
        }
        if let Some((act, at)) = self.act
            && !self.frozen()
            && let Some((pose, wait)) = playing(reaction(act), since(self.now, at))
        {
            return (pose, Some(wait));
        }
        if self.frozen() {
            let pose = match (facts.working, facts.slow) {
                (true, true) => DOZING,
                (true, false) => CURIOUS,
                (false, _) => OPEN,
            };
            return (pose, None);
        }
        // What to do, how far into it, how to rest between, and when that changes.
        let (habit, at, rest, until) = match (facts.working, facts.slow) {
            (true, true) => (&ASLEEP, idle, DOZING, u64::MAX),
            (true, false) => (&BUSY, idle, OPEN, u64::MAX),
            (false, _) if idle >= SLEEP_AFTER => (&ASLEEP, idle - SLEEP_AFTER, DOZING, u64::MAX),
            (false, _) if idle >= SLEEP_AFTER - DROWSY => {
                let at = idle - (SLEEP_AFTER - DROWSY);
                (&SLEEPY, at, OPEN, SLEEP_AFTER - idle)
            }
            (false, _) => {
                let habit = if facts.listening { &LISTENING } else { &IDLE };
                (habit, idle, OPEN, SLEEP_AFTER - DROWSY - idle)
            }
        };
        let (pose, wait) = self.habit(habit, at);
        (pose.unwrap_or(rest), Some(wait.min(until)))
    }

    /// The habit's pose at `at`, if it is doing something, and the time to its next frame.
    fn habit(&self, habit: &Habit, at: u64) -> (Option<Pose>, u64) {
        let seed = mix(self.seed ^ mix(self.stir));
        let count = habit.clips.len() as u64;
        let draw = |slot: u64| mix(seed.wrapping_add(slot));
        // The clip for a slot and when it starts; the first fifth is always a pause.
        let plan = |slot: u64| {
            let mut pick = draw(slot) % count;
            if slot > 0 && pick == draw(slot - 1) % count {
                pick = (pick + 1) % count;
            }
            let clip = habit.clips[pick as usize];
            let lead = habit.slot / 5;
            let room = habit.slot.saturating_sub(lead + length(clip)).max(1);
            (clip, lead + mix(draw(slot)) % room)
        };
        let (slot, into) = (at / habit.slot, at % habit.slot);
        let (clip, start) = plan(slot);
        if into < start {
            return (None, start - into);
        }
        if let Some((pose, left)) = playing(clip, into - start) {
            return (Some(pose), left);
        }
        (None, habit.slot - into + plan(slot + 1).1)
    }
}

pub(super) const WIDTH: usize = 24;
const HEIGHT: usize = avatar::ROWS * 2;

pub(super) fn pixels(pose: Pose) -> Grid {
    let cat = creatures::ALL[0];
    let (sprite, size) = (&cat.sprite, avatar::EYE);
    let mut rows = avatar::assemble(cat, sprite, pose.ear_down);
    let face = match pose.eyes {
        Eyes::Open | Eyes::Puzzled => avatar::Eyes::Open,
        Eyes::Shut | Eyes::Asleep => avatar::Eyes::Shut,
        Eyes::Left => avatar::Eyes::Left,
        Eyes::Right => avatar::Eyes::Right,
        Eyes::Wide => avatar::Eyes::Wide,
        Eyes::Happy => avatar::Eyes::Happy,
    };
    avatar::stamp(&mut rows, sprite, face);
    let (x, y) = sprite.eye;
    let art_width = rows.first().map_or(0, Vec::len);
    if pose.eyes == Eyes::Puzzled {
        // One brow up.
        for dx in 0..size {
            avatar::dot(&mut rows, art_width - x - size + dx, y - 1, Ink::Dark);
        }
    }
    if pose.blush {
        for dy in 0..2 {
            for dx in 0..size {
                let left = x + dx - 1;
                for x in [left, art_width - 1 - left] {
                    avatar::dot(&mut rows, x, y + size + dy, Ink::Pink);
                }
            }
        }
    }
    if pose.stretched {
        let waist = y.saturating_sub(2);
        rows.insert(waist, rows[waist].clone());
    }
    // Half way through a roll is upside down.
    if pose.turn == 2 {
        rows.reverse();
    }
    let spare = HEIGHT.saturating_sub(rows.len());
    let top = if pose.lifted { 0 } else { spare };
    // Room on the right for the tail.
    let margin: usize = 1;
    let third = rows.len() / 3;
    let mut canvas = vec![vec![Ink::Empty; WIDTH]; HEIGHT];
    for (number, row) in rows.iter().enumerate().take(HEIGHT - top) {
        // A tilt moves the head; the sides of a roll lean the whole cat.
        let lean = match (pose.turn, number / third.max(1)) {
            (1, 0) | (3, 2..) => 1,
            (3, 0) | (1, 2..) => -1,
            _ if number < third => isize::from(pose.tilt),
            _ => 0,
        };
        let left = margin.saturating_add_signed(lean);
        for (column, ink) in row.iter().enumerate() {
            if *ink != Ink::Empty {
                avatar::dot(&mut canvas, left + column, top + number, *ink);
            }
        }
    }
    let tail: &[(usize, usize)] = match pose.tail {
        1 => &[(7, 0), (6, 0), (5, 1)],
        2 => &[(7, 0), (6, 0), (5, 0)],
        _ => &[],
    };
    for &(row, column) in tail {
        for dy in 0..2 {
            for dx in 0..2 {
                let x = margin + art_width + column * 2 + dx;
                avatar::dot(&mut canvas, x, row * 2 + dy, Ink::Shade);
            }
        }
    }
    for row in canvas.iter_mut().take(usize::from(pose.unbuilt) * 4) {
        row.fill(Ink::Empty);
    }
    canvas
}

/// Characters drawn over the picture, as (row, column, text).
pub(super) fn marks(pose: Pose) -> Vec<(usize, usize, &'static str)> {
    let mut marks: Vec<_> = match pose.hearts {
        1 => vec![(3, 0, "♥"), (2, WIDTH - 1, "♥")],
        2 => vec![(2, 0, "♥"), (1, WIDTH - 1, "♥")],
        3 => vec![(0, 0, "♥"), (0, WIDTH - 1, "♥"), (3, WIDTH - 1, "♥")],
        _ => Vec::new(),
    };
    if let Some(mark) = pose.mark {
        marks.push((0, WIDTH - mark.chars().count(), mark));
    }
    marks
}

/// The same cat for terminals without block characters.
pub(super) fn ascii(pose: Pose) -> [String; 5] {
    let face = match pose.eyes {
        Eyes::Open | Eyes::Left | Eyes::Right => "o.o",
        Eyes::Shut | Eyes::Asleep => "-.-",
        Eyes::Wide => "O.O",
        Eyes::Puzzled => "o.O",
        Eyes::Happy => "^.^",
    };
    let (before, after) = match pose.eyes {
        Eyes::Left => ("(", "  )"),
        Eyes::Right => ("(  ", ")"),
        _ => ("( ", " )"),
    };
    let lean = usize::from(pose.tilt < 0);
    let ears = if pose.ear_down { "_/\\" } else { "/\\_/\\" };
    let indent = if pose.ear_down { "     " } else { "   " };
    let paws = if pose.stretched {
        " /     \\"
    } else {
        "  > ^ <"
    };
    let tail = match pose.tail {
        1 => " ~",
        2 => " |",
        _ => "",
    };
    let cat = [
        format!("{}{ears}", &indent[lean..]),
        format!("{}{before}{face}{after}", &"  "[lean..]),
        format!(" {paws}{tail}"),
        "   \"   \"".to_owned(),
    ];
    let mut out: [String; 5] = Default::default();
    let top = usize::from(!pose.lifted);
    for (row, line) in cat.into_iter().enumerate() {
        out[top + row] = line;
    }
    for line in &mut out {
        *line = format!("{line:<WIDTH$}");
    }
    for row in out.iter_mut().take(usize::from(pose.unbuilt)) {
        *row = " ".repeat(WIDTH);
    }
    let hearts = (pose.hearts > 0).then_some("<3");
    if let Some(mark) = pose.mark.or(hearts) {
        let mark = if mark == "✦" { "*" } else { mark };
        mark_corner(&mut out[0], mark);
    }
    out
}

/// Writes `mark` into the top right corner without changing the width.
fn mark_corner(row: &mut String, mark: &str) {
    let keep = WIDTH - mark.chars().count();
    *row = row.chars().take(keep).chain(mark.chars()).collect();
}

#[cfg(test)]
mod tests;
