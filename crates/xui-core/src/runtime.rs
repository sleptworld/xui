use crate::clock::{FrameClock, FrameTime};
use crate::core::Size;
use crate::render::RenderBackend;
use crate::{
    app::{App, AppRenderError},
    text::{TextHost, TextLayoutSlot},
};
use slotmap::SecondaryMap;
use std::collections::VecDeque;
use std::time::Instant;
use xui_interface::{
    Appearance, CommandId, DragEvent, EventSource, HostCapabilities, PlatformCommand,
    PlatformOutput, PlatformReply, RequestId, TextBackend as TextBackendI, WindowId, WindowState,
    events::{EventResult, RawEvent},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlFlow {
    Poll,
    Wait,
    Exit,
}

#[derive(Debug, Clone, PartialEq)]
pub enum RuntimeEvent {
    Resize(Size<f32>),
    Input(RawEvent),
    /// A command the platform raised itself: a menu item, or one of the
    /// system's standard actions (`xui_interface::commands`). Dispatched to the
    /// focused node, like a shortcut's command.
    Command {
        command: CommandId,
        timestamp: Instant,
    },
    /// The host's answer to a [`xui_interface::PlatformRequest`].
    Reply(RequestId, PlatformReply),
    /// What the host can do. Sent once, before the first frame.
    Capabilities(HostCapabilities),
    /// The system's appearance, at startup and whenever it changes.
    Appearance(Appearance),
    /// The window was made fullscreen or maximized, or left either, by someone
    /// other than the runtime.
    WindowState(WindowState),
    /// A drag from outside the window crossing it, offered to the drop target
    /// under it (`drop_accepts`). What the platform wants to know while one is
    /// in flight is answered from `PlatformOutput::surface`.
    Drag(DragEvent),
    RedrawRequested,
    Exit,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FrameReport {
    pub rendered: bool,
    pub event_results: Vec<EventResult>,
}

#[derive(Debug, Default)]
pub struct QueueEventSource {
    events: VecDeque<RuntimeEvent>,
}

impl QueueEventSource {
    pub fn new(events: impl IntoIterator<Item = RuntimeEvent>) -> Self {
        Self {
            events: events.into_iter().collect(),
        }
    }

    pub fn push(&mut self, event: RuntimeEvent) {
        self.events.push_back(event);
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }
}

impl EventSource for QueueEventSource {
    type Event = RuntimeEvent;

    fn poll_event(&mut self) -> Option<Self::Event> {
        self.events.pop_front()
    }
}

pub struct GuiRuntime<B: RenderBackend<TextHost<T>>, T: TextBackendI> {
    app: App,
    /// Draws every window.
    backend: B,
    /// The windows a host has given a surface: the main one from the start,
    /// any other once [`Self::attach`]ed. One without is not drawn.
    windows: SecondaryMap<WindowId, WindowRuntime>,
    main: WindowId,
    control_flow: ControlFlow,
    text_backend: TextHost<T>,
}

/// What one window's frames take beside the backend: the clock its
/// animations are sampled against, and what the host last read of it.
///
/// The clock is the window's own: each window has frames of its own, and
/// two ticking one clock would split each frame's delta between them.
struct WindowRuntime {
    frame_clock: FrameClock,
    platform_output: PlatformOutput,
}

impl WindowRuntime {
    fn new() -> Self {
        Self {
            frame_clock: FrameClock::new(),
            platform_output: PlatformOutput::default(),
        }
    }
}

impl<B: RenderBackend<TextHost<T>>, T: TextBackendI> GuiRuntime<B, T> {
    /// A runtime for `app`, drawing its windows with `backend`, which was
    /// made on the main window's surface.
    pub fn new(app: App, backend: B, text_backend: T) -> Self {
        let main = app.main_window();
        let mut windows = SecondaryMap::new();
        windows.insert(main, WindowRuntime::new());
        Self {
            app,
            backend,
            windows,
            main,
            control_flow: ControlFlow::Poll,
            text_backend: TextHost::new(text_backend),
        }
    }

    /// Draws window `window`, which a window block opened, from now on,
    /// once the host has made it and given the backend its surface. Until the
    /// app closes it.
    pub fn attach(&mut self, window: WindowId) {
        self.windows.insert(window, WindowRuntime::new());
    }

    /// Whether window `window` is drawn.
    pub fn is_attached(&self, window: WindowId) -> bool {
        self.windows.contains_key(window)
    }

    pub fn app(&self) -> &App {
        &self.app
    }

    pub fn app_mut(&mut self) -> &mut App {
        &mut self.app
    }

    /// The backend, which draws every window.
    pub fn backend(&self) -> &B {
        &self.backend
    }

    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }

    pub fn text_backend_mut(&mut self) -> &mut T {
        self.text_backend.backend_mut()
    }

    pub fn control_flow(&self) -> ControlFlow {
        self.control_flow
    }

    pub fn set_control_flow(&mut self, control_flow: ControlFlow) {
        self.control_flow = control_flow;
    }

    /// The clock the main window's animations are sampled against.
    pub fn frame_clock(&self) -> &FrameClock {
        &self.windows[self.main].frame_clock
    }

    pub fn frame_clock_mut(&mut self) -> &mut FrameClock {
        &mut self.windows[self.main].frame_clock
    }

    /// The time of the main window's frame in progress, or of its last one
    /// between frames.
    pub fn frame_time(&self) -> FrameTime {
        self.frame_clock().frame()
    }

    pub fn window_visible(&self) -> bool {
        self.app.window_visible(self.main)
    }

    /// When a frame is next owed to a deadline someone asked for with
    /// [`crate::event_system::EventContext::request_wake_at`], or `None`.
    ///
    /// Separate from [`App::is_dirty`], which says a frame is owed *now*. A host
    /// that is about to wait with nothing dirty schedules a frame for this
    /// instant instead of waiting indefinitely; the frame then delivers the
    /// wake. `None` while the window is off screen.
    pub fn next_wake(&self) -> Option<Instant> {
        self.app.next_wake(self.main)
    }

    /// Tells the runtime whether the main window is on screen.
    ///
    /// Two things stop together, which is why this is one call and not two.
    /// The loop stops asking for frames on animation's behalf -- see
    /// [`crate::ui_runtime::UiRuntime::is_animating`] -- and the frame clock
    /// stops, so the time nobody was watching is not time any animation
    /// advances through. Coming back on screen resumes both, from where they
    /// stopped rather than from where a wall clock got to.
    ///
    /// Being told this is best-effort and platform-dependent; a platform that
    /// never reports it simply animates the whole time, which is what every
    /// platform did before this existed.
    pub fn set_window_visible(&mut self, visible: bool) {
        self.set_visible(self.main, visible);
    }

    /// [`Self::set_window_visible`] for window `window`.
    pub fn set_visible(&mut self, window: WindowId, visible: bool) {
        if !visible && let Some(state) = self.windows.get_mut(window) {
            state.frame_clock.suspend();
        }
        self.app.set_window_visible(window, visible);
    }

    /// Tells the runtime whether the main window is minimized, which
    /// components read as [`crate::system::window::Minimized`]. Best-effort,
    /// like [`Self::set_window_visible`]: a host that cannot tell never calls it.
    pub fn set_window_minimized(&mut self, minimized: bool) {
        self.set_minimized(self.main, minimized);
    }

    /// [`Self::set_window_minimized`] for window `window`.
    pub fn set_minimized(&mut self, window: WindowId, minimized: bool) {
        self.app.set_window_minimized(window, minimized);
    }

    /// What the host should keep true of the main window.
    pub fn platform_output(&self) -> &PlatformOutput {
        &self.windows[self.main].platform_output
    }

    /// What the host should keep true of window `window`, while it is
    /// attached.
    pub fn window_platform_output(&self, window: WindowId) -> Option<&PlatformOutput> {
        self.windows.get(window).map(|state| &state.platform_output)
    }

    fn refresh_platform_output(&mut self, window: WindowId) {
        if !self.app.has_window(window) {
            return;
        }
        let Some(state) = self.windows.get_mut(window) else {
            return;
        };
        let arena = self.app.window_ui(window);
        let text_input = arena.focus_manager().focused().and_then(|id| {
            // Focus is cleared when its node is removed, so `id` is live.
            let node = arena.node_view(id);
            let rect = crate::widgets::text_input_content_box(
                arena.visual_layout(id),
                node.effective_style.layout.padding,
            );
            let layout = self
                .text_backend
                .active_slot(id, TextLayoutSlot::PRIMARY)
                .and_then(|handle| self.text_backend.query(handle));
            node.widget.platform_text_input_session(rect, layout)
        });
        let cursor = arena.resolved_cursor();
        let output = arena.platform().output();
        state.platform_output = PlatformOutput {
            text_input,
            cursor,
            title: output.title,
            menu_bar: output.menu_bar,
            menu: output.menu,
            surface: output.surface,
        };
    }

    /// Takes the commands and requests the application has queued for the
    /// host, in the order they were made, each with the window that sent it.
    ///
    /// The shell drains this after each event and each frame. Draining is the
    /// only way commands leave: nothing is sent until someone asks. The
    /// backend lets go of a window the app closed here, as the host hears of it.
    pub fn take_window_commands(&mut self) -> Vec<(WindowId, PlatformCommand)> {
        let commands = self.app.platform().take_commands();
        for (_, command) in &commands {
            if let PlatformCommand::CloseWindow(window) = command {
                self.windows.remove(*window);
                self.backend.remove_surface(*window);
            }
        }
        commands
    }

    /// [`Self::take_window_commands`] for a host with the main window alone:
    /// the main window's commands and the app's (a clipboard write, a request,
    /// a window to open), but not another window's command to its own window,
    /// which this host has no window to carry out on.
    pub fn take_platform_commands(&mut self) -> Vec<PlatformCommand> {
        let main = self.main;
        self.take_window_commands()
            .into_iter()
            .filter_map(|(window, command)| {
                if window != main && crate::platform::targets_window(&command) {
                    log::warn!("{command:?} for a window this host has not opened; dropped");
                    return None;
                }
                Some(command)
            })
            .collect()
    }

    /// Handles `event` as the main window's.
    pub fn handle_event(&mut self, event: RuntimeEvent) -> Vec<EventResult> {
        self.handle_window_event(self.main, event)
    }

    /// Handles `event` as window `window`'s. An event about the app rather
    /// than a window -- a reply, the capabilities, the appearance, exiting --
    /// is the same whichever window it comes through.
    pub fn handle_window_event(
        &mut self,
        window: WindowId,
        event: RuntimeEvent,
    ) -> Vec<EventResult> {
        match event {
            RuntimeEvent::Resize(size) => {
                self.app.resize(window, size);
                Vec::new()
            }
            RuntimeEvent::Input(event) => {
                let keyboard = match &event {
                    RawEvent::Keyboard(raw) => Some(*raw),
                    _ => None,
                };
                let mut result = self
                    .app
                    .dispatch_event(window, event, &mut self.text_backend);
                if !self.app.has_window(window) {
                    return vec![result];
                }
                if !result.is_consumed()
                    && let Some(raw) = keyboard
                {
                    if let Some((target, binding)) = self.app.resolve_shortcut(window, &raw) {
                        result = self.app.dispatch_command(
                            window,
                            target,
                            binding,
                            &raw,
                            &mut self.text_backend,
                        );
                        if !result.is_consumed() {
                            result = EventResult::Consumed;
                        }
                    }
                }
                // Scrolling is the default action of a navigation key, so it
                // goes last, after widgets and shortcuts have both passed.
                if !result.is_consumed()
                    && let Some(raw) = keyboard
                {
                    result =
                        self.app
                            .dispatch_keyboard_scroll(window, &raw, &mut self.text_backend);
                }
                self.refresh_platform_output(window);
                vec![result]
            }
            RuntimeEvent::Command { command, timestamp } => {
                let result = self.app.dispatch_platform_command(
                    window,
                    command,
                    timestamp,
                    &mut self.text_backend,
                );
                self.refresh_platform_output(window);
                vec![result]
            }
            RuntimeEvent::Reply(id, reply) => {
                self.app.deliver_platform_reply(id, reply);
                // A reply to a request a widget made is not a callback: it goes
                // to that widget as an event, in the window it is in.
                let result = self
                    .app
                    .deliver_node_replies(Instant::now(), &mut self.text_backend);
                self.refresh_platform_output(window);
                vec![result]
            }
            RuntimeEvent::Capabilities(capabilities) => {
                self.app.set_capabilities(capabilities);
                Vec::new()
            }
            RuntimeEvent::Appearance(appearance) => {
                self.app.set_appearance(appearance);
                Vec::new()
            }
            RuntimeEvent::WindowState(state) => {
                self.app.set_window_state(window, state);
                Vec::new()
            }
            RuntimeEvent::Drag(drag) => {
                let result = self
                    .app
                    .dispatch_external_drag(window, drag, &mut self.text_backend);
                self.refresh_platform_output(window);
                vec![result]
            }
            RuntimeEvent::RedrawRequested => Vec::new(),
            RuntimeEvent::Exit => {
                self.control_flow = ControlFlow::Exit;
                Vec::new()
            }
        }
    }

    /// A frame of the main window.
    pub fn frame(&mut self) -> Result<FrameReport, AppRenderError<B::Error>> {
        self.frame_at(Instant::now())
    }

    /// [`Self::frame`] with the frame's instant supplied by the caller.
    ///
    /// The loop reads the clock in exactly one place, which is here, so a test
    /// or a benchmark can drive whole sequences of frames at chosen instants
    /// and get the same animation out of them every run.
    pub fn frame_at(&mut self, now: Instant) -> Result<FrameReport, AppRenderError<B::Error>> {
        self.frame_window_at(self.main, now)
    }

    /// A frame of window `window` at `now`: what the app settles first is
    /// the app's, what is stepped and drawn is the window's. A window not
    /// attached is not drawn.
    pub fn frame_window_at(
        &mut self,
        window: WindowId,
        now: Instant,
    ) -> Result<FrameReport, AppRenderError<B::Error>> {
        self.app.drain_async_messages();
        if !self.windows.contains_key(window) {
            return Ok(FrameReport {
                rendered: false,
                event_results: Vec::new(),
            });
        }
        let visible = self.app.window_visible(window);
        // First, so what a wake changes is part of this frame. Against `now`
        // itself rather than the frame clock: a wake is a deadline on the
        // input clock, and the frame clock stands still across the idle gap a
        // wake exists to end. Off screen nothing is delivered; the wakes wait,
        // and come due together in the first frame back.
        if visible {
            self.app
                .deliver_due_wakes(window, now, &mut self.text_backend);
        }
        // Sampled once and published before anything is stepped: two
        // animations in one frame have to agree on when that frame is.
        //
        // Off screen the frame still happens -- something invalidated the
        // window and the picture has to be right the instant it is revealed --
        // but no time passes in it, so nothing moves through frames nobody saw.
        let clock = &mut self.windows[window].frame_clock;
        let frame = if visible {
            clock.tick(now)
        } else {
            clock.hold()
        };
        self.app.begin_frame(window, frame);
        self.app.tick_style_animations(window, frame.delta());
        // Before `is_dirty`, so whatever these two set in motion is part of
        // this frame rather than of the one after it.
        self.app.tick_animating_canvases(window);
        self.app.tick_tickers(window, frame);
        let should_render = self.app.window_is_dirty(window);
        if should_render {
            self.app
                .render(window, &mut self.backend, &mut self.text_backend)?;
        }
        if !self.app.has_window(window) {
            return Ok(FrameReport {
                rendered: false,
                event_results: Vec::new(),
            });
        }
        if !self.app.window_is_dirty(window) {
            // Nothing asked for another frame, so the loop is about to wait on
            // an event and the gap until the next frame is unbounded. Stopping
            // the clock here is what makes that gap cost nothing: whenever the
            // next frame comes, it starts a fresh delta instead of replaying
            // the idle into whatever animation the event started.
            self.windows[window].frame_clock.suspend();
        }
        self.refresh_platform_output(window);
        Ok(FrameReport {
            rendered: should_render,
            event_results: Vec::new(),
        })
    }

    pub fn text_measure(&self) -> &T {
        self.text_backend.backend()
    }

    pub fn text_measure_mut(&mut self) -> &mut T {
        self.text_backend.backend_mut()
    }

    pub fn tick(
        &mut self,
        event_source: &mut impl EventSource<Event = RuntimeEvent>,
    ) -> Result<FrameReport, AppRenderError<B::Error>> {
        let mut event_results = Vec::new();
        while let Some(event) = event_source.poll_event() {
            event_results.extend(self.handle_event(event));
            if self.control_flow == ControlFlow::Exit {
                return Ok(FrameReport {
                    rendered: false,
                    event_results,
                });
            }
        }

        let mut report = self.frame()?;
        report.event_results = event_results;
        Ok(report)
    }

    pub fn run_until_idle(
        &mut self,
        event_source: &mut impl EventSource<Event = RuntimeEvent>,
    ) -> Result<FrameReport, AppRenderError<B::Error>> {
        let mut merged = FrameReport {
            rendered: false,
            event_results: Vec::new(),
        };

        loop {
            let report = self.tick(event_source)?;
            merged.rendered |= report.rendered;
            merged.event_results.extend(report.event_results);
            if self.control_flow == ControlFlow::Exit || !self.app.window_is_dirty(self.main) {
                break;
            }
        }

        Ok(merged)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[allow(unused_imports)]
    use crate::test_prelude::*;

    use crate::app::App;
    use crate::render::MockRenderBackend;
    use crate::text::testing::ZeroTextBackend;

    use std::cell::{Cell, RefCell};
    use std::time::Duration;

    fn body() -> StaticTree {
        container()
            .with::<container::style>(
                StyleOf::<Container>::new()
                    .with::<container::width>(40.0)
                    .with::<container::height>(20.0),
            )
            .into_tree(Vec::new())
    }

    fn root() -> StaticTree {
        body()
    }

    thread_local! {
        static TICKS: RefCell<Vec<FrameTime>> = const { RefCell::new(Vec::new()) };
        static RENDERS: Cell<usize> = const { Cell::new(0) };
        static TICKER: RefCell<Option<crate::ticker::Ticker>> = const { RefCell::new(None) };
    }

    /// Counts its creations: a ticker runs without creating anything again.
    #[xui_macros::component]
    fn ticking() {
        RENDERS.with(|renders| renders.set(renders.get() + 1));
        let ticker: crate::ticker::Ticker = ticker!(|_cx, frame| {
            TICKS.with(|ticks| ticks.borrow_mut().push(frame));
            crate::ticker::Tick::Continue
        });
        TICKER.with(|slot| *slot.borrow_mut() = Some(ticker.clone()));
        view! { container(width: 40.0, height: 20.0) }
    }

    fn ticking_root(app: &mut App) {
        app.mount::<Ticking>(TickingProps {});
    }

    fn reset_ticking_root() {
        TICKS.with(|ticks| ticks.borrow_mut().clear());
        RENDERS.with(|renders| renders.set(0));
        TICKER.with(|slot| *slot.borrow_mut() = None);
    }

    fn ticks() -> Vec<FrameTime> {
        TICKS.with(|ticks| ticks.borrow().clone())
    }

    fn runtime() -> GuiRuntime<MockRenderBackend, ZeroTextBackend> {
        runtime_with(|app| {
            app.mount_static(root());
        })
    }

    fn runtime_with(root: crate::app::AppRoot) -> GuiRuntime<MockRenderBackend, ZeroTextBackend> {
        let mut runtime = GuiRuntime::new(
            App::new(root),
            MockRenderBackend::default(),
            ZeroTextBackend,
        );
        runtime.handle_event(RuntimeEvent::Resize(Size::new(400.0, 300.0)));
        runtime
    }

    mod keyboard_scroll {
        use super::*;

        use xui_interface::events::{
            EventResult, KeyState, Modifiers, NamedKey, PhysicalKey, RawKeyboard, ScrollSource,
        };
        use xui_interface::{CommandId, Shortcut};

        thread_local! {
            static SCROLLS: RefCell<Vec<(ScrollSource, f32)>> = const { RefCell::new(Vec::new()) };
        }

        /// A 200x100 vertical scroller over a focusable 400px row that claims
        /// End through a shortcut, the way a tab list claims its arrows.
        fn root() -> StaticTree {
            container()
                .with::<container::style>(
                    StyleOf::<Container>::new()
                        .with::<container::width>(200.0)
                        .with::<container::height>(100.0)
                        .with::<container::scroll_direction>(
                            xui_interface::ScrollDirectionStyle::Vertical,
                        ),
                )
                .with_on::<container::on_scroll, _>(|event, _| {
                    if let Some(after) = event.offset_after {
                        SCROLLS.with(|scrolls| scrolls.borrow_mut().push((event.source, after.y)));
                    }
                })
                .into_tree(vec![
                    container()
                        .with::<container::width>(200.0)
                        .with::<container::height>(400.0)
                        .with::<container::tab_index>(0)
                        .with::<container::shortcuts>([xui_interface::ShortcutBinding {
                            shortcut: Shortcut::named(NamedKey::End),
                            command: CommandId("test.end"),
                        }])
                        .with_on::<container::on_command, _>(|_, _| EventResult::Consumed)
                        .into_tree(Vec::new()),
                ])
        }

        fn key(named: NamedKey, shift: bool) -> RuntimeEvent {
            RuntimeEvent::Input(RawEvent::Keyboard(RawKeyboard {
                physical_key: PhysicalKey::Unidentified,
                named_key: Some(named),
                state: KeyState::Down,
                text: None,
                modifiers: Modifiers {
                    shift,
                    ..Modifiers::default()
                },
                timestamp: Instant::now(),
                is_repeat: false,
            }))
        }

        fn offsets() -> Vec<f32> {
            SCROLLS.with(|scrolls| {
                scrolls
                    .borrow()
                    .iter()
                    .map(|(source, y)| {
                        assert_eq!(*source, ScrollSource::Keyboard);
                        *y
                    })
                    .collect()
            })
        }

        #[test]
        fn unclaimed_navigation_keys_scroll_the_focused_nodes_container() {
            let mut runtime = runtime_with(|app| {
                app.mount_static(root());
            });
            runtime.frame().unwrap();
            runtime.handle_event(key(NamedKey::Tab, false));
            assert!(runtime.app().ui_runtime().focused_node().is_some());

            for (named, shift) in [
                (NamedKey::PageDown, false),
                (NamedKey::ArrowDown, false),
                (NamedKey::Home, false),
                (NamedKey::Space, false),
                (NamedKey::Space, true),
            ] {
                assert_eq!(
                    runtime.handle_event(key(named, shift)),
                    vec![EventResult::Consumed],
                    "{named:?} with shift={shift} did not scroll"
                );
            }

            // Page steps are 87.5% of the 100px viewport; a line is 40px.
            assert_eq!(offsets(), vec![87.5, 127.5, 0.0, 87.5, 0.0]);
        }

        #[test]
        fn a_key_claimed_by_a_shortcut_does_not_scroll() {
            let mut runtime = runtime_with(|app| {
                app.mount_static(root());
            });
            runtime.frame().unwrap();
            runtime.handle_event(key(NamedKey::Tab, false));

            assert_eq!(
                runtime.handle_event(key(NamedKey::End, false)),
                vec![EventResult::Consumed]
            );
            assert!(
                offsets().is_empty(),
                "End reached the shortcut and still scrolled"
            );
        }
    }

    mod app_shortcuts {
        use super::*;

        use xui_interface::events::{
            EventResult, KeyState, Modifiers, NamedKey, PhysicalKey, RawKeyboard,
        };
        use xui_interface::{CommandId, Shortcut};

        thread_local! {
            static RECEIVED: RefCell<Vec<(&'static str, CommandId)>> = const { RefCell::new(Vec::new()) };
        }

        fn received() -> Vec<(&'static str, CommandId)> {
            RECEIVED.with(|r| r.borrow().clone())
        }

        /// A command root over a focusable child that claims End itself.
        fn root() -> StaticTree {
            container()
                .with_on::<container::on_command, _>(|event, _| {
                    RECEIVED.with(|r| r.borrow_mut().push(("root", event.command)));
                    EventResult::Consumed
                })
                .into_tree(vec![
                    container()
                        .with::<container::width>(20.0)
                        .with::<container::height>(20.0)
                        .with::<container::tab_index>(0)
                        .with::<container::shortcuts>([xui_interface::ShortcutBinding {
                            shortcut: Shortcut::named(NamedKey::End),
                            command: CommandId("child.end"),
                        }])
                        .with_on::<container::on_command, _>(|event, _| {
                            RECEIVED.with(|r| r.borrow_mut().push(("child", event.command)));
                            EventResult::Consumed
                        })
                        .into_tree(Vec::new()),
                ])
        }

        fn key(named: NamedKey) -> RuntimeEvent {
            RuntimeEvent::Input(RawEvent::Keyboard(RawKeyboard {
                physical_key: PhysicalKey::Unidentified,
                named_key: Some(named),
                state: KeyState::Down,
                text: None,
                modifiers: Modifiers::default(),
                timestamp: Instant::now(),
                is_repeat: false,
            }))
        }

        #[test]
        fn an_app_shortcut_reaches_the_command_root_and_a_local_one_wins() {
            let mut runtime = runtime_with(|app| {
                app.mount_static(root());
                app.shortcuts_mut()
                    .register(Shortcut::named(NamedKey::Home), CommandId("app.home"));
                app.shortcuts_mut()
                    .register(Shortcut::named(NamedKey::End), CommandId("app.end"));
            });
            runtime.frame().unwrap();

            runtime.handle_event(key(NamedKey::Home));
            runtime.handle_event(key(NamedKey::Tab));
            runtime.handle_event(key(NamedKey::End));
            runtime.handle_event(key(NamedKey::Home));

            assert_eq!(
                received(),
                vec![
                    ("root", CommandId("app.home")),
                    ("child", CommandId("child.end")),
                    ("root", CommandId("app.home")),
                ]
            );
        }

        /// Tab that moves focus is used up; one that cannot is still the app's.
        #[test]
        fn an_app_shortcut_gets_a_key_only_when_its_default_action_does_nothing() {
            fn bind_tab(app: &mut App) {
                app.shortcuts_mut()
                    .register(Shortcut::named(NamedKey::Tab), CommandId("app.tab"));
            }
            fn with_focusable(app: &mut App) {
                app.mount_static(root());
                bind_tab(app);
            }
            fn without_focusable(app: &mut App) {
                app.mount_static(
                    container()
                        .with_on::<container::on_command, _>(|event, _| {
                            RECEIVED.with(|r| r.borrow_mut().push(("root", event.command)));
                            EventResult::Consumed
                        })
                        .into_tree(Vec::new()),
                );
                bind_tab(app);
            }
            let cases: [(crate::app::AppRoot, usize); 2] =
                [(with_focusable, 0), (without_focusable, 1)];
            for (mount, expected) in cases {
                RECEIVED.with(|r| r.borrow_mut().clear());
                let mut runtime = runtime_with(mount);
                runtime.frame().unwrap();
                runtime.handle_event(key(NamedKey::Tab));
                assert_eq!(received().len(), expected);
            }
        }
    }

    /// Keeps `is_dirty` true the way an animating canvas does, so the loop
    /// stays continuous without a real painter to drive.
    fn keep_animating(runtime: &mut GuiRuntime<MockRenderBackend, ZeroTextBackend>) {
        let root = runtime.app().ui_runtime().root();
        runtime
            .app_mut()
            .ui_runtime_mut()
            .request_next_frame(root, crate::ui_runtime::state::HostWorkFlags::empty());
    }

    #[test]
    fn the_frame_time_reaches_the_app_before_the_frame_runs() {
        let start = Instant::now();
        let mut runtime = runtime();
        keep_animating(&mut runtime);

        runtime.frame_at(start).unwrap();
        assert_eq!(
            runtime
                .app()
                .frame_time(runtime.app().main_window())
                .index(),
            1
        );
        assert_eq!(
            runtime
                .app()
                .frame_time(runtime.app().main_window())
                .delta(),
            Duration::ZERO
        );

        runtime.frame_at(start + Duration::from_millis(16)).unwrap();

        let frame = runtime.app().frame_time(runtime.app().main_window());
        assert_eq!(frame.index(), 2);
        assert_eq!(frame.delta(), Duration::from_millis(16));
        assert_eq!(frame.timestamp(), Duration::from_millis(16));
        assert_eq!(
            frame,
            runtime.frame_time(),
            "the runtime and the app read the same frame"
        );
    }

    #[test]
    fn an_idle_stretch_does_not_become_a_frame_step() {
        let start = Instant::now();
        let mut runtime = runtime();

        // Mount, then keep going until nothing is dirty any more.
        for step in 0..4 {
            runtime
                .frame_at(start + Duration::from_millis(16 * step))
                .unwrap();
        }
        assert!(
            runtime.frame_clock().is_suspended(),
            "an idle app stops the clock"
        );
        let idle_at = runtime.frame_time().timestamp();

        // A minute later, an event wakes the loop back up.
        runtime.frame_at(start + Duration::from_secs(60)).unwrap();

        let frame = runtime.frame_time();
        assert_eq!(
            frame.delta(),
            Duration::ZERO,
            "the wait is not time an animation should advance through"
        );
        assert_eq!(frame.timestamp(), idle_at);
    }

    #[test]
    fn a_hidden_window_stops_asking_for_frames() {
        let start = Instant::now();
        let mut runtime = runtime();
        // Settle the mount first, so the only thing left dirty is animation.
        for step in 0..4 {
            runtime
                .frame_at(start + Duration::from_millis(16 * step))
                .unwrap();
        }
        assert!(!runtime.app().is_dirty());

        keep_animating(&mut runtime);
        assert!(runtime.app().is_dirty());

        runtime.set_window_visible(false);
        assert!(
            !runtime.app().is_dirty(),
            "nothing anyone can see is animating, so nothing should schedule a frame"
        );

        runtime.set_window_visible(true);
        assert!(
            runtime.app().is_dirty(),
            "the request outlives the pause, so revealing resumes it"
        );
    }

    #[test]
    fn time_does_not_pass_while_the_window_is_hidden() {
        let start = Instant::now();
        let mut runtime = runtime();
        keep_animating(&mut runtime);

        runtime.frame_at(start).unwrap();
        runtime.frame_at(start + Duration::from_millis(16)).unwrap();
        let before = runtime.frame_time();
        assert_eq!(before.timestamp(), Duration::from_millis(16));

        runtime.set_window_visible(false);
        // Something invalidated the window while it was hidden -- a resize, a
        // state change. It still has to paint, and it still must not move.
        let main = runtime.app().main_window();
        runtime.app_mut().resize(main, Size::new(401.0, 300.0));
        runtime.frame_at(start + Duration::from_secs(30)).unwrap();
        let held = runtime.frame_time();
        assert_eq!(held.delta(), Duration::ZERO);
        assert_eq!(held.timestamp(), before.timestamp());
        assert_eq!(held.index(), before.index() + 1, "the frame still happened");

        runtime.set_window_visible(true);
        runtime.frame_at(start + Duration::from_secs(60)).unwrap();
        let resumed = runtime.frame_time();
        assert_eq!(
            resumed.delta(),
            Duration::ZERO,
            "the minute off screen is not a step any animation takes"
        );
        assert_eq!(resumed.timestamp(), before.timestamp());

        runtime
            .frame_at(start + Duration::from_secs(60) + Duration::from_millis(16))
            .unwrap();
        assert_eq!(
            runtime.frame_time().timestamp(),
            Duration::from_millis(32),
            "and from there it carries on exactly where it left off"
        );
    }

    #[test]
    fn a_ticker_runs_once_a_frame_and_does_not_rebuild_its_component() {
        reset_ticking_root();
        let start = Instant::now();
        let mut runtime = runtime_with(ticking_root);

        let frames: Vec<_> = (0..4)
            .map(|step| start + Duration::from_millis(16 * step))
            .collect();
        for at in &frames {
            runtime.frame_at(*at).unwrap();
        }

        let ticks = ticks();
        assert_eq!(
            ticks.len(),
            4,
            "mounted with the app, before the first frame, so it runs on every frame"
        );
        assert_eq!(
            ticks.iter().map(|tick| tick.index()).collect::<Vec<_>>(),
            vec![1, 2, 3, 4],
            "once per frame, with that frame's own time"
        );
        assert!(
            ticks[1..]
                .iter()
                .all(|tick| tick.delta() == Duration::from_millis(16))
        );
        assert_eq!(
            RENDERS.with(Cell::get),
            1,
            "a ticker never creates its component again"
        );
    }

    #[test]
    fn a_running_ticker_is_what_keeps_the_loop_awake() {
        reset_ticking_root();
        let start = Instant::now();
        let mut runtime = runtime_with(ticking_root);
        runtime.frame_at(start).unwrap();

        assert!(
            runtime.app().is_dirty(),
            "a ticker asks for the next frame the way an animating canvas does"
        );

        let ticker = TICKER.with(|slot| slot.borrow().clone()).unwrap();
        ticker.stop();
        runtime.frame_at(start + Duration::from_millis(16)).unwrap();
        assert!(
            !runtime.app().is_dirty(),
            "and stopping it lets the loop idle"
        );

        let before = ticks().len();
        runtime.frame_at(start + Duration::from_millis(32)).unwrap();
        assert_eq!(ticks().len(), before, "a stopped ticker does not run");

        ticker.start();
        assert!(runtime.app().is_dirty());
        runtime.frame_at(start + Duration::from_millis(48)).unwrap();
        assert_eq!(ticks().len(), before + 1);
    }

    #[test]
    fn a_hidden_window_does_not_tick() {
        reset_ticking_root();
        let start = Instant::now();
        let mut runtime = runtime_with(ticking_root);
        runtime.frame_at(start).unwrap();
        runtime.frame_at(start + Duration::from_millis(16)).unwrap();
        let before = ticks().len();
        assert_eq!(before, 2);

        runtime.set_window_visible(false);
        // Hidden, but something invalidated the window, so a frame still runs.
        let main = runtime.app().main_window();
        runtime.app_mut().resize(main, Size::new(401.0, 300.0));
        runtime.frame_at(start + Duration::from_secs(10)).unwrap();
        assert_eq!(
            ticks().len(),
            before,
            "a frame nobody sees must not advance the simulation"
        );

        runtime.set_window_visible(true);
        runtime.frame_at(start + Duration::from_secs(20)).unwrap();
        let resumed = ticks();
        assert_eq!(resumed.len(), before + 1);
        assert_eq!(
            resumed.last().unwrap().delta(),
            Duration::ZERO,
            "and the frame it comes back on is a fresh step, not a ten second one"
        );
    }

    #[test]
    fn a_stalled_frame_is_clamped_rather_than_skipped() {
        let start = Instant::now();
        let mut runtime = runtime();
        keep_animating(&mut runtime);

        runtime.frame_at(start).unwrap();
        runtime.frame_at(start + Duration::from_secs(2)).unwrap();

        assert_eq!(
            runtime.frame_time().delta(),
            FrameClock::DEFAULT_MAX_DELTA,
            "a two second stall must not fast-forward every animation past its end"
        );
    }

    mod platform_traffic {
        use super::*;

        use xui_interface::events::{EventSource as InputSource, Modifiers, NamedKey};
        use xui_interface::{
            ClipboardContent, ClipboardTarget, PlatformRequest, PointerKind, RawKeyboard,
            RawPointerLeave, RawPointerMove, XuiPointerId, commands,
        };

        thread_local! {
            static COMMANDS: RefCell<Vec<(CommandId, bool, InputSource)>> =
                const { RefCell::new(Vec::new()) };
            static LEAVES: Cell<usize> = const { Cell::new(0) };
        }

        fn record(event: &xui_interface::CommandEvent) {
            COMMANDS.with(|log| {
                log.borrow_mut()
                    .push((event.command, event.shortcut.is_none(), event.meta.source));
            });
        }

        fn commands_seen() -> Vec<(CommandId, bool, InputSource)> {
            COMMANDS.with(|log| log.borrow_mut().drain(..).collect())
        }

        /// A handler on the outer node, and a focusable inner node with none.
        fn bubbling_root() -> StaticTree {
            container()
                .with::<container::style>(
                    StyleOf::<Container>::new()
                        .with::<container::width>(100.0)
                        .with::<container::height>(100.0),
                )
                .with_on::<container::on_command, _>(|event, _| {
                    record(event);
                    xui_interface::events::EventResult::Consumed
                })
                .into_tree(vec![
                    container()
                        .with::<container::width>(50.0)
                        .with::<container::height>(50.0)
                        .with::<container::tab_index>(0)
                        .into_tree(Vec::new()),
                ])
        }

        fn tab() -> RuntimeEvent {
            RuntimeEvent::Input(RawEvent::Keyboard(RawKeyboard {
                physical_key: xui_interface::PhysicalKey::Unidentified,
                named_key: Some(NamedKey::Tab),
                state: xui_interface::KeyState::Down,
                text: None,
                modifiers: Modifiers::default(),
                timestamp: Instant::now(),
                is_repeat: false,
            }))
        }

        fn command(command: CommandId) -> RuntimeEvent {
            RuntimeEvent::Command {
                command,
                timestamp: Instant::now(),
            }
        }

        #[test]
        fn a_platform_command_bubbles_from_the_focused_node_and_has_no_shortcut() {
            commands_seen();
            let mut runtime = runtime_with(|app| {
                app.mount_static(bubbling_root());
            });
            runtime.frame().unwrap();
            runtime.handle_event(tab());
            assert!(runtime.app().ui_runtime().focused_node().is_some());

            let results = runtime.handle_event(command(commands::COPY));

            assert_eq!(results, vec![xui_interface::events::EventResult::Consumed]);
            assert_eq!(
                commands_seen(),
                vec![(commands::COPY, true, InputSource::Platform)],
                "the ancestor's handler ran, and the event says no key raised it"
            );
        }

        #[test]
        fn a_platform_command_with_nothing_focused_goes_to_the_command_root() {
            commands_seen();
            let mut runtime = runtime_with(|app| {
                app.mount_static(bubbling_root());
            });
            runtime.frame().unwrap();
            assert!(runtime.app().ui_runtime().focused_node().is_none());

            let results = runtime.handle_event(command(commands::SELECT_ALL));

            assert_eq!(results, vec![xui_interface::events::EventResult::Consumed]);
            assert_eq!(commands_seen().len(), 1);
        }

        #[test]
        fn a_platform_command_nobody_handles_is_ignored() {
            commands_seen();
            let mut runtime = runtime();
            runtime.frame().unwrap();

            let results = runtime.handle_event(command(CommandId("nobody.listens")));

            assert_eq!(results, vec![xui_interface::events::EventResult::Ignored]);
        }

        #[test]
        fn a_reply_runs_the_callback_that_asked_and_an_unknown_one_is_dropped() {
            let mut runtime = runtime();
            let got = std::rc::Rc::new(RefCell::new(None));
            let handle = runtime.app().platform().clone();
            let id = handle.request(PlatformRequest::ReadClipboard(ClipboardTarget::General), {
                let got = std::rc::Rc::clone(&got);
                move |reply| *got.borrow_mut() = Some(reply)
            });
            assert_eq!(
                runtime.take_platform_commands(),
                vec![xui_interface::PlatformCommand::Request(
                    id,
                    PlatformRequest::ReadClipboard(ClipboardTarget::General)
                )]
            );
            assert!(runtime.take_platform_commands().is_empty(), "drained once");

            let reply = PlatformReply::Clipboard(Some(ClipboardContent::Text("pasted".into())));
            runtime.handle_event(RuntimeEvent::Reply(id, reply.clone()));
            assert_eq!(got.borrow().clone(), Some(reply));

            // Answered already: nothing is waiting, and nothing panics.
            runtime.handle_event(RuntimeEvent::Reply(id, PlatformReply::Unsupported));
        }

        #[test]
        fn title_and_menu_bar_are_published_with_the_next_update() {
            let mut runtime = runtime();
            assert_eq!(runtime.platform_output().title, None);

            let handle = runtime.app().platform().clone();
            handle.set_title("Report");
            handle.set_menu_bar(Some(xui_interface::MenuBar::default()));
            runtime.frame().unwrap();

            let output = runtime.platform_output();
            assert_eq!(output.title.as_deref(), Some("Report"));
            assert_eq!(
                output.menu_bar.as_deref(),
                Some(&xui_interface::MenuBar::default())
            );
        }

        #[test]
        fn what_the_host_reports_is_readable_by_the_application() {
            let mut runtime = runtime();
            let handle = runtime.app().platform().clone();
            assert_eq!(handle.capabilities(), xui_interface::HostCapabilities::NONE);

            let capabilities = xui_interface::HostCapabilities::CLIPBOARD
                | xui_interface::HostCapabilities::FULLSCREEN;
            let appearance = xui_interface::Appearance {
                color_scheme: xui_interface::ColorScheme::Dark,
                reduce_motion: true,
                ..xui_interface::Appearance::default()
            };
            let state = xui_interface::WindowState {
                fullscreen: true,
                maximized: false,
            };
            runtime.handle_event(RuntimeEvent::Capabilities(capabilities));
            runtime.handle_event(RuntimeEvent::Appearance(appearance));
            runtime.handle_event(RuntimeEvent::WindowState(state));

            assert_eq!(handle.capabilities(), capabilities);
            assert_eq!(handle.appearance(), appearance);
            assert_eq!(handle.window_state(), state);
        }

        #[test]
        fn what_the_host_reports_is_written_under_the_system_keys() {
            use crate::system::{viewport, window};
            let mut runtime = runtime();
            assert!(runtime.app().system::<window::Focused>());
            assert!(runtime.app().system::<window::Visible>());
            assert!(!runtime.app().system::<window::Fullscreen>());

            runtime.handle_event(RuntimeEvent::WindowState(xui_interface::WindowState {
                fullscreen: true,
                maximized: true,
            }));
            runtime.handle_event(RuntimeEvent::Resize(Size::new(1024.0, 768.0)));
            runtime.handle_event(RuntimeEvent::Input(RawEvent::WindowBlur(
                xui_interface::events::RawWindowEvent {
                    timestamp: Instant::now(),
                    modifiers: Default::default(),
                },
            )));
            runtime.set_window_minimized(true);
            runtime.set_window_visible(false);
            let main = runtime.app().main_window();
            runtime.app_mut().set_scale_factor(main, 2.0);

            let app = runtime.app();
            assert!(app.system::<window::Fullscreen>());
            assert!(app.system::<window::Maximized>());
            assert!(app.system::<window::Minimized>());
            assert!(!app.system::<window::Focused>());
            assert!(!app.system::<window::Visible>());
            assert_eq!(
                app.system::<viewport::LogicalSize>(),
                Size::new(1024.0, 768.0)
            );
            assert_eq!(app.system::<viewport::ScaleFactor>(), 2.0);
        }

        fn leaving_root() -> StaticTree {
            container()
                .with::<container::style>(
                    StyleOf::<Container>::new()
                        .with::<container::width>(100.0)
                        .with::<container::height>(100.0),
                )
                .with_on::<container::on_pointer_leave, _>(|_, _| {
                    LEAVES.with(|leaves| leaves.set(leaves.get() + 1))
                })
                .into_tree(Vec::new())
        }

        fn pointer_at(x: f32, y: f32) -> RuntimeEvent {
            RuntimeEvent::Input(RawEvent::PointerMove(RawPointerMove {
                position: xui_interface::Point::new(x, y),
                pointer_id: XuiPointerId::new(0),
                device_id: None,
                kind: PointerKind::Mouse,
                button: None,
                buttons: xui_interface::PointerButtons::default(),
                modifiers: Modifiers::default(),
                timestamp: Instant::now(),
            }))
        }

        fn pointer_leaves() -> RuntimeEvent {
            RuntimeEvent::Input(RawEvent::PointerLeave(RawPointerLeave {
                pointer_id: XuiPointerId::new(0),
                device_id: None,
                kind: PointerKind::Mouse,
                position: None,
                modifiers: Modifiers::default(),
                timestamp: Instant::now(),
            }))
        }

        #[test]
        fn leaving_the_window_clears_hover_once() {
            LEAVES.with(|leaves| leaves.set(0));
            let mut runtime = runtime_with(|app| {
                app.mount_static(leaving_root());
            });
            runtime.frame().unwrap();

            runtime.handle_event(pointer_at(10.0, 10.0));
            assert_eq!(LEAVES.with(Cell::get), 0, "still hovering");

            runtime.handle_event(pointer_leaves());
            assert_eq!(LEAVES.with(Cell::get), 1, "hover ended");

            runtime.handle_event(pointer_leaves());
            assert_eq!(LEAVES.with(Cell::get), 1, "there was nothing left to end");
        }
    }

    /// The caret blinks on deadlines rather than on frames: a focused field
    /// asks for a wake per half-period, the frame at that instant delivers it,
    /// and nothing else asks for a frame in between.
    mod caret_blink {
        use super::*;
        use crate::widgets::Widgets;
        use xui_interface::events::{
            KeyState, Modifiers, NamedKey, PhysicalKey, PointerButton, PointerButtons, PointerKind,
            RawKeyboard, RawPointerButton, XuiPointerId,
        };
        use xui_interface::{HostCapabilities, KeyText, NodeId, Point, Size as XSize};

        const HALF: Duration = Duration::from_millis(500);

        /// Two fields side by side, so focus has somewhere to move.
        fn fields() -> StaticTree {
            container()
                .with::<container::width>(400.0)
                .with::<container::height>(300.0)
                .into_tree(vec![
                    text_input()
                        .with::<text_input::style>(
                            StyleOf::<TextInput>::new()
                                .with::<text_input::size>(XSize::fix(120.0, 30.0)),
                        )
                        .into_tree(Vec::new()),
                    text_input()
                        .with::<text_input::style>(
                            StyleOf::<TextInput>::new()
                                .with::<text_input::size>(XSize::fix(120.0, 30.0)),
                        )
                        .into_tree(Vec::new()),
                ])
        }

        fn started(
            capabilities: HostCapabilities,
            t0: Instant,
        ) -> GuiRuntime<MockRenderBackend, ZeroTextBackend> {
            let mut runtime = runtime_with(|app| {
                app.mount_static(fields());
            });
            runtime.handle_event(RuntimeEvent::Capabilities(capabilities));
            runtime.frame_at(t0).unwrap();
            runtime
        }

        fn press(at: Instant, down: bool) -> RuntimeEvent {
            let raw = RawPointerButton {
                position: Point::new(10.0, 10.0),
                pointer_id: XuiPointerId::new(0),
                device_id: None,
                kind: PointerKind::Mouse,
                button: PointerButton::Primary,
                buttons: PointerButtons::default(),
                modifiers: Modifiers::default(),
                timestamp: at,
            };
            RuntimeEvent::Input(if down {
                RawEvent::PointerDown(raw)
            } else {
                RawEvent::PointerUp(raw)
            })
        }

        /// Clicks into the first field at `at`, and returns it.
        fn click_first(
            runtime: &mut GuiRuntime<MockRenderBackend, ZeroTextBackend>,
            at: Instant,
        ) -> NodeId {
            runtime.handle_event(press(at, true));
            runtime.handle_event(press(at, false));
            runtime
                .app()
                .ui_runtime()
                .focused_node()
                .expect("clicking a field focuses it")
        }

        fn key(at: Instant, named: Option<NamedKey>, text: Option<&str>) -> RuntimeEvent {
            RuntimeEvent::Input(RawEvent::Keyboard(RawKeyboard {
                physical_key: PhysicalKey::Unidentified,
                named_key: named,
                state: KeyState::Down,
                text: text.and_then(KeyText::try_new),
                modifiers: Modifiers::default(),
                timestamp: at,
                is_repeat: false,
            }))
        }

        fn caret_shown(
            runtime: &GuiRuntime<MockRenderBackend, ZeroTextBackend>,
            node: NodeId,
        ) -> bool {
            runtime
                .app()
                .ui_runtime()
                .node_view(node)
                .widget
                .with_widgets(|widget| match widget {
                    Widgets::TextInput(input) => input.state.caret_shown(),
                    _ => panic!("not a text input"),
                })
        }

        #[test]
        fn a_focused_field_blinks_on_its_deadlines_and_nothing_in_between() {
            let t0 = Instant::now();
            let mut runtime = started(HostCapabilities::TIMED_REDRAW, t0);
            let field = click_first(&mut runtime, t0);
            runtime.frame_at(t0).unwrap();
            assert!(caret_shown(&runtime, field));
            assert!(!runtime.app().is_dirty(), "an idle field owes no frame now");
            assert_eq!(runtime.next_wake(), Some(t0 + HALF));

            let early = runtime
                .frame_at(t0 + HALF - Duration::from_millis(1))
                .unwrap();
            assert!(
                !early.rendered,
                "a frame before the deadline changes nothing"
            );
            assert!(caret_shown(&runtime, field));

            let off = runtime.frame_at(t0 + HALF).unwrap();
            assert!(
                off.rendered,
                "the wake is painted in the frame that delivered it"
            );
            assert!(!caret_shown(&runtime, field));
            assert_eq!(runtime.next_wake(), Some(t0 + HALF * 2));

            // Late by 30ms: the next deadline still keeps to the original beat.
            runtime
                .frame_at(t0 + HALF * 2 + Duration::from_millis(30))
                .unwrap();
            assert!(caret_shown(&runtime, field));
            assert_eq!(runtime.next_wake(), Some(t0 + HALF * 3));
            assert!(!runtime.app().is_dirty());
        }

        #[test]
        fn typing_shows_the_caret_and_starts_the_blink_over() {
            let t0 = Instant::now();
            let mut runtime = started(HostCapabilities::TIMED_REDRAW, t0);
            let field = click_first(&mut runtime, t0);
            runtime.frame_at(t0 + HALF).unwrap();
            assert!(!caret_shown(&runtime, field));

            let typed = t0 + HALF + Duration::from_millis(120);
            runtime.handle_event(key(typed, None, Some("a")));
            assert!(caret_shown(&runtime, field));
            assert_eq!(runtime.next_wake(), Some(typed + HALF));
        }

        #[test]
        fn leaving_the_field_cancels_its_wake() {
            let t0 = Instant::now();
            let mut runtime = started(HostCapabilities::TIMED_REDRAW, t0);
            let first = click_first(&mut runtime, t0);
            let moved = t0 + Duration::from_millis(100);
            runtime.handle_event(key(moved, Some(NamedKey::Tab), None));
            let second = runtime.app().ui_runtime().focused_node().unwrap();
            assert_ne!(first, second);

            assert_eq!(runtime.app().ui_runtime().wake_of(first), None);
            assert_eq!(runtime.next_wake(), Some(moved + HALF));
        }

        #[test]
        fn a_host_that_cannot_time_a_frame_gets_a_steady_caret() {
            let t0 = Instant::now();
            let mut runtime = started(HostCapabilities::NONE, t0);
            let field = click_first(&mut runtime, t0);
            assert_eq!(runtime.next_wake(), None);

            runtime.frame_at(t0 + HALF * 3).unwrap();
            assert!(
                caret_shown(&runtime, field),
                "the caret only blinks on time"
            );
        }

        #[test]
        fn an_unseen_window_owes_no_wake_and_resumes_from_now() {
            let t0 = Instant::now();
            let mut runtime = started(HostCapabilities::TIMED_REDRAW, t0);
            let field = click_first(&mut runtime, t0);

            runtime.set_window_visible(false);
            assert_eq!(runtime.next_wake(), None);
            runtime.frame_at(t0 + HALF * 4).unwrap();
            assert!(
                caret_shown(&runtime, field),
                "nothing is delivered off screen"
            );

            runtime.set_window_visible(true);
            assert_eq!(runtime.next_wake(), Some(t0 + HALF), "the wake was kept");
            let back = t0 + HALF * 7 + Duration::from_millis(10);
            runtime.frame_at(back).unwrap();
            assert!(!caret_shown(&runtime, field));
            assert_eq!(
                runtime.next_wake(),
                Some(back + HALF),
                "one blink, then the beat starts over, rather than a burst to catch up"
            );
        }
    }

    mod external_drop {
        use super::*;
        use std::path::PathBuf;
        use xui_interface::{
            Color, DragPayload, DropAccepts, DropEffect, DropEvent, Point, Rect, WidgetState,
        };

        thread_local! {
            static SEEN: RefCell<Vec<(&'static str, &'static str, Vec<PathBuf>)>> =
                const { RefCell::new(Vec::new()) };
        }

        fn record(zone: &'static str, kind: &'static str, event: &DropEvent) {
            SEEN.with(|seen| {
                seen.borrow_mut()
                    .push((zone, kind, event.payload.files.clone()))
            });
        }

        fn seen() -> Vec<(&'static str, &'static str)> {
            SEEN.with(|seen| seen.borrow().iter().map(|(z, k, _)| (*z, *k)).collect())
        }

        fn zone(name: &'static str, accepts: DropAccepts, children: Vec<StaticTree>) -> StaticTree {
            container()
                .with::<container::width>(100.0)
                .with::<container::height>(100.0)
                .with::<container::drop_accepts>(accepts)
                .with_on::<container::on_drop_enter, _>(move |event, _| {
                    record(name, "enter", event)
                })
                .with_on::<container::on_drop_over, _>(move |event, _| record(name, "over", event))
                .with_on::<container::on_drop_leave, _>(move |event, _| {
                    record(name, "leave", event)
                })
                .with_on::<container::on_drop, _>(move |event, _| record(name, "drop", event))
                .into_tree(children)
        }

        /// Files at y 0..100, text at y 100..200, nothing below.
        fn root() -> StaticTree {
            container()
                .with::<container::width>(400.0)
                .with::<container::height>(300.0)
                .into_tree(vec![
                    zone("files", DropAccepts::FILES, Vec::new()),
                    zone("text", DropAccepts::TEXT, Vec::new()),
                ])
        }

        fn drop_runtime() -> GuiRuntime<MockRenderBackend, ZeroTextBackend> {
            SEEN.with(|seen| seen.borrow_mut().clear());
            let mut runtime = runtime_with(|app| {
                app.mount_static(root());
            });
            runtime.frame().unwrap();
            runtime
        }

        fn files() -> DragPayload {
            DragPayload {
                files: vec![PathBuf::from("/tmp/a.png")],
                text: None,
            }
        }

        fn drag(event: xui_interface::DragEvent) -> RuntimeEvent {
            RuntimeEvent::Drag(event)
        }

        fn state_at(
            runtime: &GuiRuntime<MockRenderBackend, ZeroTextBackend>,
            y: f32,
        ) -> WidgetState {
            let arena = runtime.app().ui_runtime();
            let id = arena.hit_test(Point::new(10.0, y)).unwrap();
            arena.node(id).unwrap().state
        }

        #[test]
        fn declared_targets_are_published_in_paint_order() {
            let runtime = drop_runtime();
            let targets = &runtime.platform_output().surface.drop_targets;
            assert_eq!(targets.len(), 2);
            assert_eq!(targets[0].rect, Rect::new(0.0, 0.0, 100.0, 100.0));
            assert_eq!(targets[0].accepts, DropAccepts::FILES);
            assert_eq!(targets[0].effect, DropEffect::Copy);
            assert_eq!(targets[1].rect, Rect::new(0.0, 100.0, 100.0, 100.0));
            let surface = &runtime.platform_output().surface;
            assert_eq!(
                surface.drop_effect_at(Point::new(10.0, 10.0), DropAccepts::FILES),
                DropEffect::Copy
            );
            assert_eq!(
                surface.drop_effect_at(Point::new(10.0, 110.0), DropAccepts::FILES),
                DropEffect::None
            );
        }

        #[test]
        fn a_drag_is_offered_only_to_a_target_that_takes_it() {
            let mut runtime = drop_runtime();
            use xui_interface::DragEvent::*;
            runtime.handle_event(drag(Enter {
                payload: files(),
                position: Point::new(10.0, 10.0),
            }));
            assert!(state_at(&runtime, 10.0).contains(WidgetState::DROP_OVER));
            runtime.handle_event(drag(Over {
                position: Point::new(20.0, 20.0),
            }));
            // Onto the text zone, which does not take files, then off both.
            runtime.handle_event(drag(Over {
                position: Point::new(20.0, 120.0),
            }));
            assert!(!state_at(&runtime, 10.0).contains(WidgetState::DROP_OVER));
            assert!(!state_at(&runtime, 120.0).contains(WidgetState::DROP_OVER));
            runtime.handle_event(drag(Over {
                position: Point::new(20.0, 20.0),
            }));
            runtime.handle_event(drag(Leave));
            assert_eq!(
                seen(),
                vec![
                    ("files", "enter"),
                    ("files", "over"),
                    ("files", "leave"),
                    ("files", "enter"),
                    ("files", "leave"),
                ]
            );
            assert!(!state_at(&runtime, 10.0).contains(WidgetState::DROP_OVER));
        }

        #[test]
        fn a_drop_reaches_the_target_under_it_with_its_payload() {
            let mut runtime = drop_runtime();
            use xui_interface::DragEvent::*;
            runtime.handle_event(drag(Enter {
                payload: files(),
                position: Point::new(10.0, 10.0),
            }));
            runtime.handle_event(drag(Drop {
                payload: files(),
                position: Point::new(30.0, 40.0),
            }));
            assert_eq!(
                seen(),
                vec![("files", "enter"), ("files", "over"), ("files", "drop")]
            );
            let files = SEEN.with(|seen| seen.borrow().last().unwrap().2.clone());
            assert_eq!(files, vec![PathBuf::from("/tmp/a.png")]);
            assert!(!state_at(&runtime, 10.0).contains(WidgetState::DROP_OVER));

            // The drag is over: a stray move afterwards reaches no one.
            runtime.handle_event(drag(Over {
                position: Point::new(10.0, 10.0),
            }));
            assert_eq!(seen().len(), 3);
        }

        #[test]
        fn a_drop_outside_every_target_is_ignored() {
            let mut runtime = drop_runtime();
            use xui_interface::DragEvent::*;
            runtime.handle_event(drag(Enter {
                payload: files(),
                position: Point::new(10.0, 250.0),
            }));
            let results = runtime.handle_event(drag(Drop {
                payload: files(),
                position: Point::new(10.0, 250.0),
            }));
            assert!(seen().is_empty());
            assert_eq!(results, vec![EventResult::Ignored]);
        }

        #[test]
        fn the_innermost_target_decides_and_does_not_pass_the_drag_on() {
            SEEN.with(|seen| seen.borrow_mut().clear());
            let mut runtime = runtime_with(|app| {
                app.mount_static(zone(
                    "outer",
                    DropAccepts::ALL,
                    vec![
                        container()
                            .with::<container::width>(50.0)
                            .with::<container::height>(50.0)
                            .with::<container::drop_accepts>(DropAccepts::TEXT)
                            .into_tree(Vec::new()),
                    ],
                ));
            });
            runtime.frame().unwrap();
            let surface = runtime.platform_output().surface.clone();
            assert_eq!(surface.drop_targets.len(), 2, "the inner one paints last");
            assert_eq!(
                surface.drop_effect_at(Point::new(10.0, 10.0), DropAccepts::FILES),
                DropEffect::None
            );
            assert_eq!(
                surface.drop_effect_at(Point::new(10.0, 80.0), DropAccepts::FILES),
                DropEffect::Copy
            );

            use xui_interface::DragEvent::*;
            runtime.handle_event(drag(Enter {
                payload: files(),
                position: Point::new(10.0, 10.0),
            }));
            runtime.handle_event(drag(Over {
                position: Point::new(10.0, 80.0),
            }));
            assert_eq!(seen(), vec![("outer", "enter")]);
        }

        #[test]
        fn a_target_is_published_clipped_to_its_ancestors() {
            let mut runtime = runtime_with(|app| {
                app.mount_static(
                    container()
                        .with::<container::style>(
                            StyleOf::<Container>::new()
                                .with::<container::width>(100.0)
                                .with::<container::height>(40.0)
                                .with::<container::clip>(true),
                        )
                        .into_tree(vec![zone("files", DropAccepts::FILES, Vec::new())]),
                );
            });
            runtime.frame().unwrap();
            let targets = &runtime.platform_output().surface.drop_targets;
            assert_eq!(targets.len(), 1);
            assert_eq!(targets[0].rect, Rect::new(0.0, 0.0, 100.0, 40.0));
        }

        #[test]
        fn a_drop_over_rule_styles_the_target_while_a_drag_is_over_it() {
            let mut runtime = runtime_with(|app| {
                app.mount_static(
                    container()
                        .with::<container::style>(xui_macros::style!(container {
                            width: 100.0,
                            height: 100.0,
                            background: if drop_over {
                                Color::WHITE
                            } else {
                                Color::BLACK
                            },
                        }))
                        .with::<container::drop_accepts>(DropAccepts::FILES)
                        .into_tree(Vec::new()),
                );
            });
            runtime.frame().unwrap();
            let background = |runtime: &GuiRuntime<MockRenderBackend, ZeroTextBackend>| {
                let arena = runtime.app().ui_runtime();
                let id = arena.hit_test(Point::new(10.0, 10.0)).unwrap();
                arena.node(id).unwrap().effective_style.paint.background
            };
            assert_eq!(background(&runtime), Color::BLACK.into());

            runtime.handle_event(drag(xui_interface::DragEvent::Enter {
                payload: files(),
                position: Point::new(10.0, 10.0),
            }));
            runtime.frame().unwrap();
            assert_eq!(background(&runtime), Color::WHITE.into());

            runtime.handle_event(drag(xui_interface::DragEvent::Leave));
            runtime.frame().unwrap();
            assert_eq!(background(&runtime), Color::BLACK.into());
        }
    }
}
