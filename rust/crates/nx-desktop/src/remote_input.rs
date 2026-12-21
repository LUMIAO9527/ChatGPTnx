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
    fn release(&mut self, held: Held) -> io::Result<()>;
}

pub struct InputGuard {
    controller: Box<dyn InputController>,
    held: BTreeSet<Held>,
    cleanup: bool,
    owner: Option<WindowId>,
}

impl InputGuard {
    pub fn new(controller: impl InputController + 'static) -> Self {
        Self {
            controller: Box::new(controller),
            held: BTreeSet::new(),
            cleanup: false,
            owner: None,
        }
    }

    pub fn acquire(&mut self, target: WindowId, automatic: bool) -> io::Result<()> {
        if self.cleanup || self.owner.is_some_and(|owner| owner != target) {
            self.release_all()?;
        }
        self.controller.acquire(target, automatic)
    }

    pub fn execute(&mut self, target: WindowId, event: Event) -> io::Result<()> {
        if self.cleanup || self.owner.is_some_and(|owner| owner != target) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        match event {
            Event::Down(held) => {
                if !self.held.contains(&held) {
                    // Track before calling the backend in case injection fails partway.
                    self.owner = Some(target);
                    self.held.insert(held);
                    self.controller.execute(target, &event)?;
                }
            }
            Event::Up(held) => {
                if self.held.contains(&held) {
                    self.controller.execute(target, &event)?;
                    self.held.remove(&held);
                    if self.held.is_empty() {
                        self.owner = None;
                    }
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

    pub fn retry_cleanup(&mut self) -> io::Result<()> {
        if self.cleanup {
            self.release_all()?;
        }
        Ok(())
    }

    pub fn release_all(&mut self) -> io::Result<()> {
        let mut failure = None;
        self.held
            .retain(|held| match self.controller.release(*held) {
                Ok(()) => false,
                Err(error) => {
                    failure = Some(error);
                    true
                }
            });
        self.cleanup = !self.held.is_empty();
        if !self.cleanup {
            self.owner = None;
        }
        failure.map_or(Ok(()), Err)
    }
}

impl Drop for InputGuard {
    fn drop(&mut self) {
        let _ = self.release_all();
    }
}
