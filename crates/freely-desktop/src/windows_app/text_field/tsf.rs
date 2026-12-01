//! Text Services Framework document for the GPUI question field.
//!
//! GPUI paints and edits the field. While the field owns focus, the Win32 subclass
//! gives TSF the first chance to handle keys before GPUI translates them.
mod store;

use super::{FieldKind, FieldLayout, TextField, MAX_QUESTION_BYTES};
use gpui::{point, px, AsyncWindowContext, Bounds, Context, Pixels, WeakEntity, Window};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;
use windows::core::{IUnknown, Interface, Result};
use windows::Win32::Foundation::{E_FAIL, HWND, LPARAM, LRESULT, POINT, RECT, S_OK, WPARAM};
use windows::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Input::Ime::{ImmGetIMEFileNameW, ImmGetVirtualKey};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, GetKeyboardLayout, VK_PROCESSKEY, VK_RETURN,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::TextServices::{
    CLSID_TF_InputProcessorProfiles, CLSID_TF_ThreadMgr, ITextStoreACP, ITfCompositionView,
    ITfContextOwnerCompositionServices, ITfDocumentMgr, ITfInputProcessorProfileMgr,
    ITfKeystrokeMgr, ITfThreadMgr, GUID_TFCAT_TIP_KEYBOARD, GXFPF_NEAREST,
    TF_INPUTPROCESSORPROFILE, TF_IPP_FLAG_SUBSTITUTEDBYINPUTPROCESSOR, TF_POPF_ALL,
    TF_PROFILETYPE_INPUTPROCESSOR, TS_E_INVALIDPOINT, TS_E_NOLAYOUT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    IsWindowVisible, WM_APP, WM_IME_CHAR, WM_IME_COMPOSITION, WM_IME_ENDCOMPOSITION,
    WM_IME_STARTCOMPOSITION, WM_KEYDOWN, WM_KEYUP, WM_NCDESTROY, WM_SHOWWINDOW, WM_SYSKEYDOWN,
    WM_SYSKEYUP, WM_WINDOWPOSCHANGED,
};

const SUBCLASS_ID: usize = 0x46524654;
const WM_TSF_CHANGED: u32 = WM_APP + 0x4f1;
const VIEW_COOKIE: u32 = 1;

thread_local! {
    // One expanded question field can own the UI thread's native text focus.
    static ACTIVE: RefCell<Option<Rc<Bridge>>> = const { RefCell::new(None) };
}

#[derive(Clone, Default, PartialEq)]
pub(super) struct Snapshot {
    pub(super) text: String,
    pub(super) anchor: usize,
    pub(super) caret: usize,
    pub(super) underlined: Option<Range<usize>>,
}

pub(super) struct Geometry {
    pub(super) layout: Rc<FieldLayout>,
    pub(super) visible: Bounds<Pixels>,
    pub(super) scale: f32,
}

impl PartialEq for Geometry {
    fn eq(&self, other: &Self) -> bool {
        self.visible == other.visible
            && self.scale == other.scale
            && self.layout.origin == other.layout.origin
            && self.layout.line_height == other.layout.line_height
            && self.layout.lines.len() == other.layout.lines.len()
            && self
                .layout
                .lines
                .iter()
                .zip(&other.layout.lines)
                .all(|(left, right)| {
                    left.start == right.start
                        && left.top == right.top
                        && left.text.len() == right.text.len()
                        && left.text.size(self.layout.line_height)
                            == right.text.size(other.layout.line_height)
                })
    }
}

impl Geometry {
    fn index_at(&self, hwnd: HWND, mut screen: POINT, flags: u32) -> Result<usize> {
        unsafe { ScreenToClient(hwnd, &mut screen) }.ok()?;
        let point = point(
            px(screen.x as f32 / self.scale),
            px(screen.y as f32 / self.scale),
        );
        if !self.visible.contains(&point) && flags & GXFPF_NEAREST == 0 {
            return Err(TS_E_INVALIDPOINT.into());
        }
        Ok(self.layout.index_at(point))
    }

