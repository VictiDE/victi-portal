//! The Access dialog's logic: its switches and its two buttons. Deny has
//! the focus at first, so Enter alone never grants: the user moves to
//! Grant (Tab, Right) or presses it. Escape denies.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Toggle(usize),
    Deny,
    Grant,
}

impl Focus {
    /// The scene's `focus_kind`.
    pub fn kind(self) -> u32 {
        match self {
            Self::Toggle(_) => 0,
            Self::Deny => 1,
            Self::Grant => 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Tab,
    BackTab,
    Left,
    Right,
    Up,
    Down,
    Space,
    Enter,
    Escape,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Press {
    Toggle(usize),
    Deny,
    Grant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Continue,
    Deny,
    /// Granted, with the switches as they are.
    Grant(Vec<bool>),
}

#[derive(Debug, Clone)]
pub struct Dialog {
    toggles: Vec<bool>,
    focus: Focus,
}

impl Dialog {
    pub fn new(toggles: Vec<bool>) -> Self {
        Self {
            toggles,
            focus: Focus::Deny,
        }
    }

    pub fn focus(&self) -> Focus {
        self.focus
    }

    pub fn toggles(&self) -> &[bool] {
        &self.toggles
    }

    fn ring(&self) -> Vec<Focus> {
        let mut r: Vec<Focus> = (0..self.toggles.len()).map(Focus::Toggle).collect();
        r.push(Focus::Deny);
        r.push(Focus::Grant);
        r
    }

    fn step(&mut self, forward: bool) {
        let ring = self.ring();
        let here = ring.iter().position(|f| *f == self.focus).unwrap_or(0);
        let n = ring.len();
        self.focus = ring[if forward {
            (here + 1) % n
        } else {
            (here + n - 1) % n
        }];
    }

    pub fn key(&mut self, key: Key) -> Outcome {
        match (self.focus, key) {
            (_, Key::Escape) => return Outcome::Deny,
            (_, Key::Tab) => self.step(true),
            (_, Key::BackTab) => self.step(false),
            (Focus::Deny, Key::Right) => self.focus = Focus::Grant,
            (Focus::Grant, Key::Left) => self.focus = Focus::Deny,
            (Focus::Toggle(_), Key::Down) | (Focus::Deny | Focus::Grant, Key::Up) => {
                self.step(key == Key::Down)
            }
            (Focus::Toggle(i), Key::Space | Key::Enter) => self.toggles[i] = !self.toggles[i],
            (Focus::Deny, Key::Space | Key::Enter) => return Outcome::Deny,
            (Focus::Grant, Key::Space | Key::Enter) => {
                return Outcome::Grant(self.toggles.clone());
            }
            _ => {}
        }
        Outcome::Continue
    }

    pub fn press(&mut self, press: Press) -> Outcome {
        match press {
            Press::Toggle(i) if i < self.toggles.len() => {
                self.focus = Focus::Toggle(i);
                self.toggles[i] = !self.toggles[i];
                Outcome::Continue
            }
            Press::Toggle(_) => Outcome::Continue,
            Press::Deny => Outcome::Deny,
            Press::Grant => Outcome::Grant(self.toggles.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enter_alone_denies() {
        let mut d = Dialog::new(vec![]);
        assert_eq!(d.focus(), Focus::Deny);
        assert_eq!(d.key(Key::Enter), Outcome::Deny);
    }

    #[test]
    fn grant_takes_a_move_first() {
        let mut d = Dialog::new(vec![]);
        d.key(Key::Right);
        assert_eq!(d.key(Key::Enter), Outcome::Grant(vec![]));
        let mut d = Dialog::new(vec![]);
        d.key(Key::Tab);
        assert_eq!(d.focus(), Focus::Grant);
        assert_eq!(d.key(Key::Escape), Outcome::Deny);
    }

    #[test]
    fn switches_go_with_the_grant() {
        let mut d = Dialog::new(vec![false, true]);
        d.key(Key::Tab);
        d.key(Key::Tab);
        assert_eq!(d.focus(), Focus::Toggle(0));
        d.key(Key::Space);
        d.key(Key::Down);
        d.key(Key::Space);
        assert_eq!(d.toggles(), &[true, false]);
        d.key(Key::BackTab);
        d.key(Key::BackTab);
        assert_eq!(d.focus(), Focus::Grant);
        assert_eq!(d.key(Key::Enter), Outcome::Grant(vec![true, false]));
        let mut d = Dialog::new(vec![false]);
        assert_eq!(d.press(Press::Toggle(0)), Outcome::Continue);
        assert_eq!(d.press(Press::Grant), Outcome::Grant(vec![true]));
        assert_eq!(d.press(Press::Deny), Outcome::Deny);
    }
}
