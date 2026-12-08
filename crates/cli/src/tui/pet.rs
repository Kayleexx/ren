//! Ren's moods and sprites. Poses follow real events; time only plays them out.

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
    Blink,
    Stretch,
    Surprise,
    Love,
    Wiggle,
    Dance,
    /// Lasts until the user does something.
    Confused,
}

const GREETINGS: [(Act, &str); 9] = [
    (Act::Blink, ""),
    (Act::Bounce, "boing."),
    (Act::Stretch, ""),
    (Act::Curious, "hm?"),
    (Act::Surprise, "oh!"),
    (Act::Happy, ""),
    (Act::Love, "purr."),
    (Act::Wiggle, ""),
    (Act::Dance, "wiggle wiggle."),
];
const COOLDOWN: u64 = 250;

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
        Act::Blink => &[(150, SHUT), (200, OPEN), (150, SHUT)],
        Act::Stretch => &[(250, SHUT), (700, STRETCH), (200, SHUT)],
        Act::Surprise => &[(200, STARTLED), (140, OPEN), (500, CURIOUS)],
        Act::Love => &[(500, HEART), (250, SHUT), (600, HEART)],
        Act::Wiggle => &[(220, WAG_OUT), (220, WAG_IN), (220, WAG_OUT), (220, WAG_IN)],
        Act::Dance => &[
            (220, WAG_OUT),
            (220, TILTED),
            (220, UP),
            (220, WAG_IN),
            (220, TILTED),
            (220, UP),
        ],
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

    fn seeded(still: bool, seed: u64) -> Self {
        let now = Instant::now();
        Self {
            now,
            still,
            strained: false,
            said: None,
            greeted: None,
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

    // Dropped while a reaction plays, so clicks never queue.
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
        self.react(act);
        if !line.is_empty() {
            self.say(line);
        }
        let busy = Duration::from_millis(length(reaction(act)) + COOLDOWN);
        self.greeted = Some((index, self.now + busy));
    }

    pub(super) fn beat(&self) -> Option<u64> {
        (!self.frozen()).then(|| since(self.now, self.born) / super::avatar::FRAME_MS)
    }

    pub(super) fn until_beat(&self) -> Duration {
        let frame = super::avatar::FRAME_MS;
        Duration::from_millis(frame - since(self.now, self.born) % frame)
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
        let left = usize::from(!(pose.tilted && y < 3));
        for (x, on) in row.iter().enumerate() {
            canvas[top + y][left + x] |= *on;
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
    let lean = usize::from(pose.tilted);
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

    /// Follows the timers for `span` as the event loop does, collecting each change.
    fn watch(pet: &mut Pet, facts: Facts, span: Duration) -> Vec<(u64, Pose)> {
        let start = pet.now;
        let mut seen: Vec<(u64, Pose)> = Vec::new();
        while pet.now < start + span {
            let (pose, wait) = pet.frame(facts);
            if seen.last().is_none_or(|(_, last)| *last != pose) {
                seen.push((since(pet.now, start), pose));
            }
            let Some(wait) = wait else { break };
            assert!(!wait.is_zero(), "busy loop");
            pet.now += wait;
        }
        seen
    }

    #[test]
    fn it_never_stops_moving_and_sleep_wakes_it_only_rarely() {
        let idle = Facts::default();
        let onboarding = Facts {
            listening: true,
            ..idle
        };
        let working = Facts {
            working: true,
            ..idle
        };
        let slow = Facts {
            slow: true,
            ..working
        };
        let lost = Facts { lost: true, ..idle };
        for facts in [idle, onboarding, working, slow, lost] {
            let mut pet = Pet::seeded(false, 7);
            pet.now += Duration::from_secs(3_600);
            let seen = watch(&mut pet, facts, Duration::from_secs(600));
            assert!(seen.len() > 40, "{facts:?} froze: {}", seen.len());
            let longest = seen.windows(2).map(|w| w[1].0 - w[0].0).max();
            assert!(longest < Some(45_000), "{facts:?} {longest:?}");
        }
        let mut pet = Pet::seeded(false, 7);
        pet.now += Duration::from_secs(3_600);
        let asleep = watch(&mut pet, idle, Duration::from_secs(600));
        assert!(asleep.len() < 150, "{} frames in 10 minutes", asleep.len());
    }

    #[test]
    fn an_awake_cat_is_never_still_long_enough_to_look_frozen() {
        for seed in 0..50 {
            for listening in [false, true] {
                let facts = Facts {
                    listening,
                    ..Facts::default()
                };
                let mut pet = Pet::seeded(false, seed);
                let seen = watch(&mut pet, facts, Duration::from_secs(60));
                let longest = seen.windows(2).map(|w| w[1].0 - w[0].0).max();
                assert!(longest < Some(5_000), "seed {seed}: {longest:?}");
            }
        }
    }

    #[test]
    fn a_tilt_goes_left_and_always_comes_back_to_the_middle() {
        let onboarding = Facts {
            listening: true,
            ..Facts::default()
        };
        for facts in [
            onboarding,
            Facts {
                lost: true,
                ..onboarding
            },
        ] {
            let mut pet = Pet::seeded(false, 7);
            let seen = watch(&mut pet, facts, Duration::from_secs(60));
            for pair in seen.windows(2) {
                let held = pair[1].0 - pair[0].0;
                assert!(
                    !pair[0].1.tilted || held <= 1_000,
                    "{facts:?} stuck {held} ms"
                );
            }
            assert_eq!(seen.iter().any(|(_, pose)| pose.tilted), !facts.lost);
        }
        // The top of the head moves left; the feet stay where they are.
        let (upright, tilted) = (pixels(OPEN), pixels(TILTED));
        let edge = |row: &String| row.chars().position(|c| c != ' ');
        assert!(edge(&tilted[1]) < edge(&upright[1]), "{tilted:?}");
        assert_eq!(tilted[4], upright[4]);
    }

    #[test]
    fn idle_pauses_vary_and_follow_the_seed() {
        let times = |seed| {
            let mut pet = Pet::seeded(false, seed);
            let seen = watch(&mut pet, Facts::default(), Duration::from_secs(70));
            seen.iter().map(|(at, _)| *at).collect::<Vec<_>>()
        };
        assert_eq!(times(1), times(1));
        assert_ne!(times(1), times(2));
        let mut gaps: Vec<u64> = times(1).windows(2).map(|w| w[1] - w[0]).collect();
        gaps.retain(|gap| *gap > 1_000);
        gaps.sort_unstable();
        gaps.dedup();
        assert!(gaps.len() > 3, "{gaps:?}");
        for habit in [&IDLE, &LISTENING, &SLEEPY, &ASLEEP, &BUSY, &PUZZLING] {
            for clip in habit.clips {
                assert!(length(clip) < habit.slot - habit.slot / 5);
            }
        }
    }

    #[test]
    fn greetings_vary_never_queue_and_return_to_what_is_true() {
        let mut pet = Pet::seeded(false, 7);
        let mut seen = Vec::new();
        for _ in 0..60 {
            pet.now += Duration::from_secs(5);
            pet.touch();
            pet.greet();
            let act = pet.act.map(|(act, _)| act);
            assert_ne!(seen.last(), Some(&act), "the same reaction twice running");
            seen.push(act);
            let (before, started) = (pet.act, pet.stir);
            for _ in 0..20 {
                pet.now += Duration::from_millis(5);
                pet.greet();
            }
            assert_eq!((pet.act, pet.stir), (before, started));
        }
        let distinct: std::collections::HashSet<String> =
            seen.iter().map(|a| format!("{a:?}")).collect();
        assert!(distinct.len() >= 6, "{distinct:?}");
        pet.now += Duration::from_secs(5);
        let facts = Facts::default();
        let (pose, _) = pet.frame(facts);
        assert!(pose.mark != Some("<3") && pose.mark != Some("!"));
    }

    #[test]
    fn moods_follow_events() {
        let mut pet = Pet::seeded(false, 1);
        let start = pet.now;
        let idle = Facts::default();
        assert!(at(&mut pet, start, 0, idle).0.stretched);
        assert_eq!(at(&mut pet, start, 1_000, idle).0, OPEN);
        assert_eq!(at(&mut pet, start, SLEEP_AFTER, idle).0, DOZING);

        pet.touch();
        assert!(pet.frame(idle).0.stretched);
        pet.react(Act::Happy);
        assert!(pet.frame(idle).0.lifted);
        pet.react(Act::Confused);
        assert_eq!(pet.frame(idle).0, CONFUSED);
        pet.touch();
        assert_ne!(pet.frame(idle).0, CONFUSED);

        let waiting = Facts {
            working: true,
            slow: true,
            ..idle
        };
        pet.react(Act::Bounce);
        pet.now += Duration::from_millis(500);
        assert_eq!(pet.frame(waiting).0, DOZING);
        pet.say("hi.");
        assert_eq!(pet.says(), Some("hi."));
        pet.now += Duration::from_millis(SAID_FOR);
        assert_eq!(pet.says(), None);
    }

    #[test]
    fn reduced_motion_has_no_timer_and_low_memory_only_a_slow_one() {
        let mut still = Pet::seeded(true, 1);
        let working = Facts {
            working: true,
            ..Facts::default()
        };
        for facts in [Facts::default(), working] {
            assert_eq!(still.frame(facts).1, None);
        }
        still.react(Act::Happy);
        assert_eq!(still.frame(Facts::default()), (OPEN, None));

        let mut strained = Pet::seeded(false, 1);
        strained.strained = true;
        let recheck = Duration::from_millis(STRAINED_RECHECK);
        assert_eq!(strained.frame(Facts::default()), (OPEN, Some(recheck)));
    }

    #[test]
    fn sprites_keep_one_size_in_every_pose() {
        for act in [
            Act::Wake,
            Act::Bounce,
            Act::Curious,
            Act::Happy,
            Act::Blink,
            Act::Stretch,
            Act::Surprise,
            Act::Love,
            Act::Wiggle,
            Act::Dance,
        ] {
            for (_, pose) in reaction(act) {
                for row in pixels(*pose).iter().chain(ascii(*pose).iter()) {
                    assert_eq!(row.chars().count(), WIDTH, "{pose:?} {row:?}");
                }
            }
        }
        let habits = [&IDLE, &SLEEPY, &ASLEEP, &BUSY, &PUZZLING];
        let fidgets = habits.iter().flat_map(|h| h.clips).flat_map(|c| c.iter());
        let rests = [CONFUSED, DOZING, OPEN];
        for pose in fidgets.map(|(_, pose)| *pose).chain(rests) {
            for row in pixels(pose).iter().chain(ascii(pose).iter()) {
                assert_eq!(row.chars().count(), WIDTH, "{pose:?} {row:?}");
            }
        }
    }
}