    fn text_extent(&self, hwnd: HWND, range: Range<usize>) -> Result<(RECT, bool)> {
        let bounds = self.layout.text_bounds(range);
        if !bounds.intersects(&self.visible) {
            return Ok((RECT::default(), true));
        }
        let visible = bounds.intersect(&self.visible);
        Ok((self.to_screen(hwnd, visible)?, visible != bounds))
    }

    fn screen_extent(&self, hwnd: HWND) -> Result<RECT> {
        self.to_screen(hwnd, self.visible)
    }

    fn to_screen(&self, hwnd: HWND, bounds: Bounds<Pixels>) -> Result<RECT> {
        if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
            return Err(TS_E_NOLAYOUT.into());
        }
        let mut origin = POINT {
            x: (f32::from(bounds.left()) * self.scale).floor() as i32,
            y: (f32::from(bounds.top()) * self.scale).floor() as i32,
        };
        let mut end = POINT {
            x: (f32::from(bounds.right()) * self.scale).ceil() as i32,
            y: (f32::from(bounds.bottom()) * self.scale).ceil() as i32,
        };
        unsafe {
            ClientToScreen(hwnd, &mut origin).ok()?;
            ClientToScreen(hwnd, &mut end).ok()?;
        }
        Ok(RECT {
            left: origin.x,
            top: origin.y,
            right: end.x,
            bottom: end.y,
        })
    }
}

// GPUI initializes OLE on its owner thread before creating its first HWND.
struct ActivatedManager {
    manager: ITfThreadMgr,
    client_id: u32,
    active: Cell<bool>,
}

impl ActivatedManager {
    fn new() -> Result<Self> {
        let manager: ITfThreadMgr = unsafe {
            CoCreateInstance(&CLSID_TF_ThreadMgr, None::<&IUnknown>, CLSCTX_INPROC_SERVER)?
        };
        let client_id = unsafe { manager.Activate()? };
        Ok(Self {
            manager,
            client_id,
            active: Cell::new(true),
        })
    }

    fn deactivate(&self) {
        if self.active.replace(false) {
            let _ = unsafe { self.manager.Deactivate() };
        }
    }
}

impl Drop for ActivatedManager {
    fn drop(&mut self) {
        self.deactivate();
    }
}

struct Bridge {
    hwnd: HWND,
    field: WeakEntity<TextField>,
    window: AsyncWindowContext,
    state: Rc<store::State>,
    manager: ActivatedManager,
    document: ITfDocumentMgr,
    composition: ITfContextOwnerCompositionServices,
    keys: ITfKeystrokeMgr,
    profiles: Option<ITfInputProcessorProfileMgr>,
    previous_focus: Option<ITfDocumentMgr>,
    active: Cell<bool>,
    retired: Cell<bool>,
    dispatching: Cell<bool>,
    draft_on_close: RefCell<Option<Snapshot>>,
}

pub(super) struct Document(Rc<Bridge>);

