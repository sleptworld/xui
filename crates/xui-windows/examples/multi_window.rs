//! An end-to-end check of windows beyond the main one, against real Win32 and
//! the real Vello backend.
//!
//! ```sh
//! cargo run -p xui-windows --example multi_window
//! ```
//!
//! The app mounts a `window(..) { .. }` block with its root, so a second window
//! opens at launch, one that draws its own title bar. The check drives both with
//! messages sent to them: each gets its own input, and the second closes
//! through its block, opens again and closes with the run. One line per check;
//! non-zero if any failed. Needs no input and no screen.

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    check::main()
}

#[cfg(windows)]
mod check {
    use std::process::ExitCode;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::time::Duration;

    use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::ClientToScreen;
    use windows::Win32::UI::HiDpi::{GetDpiForWindow, SetThreadDpiAwarenessContext};
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowW, GetClientRect, HTCAPTION, HTCLIENT, IsIconic, IsWindow, IsWindowVisible,
        PostMessageW, SC_KEYMENU, SW_MINIMIZE, SW_RESTORE, SendMessageW, ShowWindow, WM_CANCELMODE,
        WM_CLOSE, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCHITTEST, WM_SYSCOMMAND,
    };
    use windows::core::{HSTRING, w};
    use xui_core::prelude::*;
    use xui_core::ticker::{Tick, Ticker};
    use xui_interface::Size;
    use xui_macros::component;
    use xui_windows::{
        WinRunnerOptions, WindowOptions, WindowSize, WindowsTitleBar, WindowsWindowOptions,
    };

    /// What the application saw, in the order it did.
    static SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());

    fn saw(what: impl Into<String>) {
        SEEN.lock().unwrap().push(what.into());
    }

    fn seen() -> Vec<String> {
        std::mem::take(&mut *SEEN.lock().unwrap())
    }

    fn name(second: bool) -> &'static str {
        if second { "second" } else { "main" }
    }

    /// Whether both windows animate, as of the next pointer move over the main
    /// one, and the frames each was given while they did.
    static SPIN: AtomicBool = AtomicBool::new(false);
    static FRAMES: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];

    #[component]
    fn spinner(second: &bool) {
        let width: f32 = state!(0.0);
        let _ticker: Ticker = ticker!(|cx, _frame| {
            FRAMES[usize::from(*second)].fetch_add(1, Ordering::Relaxed);
            width.update(cx, |width| *width = (*width + 1.0) % 100.0);
            Tick::Continue
        });
        view! { container(width: *width, height: 10.0, background: Color::BLACK) }
    }

    fn frames(of: Duration) -> [u32; 2] {
        for count in &FRAMES {
            count.store(0, Ordering::Relaxed);
        }
        std::thread::sleep(of);
        [0, 1].map(|window: usize| FRAMES[window].load(Ordering::Relaxed))
    }

    /// Mounted in either window, and telling what that window's keys read.
    #[component]
    fn watch(second: &bool) {
        let buttons: bool = context!(xui_core::system::window::AppCaptionButtons);
        let visible: bool = context!(xui_core::system::window::Visible);
        effect!(|_cx| saw(format!("{} draws buttons {}", name(*second), *buttons)));
        effect!(|_cx| saw(format!("{} visible {}", name(*second), *visible)));
        view! { text("") }
    }

    #[component]
    fn two_windows() {
        let open: bool = state!(true);
        let clicks: i32 = state!(0);
        let spin: bool = state!(false);
        effect!(|_cx| saw(format!("clicks {}", *clicks)));
        view! {
            container(
                width: 400.0,
                height: 300.0,
                on_pointer_move: |cx, _event| spin.set(cx, SPIN.load(Ordering::Relaxed)),
                on_press_start: |cx| {
                    saw("main pressed");
                    open.set(cx, true);
                },
            ) {
                watch(second: false)
                if *spin {
                    spinner(second: false)
                }
                if *open {
                    window(
                        title: "xui second",
                        size: (320.0, 200.0),
                        windows: WindowsWindowOptions {
                            title_bar: WindowsTitleBar::Custom,
                            ..WindowsWindowOptions::default()
                        },
                        on_close_requested: |cx| open.set(cx, false),
                    ) {
                        container(
                            width: 320.0,
                            height: 200.0,
                            on_press_start: |cx| {
                                saw("second pressed");
                                clicks.set(cx, 1);
                            },
                        ) {
                            container(
                                width: 320.0,
                                height: 30.0,
                                window_region: WindowRegion::Caption,
                            )
                            watch(second: true)
                            if *spin {
                                spinner(second: true)
                            }
                        }
                    }
                }
            }
        }
    }

    fn root(app: &mut App) {
        app.mount::<TwoWindows>(TwoWindowsProps {});
    }

    /// The window on screen titled `title`, if there is one.
    fn visible(title: &str) -> Option<HWND> {
        // SAFETY: the strings outlive the calls.
        unsafe {
            let hwnd = FindWindowW(w!("XuiWindow"), &HSTRING::from(title)).ok()?;
            IsWindowVisible(hwnd).as_bool().then_some(hwnd)
        }
    }

    fn settle() {
        std::thread::sleep(Duration::from_millis(400));
    }

    fn at(x: i32, y: i32) -> LPARAM {
        LPARAM(((y as u16 as isize) << 16) | x as u16 as isize)
    }

    fn send(hwnd: HWND, msg: u32, wparam: usize, lparam: LPARAM) -> isize {
        // SAFETY: a message with no pointers in it.
        unsafe { SendMessageW(hwnd, msg, Some(WPARAM(wparam)), Some(lparam)).0 }
    }

    fn click(hwnd: HWND) {
        send(hwnd, WM_MOUSEMOVE, 0, at(100, 100));
        send(hwnd, WM_LBUTTONDOWN, 1, at(100, 100));
        send(hwnd, WM_LBUTTONUP, 0, at(100, 100));
        settle();
    }

    fn post_close(hwnd: HWND) {
        // SAFETY: as above.
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        settle();
    }

    fn hit(hwnd: HWND, x: i32, y: i32) -> u32 {
        let mut point = POINT { x, y };
        // SAFETY: `point` is a valid in-out parameter.
        unsafe {
            let _ = ClientToScreen(hwnd, &mut point);
        }
        send(hwnd, WM_NCHITTEST, 0, at(point.x, point.y)) as u32
    }

    fn drive(check: &mut impl FnMut(&str, bool, String)) -> Option<()> {
        let main = visible("xui main");
        let second = visible("xui second");
        check(
            "the main window is on screen",
            main.is_some(),
            String::new(),
        );
        check(
            "a window block mounted with the root opened a second window",
            second.is_some(),
            String::new(),
        );
        let (main, second) = (main?, second?);

        let mut rect = RECT::default();
        // SAFETY: `rect` is a valid out-parameter.
        let scale = unsafe {
            let _ = GetClientRect(second, &mut rect);
            GetDpiForWindow(second) as i32
        };
        check(
            "the second window has the size its block asked for",
            (rect.right, rect.bottom) == (320 * scale / 96, 200 * scale / 96),
            format!("{rect:?}"),
        );
        let first = seen();
        let last = |prefix: &str| first.iter().rfind(|seen| seen.starts_with(prefix)).cloned();
        for (name, want) in [
            ("main visible", "main visible true"),
            ("second visible", "second visible true"),
            ("main draws", "main draws buttons false"),
            ("second draws", "second draws buttons true"),
        ] {
            check(
                want,
                last(name).as_deref() == Some(want),
                format!("{first:?}"),
            );
        }
        let hits = (
            hit(second, 100, 15),
            hit(second, 100, 100),
            hit(main, 100, 15),
        );
        check(
            "hit tests are answered from the window's own regions",
            hits == (HTCAPTION, HTCLIENT, HTCLIENT),
            format!("{hits:?}"),
        );

        click(second);
        let got = seen();
        check(
            "the second window's input is its own, and its state shared",
            got.iter().any(|seen| seen == "second pressed")
                && got.iter().any(|seen| seen == "clicks 1")
                && !got.iter().any(|seen| seen == "main pressed"),
            format!("{got:?}"),
        );
        click(main);
        let got = seen();
        check(
            "the main window's input is its own",
            got == ["main pressed"],
            format!("{got:?}"),
        );

        // Windows would paint the one alone for as long as it animates.
        SPIN.store(true, Ordering::Relaxed);
        send(main, WM_MOUSEMOVE, 0, at(120, 120));
        settle();
        let [a, b] = frames(Duration::from_secs(2));
        check(
            "two windows that animate are both drawn",
            a.min(b) >= 10 && a.abs_diff(b) <= 2,
            format!("{a} and {b} frames"),
        );
        check(
            "and no faster than a display shows",
            a.max(b) <= 2 * 250,
            format!("{a} and {b} frames"),
        );
        // A drag of the window's edge runs a loop of Windows' own.
        // SAFETY: a message with no pointers in it.
        unsafe {
            let _ = PostMessageW(
                Some(main),
                WM_SYSCOMMAND,
                WPARAM(SC_KEYMENU as usize),
                LPARAM(isize::from(b' ')),
            );
        }
        settle();
        let [a, b] = frames(Duration::from_secs(1));
        check(
            "they go on while a menu is open",
            a.min(b) >= 5,
            format!("{a} and {b} frames"),
        );
        send(main, WM_CANCELMODE, 0, LPARAM(0));
        settle();
        SPIN.store(false, Ordering::Relaxed);
        send(main, WM_MOUSEMOVE, 0, at(130, 130));
        settle();
        let idle = frames(Duration::from_secs(1));
        check(
            "and stop when nothing does",
            idle == [0, 0],
            format!("{idle:?}"),
        );
        seen();

        // SAFETY: live window handles.
        unsafe {
            let _ = ShowWindow(second, SW_MINIMIZE);
            settle();
            let iconic = (IsIconic(second).as_bool(), IsIconic(main).as_bool());
            let got = seen();
            check(
                "minimizing one leaves the other",
                iconic == (true, false)
                    && got.iter().any(|seen| seen == "second visible false")
                    && !got.iter().any(|seen| seen.starts_with("main visible")),
                format!("{iconic:?} {got:?}"),
            );
            let _ = ShowWindow(second, SW_RESTORE);
            settle();
        }

        post_close(second);
        check(
            "the close button closed the second window through its block",
            // SAFETY: a handle may be stale here.
            visible("xui second").is_none() && !unsafe { IsWindow(Some(second)) }.as_bool(),
            String::new(),
        );
        check(
            "the main window stays when the second closes",
            visible("xui main").is_some(),
            String::new(),
        );

        seen();
        for round in 0..3 {
            click(main);
            let again = visible("xui second");
            check(
                "the second window opens again",
                again.is_some(),
                format!("round {round}"),
            );
            let again = again?;
            click(again);
            let got = seen();
            check(
                "and takes input",
                got.iter().any(|seen| seen == "second pressed"),
                format!("{got:?}"),
            );
            post_close(again);
        }
        click(main);
        check(
            "it is open as the run ends",
            visible("xui second").is_some(),
            String::new(),
        );
        Some(())
    }

    pub fn main() -> ExitCode {
        let options = WinRunnerOptions {
            window: WindowOptions::default()
                .with_title("xui main")
                .with_inner_size(WindowSize::Logical(Size::new(400.0, 300.0))),
            ..WinRunnerOptions::default()
        };

        let driver = std::thread::spawn(|| {
            // In pixels, as the windows are.
            // SAFETY: no preconditions.
            unsafe {
                SetThreadDpiAwarenessContext(
                    windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
                );
            }
            // The Vello pipelines are built in this time.
            for _ in 0..60 {
                std::thread::sleep(Duration::from_millis(500));
                if visible("xui main").is_some() && visible("xui second").is_some() {
                    break;
                }
            }
            std::thread::sleep(Duration::from_secs(4));
            let (mut checks, mut failed) = (0, 0);
            drive(&mut |name, ok, detail| {
                checks += 1;
                if ok {
                    println!("ok    {name}");
                } else {
                    failed += 1;
                    println!("FAIL  {name}: {detail}");
                }
            });
            println!("{checks} checks, {failed} failed");
            if let Some(main) = visible("xui main") {
                post_close(main);
            }
            failed
        });

        if let Err(error) = xui_windows::runner(root, Some(options)).run() {
            eprintln!("the runner failed: {error}");
            return ExitCode::FAILURE;
        }
        match driver.join() {
            Ok(0) => ExitCode::SUCCESS,
            _ => ExitCode::FAILURE,
        }
    }
}
