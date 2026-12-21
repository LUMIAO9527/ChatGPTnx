use std::collections::BTreeSet;
use std::io;

use nx_win::WindowId;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Held {
    Key(u16),
    Mouse(u8),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Event {
    Move { x: u16, y: u16 },
    Down(Held),
    Up(Held),
    Click(u8),
    Drag { x: u16, y: u16, button: u8 },
    Wheel(i16),
    HorizontalWheel(i16),
    Text(String),
}

pub trait InputController: Send {
    fn acquire(&mut self, _target: WindowId, _automatic: bool) -> io::Result<()> {
        Ok(())
    }

    fn execute(&mut self, target: WindowId, event: &Event) -> io::Result<()>;
    fn release(&mut self, held: Held);
}

pub struct InputGuard {
    controller: Box<dyn InputController>,
    held: BTreeSet<Held>,
}

impl InputGuard {
    pub fn new(controller: impl InputController + 'static) -> Self {
        Self {
            controller: Box::new(controller),
            held: BTreeSet::new(),
        }
    }

    pub fn acquire(&mut self, target: WindowId, automatic: bool) -> io::Result<()> {
        self.controller.acquire(target, automatic)
    }

    pub fn execute(&mut self, target: WindowId, event: Event) -> io::Result<()> {
        match event {
            Event::Down(held) => {
                if !self.held.contains(&held) {
                    // Track before calling the backend in case injection fails partway.
                    self.held.insert(held);
                    self.controller.execute(target, &event)?;
                }
            }
            Event::Up(held) => {
                if self.held.contains(&held) {
                    self.controller.execute(target, &event)?;
                    self.held.remove(&held);
                }
            }
            Event::Click(button) => {
                let held = Held::Mouse(button);
                if self.held.contains(&held) {
                    return Err(io::ErrorKind::InvalidInput.into());
                }
                self.execute(target, Event::Down(held))?;
                self.execute(target, Event::Up(held))?;
            }
            Event::Drag { x, y, button } => {
                if !self.held.contains(&Held::Mouse(button)) {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
                self.controller.execute(target, &Event::Move { x, y })?;
            }
            _ => self.controller.execute(target, &event)?,
        }
        Ok(())
    }

    pub fn release_all(&mut self) {
        for held in std::mem::take(&mut self.held) {
            self.controller.release(held);
        }
    }
}

impl Drop for InputGuard {
    fn drop(&mut self) {
        self.release_all();
    }
}
