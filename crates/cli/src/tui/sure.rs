use super::{
    app::{App, Effect, Overlay},
    changes::{PICK, choose, either},
    memory::Ask,
    overlay::Rows,
    tasks::TaskPage,
};
use protocol::{Erased, LearningMode, LearningView, ModelSettings, Request, RunId, RunView};
use ratatui::{crossterm::event::KeyCode, style::Style, text::Line};

#[derive(Debug)]
enum Then {
    Do(Vec<Effect>),
    Send(String),
}

#[derive(Debug)]
pub(super) struct Sure {
    title: String,
    text: String,
    no: &'static str,
    yes: &'static str,
    chosen: Option<bool>,
    then: Then,
}

pub(super) fn draw(rows: &Rows<'_>, sure: &Sure) -> Vec<Line<'static>> {
    let mut lines = rows.prose(&sure.title, rows.theme.attention);
    lines.push(Line::default());
    lines.extend(rows.prose(&sure.text, Style::new()));
    lines.push(Line::default());
    lines.extend(either(rows, sure.no, sure.yes, sure.chosen));
    lines
}

pub(super) fn deletable(run: &RunView) -> bool {
    run.parent.is_none() && !super::app::unfinished(run.status)
}

impl App {
    pub(super) fn answer_sure(&mut self, mut sure: Sure, code: KeyCode) -> Vec<Effect> {
        if code != KeyCode::Enter || sure.chosen.is_none() {
            if code == KeyCode::Enter {
                self.notice = Some(PICK.to_owned());
            }
            sure.chosen = choose(code, sure.chosen);
            self.overlay = Some(Overlay::Sure(Box::new(sure)));
            return vec![];
        }
        self.uncover();
        if sure.chosen != Some(true) {
            return vec![];
        }
        match sure.then {
            Then::Do(effects) => effects,
            Then::Send(draft) => {
                self.cleared = Some(draft);
                self.submit()
            }
        }
    }

    pub(super) fn ask_delete(&mut self, page: TaskPage) -> Vec<Effect> {
        let run = page.report.run.id;
        self.keep_under(page);
        self.overlay = Some(Overlay::Sure(Box::new(Sure {
            title: "Delete this task and its history?".to_owned(),
            text: "What you asked, the answer, every step and its helpers are erased for good, \
                   also from Ren's saved copies. Notes that came only from this task go too, \
                   unless you changed or accepted them.\n\n\
                   Files it changed in your project stay as they are, and you can no longer undo \
                   them from here.\n\n\
                   An online model may keep its own copy of what was sent to it."
                .to_owned(),
            no: "Keep it",
            yes: "Delete it",
            chosen: None,
            then: Then::Do(vec![Effect::Delete(run)]),
        })));
        vec![]
    }

    pub(super) fn ask_unfinished(&mut self, run: RunId, keep_mine: bool) -> Vec<Effect> {
        self.overlay = Some(Overlay::Sure(Box::new(Sure {
            title: "This task stopped before it finished.".to_owned(),
            text: "Its changes may be only half done. Apply them only if you want unfinished \
                   work in your files."
                .to_owned(),
            no: "Not now",
            yes: "Apply unfinished",
            chosen: None,
            then: Then::Do(vec![Effect::Apply(run, keep_mine, true)]),
        })));
        vec![]
    }

    pub(super) fn deleted(&mut self, run: RunId, erased: &Erased) -> Vec<Effect> {
        let said = self
            .conversation
            .iter()
            .filter(|m| m.run == run && m.role == protocol::Role::User)
            .map(|m| m.content.clone())
            .chain(
                self.runs
                    .iter()
                    .filter(|r| r.id == run)
                    .map(|r| r.input.clone()),
            );
        for text in said.collect::<Vec<_>>() {
            self.composer.forget(&text);
        }
        self.overlay = None;
        self.peek = None;
        self.inspected = None;
        self.live.remove(&run);
        self.runs.retain(|r| r.id != run && r.parent != Some(run));
        self.conversation.retain(|m| m.run != run);
        self.steps.reset();
        self.memory.stale = true;
        let said = match erased.notes {
            0 => "deleted".to_owned(),
            1 => "deleted, with 1 note that came only from it".to_owned(),
            n => format!("deleted, with {n} notes that came only from it"),
        };
        self.notice = Some(match &erased.left {
            Some(why) => format!("deleted, but {}", crate::client::left(why)),
            None => said,
        });
        self.refresh().into_iter().collect()
    }

    pub(super) fn hold_key(&mut self, draft: &str) -> bool {
        let cleared = self.cleared.take();
        if self.exploring || cleared.as_deref() == Some(draft) || !runtime::tool::holds_key(draft) {
            return false;
        }
        let place = match self.model() {
            Some(model) if model.is_local() => "to the model on this computer".to_owned(),
            Some(model) => format!("to {}", super::view::provider(model)),
            None => "to the model".to_owned(),
        };
        self.overlay = Some(Overlay::Sure(Box::new(Sure {
            title: "This looks like a key or password.".to_owned(),
            text: format!(
                "If you send it, it goes {place} and stays in this task's history until you \
                 delete the task.\n\nNothing was sent yet. Go back to take it out."
            ),
            no: "Go back",
            yes: "Send it anyway",
            chosen: None,
            then: Then::Send(draft.to_owned()),
        })));
        true
    }

    pub(super) fn ask_to_spend(&mut self, ask: Box<Ask>, view: &LearningView) -> Vec<Effect> {
        let learning = matches!(
            ask.change.as_deref(),
            Some(Request::Learning { set: Some(mode), .. }) if *mode != LearningMode::Off
        );
        let model = self.model();
        let cost = if view.hosted {
            let limit = super::kit::tokens(view.daily_limit);
            let who = model.map_or_else(|| "your account".to_owned(), payer);
            format!(
                "It uses your online model and is paid by {who}: up to about {limit} a day for \
                 all learning. Your tasks and notes are sent to it again."
            )
        } else {
            "It runs on this computer and costs nothing, but it can slow other work down."
                .to_owned()
        };
        let (title, does, no, yes) = if learning {
            (
                "Turn on automatic learning?",
                "After each task Ren reads it again and writes down facts worth keeping. It also \
                 tidies up its notes when nothing else is running.",
                "Leave it off",
                "Turn it on",
            )
        } else {
            (
                "Tidy up memory now?",
                "Ren reads its notes again, joins the ones that belong together and suggests \
                 better ones. You decide which to keep.",
                "Not now",
                "Tidy up",
            )
        };
        self.overlay = Some(Overlay::Sure(Box::new(Sure {
            title: title.to_owned(),
            text: format!("{does}\n\n{cost}"),
            no,
            yes,
            chosen: None,
            then: Then::Do(vec![Effect::Memory(ask)]),
        })));
        vec![]
    }
}

pub(super) fn payer(model: &ModelSettings) -> String {
    match model {
        ModelSettings::OpenaiCompatible {
            server,
            sign_in: Some(sign_in),
            ..
        } => server.paid_by(*sign_in).to_owned(),
        _ if model.uses_plan() => "your ChatGPT plan".to_owned(),
        _ => format!("your {} account", super::view::provider(model)),
    }
}
