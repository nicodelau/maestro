use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// High-level TUI actions produced by the keymap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    GoTo(usize),
    Next,
    Prev,
    Last,
    OpenPicker,
    CreateProject,
    EditProjectRepos,
    OpenJira,
    Rename,
    Close,
    ToggleZoom,
    SendLiteralCtrlA,
    ConfirmQuit,
    Quit,
    Passthrough(KeyEvent),
    None,
}

/// Stateful prefix-based keymap (`Ctrl-a` by default, never consuming `Ctrl-b`).
#[derive(Debug, Clone)]
pub struct Keymap {
    prefix: KeyEvent,
    pending: bool,
}

impl Default for Keymap {
    fn default() -> Self {
        Self::new(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL))
    }
}

impl Keymap {
    pub fn new(prefix: KeyEvent) -> Self {
        Self {
            prefix,
            pending: false,
        }
    }

    pub fn is_pending(&self) -> bool {
        self.pending
    }

    pub fn handle(&mut self, key: KeyEvent) -> Action {
        if key.code == KeyCode::Char('b') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.pending = false;
            return Action::Passthrough(key);
        }

        if !self.pending {
            if key.code == self.prefix.code && key.modifiers == self.prefix.modifiers {
                self.pending = true;
                return Action::None;
            }
            if key.code == KeyCode::Char('q') && key.modifiers == KeyModifiers::NONE {
                return Action::ConfirmQuit;
            }
            return Action::Passthrough(key);
        }

        self.pending = false;
        match (key.code, key.modifiers) {
            (KeyCode::Char(c @ '1'..='9'), KeyModifiers::NONE) => {
                let idx = (c as usize) - ('1' as usize);
                Action::GoTo(idx)
            }
            (KeyCode::Char('n'), KeyModifiers::NONE) => Action::Next,
            (KeyCode::Char('p'), KeyModifiers::NONE) => Action::Prev,
            (KeyCode::Tab, KeyModifiers::NONE) => Action::Last,
            (KeyCode::Char('w'), KeyModifiers::NONE) => Action::OpenPicker,
            (KeyCode::Char('c'), KeyModifiers::NONE) => Action::CreateProject,
            (KeyCode::Char('r'), KeyModifiers::NONE) => Action::EditProjectRepos,
            (KeyCode::Char('j'), KeyModifiers::NONE) => Action::OpenJira,
            (KeyCode::Char(','), KeyModifiers::NONE) => Action::Rename,
            (KeyCode::Char('x'), KeyModifiers::NONE) => Action::Close,
            (KeyCode::Char('z'), KeyModifiers::NONE) => Action::ToggleZoom,
            (KeyCode::Char('q'), KeyModifiers::NONE) => Action::Quit,
            (KeyCode::Char('a'), KeyModifiers::NONE | KeyModifiers::CONTROL) => {
                Action::SendLiteralCtrlA
            }
            _ => Action::None,
        }
    }
}
