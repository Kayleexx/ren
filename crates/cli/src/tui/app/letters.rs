use super::*;
use crate::tui::{memory::Purpose, objective::Plan, overlay};

const HOW: &str = "hold alt for a shortcut, such as alt+";

impl App {
    pub(super) fn acts(&self) -> bool {
        match self.page() {
            None => match self.view {
                View::Work => false,
                View::Team | View::Runs => true,
                View::Memory => !self.memory.busy(),
            },
            Some(Overlay::Task(page)) => !page.confirming,
            Some(
                Overlay::Status(..)
                | Overlay::Permissions(_)
                | Overlay::Question(..)
                | Overlay::Goal { .. },
            ) => true,
            Some(Overlay::Plan(plan)) => !Plan::typing(plan),
            Some(Overlay::Setup(setup)) => setup.listing(),
            Some(_) => false,
        }
    }

    pub(super) fn lettered(&mut self, mut key: KeyEvent) -> Result<KeyEvent, Vec<Effect>> {
        let KeyCode::Char(letter) = key.code else {
            return Ok(key);
        };
        let menu = self.overlay.as_ref().is_some_and(overlay::is_menu);
        if menu || !letter.is_alphabetic() || key.modifiers.contains(KeyModifiers::CONTROL) {
            return Ok(key);
        }
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        if self.overlay.is_none() && self.view == View::Work {
            return if alt && letter == 'a' && self.steps.all() {
                Err(vec![])
            } else {
                Ok(key)
            };
        }
        if !self.acts() {
            return Ok(key);
        }
        if alt {
            key.modifiers.remove(KeyModifiers::ALT);
            return Ok(key);
        }
        self.typed_on_a_page(letter);
        Err(vec![])
    }

    fn typed_on_a_page(&mut self, letter: char) {
        if let Some(Overlay::Setup(setup)) = &mut self.overlay
            && setup.look_for(letter)
        {
            return;
        }
        if self.overlay.is_none() {
            match self.view {
                View::Runs => {
                    let (query, index) = (letter.to_string(), 0);
                    self.overlay = Some(Overlay::History { query, index });
                    return;
                }
                View::Memory => return self.memory.look_for(letter),
                View::Work | View::Team => {}
            }
        }
        self.notice = Some(format!("{HOW}{}", letter.to_lowercase()));
    }
}

impl MemoryPage {
    fn busy(&self) -> bool {
        self.typing.is_some() || self.confirming || self.sharing
    }

    fn look_for(&mut self, letter: char) {
        let purpose = if self.mode == memory::Mode::Connections {
            self.names = None;
            Purpose::Entity
        } else {
            self.mode = memory::Mode::Remembered;
            self.open = None;
            Purpose::Search
        };
        self.typing = Some((purpose, letter.to_string()));
    }
}
