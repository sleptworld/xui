//! Drags from other programs, as an OLE drop target.
//!
//! What a drop would do is answered from the published drop targets, after the
//! runtime has seen the event, and is limited to what the drag's source allows.

use std::cell::Cell;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;

use windows::Win32::Foundation::{E_POINTER, HGLOBAL, HWND, POINT, POINTL};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, DVASPECT_CONTENT, FORMATETC, IDataObject, STGMEDIUM,
    TYMED_HGLOBAL,
};
use windows::Win32::System::Ole::{
    CF_HDROP, CF_UNICODETEXT, CLIPBOARD_FORMAT, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK,
    DROPEFFECT_MOVE, DROPEFFECT_NONE, IDropTarget, IDropTarget_Impl, OleInitialize,
    OleUninitialize, RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Shell::{CLSID_DragDropHelper, DragQueryFileW, HDROP, IDropTargetHelper};
use windows::core::{Ref, Result, implement};
use xui_interface::{DragEvent, DragPayload, DropAccepts, DropEffect, Point};
use xui_shell::ShellEvent;

use crate::host::{drop_effect_at, send};
use crate::perform;
use crate::window::scale_of;

/// OLE on this thread, which must be the window's, from before the window is
/// registered until after it is destroyed.
pub(crate) struct Ole(());

impl Ole {
    /// `None` where the application has put the thread in COM's other mode: its
    /// windows then take no drops.
    pub(crate) fn enter() -> Option<Self> {
        // SAFETY: no preconditions.
        unsafe { OleInitialize(None) }.ok().map(|()| Self(()))
    }

    /// Undoes one [`Self::enter`], on the same thread.
    pub(crate) fn leave() {
        // SAFETY: the caller entered.
        unsafe { OleUninitialize() }
    }
}

/// Takes drops on `hwnd` from now on, until [`revoke`].
pub(crate) fn register(hwnd: HWND, _ole: &Ole) -> bool {
    // SAFETY: no preconditions. Without it only the dragged image is missing.
    let helper = unsafe { CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER) };
    let target: IDropTarget = Target {
        hwnd,
        kinds: Cell::new(None),
        helper: helper.ok(),
    }
    .into();
    // SAFETY: a live window of this thread, which OLE is initialized on.
    let registered = unsafe { RegisterDragDrop(hwnd, &target) };
    if let Err(error) = &registered {
        log::warn!("the window takes no drops: {error}");
    }
    registered.is_ok()
}

/// Lets go of what [`register`] gave OLE. While the window is being destroyed:
/// later, OLE no longer finds it.
pub(crate) fn revoke(hwnd: HWND) {
    // SAFETY: fails for a window that is not registered.
    unsafe {
        let _ = RevokeDragDrop(hwnd);
    }
}

#[implement(IDropTarget)]
struct Target {
    hwnd: HWND,
    /// What the drag over the window carries, while there is one.
    kinds: Cell<Option<DropAccepts>>,
    /// Draws the dragged image over the window, as Explorer does over its own.
    helper: Option<IDropTargetHelper>,
}

impl Target {
    fn position(&self, point: &POINTL) -> Point {
        let mut point = POINT {
            x: point.x,
            y: point.y,
        };
        // SAFETY: `point` is a valid in-out parameter.
        unsafe {
            let _ = ScreenToClient(self.hwnd, &mut point);
        }
        let scale = scale_of(self.hwnd);
        Point::new(
            (f64::from(point.x) / scale) as f32,
            (f64::from(point.y) / scale) as f32,
        )
    }

    /// What the drop target under `position` asks for, if the drag's source
    /// allows it.
    fn answer(&self, position: Point, kinds: DropAccepts, allowed: DROPEFFECT) -> DROPEFFECT {
        let effect = match drop_effect_at(self.hwnd, position, kinds) {
            DropEffect::None => DROPEFFECT_NONE,
            DropEffect::Copy => DROPEFFECT_COPY,
            DropEffect::Move => DROPEFFECT_MOVE,
            DropEffect::Link => DROPEFFECT_LINK,
        };
        DROPEFFECT(effect.0 & allowed.0)
    }

    fn send(&self, event: DragEvent) {
        send(self.hwnd, ShellEvent::Drag(event));
    }

    fn help(&self, f: impl FnOnce(&IDropTargetHelper) -> Result<()>) {
        if let Some(helper) = &self.helper {
            let _ = f(helper);
        }
    }
}

