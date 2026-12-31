use std::collections::BTreeSet;

pub(super) const LOOKBACK: u32 = 64;
const PATIENCE: usize = 8;
const REPEATS: usize = 5;
const FUMBLES: u32 = 24;
const FAILURES: u32 = 6;
const COMPARED: usize = 20;

pub(super) struct Turn {
    pub new_results: u32,
    pub calls: u32,
    pub failures: u32,
    pub text: String,
}

fn words(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| word.len() > 1)
        .map(str::to_lowercase)
        .collect()
}

fn similar(a: &BTreeSet<String>, b: &BTreeSet<String>) -> bool {
    if a.is_empty() || b.is_empty() {
        return a.is_empty() && b.is_empty();
    }
    let shared = a.intersection(b).count();
    shared * 100 >= a.union(b).count() * 85
}

pub(super) fn fumbled(replies: u32) -> Option<String> {
    (replies >= FUMBLES).then(|| {
        format!(
            "stopped: {replies} replies in a row only misused Ren's own notes and progress tools"
        )
    })
}

pub(super) fn stalled(turns: &[Turn]) -> Option<String> {
    let streak = turns.iter().take_while(|t| t.new_results == 0).count();
    if streak == 0 {
        return None;
    }
    let failing: Vec<u32> = turns[..streak].iter().map(|t| t.failures).collect();
    if failing.iter().sum::<u32>() >= FAILURES && failing.iter().filter(|f| **f > 0).count() > 1 {
        return Some("stopped after repeated invalid or failing tool calls".to_owned());
    }
    let progressed = turns.iter().filter(|t| t.new_results > 0).count();
    let said: Vec<BTreeSet<String>> = turns.iter().map(|t| words(&t.text)).collect();
    let repeated: Vec<bool> = (0..streak)
        .map(|i| {
            turns[i].calls > 0
                || said
                    .iter()
                    .skip(i + 1)
                    .take(COMPARED)
                    .any(|earlier| similar(&said[i], earlier))
        })
        .collect();
    let repeats = repeated.iter().filter(|r| **r).count();
    let halves: usize = repeated.iter().map(|r| if *r { 2 } else { 1 }).sum();
    if repeats >= REPEATS {
        return Some(format!(
            "stopped: the last {streak} steps found nothing new, and {repeats} of them \
             repeated earlier steps or answers"
        ));
    }
    let patience = PATIENCE + progressed;
    (halves >= patience * 2).then(|| {
        format!(
            "stopped: {streak} steps in a row found nothing new (after {progressed} \
             that did, the limit was {patience})"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::{Turn, stalled};

    fn turn(new_results: u32, calls: u32, text: &str) -> Turn {
        Turn {
            new_results,
            calls,
            failures: 0,
            text: text.to_owned(),
        }
    }

    #[test]
    fn repetition_stops_soon_and_fresh_reasoning_is_given_room_that_grows_with_progress() {
        let looping: Vec<Turn> = (0..5).map(|_| turn(0, 1, "")).collect();
        assert!(stalled(&looping).is_some_and(|r| r.contains("repeated")));
        let same_answer: Vec<Turn> = (0..6)
            .map(|k| {
                turn(
                    0,
                    0,
                    if k % 2 == 0 {
                        "The answer is 42, done."
                    } else {
                        "the answer is 42 done"
                    },
                )
            })
            .collect();
        assert!(stalled(&same_answer).is_some());

        let mut thinking: Vec<Turn> = (0..7)
            .map(|k| {
                turn(
                    0,
                    0,
                    &format!("step {k}: compare option {k} with the evidence {}", k * 7),
                )
            })
            .collect();
        assert!(
            stalled(&thinking).is_none(),
            "new reasoning is not stagnation"
        );
        for k in 7..16 {
            thinking.push(turn(
                0,
                0,
                &format!("further angle {k} brings up {} ideas", k * 13),
            ));
        }
        assert!(stalled(&thinking).is_some_and(|r| r.contains("found nothing new")));
        thinking.extend((0..10).map(|_| turn(3, 1, "")));
        assert!(
            stalled(&thinking).is_none(),
            "earlier progress buys patience"
        );

        assert!(stalled(&[turn(1, 1, ""), turn(0, 1, "")]).is_none());
    }
}
