use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::{Rc, Weak};
use std::time::Instant;

use xui_core::app::AppRenderError;
use xui_core::render::RenderBackend;
use xui_core::text::TextHost;
use xui_interface::{TextBackend, WindowId};

use crate::handle::ShellHandle;
use crate::shell::{ShellControl, ShellEvent, ShellOutcome};
use crate::window::{PlatformWindow, SurfaceBackend};

/// Where a native window's callbacks deliver its events. Object-safe, because a
/// window procedure or an Objective-C class cannot be generic over the backend.
pub trait EventSink {
    /// Delivers `event`, which happened at `at`, and says what became of it.
    ///
    /// Safe to call at any moment, including from inside a call the shell itself
    /// is making: the event is queued and the call already running handles it.
    fn send(&self, at: Instant, event: ShellEvent) -> ShellOutcome;
}

/// What a native host keeps for a run: the shell, and the way to it for events,
/// from before there is one. As a sink it is the main window's; another window
/// the shell opened has a [`WindowSink`].
pub struct Host<W, B, T>
where
    W: PlatformWindow,
    B: RenderBackend<TextHost<T>> + SurfaceBackend,
    T: TextBackend,
{
    shell: RefCell<Option<Rc<ShellHandle<W, B, T>>>>,
    /// Events that arrive before there is a shell to give them to.
    ///
    /// Starting the shell shows the main window, and giving it its opener the
    /// windows mounted with the root, which a platform reports synchronously.
    /// Once the shell is installed, [`ShellHandle`] does this job itself, for
    /// the events that arrive while it is busy.
    starting: RefCell<VecDeque<(Option<WindowId>, Instant, ShellEvent)>>,
    exited: Cell<bool>,
    render_error: RefCell<Option<AppRenderError<B::Error>>>,
    /// Ends the native event loop.
    stop: fn(),
}

impl<W, B, T> Host<W, B, T>
where
    W: PlatformWindow,
    B: RenderBackend<TextHost<T>> + SurfaceBackend,
    T: TextBackend,
{
    /// `stop` ends the native event loop; it is called once, when the run is
    /// over.
    pub fn new(stop: fn()) -> Self {
        Self {
            shell: RefCell::new(None),
            starting: RefCell::new(VecDeque::new()),
            exited: Cell::new(false),
            render_error: RefCell::new(None),
            stop,
        }
    }

    /// Hands the host its shell, then delivers whatever arrived while the
    /// shell was starting.
    pub fn install(&self, shell: ShellHandle<W, B, T>, control: ShellControl) {
        let shell = Rc::new(shell);
        self.apply(&shell, control);
        *self.shell.borrow_mut() = Some(Rc::clone(&shell));
        loop {
            let next = self.starting.borrow_mut().pop_front();
            let Some((window, at, event)) = next else {
                break;
            };
            let _ = self.deliver(&shell, window, at, event);
        }
    }

    pub fn take_render_error(&self) -> Option<AppRenderError<B::Error>> {
        self.render_error.borrow_mut().take()
    }

    /// Drops the shell -- the backend and the windows with it -- here, on the
    /// thread that owns them, instead of wherever the last reference goes.
    pub fn shut_down(&self) {
        self.starting.borrow_mut().clear();
        let shell = self.shell.borrow_mut().take();
        drop(shell);
    }

    /// Delivers `event` to window `window` -- one the shell opened -- or, for
    /// `None`, to the main window.
    pub fn send_to(
        &self,
        window: Option<WindowId>,
        at: Instant,
        event: ShellEvent,
    ) -> ShellOutcome {
        if self.exited.get() {
            return ShellOutcome::CONTINUE;
        }
        // Cloned out so the cell is not held while the shell runs: the shell may
        // call back in here.
        let shell = self.shell.borrow().clone();
        match shell {
            Some(shell) => self.deliver(&shell, window, at, event),
            None => {
                self.starting.borrow_mut().push_back((window, at, event));
                ShellOutcome::CONTINUE
            }
        }
    }

    fn deliver(
        &self,
        shell: &ShellHandle<W, B, T>,
        window: Option<WindowId>,
        at: Instant,
        event: ShellEvent,
    ) -> ShellOutcome {
        let outcome = match window {
            Some(window) => shell.submit_window(window, at, event),
            None => shell.submit(at, event),
        };
        self.apply(shell, outcome.control);
        // A native loop has no "about to wait" worth the trouble; the moment an
        // event has been handled is the same moment for everything the shell does
        // with it. A no-op if this was a nested call and the outer one still runs.
        let control = shell.about_to_wait();
        self.apply(shell, control);
        outcome
    }

    fn apply(&self, shell: &ShellHandle<W, B, T>, control: ShellControl) {
        if control != ShellControl::Exit || self.exited.replace(true) {
            return;
        }
        *self.render_error.borrow_mut() = shell.take_render_error();
        (self.stop)();
    }
}

/// The main window's sink.
impl<W, B, T> EventSink for Host<W, B, T>
where
    W: PlatformWindow,
    B: RenderBackend<TextHost<T>> + SurfaceBackend,
    T: TextBackend,
{
    fn send(&self, at: Instant, event: ShellEvent) -> ShellOutcome {
        self.send_to(None, at, event)
    }
}

/// The sink of a window the shell opened beside the main one.
pub struct WindowSink<W, B, T>
where
    W: PlatformWindow,
    B: RenderBackend<TextHost<T>> + SurfaceBackend,
    T: TextBackend,
{
    pub host: Weak<Host<W, B, T>>,
    pub window: WindowId,
}

impl<W, B, T> EventSink for WindowSink<W, B, T>
where
    W: PlatformWindow,
    B: RenderBackend<TextHost<T>> + SurfaceBackend,
    T: TextBackend,
{
    fn send(&self, at: Instant, event: ShellEvent) -> ShellOutcome {
        match self.host.upgrade() {
            Some(host) => host.send_to(Some(self.window), at, event),
            None => ShellOutcome::CONTINUE,
        }
    }
}
