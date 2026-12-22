use super::*;

#[test]
fn every_expression_shows_and_leaves_the_outline_alone() {
    let shown = |face| pixels(eyes(face));
    let open = shown(Eyes::Open);
    let outline = |grid: &Grid| -> Vec<bool> {
        grid.iter()
            .flatten()
            .map(|ink| *ink == Ink::Empty)
            .collect()
    };
    for face in [
        Eyes::Shut,
        Eyes::Left,
        Eyes::Right,
        Eyes::Wide,
        Eyes::Puzzled,
        Eyes::Happy,
    ] {
        assert_ne!(shown(face), open, "{face:?}");
        assert_eq!(outline(&shown(face)), outline(&open), "{face:?}");
    }
}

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
                pair[0].1.tilt == 0 || held <= 1_000,
                "{facts:?} stuck {held} ms"
            );
        }
        assert_eq!(seen.iter().any(|(_, pose)| pose.tilt != 0), !facts.lost);
    }
    // The top of the head moves left; the feet stay where they are.
    let (upright, tilted) = (pixels(OPEN), pixels(TILTED));
    let edge = |row: &[Ink]| row.iter().position(|ink| *ink != Ink::Empty);
    assert!(edge(&tilted[2]) < edge(&upright[2]), "{tilted:?}");
    assert_eq!(tilted[9], upright[9]);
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
        let act = pet.greeting.map(|(act, _)| act);
        assert_ne!(seen.last(), Some(&act), "the same reaction twice running");
        seen.push(act);
        let (before, started) = (pet.greeting, pet.stir);
        for _ in 0..20 {
            pet.now += Duration::from_millis(5);
            pet.greet();
        }
        assert_eq!((pet.greeting, pet.stir), (before, started));
    }
    let distinct: std::collections::HashSet<String> =
        seen.iter().map(|a| format!("{a:?}")).collect();
    assert_eq!(distinct.len(), GREETINGS.len(), "{distinct:?}");
    pet.now += Duration::from_secs(5);
    let facts = Facts::default();
    let (pose, _) = pet.frame(facts);
    assert!(pose.hearts == 0 && !pose.blush && pose.turn == 0);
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

fn sized(pose: Pose) {
    let grid = pixels(pose);
    assert_eq!(grid.len(), HEIGHT, "{pose:?}");
    assert!(grid.iter().all(|r| r.len() == WIDTH), "{pose:?}");
    for row in ascii(pose) {
        assert_eq!(row.chars().count(), WIDTH, "{pose:?} {row:?}");
    }
    assert!(marks(pose).iter().all(|(y, x, _)| *y < 5 && *x < WIDTH));
}

#[test]
fn sprites_keep_one_size_in_every_pose() {
    let events = [Act::Wake, Act::Bounce, Act::Curious, Act::Happy];
    let greetings = GREETINGS.map(|(act, _)| act);
    for act in events.into_iter().chain(greetings) {
        for (_, pose) in reaction(act) {
            sized(*pose);
        }
    }
    let habits = [&IDLE, &SLEEPY, &ASLEEP, &BUSY, &PUZZLING, &LISTENING];
    let fidgets = habits.iter().flat_map(|h| h.clips).flat_map(|c| c.iter());
    let rests = [CONFUSED, DOZING, OPEN];
    for pose in fidgets.map(|(_, pose)| *pose).chain(rests) {
        sized(pose);
    }
}

#[test]
fn every_greeting_shows_in_full_whatever_ren_was_doing() {
    let idle = Facts::default();
    let states = [
        idle,
        Facts {
            working: true,
            ..idle
        },
        Facts {
            working: true,
            slow: true,
            ..idle
        },
        Facts {
            listening: true,
            ..idle
        },
        Facts { lost: true, ..idle },
    ];
    for (act, line) in GREETINGS {
        for facts in states {
            for asleep in [false, true] {
                let mut pet = Pet::seeded(false, 3);
                pet.now += Duration::from_secs(if asleep { 3_600 } else { 1 });
                pet.greeting = Some((act, pet.now));
                let start = pet.now;
                for &(length, pose) in reaction(act) {
                    assert_eq!(pet.frame(facts).0, pose, "{line} {facts:?}");
                    // Things happening meanwhile do not cut it short.
                    pet.react(Act::Bounce);
                    pet.touch();
                    pet.now += Duration::from_millis(length);
                }
                assert!(pet.now - start >= Duration::from_millis(1_200), "{line}");
                pet.now += Duration::from_secs(1);
                assert_ne!(pet.frame(facts).0.hearts, 1);
            }
        }
        // Without motion there is still one visible reaction, and one timer to end it.
        let mut still = Pet::seeded(true, 3);
        still.greeting = Some((act, still.now));
        let (pose, wait) = still.frame(idle);
        assert_ne!(pose, OPEN, "{line}");
        assert_eq!(wait, Some(Duration::from_millis(length(reaction(act)))));
        still.now += Duration::from_millis(length(reaction(act)));
        assert_eq!(still.frame(idle), (OPEN, None));
    }
}