impl Document {
    pub(super) fn open(
        snapshot: Snapshot,
        window: &mut Window,
        cx: &mut Context<TextField>,
    ) -> Result<Option<Self>> {
        let Ok(handle) = window.window_handle() else {
            return Ok(None);
        };
        let RawWindowHandle::Win32(raw) = handle.as_raw() else {
            return Ok(None);
        };
        let hwnd = HWND(raw.hwnd.get() as *mut _);
        if unsafe { GetFocus() } != hwnd || !unsafe { IsWindowVisible(hwnd) }.as_bool() {
            return Ok(None);
        }
        if ACTIVE.with_borrow(Option::is_some) {
            return Ok(None);
        }
        let state = store::State::new(hwnd, snapshot);
        let store: ITextStoreACP = store::TextStore(state.clone()).into();
        let manager = ActivatedManager::new()?;
        let keys = manager.manager.cast()?;
        let profiles = unsafe {
            CoCreateInstance(
                &CLSID_TF_InputProcessorProfiles,
                None::<&IUnknown>,
                CLSCTX_INPROC_SERVER,
            )
            .ok()
        };
        let document = unsafe { manager.manager.CreateDocumentMgr()? };
        let mut context = None;
        unsafe { document.CreateContext(manager.client_id, 0, &store, &mut context, &mut 0)? };
        let composition: ITfContextOwnerCompositionServices =
            context.as_ref().ok_or(E_FAIL)?.cast()?;
        unsafe { document.Push(context.as_ref().ok_or(E_FAIL)?)? };
        let previous_focus = match associate_focus(&manager.manager, hwnd, Some(&document)) {
            Ok(previous) => previous,
            Err(error) => {
                let _ = unsafe { document.Pop(TF_POPF_ALL) };
                return Err(error);
            }
        };
        let opened = Self(Rc::new(Bridge {
            hwnd,
            field: cx.weak_entity(),
            window: window.to_async(cx),
            state,
            manager,
            document,
            composition,
            keys,
            profiles,
            previous_focus,
            active: Cell::new(true),
            retired: Cell::new(false),
            dispatching: Cell::new(false),
            draft_on_close: RefCell::new(None),
        }));
        let bridge = &opened.0;
        unsafe { SetWindowSubclass(hwnd, Some(subclass), SUBCLASS_ID, 0) }.ok()?;
        ACTIVE.with(|slot| slot.replace(Some(bridge.clone())));
        unsafe { bridge.manager.manager.SetFocus(&bridge.document)? };
        Ok(Some(opened))
    }

    pub(super) fn live(&self) -> bool {
        self.0.active.get()
    }

    pub(super) fn blocks_submit(&self) -> bool {
        !self.live() || self.0.state.composing() || self.0.state.has_pending()
    }

    pub(super) fn sync_from_view(&self, snapshot: Snapshot, geometry: Option<Geometry>) {
        self.0.state.sync_from_view(snapshot, geometry);
    }

    pub(super) fn pending_snapshot(&self) -> Option<Snapshot> {
        if !self.live() || self.0.dispatching.get() || self.0.state.locked() {
            return None;
        }
        self.0.state.take_pending()
    }

    pub(super) fn close(self) -> Option<Snapshot> {
        self.0.retire();
        self.0.draft_on_close.take()
    }
}

impl Bridge {
    fn drain(self: &Rc<Self>) -> Option<bool> {
        if self.dispatching.get() || self.state.locked() {
            if self.state.locked() {
                self.state.wake_on_unlock();
            }
            return None;
        }
        let mut window = self.window.clone();
        self.field
            .update_in(&mut window, |field, window, cx| {
                if !field
                    .tsf
                    .as_ref()
                    .is_some_and(|document| Rc::ptr_eq(&document.0, self))
                {
                    return false;
                }
                if let Some(snapshot) = self.state.take_pending() {
                    field.accept_tsf_snapshot(snapshot, cx);
                }
                field.focus.is_focused(window)
            })
            .ok()
    }

    fn retire(&self) {
        if !self.active.replace(false) {
            return;
        }
        self.draft_on_close
            .replace(Some(self.state.retained_draft()));
        self.finish_retire(false);
    }

    fn finish_retire(&self, destroying: bool) {
        if !destroying && (self.dispatching.get() || self.state.locked()) {
            if self.state.locked() {
                self.state.wake_on_unlock();
            }
            return;
        }
        if self.retired.replace(true) {
            return;
        }
        // A disappearing field must also discard its system candidate/composition UI.
        unsafe {
            if self.state.composing() && !self.state.locked() {
                let _ = self
                    .composition
                    .TerminateComposition(None::<&ITfCompositionView>);
            }
            let _ = RemoveWindowSubclass(self.hwnd, Some(subclass), SUBCLASS_ID);
            let _ = associate_focus(
                &self.manager.manager,
                self.hwnd,
                self.previous_focus.as_ref(),
            );
            if let Some(previous) = self.previous_focus.as_ref().filter(|_| self.focused()) {
                let _ = self.manager.manager.SetFocus(previous);
            }
            let _ = self.document.Pop(TF_POPF_ALL);
        }
        self.state.disconnect();
        self.manager.deactivate();
        ACTIVE.with_borrow_mut(|slot| {
            if slot
                .as_ref()
                .is_some_and(|bridge| std::ptr::eq(Rc::as_ptr(bridge), self))
            {
                slot.take();
            }
        });
    }

