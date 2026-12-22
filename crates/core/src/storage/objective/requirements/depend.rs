use super::super::edits::Said;
use protocol::{RequirementState, RequirementView};
use std::collections::BTreeMap;

pub(super) struct Batch {
    pub state: BTreeMap<String, RequirementState>,
    pub after: BTreeMap<String, Vec<String>>,
    pub coming: Vec<String>,
}

fn named(wanted: &str) -> (&str, bool) {
    wanted
        .strip_suffix('?')
        .map_or((wanted, false), |id| (id, true))
}

const fn failed(state: RequirementState) -> bool {
    matches!(state, RequirementState::Blocked | RequirementState::Dropped)
}

impl Batch {
    pub(super) fn of(views: Vec<RequirementView>, goal: u32) -> Self {
        Self {
            state: views
                .iter()
                .map(|r| {
                    let state = if r.revision < goal && r.state == RequirementState::Done {
                        RequirementState::Pending
                    } else {
                        r.state
                    };
                    (r.id.clone(), state)
                })
                .collect(),
            after: views.into_iter().map(|r| (r.id, r.after)).collect(),
            coming: Vec::new(),
        }
    }

    pub(super) fn admits(
        &self,
        id: &str,
        state: RequirementState,
        after: &[String],
    ) -> Result<(), String> {
        for wanted in after {
            let (first, _) = named(wanted);
            if first != id
                && !self.state.contains_key(first)
                && !self.coming.iter().any(|coming| coming == first)
            {
                return Err(format!(
                    "there is no `{first}` to come after; record it first"
                ));
            }
            if self.reaches(first, id) {
                return Err(format!("`after` would make a cycle through {first}"));
            }
        }
        if state != RequirementState::Done {
            return Ok(());
        }
        let unmet = after
            .iter()
            .map(|wanted| named(wanted))
            .find(|(first, optional)| {
                !self.state.get(*first).is_some_and(|state| {
                    *state == RequirementState::Done || *optional && failed(*state)
                })
            });
        match unmet {
            Some((first, _)) => Err(format!("{id} waits for {first}; finish that first")),
            None => Ok(()),
        }
    }

    fn reaches(&self, from: &str, to: &str) -> bool {
        let mut open = vec![from];
        let mut seen = Vec::new();
        while let Some(id) = open.pop() {
            if id == to {
                return true;
            }
            if seen.contains(&id) {
                continue;
            }
            seen.push(id);
            open.extend(
                self.after
                    .get(id)
                    .into_iter()
                    .flatten()
                    .map(|wanted| named(wanted).0),
            );
        }
        false
    }
}

struct Graph<'a> {
    views: &'a [RequirementView],
    streaks: &'a BTreeMap<String, Vec<usize>>,
    goal: u32,
    said: &'a BTreeMap<&'a str, Said>,
    found: BTreeMap<&'a str, Option<usize>>,
}

impl<'a> Graph<'a> {
    fn view(&self, id: &str) -> Option<&'a RequirementView> {
        self.views.iter().find(|r| r.id == id)
    }

    fn waits(&mut self, view: &'a RequirementView) -> (Vec<String>, usize) {
        let (mut waits, mut floor) = (Vec::new(), 0);
        for wanted in &view.after {
            let (first, optional) = named(wanted);
            if let Some(user) = self.said.get(first).filter(|user| user.removed) {
                if user.revision > view.revision {
                    floor = usize::MAX;
                }
                continue;
            }
            match self.view(first) {
                Some(needed) => match self.established(needed) {
                    Some(at) => floor = floor.max(at.saturating_add(1)),
                    None if optional && failed(needed.state) => {}
                    None => waits.push(first.to_owned()),
                },
                None => waits.push(first.to_owned()),
            }
        }
        (waits, floor)
    }

    fn established(&mut self, view: &'a RequirementView) -> Option<usize> {
        if let Some(known) = self.found.get(view.id.as_str()) {
            return *known;
        }
        self.found.insert(&view.id, None);
        let at = if view.state == RequirementState::Done && view.revision >= self.goal {
            let (waits, floor) = self.waits(view);
            self.streaks
                .get(&view.id)
                .filter(|_| waits.is_empty())
                .and_then(|done| done.iter().find(|at| **at >= floor).copied())
        } else {
            None
        };
        self.found.insert(&view.id, at);
        at
    }
}

pub(super) fn settle(
    views: &mut [RequirementView],
    streaks: &BTreeMap<String, Vec<usize>>,
    goal: u32,
    said: &BTreeMap<&str, Said>,
) {
    let mut graph = Graph {
        views,
        streaks,
        goal,
        said,
        found: BTreeMap::new(),
    };
    let verdicts: Vec<(Vec<String>, bool)> = graph
        .views
        .iter()
        .map(|view| {
            if view.removed || view.after.is_empty() {
                return (Vec::new(), false);
            }
            let (waits, _) = graph.waits(view);
            let reopened = view.state == RequirementState::Done
                && view.revision >= goal
                && graph.established(view).is_none();
            (waits, reopened)
        })
        .collect();
    drop(graph);
    for (view, (waits, reopened)) in views.iter_mut().zip(verdicts) {
        if reopened {
            view.state = RequirementState::Pending;
            view.support = None;
            view.note = Some("what it needs was changed or redone; establish it again".to_owned());
        }
        view.waits = waits;
    }
}