/// The effects the source allows, which the answer replaces.
fn effect<'a>(effect: *mut DROPEFFECT) -> Result<&'a mut DROPEFFECT> {
    // SAFETY: OLE passes one to each method that takes it, the method's own
    // until it returns.
    unsafe { effect.as_mut() }.ok_or_else(|| E_POINTER.into())
}

impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(
        &self,
        data: Ref<'_, IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        allowed: *mut DROPEFFECT,
    ) -> Result<()> {
        let (data, effect) = (data.ok()?, effect(allowed)?);
        let payload = payload(data);
        let (kinds, position) = (payload.kinds(), self.position(point));
        self.kinds.set(Some(kinds));
        self.send(DragEvent::Enter { payload, position });
        *effect = self.answer(position, kinds, *effect);
        let screen = POINT {
            x: point.x,
            y: point.y,
        };
        // SAFETY: the window is live, and the rest outlives the call.
        self.help(|helper| unsafe { helper.DragEnter(self.hwnd, data, &screen, *effect) });
        Ok(())
    }

    fn DragOver(
        &self,
        _keys: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        allowed: *mut DROPEFFECT,
    ) -> Result<()> {
        let effect = effect(allowed)?;
        let Some(kinds) = self.kinds.get() else {
            *effect = DROPEFFECT_NONE;
            return Ok(());
        };
        let position = self.position(point);
        self.send(DragEvent::Over { position });
        *effect = self.answer(position, kinds, *effect);
        let screen = POINT {
            x: point.x,
            y: point.y,
        };
        // SAFETY: `screen` outlives the call.
        self.help(|helper| unsafe { helper.DragOver(&screen, *effect) });
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        if self.kinds.take().is_some() {
            self.send(DragEvent::Leave);
        }
        // SAFETY: no preconditions.
        self.help(|helper| unsafe { helper.DragLeave() });
        Ok(())
    }

    fn Drop(
        &self,
        data: Ref<'_, IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        allowed: *mut DROPEFFECT,
    ) -> Result<()> {
        let (data, effect) = (data.ok()?, effect(allowed)?);
        let position = self.position(point);
        let answer = self
            .kinds
            .get()
            .map(|kinds| self.answer(position, kinds, *effect));
        *effect = answer.unwrap_or(DROPEFFECT_NONE);
        let screen = POINT {
            x: point.x,
            y: point.y,
        };
        // Before the runtime sees the drop: the image is still on the screen,
        // and what the application does about the drop may take a while.
        // SAFETY: both outlive the call.
        self.help(|helper| unsafe { helper.Drop(data, &screen, *effect) });
        if self.kinds.take().is_some() {
            // The source is told what `effect` says, and may delete what it
            // thinks was moved: the runtime must not take what was refused.
            self.send(if *effect == DROPEFFECT_NONE {
                DragEvent::Leave
            } else {
                DragEvent::Drop {
                    payload: payload(data),
                    position,
                }
            });
        }
        Ok(())
    }
}

/// What a drag carries. A drag of files reports only the files: a source may
/// offer their names as text as well, which would keep a target that takes files
/// but not text from accepting them.
fn payload(data: &IDataObject) -> DragPayload {
    let files = read(data, CF_HDROP, files).unwrap_or_default();
    let text = if files.is_empty() {
        read(data, CF_UNICODETEXT, perform::text_in).flatten()
    } else {
        None
    };
    DragPayload { files, text }
}