    fn focused(&self) -> bool {
        (unsafe { GetFocus() }) == self.hwnd
            && unsafe { self.manager.manager.GetFocus() }
                .is_ok_and(|focused| focused == self.document)
    }

    fn uses_legacy_ime(&self) -> bool {
        // IME profile changes are not guaranteed to produce WM_INPUTLANGCHANGE.
        let profile = self.profiles.as_ref().and_then(active_keyboard_profile);
        uses_legacy_imm(profile.as_ref(), || unsafe {
            ImmGetIMEFileNameW(GetKeyboardLayout(0), None) != 0
        })
    }

    fn handle_key(&self, message: u32, key: WPARAM, data: LPARAM) -> bool {
        self.dispatching.set(true);
        let down = matches!(message, WM_KEYDOWN | WM_SYSKEYDOWN);
        // Resolve the underlying key before a text service can translate or commit it.
        let composition_enter = down
            && self.state.composing()
            && logical_enter(key, || unsafe { ImmGetVirtualKey(self.hwnd) });
        let eaten = unsafe {
            if down {
                self.keys
                    .TestKeyDown(key, data)
                    .ok()
                    .filter(|eaten| eaten.as_bool() && self.active.get() && self.focused())
                    .and_then(|_| self.keys.KeyDown(key, data).ok())
            } else {
                self.keys
                    .TestKeyUp(key, data)
                    .ok()
                    .filter(|eaten| eaten.as_bool() && self.active.get() && self.focused())
                    .and_then(|_| self.keys.KeyUp(key, data).ok())
            }
        }
        .is_some_and(|eaten| eaten.as_bool());
        self.dispatching.set(false);
        if !self.active.get() {
            self.finish_retire(false);
        }
        // A TIP can finish composition synchronously and still leave Enter unhandled.
        eaten || composition_enter
    }
}

impl Drop for Document {
    fn drop(&mut self) {
        self.0.retire();
    }
}

fn associate_focus(
    manager: &ITfThreadMgr,
    hwnd: HWND,
    document: Option<&ITfDocumentMgr>,
) -> Result<Option<ITfDocumentMgr>> {
    let mut previous = std::ptr::null_mut();
    let document = document.map_or(std::ptr::null_mut(), Interface::as_raw);
    // A successful call is allowed to return a null previous document.
    unsafe {
        (manager.vtable().AssociateFocus)(manager.as_raw(), hwnd, document, &mut previous).ok()?;
        Ok((!previous.is_null()).then(|| ITfDocumentMgr::from_raw(previous)))
    }
}

fn active_keyboard_profile(
    profiles: &ITfInputProcessorProfileMgr,
) -> Option<TF_INPUTPROCESSORPROFILE> {
    let mut profile = TF_INPUTPROCESSORPROFILE::default();
    // GetActiveProfile can return S_FALSE with no active profile. The projected method loses
    // this distinction because it converts all successful HRESULTs to ().
    let status = unsafe {
        (profiles.vtable().GetActiveProfile)(
            profiles.as_raw(),
            &GUID_TFCAT_TIP_KEYBOARD,
            std::ptr::addr_of_mut!(profile).cast(),
        )
    };
    (status == S_OK).then_some(profile)
}

fn uses_legacy_imm(
    profile: Option<&TF_INPUTPROCESSORPROFILE>,
    layout_has_ime_dll: impl FnOnce() -> bool,
) -> bool {
    // TSF text services can substitute an HKL that has an IMM implementation registered.
    let uses_tsf = profile.is_some_and(|profile| {
        profile.dwProfileType == TF_PROFILETYPE_INPUTPROCESSOR
            || profile.dwFlags & TF_IPP_FLAG_SUBSTITUTEDBYINPUTPROCESSOR != 0
    });
    !uses_tsf && layout_has_ime_dll()
}

