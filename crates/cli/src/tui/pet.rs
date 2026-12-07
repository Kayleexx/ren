//! Ren's moods and sprites. Poses follow real events; time only plays them out.

use std::time::{Duration, Instant};

const SLEEP_AFTER: u64 = 90_000;
/// The z's drift this long, then the picture holds still until something happens.
const DOZE: u64 = 12_000;
const SAID_FOR: u64 = 4_000;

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
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Pose {
    pub eyes: Eyes,
    pub ear_down: bool,
    pub lifted: bool,
    pub tilted: bool,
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
    Pat,
    Feed,
    Boop,
    Dance,
    /// Lasts until the user does something.
    Confused,
}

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
    pats: usize,
    act: Option<(Act, Instant)>,
    active: Instant,
}

const fn eyes(eyes: Eyes) -> Pose {
    Pose {
        eyes,
        ear_down: false,
        lifted: false,
        tilted: false,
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
const TILTED: Pose = Pose {
    tilted: true,
    ..OPEN
};
const CURIOUS: Pose = eyes(Eyes::Wide);
const LEFT: Pose = eyes(Eyes::Left);
const RIGHT: Pose = eyes(Eyes::Right);
const CONFUSED: Pose = Pose {
    mark: Some("?"),
    tilted: true,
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
const MUNCH: Pose = Pose {
    lifted: false,
    ..eyes(Eyes::Asleep)
};
const BUILDING: Pose = Pose {
    unbuilt: 3,
    ..STRETCH
};
const BUILT: Pose = Pose {
    unbuilt: 2,
    ..STRETCH
};
const HEART: Pose = Pose {
    mark: Some("<3"),
    ..SHUT
};

const fn asleep(mark: &'static str) -> Pose {
    Pose {
        mark: Some(mark),
        ..eyes(Eyes::Asleep)
    }
}

/// Idle fidgets as `(start, length, pose)` within a repeating stretch of time.
const IDLE_PERIOD: u64 = 20_000;
const IDLE: [(u64, u64, Pose); 5] = [
    (4_000, 160, SHUT),
    (9_000, 900, eyes(Eyes::Left)),
    (9_900, 900, eyes(Eyes::Right)),
    (
        14_000,
        300,
        Pose {
            ear_down: true,
            ..OPEN
        },
    ),
    (18_000, 160, SHUT),
];
/// Happens once in a long idle spell.
const WAG: [(u64, u64, Pose); 4] = [
    (47_000, 220, WAG_OUT),
    (47_220, 220, WAG_IN),
    (47_440, 220, WAG_OUT),
    (47_660, 220, WAG_IN),
];

/// The pose at `at` and how long until another one, for a list of `(start, length, pose)`.
fn scheduled(parts: &[(u64, u64, Pose)], at: u64, rest: Pose) -> (Pose, Option<u64>) {
    for &(start, length, pose) in parts {
        if at < start {
            return (rest, Some(start - at));
        }
        if at < start + length {
            return (pose, Some(start + length - at));
        }
    }
    (rest, None)
}

fn reaction(act: Act) -> &'static [(u64, u64, Pose)] {
    match act {
        Act::Wake => &[
            (0, 70, BUILDING),
            (70, 70, BUILT),
            (140, 600, STRETCH),
            (740, 200, SHUT),
        ],
        Act::Bounce => &[(0, 180, UP), (180, 140, OPEN), (320, 180, UP)],
        Act::Curious => &[(0, 500, CURIOUS), (500, 500, LEFT), (1_000, 500, RIGHT)],
        Act::Pat => &[(0, 900, HEART)],
        Act::Feed => &[
            (0, 220, MUNCH),
            (220, 220, SHUT),
            (440, 220, MUNCH),
            (660, 400, HEART),
        ],
        Act::Boop => &[(0, 600, CURIOUS)],
        Act::Dance => &[
            (0, 220, WAG_OUT),
            (220, 220, TILTED),
            (440, 220, UP),
            (660, 220, WAG_IN),
            (880, 220, TILTED),
            (1_100, 220, UP),
        ],
        Act::Happy => &[
            (0, 220, SPARKLE),
            (220, 160, OPEN),
            (380, 220, SPARKLE),
            (600, 600, SHUT),
        ],
        Act::Confused => &[],
    }
}

fn since(now: Instant, then: Instant) -> u64 {
    u64::try_from(now.saturating_duration_since(then).as_millis()).unwrap_or(u64::MAX)
}

impl Pet {
    pub(super) fn new(still: bool) -> Self {
        let now = Instant::now();
        Self {
            now,
            still,
            strained: false,
            said: None,
            pats: 0,
            // Arriving counts as the user coming back.
            act: Some((Act::Wake, now)),
            active: now,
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

    /// A cosmetic interaction: a reaction and a line, nothing else.
    pub(super) fn play(&mut self, act: Act) {
        const PATS: [&str; 3] = ["purr.", "no thoughts. just bytes.", "again, please."];
        let line = match act {
            Act::Pat => {
                self.pats += 1;
                PATS[(self.pats - 1) % PATS.len()]
            }
            Act::Feed => "nom nom.",
            Act::Boop => "boop.",
            Act::Dance => "wiggle wiggle.",
            Act::Wake | Act::Bounce | Act::Curious | Act::Happy | Act::Confused => "",
        };
        self.react(act);
        if !line.is_empty() {
            self.say(line);
        }
    }

    /// Asleep until the next key.
    pub(super) fn nap(&mut self) {
        self.act = None;
        let asleep = Duration::from_millis(SLEEP_AFTER);
        self.active = self.now.checked_sub(asleep).unwrap_or(self.now);
        self.say("five more minutes.");
    }

    pub(super) fn react(&mut self, act: Act) {
        self.act = Some((act, self.now));
        self.active = self.now;
    }

    /// The user pressed something: wake if asleep and stop being puzzled.
    pub(super) fn touch(&mut self) {
        if since(self.now, self.active) >= SLEEP_AFTER {
            self.react(Act::Wake);
        } else if matches!(self.act, Some((Act::Confused, _))) {
            self.act = None;
        }
        self.active = self.now;
    }

    /// The pose to draw and when it next changes by itself.
    pub(super) fn frame(&self, facts: Facts) -> (Pose, Option<Duration>) {
        let (pose, wait) = self.timed(facts);
        if self.frozen() {
            return (pose, None);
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
        if facts.lost || matches!(self.act, Some((Act::Confused, _))) {
            return (CONFUSED, None);
        }
        let rest = if facts.listening { TILTED } else { OPEN };
        if let Some((act, at)) = self.act
            && !self.frozen()
            && let (pose, Some(wait)) = scheduled(reaction(act), since(self.now, at), rest)
        {
            return (pose, Some(wait));
        }
        if facts.working {
            if facts.slow {
                return (asleep("z"), None);
            }
            if self.frozen() {
                return (CURIOUS, None);
            }
            let at = since(self.now, self.active) % 3_000;
            let (pose, wait) = scheduled(&[(2_840, 160, SHUT)], at, OPEN);
            return (pose, wait);
        }
        if self.frozen() {
            return (rest, None);
        }
        let idle = since(self.now, self.active);
        if idle >= SLEEP_AFTER {
            let dozing = idle - SLEEP_AFTER;
            if dozing >= DOZE {
                return (asleep("z"), None);
            }
            let mark = ["z", "zz", "z "][(dozing / 1_500 % 3) as usize];
            return (asleep(mark), Some(1_500 - dozing % 1_500));
        }
        let until_sleep = SLEEP_AFTER - idle;
        // Someone typing is not interrupted by fidgets.
        if facts.listening {
            return (TILTED, Some(until_sleep));
        }
        if let (pose, Some(wait)) = scheduled(&WAG, idle, OPEN)
            && idle >= WAG[0].0
        {
            return (pose, Some(wait));
        }
        let at = idle % IDLE_PERIOD;
        let (pose, wait) = scheduled(&IDLE, at, OPEN);
        let wait = wait.unwrap_or(IDLE_PERIOD - at + IDLE[0].0);
        let wag = WAG[0].0.checked_sub(idle).filter(|w| *w > 0);
        (
            pose,
            Some(wait.min(until_sleep).min(wag.unwrap_or(u64::MAX))),
        )
    }
}

const WIDTH: usize = 13;
/// Head, face and feet. Eyes are cut out per pose.
const BODY: [&str; 8] = [
    "#........#",
    "##......##",
    "##########",
    "##########",
    "##########",
    "###.##.###",
    "####..####",
    ".##....##.",
];

/// The cat as five rows of half-block characters; the top row is headroom for jumps.
pub(super) fn pixels(pose: Pose) -> [String; 5] {
    let mut rows: Vec<[bool; 10]> = BODY
        .iter()
        .map(|row| std::array::from_fn(|x| row.as_bytes().get(x) == Some(&b'#')))
        .collect();
    let holes: &[(usize, usize)] = match pose.eyes {
        Eyes::Open => &[(3, 2), (3, 7)],
        Eyes::Shut => &[],
        Eyes::Asleep => &[(3, 2), (3, 3), (3, 6), (3, 7)],
        Eyes::Left => &[(3, 1), (3, 6)],
        Eyes::Right => &[(3, 3), (3, 8)],
        Eyes::Wide => &[(2, 2), (3, 2), (2, 7), (3, 7)],
        Eyes::Puzzled => &[(2, 2), (3, 7)],
    };
    for &(y, x) in holes {
        rows[y][x] = false;
    }
    if pose.ear_down {
        rows[0][0] = false;
    }
    if pose.stretched {
        rows.insert(4, rows[4]);
    }
    let top = match (pose.lifted, pose.stretched) {
        (true, _) => 0,
        (false, true) => 1,
        (false, false) => 2,
    };
    let mut canvas = [[false; WIDTH]; 10];
    for (y, row) in rows.iter().enumerate() {
        let shift = usize::from(pose.tilted && y < 3);
        for (x, on) in row.iter().enumerate() {
            canvas[top + y][1 + shift + x] |= *on;
        }
    }
    let tail: &[(usize, usize)] = match pose.tail {
        1 => &[(6, 11), (5, 11), (4, 12)],
        2 => &[(6, 11), (5, 11), (4, 11)],
        _ => &[],
    };
    for &(y, x) in tail {
        canvas[top + y][x] = true;
    }
    let mut out: [String; 5] = std::array::from_fn(|row| {
        (0..WIDTH)
            .map(|x| match (canvas[row * 2][x], canvas[row * 2 + 1][x]) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            })
            .collect()
    });
    for row in out.iter_mut().take(usize::from(pose.unbuilt)) {
        *row = " ".repeat(WIDTH);
    }
    if let Some(mark) = pose.mark {
        mark_corner(&mut out[0], mark);
    }
    out
}

/// The same cat for terminals without block characters.
pub(super) fn ascii(pose: Pose) -> [String; 5] {
    let face = match pose.eyes {
        Eyes::Open | Eyes::Left | Eyes::Right => "o.o",
        Eyes::Shut | Eyes::Asleep => "-.-",
        Eyes::Wide => "O.O",
        Eyes::Puzzled => "o.O",
    };
    let (before, after) = match pose.eyes {
        Eyes::Left => ("(", "  )"),
        Eyes::Right => ("(  ", ")"),
        _ => ("( ", " )"),
    };
    let lean = if pose.tilted { " " } else { "" };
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
        format!("{indent}{lean}{ears}"),
        format!("  {lean}{before}{face}{after}"),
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
    if let Some(mark) = pose.mark {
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
mod tests {
    use super::*;

    fn at(pet: &mut Pet, start: Instant, millis: u64, facts: Facts) -> (Pose, Option<Duration>) {
        pet.now = start + Duration::from_millis(millis);
        pet.frame(facts)
    }

    #[test]
    fn moods_follow_events_and_an_idle_cat_stops_waking_the_program() {
        let mut pet = Pet::new(false);
        let start = pet.now;
        let idle = Facts::default();
        assert!(at(&mut pet, start, 0, idle).0.stretched);
        assert_eq!(at(&mut pet, start, 2_000, idle).0, OPEN);
        assert_eq!(at(&mut pet, start, 4_050, idle).0, SHUT);
        assert_eq!(at(&mut pet, start, 47_100, idle).0.tail, 1);
        let (dozing, wait) = at(&mut pet, start, SLEEP_AFTER, idle);
        assert!(dozing.eyes == Eyes::Asleep && wait.is_some());
        assert_eq!(at(&mut pet, start, SLEEP_AFTER + DOZE, idle).1, None);

        pet.touch();
        assert!(pet.frame(idle).0.stretched);
        pet.react(Act::Happy);
        assert!(pet.frame(idle).0.lifted);
        pet.react(Act::Confused);
        assert_eq!(pet.frame(idle), (CONFUSED, None));
        pet.touch();
        assert_ne!(pet.frame(idle).0, CONFUSED);

        let waiting = Facts {
            working: true,
            slow: true,
            ..idle
        };
        pet.react(Act::Bounce);
        pet.now += Duration::from_secs(30);
        assert_eq!(pet.frame(waiting).0.eyes, Eyes::Asleep);
        pet.play(Act::Feed);
        assert_eq!(pet.says(), Some("nom nom."));
        pet.now += Duration::from_millis(SAID_FOR);
        assert_eq!(pet.says(), None);
        pet.nap();
        assert_eq!(pet.frame(idle).0.eyes, Eyes::Asleep);
    }

    #[test]
    fn every_timer_moves_forward_and_reduced_motion_has_none() {
        let mut pet = Pet::new(false);
        let start = pet.now;
        let mut millis = 0;
        let mut frames = 0;
        // Following the timers reaches stillness in a bounded number of redraws.
        while let (_, Some(wait)) = at(&mut pet, start, millis, Facts::default()) {
            assert!(!wait.is_zero(), "busy loop at {millis}");
            millis += u64::try_from(wait.as_millis()).unwrap_or(u64::MAX);
            frames += 1;
            assert!(frames < 80);
        }
        let mut still = Pet::new(true);
        for facts in [
            Facts::default(),
            Facts {
                working: true,
                ..Facts::default()
            },
        ] {
            assert_eq!(still.frame(facts).1, None);
        }
        still.react(Act::Happy);
        assert_eq!(still.frame(Facts::default()), (OPEN, None));
    }

    #[test]
    fn sprites_keep_one_size_in_every_pose() {
        for act in [
            Act::Wake,
            Act::Bounce,
            Act::Curious,
            Act::Happy,
            Act::Pat,
            Act::Feed,
            Act::Boop,
            Act::Dance,
        ] {
            for (_, _, pose) in reaction(act) {
                for row in pixels(*pose).iter().chain(ascii(*pose).iter()) {
                    assert_eq!(row.chars().count(), WIDTH, "{pose:?} {row:?}");
                }
            }
        }
        for pose in [CONFUSED, asleep("zz"), WAG_OUT, TILTED] {
            for row in pixels(pose).iter().chain(ascii(pose).iter()) {
                assert_eq!(row.chars().count(), WIDTH, "{pose:?} {row:?}");
            }
        }
    }
}