/// What `f` makes of the data in one format, if it has that.
fn read<R>(
    data: &IDataObject,
    format: CLIPBOARD_FORMAT,
    f: impl FnOnce(HGLOBAL) -> R,
) -> Option<R> {
    let format = FORMATETC {
        cfFormat: format.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    // SAFETY: the medium is what was asked for -- checked all the same -- and
    // released once, after its last use.
    unsafe {
        let mut medium: STGMEDIUM = data.GetData(&format).ok()?;
        let result = (medium.tymed == TYMED_HGLOBAL.0 as u32).then(|| f(medium.u.hGlobal));
        ReleaseStgMedium(&mut medium);
        result
    }
}

fn files(block: HGLOBAL) -> Vec<PathBuf> {
    let drop = HDROP(block.0);
    // SAFETY: the block is a `CF_HDROP`'s, and each buffer as long as was asked
    // for, with the NUL.
    unsafe {
        (0..DragQueryFileW(drop, u32::MAX, None))
            .map(|index| {
                let length = DragQueryFileW(drop, index, None) as usize;
                let mut path = vec![0; length + 1];
                let copied = DragQueryFileW(drop, index, Some(&mut path)) as usize;
                PathBuf::from(OsString::from_wide(&path[..copied.min(length)]))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::{Rc, Weak};
    use std::sync::{Mutex, MutexGuard, PoisonError};
    use std::time::Instant;

    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Graphics::Gdi::ClientToScreen;
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows::Win32::UI::Shell::{
        BHID_DataObject, SHCreateDataObject, SHCreateShellItemArrayFromIDLists, SHParseDisplayName,
    };
    use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, GetPropW};
    use windows::core::{HSTRING, Interface, w};
    use xui_core::prelude::*;
    use xui_core::render::MockRenderBackend;
    use xui_interface::HostCapabilities;
    use xui_macros::component;
    use xui_shell::{
        EventSink, PlatformWindow, PublishedHandle, Shell, ShellHandle, ShellOptions, ShellOutcome,
        WindowOptions, WindowSize,
    };

    use super::*;
    use crate::host::{set_published, set_sink};
    use crate::window::WinWindow;

    /// What Explorer drags: the shell's own object for `paths`, with `text` in it
    /// as well. Neither is an object that carries nothing.
    fn data(paths: &[&str], text: Option<&str>) -> IDataObject {
        // SAFETY: the lists are the shell's, freed as it says, and the block the
        // object's, once it has taken it.
        unsafe {
            let lists: Vec<*mut ITEMIDLIST> = paths
                .iter()
                .map(|path| {
                    let mut list = std::ptr::null_mut();
                    SHParseDisplayName(&HSTRING::from(*path), None, &mut list, 0, None).unwrap();
                    list
                })
                .collect();
            let items: Vec<*const ITEMIDLIST> =
                lists.iter().map(|list| list.cast_const()).collect();
            let data: IDataObject = if items.is_empty() {
                SHCreateDataObject(None, None, None).unwrap()
            } else {
                SHCreateShellItemArrayFromIDLists(&items)
                    .unwrap()
                    .BindToHandler(None, &BHID_DataObject)
                    .unwrap()
            };
            for list in lists {
                CoTaskMemFree(Some(list.cast()));
            }
            if let Some(text) = text {
                let units: Vec<u16> = text.encode_utf16().chain([0]).collect();
                let block = GlobalAlloc(GMEM_MOVEABLE, size_of_val(&units[..])).unwrap();
                GlobalLock(block)
                    .cast::<u16>()
                    .copy_from_nonoverlapping(units.as_ptr(), units.len());
                let _ = GlobalUnlock(block);
                let format = FORMATETC {
                    cfFormat: CF_UNICODETEXT.0,
                    ptd: std::ptr::null_mut(),
                    dwAspect: DVASPECT_CONTENT.0,
                    lindex: -1,
                    tymed: TYMED_HGLOBAL.0 as u32,
                };
                let mut medium = STGMEDIUM {
                    tymed: TYMED_HGLOBAL.0 as u32,
                    ..Default::default()
                };
                medium.u.hGlobal = HGLOBAL(HANDLE(block.0).0);
                data.SetData(&format, &medium, true).unwrap();
            }
            data
        }
    }

    thread_local! {
        static SEEN: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    fn saw(what: &str, event: &DropEvent) {
        let payload = &event.payload;
        SEEN.with(|seen| {
            seen.borrow_mut().push(format!(
                "{what} {:?} {:?} {:?}",
                (event.position.x, event.position.y),
                payload.files,
                payload.text
            ));
        });
    }

    fn seen() -> Vec<String> {
        SEEN.with(|seen| std::mem::take(&mut *seen.borrow_mut()))
    }

    /// Files to copy above y = 100, text to move below.
    #[component]
    fn zones() {
        view! {
            column {
                container(
                    width: 400.0,
                    height: 100.0,
                    drop_accepts: DropAccepts::FILES,
                    on_drop_enter: |_cx, event| saw("enter", event),
                    on_drop_over: |_cx, event| saw("over", event),
                    on_drop_leave: |_cx, event| saw("leave", event),
                    on_drop: |_cx, event| saw("drop", event),
                )
                container(
                    width: 400.0,
                    height: 100.0,
                    drop_accepts: DropAccepts::TEXT,
                    drop_effect: DropEffect::Move,
                    on_drop: |_cx, event| saw("text drop", event),
                )
            }
        }
    }

    type TestShell = ShellHandle<WinWindow, MockRenderBackend, xui_f::FBackend>;

    struct Sink(TestShell);

    impl EventSink for Sink {
        fn send(&self, at: Instant, event: ShellEvent) -> ShellOutcome {
            self.0.submit(at, event)
        }
    }

    /// A hidden window running [`zones`], and its drop target as OLE has it.
    struct Fixture {
        target: IDropTarget,
        window: std::sync::Arc<WinWindow>,
        _sink: Rc<dyn EventSink>,
        _one_at_a_time: MutexGuard<'static, ()>,
    }

    /// There is one drag at a time on a desktop, and the shell's helper crashes
    /// when there are several.
    static DRAG: Mutex<()> = Mutex::new(());

    fn target_of(hwnd: HWND) -> Option<IDropTarget> {
        // SAFETY: what OLE keeps in this property is the registered target, in
        // the process that registered it.
        unsafe {
            let raw = GetPropW(hwnd, w!("OleDropTargetInterface")).0;
            IDropTarget::from_raw_borrowed(&raw).cloned()
        }
    }

    fn start() -> Fixture {
        let guard = DRAG.lock().unwrap_or_else(PoisonError::into_inner);
        let options = WindowOptions::default()
            .with_visible(false)
            .with_inner_size(WindowSize::Logical(Size::new(400.0, 300.0)));
        let window = std::sync::Arc::new(WinWindow::new(&options).unwrap());
        let app = App::new(|app| {
            app.mount::<Zones>(ZonesProps {});
        });
        let (shell, _) = Shell::new(
            window.clone(),
            app,
            xui_f::FBackend::new(),
            MockRenderBackend::default(),
            ShellOptions {
                visible: false,
                ..ShellOptions::default()
            },
        );
        let published: PublishedHandle = shell.published();
        let sink: Rc<dyn EventSink> = Rc::new(Sink(ShellHandle::new(shell)));
        let weak: Weak<dyn EventSink> = Rc::downgrade(&sink);
        set_sink(window.handle(), Some(weak));
        set_published(window.handle(), published);
        seen();
        Fixture {
            _one_at_a_time: guard,
            target: target_of(window.handle()).expect("the window is registered"),
            window,
            _sink: sink,
        }
    }

    const KEYS: MODIFIERKEYS_FLAGS = MODIFIERKEYS_FLAGS(0);
    const ANY: DROPEFFECT = DROPEFFECT(7);

    impl Fixture {
        /// `(x, y)` of the window, logical, on the screen.
        fn at(&self, x: f32, y: f32) -> POINTL {
            let scale = scale_of(self.window.handle()) as f32;
            let mut point = POINT {
                x: (x * scale) as i32,
                y: (y * scale) as i32,
            };
            // SAFETY: `point` is a valid in-out parameter.
            unsafe { ClientToScreen(self.window.handle(), &mut point) }.unwrap();
            POINTL {
                x: point.x,
                y: point.y,
            }
        }

        fn enter(&self, data: &IDataObject, y: f32, allowed: DROPEFFECT) -> DROPEFFECT {
            let mut effect = allowed;
            let at = self.at(20.0, y);
            // SAFETY: `effect` outlives the call, here and below.
            unsafe { self.target.DragEnter(data, KEYS, at, &mut effect) }.unwrap();
            effect
        }

        fn over(&self, y: f32, allowed: DROPEFFECT) -> DROPEFFECT {
            let mut effect = allowed;
            let at = self.at(20.0, y);
            unsafe { self.target.DragOver(KEYS, at, &mut effect) }.unwrap();
            effect
        }

        fn drop(&self, data: &IDataObject, y: f32, allowed: DROPEFFECT) -> DROPEFFECT {
            let mut effect = allowed;
            let at = self.at(20.0, y);
            unsafe { self.target.Drop(data, KEYS, at, &mut effect) }.unwrap();
            effect
        }

        fn leave(&self) {
            unsafe { self.target.DragLeave() }.unwrap();
        }
    }

    const FILE: &str = "C:\\Windows\\explorer.exe";
    const DIR: &str = "C:\\Windows\\System32";

    #[test]
    fn files_are_offered_followed_and_dropped() {
        let fixture = start();
        assert!(
            fixture
                .window
                .capabilities()
                .contains(HostCapabilities::DRAG_DROP)
        );
        // Text too, as a source may have it: the target takes none.
        let data = data(&[FILE, DIR], Some("explorer.exe"));
        let files = "[\"C:\\\\Windows\\\\explorer.exe\", \"C:\\\\Windows\\\\System32\"] None";

        assert_eq!(fixture.enter(&data, 10.0, ANY), DROPEFFECT_COPY);
        assert_eq!(seen(), [format!("enter (20.0, 10.0) {files}")]);
        assert_eq!(fixture.over(30.0, ANY), DROPEFFECT_COPY);
        assert_eq!(seen(), [format!("over (20.0, 30.0) {files}")]);
        assert_eq!(fixture.over(150.0, ANY), DROPEFFECT_NONE, "takes text only");
        assert_eq!(seen(), [format!("leave (20.0, 150.0) {files}")]);
        assert_eq!(fixture.over(250.0, ANY), DROPEFFECT_NONE, "no target");
        assert_eq!(fixture.over(40.0, ANY), DROPEFFECT_COPY);
        assert_eq!(seen(), [format!("enter (20.0, 40.0) {files}")]);
        assert_eq!(fixture.drop(&data, 50.0, ANY), DROPEFFECT_COPY);
        assert_eq!(
            seen().last().unwrap(),
            &format!("drop (20.0, 50.0) {files}")
        );
    }

    #[test]
    fn a_drag_that_leaves_ends() {
        let fixture = start();
        let data = data(&[FILE], None);
        fixture.enter(&data, 10.0, ANY);
        seen();
        fixture.leave();
        assert!(seen()[0].starts_with("leave"));
        fixture.leave();
        assert_eq!(fixture.over(10.0, ANY), DROPEFFECT_NONE);
        assert_eq!(fixture.drop(&data, 10.0, ANY), DROPEFFECT_NONE);
        assert!(seen().is_empty(), "nothing of a drag that is over");

        assert_eq!(fixture.enter(&data, 10.0, ANY), DROPEFFECT_COPY);
        assert!(seen()[0].starts_with("enter"));
    }

    #[test]
    fn what_the_source_does_not_allow_is_not_done() {
        let fixture = start();
        let data = data(&[FILE], None);
        let moves = DROPEFFECT_MOVE | DROPEFFECT_LINK;
        assert_eq!(fixture.enter(&data, 10.0, moves), DROPEFFECT_NONE);
        // OLE would not call it; were it to, the source is told nothing was
        // done, so nothing may be.
        assert_eq!(fixture.drop(&data, 10.0, moves), DROPEFFECT_NONE);
        assert!(!seen().iter().any(|seen| seen.starts_with("drop")));
    }

    #[test]
    fn text_is_dropped_with_the_effect_of_its_target() {
        let fixture = start();
        let data = data(&[], Some("a\r\n中😀"));
        assert_eq!(fixture.enter(&data, 10.0, ANY), DROPEFFECT_NONE);
        assert_eq!(fixture.over(150.0, ANY), DROPEFFECT_MOVE);
        assert_eq!(fixture.drop(&data, 160.0, ANY), DROPEFFECT_MOVE);
        assert_eq!(seen(), ["text drop (20.0, 160.0) [] Some(\"a\\n中😀\")"]);
    }

    #[test]
    fn a_drag_of_neither_is_refused() {
        let fixture = start();
        let data = data(&[], None);
        assert!(payload(&data).kinds().is_empty());
        for y in [10.0, 150.0] {
            assert_eq!(fixture.enter(&data, y, ANY), DROPEFFECT_NONE);
            assert_eq!(fixture.drop(&data, y, ANY), DROPEFFECT_NONE);
        }
        assert!(seen().is_empty(), "{:?}", seen());
    }

    #[test]
    fn a_folder_is_a_file() {
        let _fixture = start();
        assert_eq!(payload(&data(&[DIR], None)).files, [PathBuf::from(DIR)]);
    }

    #[test]
    fn ole_lets_the_target_go_with_the_window() {
        // For the reference taken below, which outlives the window and its OLE.
        let _ole = Ole::enter().unwrap();
        for behind_its_back in [false, true] {
            let window = WinWindow::new(&WindowOptions::default().with_visible(false)).unwrap();
            let hwnd = window.handle();
            let target = target_of(hwnd).unwrap();
            if behind_its_back {
                // SAFETY: a window of this thread.
                unsafe { DestroyWindow(hwnd) }.unwrap();
            }
            std::mem::drop(window);
            // SAFETY: counts are read by taking and giving back one.
            let left = unsafe {
                let raw = target.as_raw();
                (target.vtable().base__.AddRef)(raw);
                (target.vtable().base__.Release)(raw)
            };
            assert_eq!(left, 1, "the test's own");
        }
    }
}