fn logical_enter(key: WPARAM, original_ime_key: impl FnOnce() -> u32) -> bool {
    if key.0 == usize::from(VK_PROCESSKEY.0) {
        original_ime_key() == u32::from(VK_RETURN.0)
    } else {
        key.0 == usize::from(VK_RETURN.0)
    }
}

unsafe extern "system" fn subclass(
    hwnd: HWND,
    message: u32,
    key: WPARAM,
    data: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    let bridge = ACTIVE.with_borrow(Clone::clone);
    if let Some(bridge) = bridge.filter(|bridge| bridge.hwnd == hwnd) {
        if !bridge.active.get() {
            match message {
                WM_TSF_CHANGED => {
                    bridge.finish_retire(false);
                    return LRESULT(0);
                }
                WM_NCDESTROY => bridge.finish_retire(true),
                _ => {}
            }
            return unsafe { DefSubclassProc(hwnd, message, key, data) };
        }
        match message {
            WM_TSF_CHANGED => {
                bridge.drain();
                return LRESULT(0);
            }
            WM_NCDESTROY => {
                bridge.retire();
                if bridge.dispatching.get() || bridge.state.locked() {
                    bridge.finish_retire(true);
                }
            }
            WM_SHOWWINDOW if key.0 == 0 => bridge.retire(),
            WM_WINDOWPOSCHANGED => bridge.state.notify_layout(),
            WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP if bridge.focused() => {
                if bridge.drain() == Some(true)
                    && bridge.active.get()
                    && bridge.handle_key(message, key, data)
                {
                    bridge.drain();
                    return LRESULT(0);
                }
                bridge.drain();
            }
            // TSF owns composition for this field. Keep the platform's normal character path
            // for ordinary text and leave all IMM handling intact outside the question scope.
            WM_IME_STARTCOMPOSITION | WM_IME_COMPOSITION | WM_IME_ENDCOMPOSITION | WM_IME_CHAR
                if bridge.focused()
                    && bridge.drain() != Some(false)
                    && (bridge.state.composing() || !bridge.uses_legacy_ime()) =>
            {
                return LRESULT(0);
            }
            _ => {}
        }
    }
    unsafe { DefSubclassProc(hwnd, message, key, data) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_SPACE;
    use windows::Win32::UI::TextServices::TF_PROFILETYPE_KEYBOARDLAYOUT;

    #[test]
    fn active_tsf_profile_takes_precedence_over_an_imm_dll_registration() {
        let service = TF_INPUTPROCESSORPROFILE {
            dwProfileType: TF_PROFILETYPE_INPUTPROCESSOR,
            ..TF_INPUTPROCESSORPROFILE::default()
        };
        let substituted_layout = TF_INPUTPROCESSORPROFILE {
            dwProfileType: TF_PROFILETYPE_KEYBOARDLAYOUT,
            dwFlags: TF_IPP_FLAG_SUBSTITUTEDBYINPUTPROCESSOR,
            ..TF_INPUTPROCESSORPROFILE::default()
        };
        let layout = TF_INPUTPROCESSORPROFILE {
            dwProfileType: TF_PROFILETYPE_KEYBOARDLAYOUT,
            ..TF_INPUTPROCESSORPROFILE::default()
        };
        assert!(!uses_legacy_imm(Some(&service), || true));
        assert!(!uses_legacy_imm(Some(&substituted_layout), || true));
        assert!(uses_legacy_imm(Some(&layout), || true));
        assert!(!uses_legacy_imm(Some(&layout), || false));
        assert!(uses_legacy_imm(None, || true));
    }

    #[test]
    fn enter_fence_recognizes_the_virtual_key_hidden_by_ime_processing() {
        let enter = WPARAM(usize::from(VK_RETURN.0));
        let processed = WPARAM(usize::from(VK_PROCESSKEY.0));
        assert!(logical_enter(enter, || unreachable!()));
        assert!(logical_enter(processed, || u32::from(VK_RETURN.0)));
        assert!(!logical_enter(processed, || u32::from(VK_SPACE.0)));
    }
}
