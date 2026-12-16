use super::{FieldKind, Geometry, Snapshot, MAX_QUESTION_BYTES, VIEW_COOKIE, WM_TSF_CHANGED};
use fragile::Sticky;
use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;
use windows::core::{
    implement, Error, IUnknown, IUnknownImpl, Interface, Ref, Result, BOOL, GUID, HRESULT, PCWSTR,
    PWSTR,
};
use windows::Win32::Foundation::{
    E_INVALIDARG, E_NOINTERFACE, E_NOTIMPL, E_UNEXPECTED, HWND, LPARAM, POINT, RECT,
    RPC_E_WRONG_THREAD, S_OK, WPARAM,
};
use windows::Win32::System::Com::{IDataObject, FORMATETC};
use windows::Win32::System::Ole::{CONNECT_E_ADVISELIMIT, CONNECT_E_NOCONNECTION};
use windows::Win32::UI::TextServices::*;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

struct Sink {
    identity: IUnknown,
    callbacks: ITextStoreACPSink,
    mask: u32,
}

struct Composition {
    view: ITfCompositionView,
    before: Snapshot,
}

pub(super) struct State {
    hwnd: HWND,
    snapshot: RefCell<Snapshot>,
    geometry: RefCell<Option<Geometry>>,
    composition: RefCell<Option<Composition>>,
    before_native_edit: RefCell<Option<Snapshot>>,
    interim_selection: Cell<BOOL>,
    sink: RefCell<Option<Sink>>,
    lock: Cell<u32>,
    upgrade_pending: Cell<bool>,
    wake_on_unlock: Cell<bool>,
    pending: Cell<bool>,
    connected: Cell<bool>,
}

impl State {
    pub(super) fn new(hwnd: HWND, snapshot: Snapshot) -> Rc<Self> {
        Rc::new(Self {
            hwnd,
            snapshot: RefCell::new(snapshot),
            geometry: RefCell::new(None),
            composition: RefCell::new(None),
            before_native_edit: RefCell::new(None),
            interim_selection: Cell::new(false.into()),
            sink: RefCell::new(None),
            lock: Cell::new(0),
            upgrade_pending: Cell::new(false),
            wake_on_unlock: Cell::new(false),
            pending: Cell::new(false),
            connected: Cell::new(true),
        })
    }

    pub(super) fn composing(&self) -> bool {
        self.composition.borrow().is_some()
    }

    pub(super) fn has_pending(&self) -> bool {
        self.pending.get()
    }

    pub(super) fn locked(&self) -> bool {
        self.lock.get() != 0
    }

    pub(super) fn wake_on_unlock(&self) {
        self.wake_on_unlock.set(true);
    }

    pub(super) fn take_pending(&self) -> Option<Snapshot> {
        self.pending.replace(false).then(|| {
            self.before_native_edit.take();
            self.snapshot.borrow().clone()
        })
    }

    pub(super) fn retained_draft(&self) -> Snapshot {
        self.composition.borrow().as_ref().map_or_else(
            || self.snapshot.borrow().clone(),
            |composition| composition.before.clone(),
        )
    }

    fn publish_to_view(&self) {
        if self.connected.get() && !self.pending.replace(true) {
            self.wake_view();
        }
    }

    pub(super) fn wake_view(&self) {
        // The view receives only a wake-up. Text and selection stay on this UI thread.
        let _ = unsafe { PostMessageW(Some(self.hwnd), WM_TSF_CHANGED, WPARAM(0), LPARAM(0)) };
    }

    pub(super) fn sync_from_view(&self, snapshot: Snapshot, geometry: Option<Geometry>) {
        if !self.connected.get() || self.pending.get() || self.lock.get() != 0 {
            return;
        }
        let previous = self.snapshot.replace(snapshot);
        let snapshot = self.snapshot.borrow();
        let text_change = (snapshot.text != previous.text).then(|| TS_TEXTCHANGE {
            acpStart: 0,
            acpOldEnd: previous.text.encode_utf16().count() as i32,
            acpNewEnd: snapshot.text.encode_utf16().count() as i32,
        });
        let selection_changed =
            (snapshot.anchor, snapshot.caret) != (previous.anchor, previous.caret);
        drop(snapshot);
        if selection_changed {
            self.interim_selection.set(false.into());
        }
        let geometry_changed = *self.geometry.borrow() != geometry;
        self.geometry.replace(geometry);
        let Some((callbacks, mask)) = self
            .sink
            .borrow()
            .as_ref()
            .map(|sink| (sink.callbacks.clone(), sink.mask))
        else {
            return;
        };
        // Each callback can synchronously request a new document lock.
        unsafe {
            if let Some(change) = text_change.filter(|_| mask & TS_AS_TEXT_CHANGE != 0) {
                let _ = callbacks.OnTextChange(TS_ST_NONE, &change);
            }
            if selection_changed && mask & TS_AS_SEL_CHANGE != 0 {
                let _ = callbacks.OnSelectionChange();
            }
            if geometry_changed && mask & TS_AS_LAYOUT_CHANGE != 0 {
                let _ = callbacks.OnLayoutChange(TS_LC_CHANGE, VIEW_COOKIE);
            }
        }
    }

    pub(super) fn disconnect(&self) {
        self.connected.set(false);
        self.composition.take();
        self.before_native_edit.take();
        self.sink.take();
        self.pending.set(false);
        self.snapshot.replace(Snapshot::default());
        self.geometry.take();
    }

    pub(super) fn notify_layout(&self) {
        let callbacks = self
            .sink
            .borrow()
            .as_ref()
            .filter(|sink| sink.mask & TS_AS_LAYOUT_CHANGE != 0)
            .map(|sink| sink.callbacks.clone());
        if let Some(callbacks) = callbacks {
            let _ = unsafe { callbacks.OnLayoutChange(TS_LC_CHANGE, VIEW_COOKIE) };
        }
    }

    fn check_lock(&self, required: u32) -> Result<()> {
        if !self.connected.get() {
            return Err(Error::from_hresult(TF_E_DISCONNECTED));
        }
        if self.lock.get() & required != required {
            return Err(Error::from_hresult(TS_E_NOLOCK));
        }
        Ok(())
    }

    fn capture_before_native_edit(&self, snapshot: &Snapshot) {
        if !self.composing() && self.before_native_edit.borrow().is_none() {
            // TSF can insert the initial text before invoking OnStartComposition.
            self.before_native_edit.replace(Some(snapshot.clone()));
        }
    }

    fn replace(&self, range: Range<usize>, utf16: &[u16]) -> Result<TS_TEXTCHANGE> {
        let inserted = String::from_utf16(utf16).map_err(|_| E_INVALIDARG)?;
        let mut snapshot = self.snapshot.borrow_mut();
        if !FieldKind::Question.fits(&inserted, snapshot.text.len() - range.len()) {
            return Err(Error::from_hresult(TS_E_INVALIDPOS));
        }
        let start = byte_to_acp(&snapshot.text, range.start);
        let old_end = byte_to_acp(&snapshot.text, range.end);
        let caret = range.start + inserted.len();
        if self.composing() {
            // The composition callback supplies the authoritative extent after each edit.
            snapshot.underlined = Some(range.start..caret);
        } else {
            self.capture_before_native_edit(&snapshot);
        }
        snapshot.text.replace_range(range, &inserted);
        snapshot.anchor = caret;
        snapshot.caret = caret;
        drop(snapshot);
        self.interim_selection.set(false.into());
        self.geometry.take();
        self.publish_to_view();
        Ok(TS_TEXTCHANGE {
            acpStart: start,
            acpOldEnd: old_end,
            acpNewEnd: start + utf16.len() as i32,
        })
    }
}

// COM can release the last reference on another thread even with agility off.
// Keep the Rc, layout and TSF sinks on the HWND owner thread.
#[implement(ITextStoreACP, ITfContextOwnerCompositionSink, Agile = false)]
pub(super) struct TextStore(Sticky<Rc<State>>);

impl TextStore {
    pub(super) fn new(state: Rc<State>) -> Self {
        Self(Sticky::new(state))
    }

    fn state(&self) -> Result<Rc<State>> {
        self.0
            .try_with(Rc::clone)
            .map_err(|_| RPC_E_WRONG_THREAD.into())
    }
}

impl ITextStoreACP_Impl for TextStore_Impl {
    fn AdviseSink(&self, riid: *const GUID, punk: Ref<'_, IUnknown>, mask: u32) -> Result<()> {
        let state = self.state()?;
        if riid.is_null() {
            return Err(E_INVALIDARG.into());
        }
        if unsafe { *riid } != ITextStoreACPSink::IID {
            return Err(E_NOINTERFACE.into());
        }
        let identity: IUnknown = punk.ok()?.cast()?;
        let callbacks: ITextStoreACPSink = identity.cast()?;
        let mut sink = state.sink.borrow_mut();
        if sink.as_ref().is_some_and(|sink| sink.identity != identity) {
            return Err(CONNECT_E_ADVISELIMIT.into());
        }
        // Release the previous COM references after ending the borrow.
        let old = sink.replace(Sink {
            identity,
            callbacks,
            mask,
        });
        drop(sink);
        drop(old);
        Ok(())
    }

    fn UnadviseSink(&self, punk: Ref<'_, IUnknown>) -> Result<()> {
        let state = self.state()?;
        let identity: IUnknown = punk.ok()?.cast()?;
        let mut sink = state.sink.borrow_mut();
        if sink.as_ref().is_none_or(|sink| sink.identity != identity) {
            return Err(CONNECT_E_NOCONNECTION.into());
        }
        let old = sink.take();
        drop(sink);
        drop(old);
        Ok(())
    }

    fn RequestLock(&self, flags: u32) -> Result<HRESULT> {
        let state = self.state()?;
        let flags_without_sync = flags & !TS_LF_SYNC;
        if flags_without_sync != TS_LF_READ.0 && flags_without_sync != TS_LF_READWRITE.0 {
            return Err(E_INVALIDARG.into());
        }
        let callbacks = state
            .sink
            .borrow()
            .as_ref()
            .map(|sink| sink.callbacks.clone())
            .ok_or(E_UNEXPECTED)?;
        if state.lock.get() != 0 {
            if flags & TS_LF_SYNC != 0 {
                return Ok(TS_E_SYNCHRONOUS);
            }
            if state.lock.get() == TS_LF_READ.0 && flags_without_sync == TS_LF_READWRITE.0 {
                state.upgrade_pending.set(true);
                return Ok(TS_S_ASYNC);
            }
            return Err(E_INVALIDARG.into());
        }
        // Reentrant TSF notifications can pop their reference to this store.
        let _store = self.to_interface::<ITextStoreACP>();
        let grant = |flags| {
            state.lock.set(flags & !TS_LF_SYNC);
            let result =
                unsafe { callbacks.OnLockGranted(TEXT_STORE_LOCK_FLAGS(flags & !TS_LF_SYNC)) };
            state.lock.set(0);
            result.err().map_or(S_OK, |error| error.code())
        };
        let result = grant(flags);
        if state.upgrade_pending.replace(false) {
            let _ = grant(TS_LF_READWRITE.0);
        }
        if state.wake_on_unlock.replace(false) {
            state.wake_view();
        }
        Ok(result)
    }

    fn GetStatus(&self) -> Result<TS_STATUS> {
        Ok(TS_STATUS {
            dwDynamicFlags: 0,
            dwStaticFlags: TS_SS_NOHIDDENTEXT,
        })
    }

    fn QueryInsert(
        &self,
        start: i32,
        end: i32,
        length: u32,
        first: *mut i32,
        last: *mut i32,
    ) -> Result<()> {
        let state = self.state()?;
        let text = &state.snapshot.borrow().text;
        acp_range(text, start, end)?;
        let remaining = text.encode_utf16().count() - (end - start) as usize;
        if length as usize > MAX_QUESTION_BYTES.saturating_sub(remaining) {
            return Err(TS_E_INVALIDPOS.into());
        }
        write_required(first, start)?;
        write_required(last, end)
    }

    fn GetSelection(
        &self,
        index: u32,
        count: u32,
        selection: *mut TS_SELECTION_ACP,
        fetched: *mut u32,
    ) -> Result<()> {
        let state = self.state()?;
        state.check_lock(TS_LF_READ.0)?;
        if index != 0 && index != TS_DEFAULT_SELECTION {
            return Err(TS_E_NOSELECTION.into());
        }
        let snapshot = state.snapshot.borrow();
        let interim = state.interim_selection.get();
        let (start, end) = (
            snapshot.anchor.min(snapshot.caret),
            snapshot.anchor.max(snapshot.caret),
        );
        if count != 0 {
            write_required(
                selection,
                TS_SELECTION_ACP {
                    acpStart: byte_to_acp(&snapshot.text, start),
                    acpEnd: byte_to_acp(&snapshot.text, end),
                    style: TS_SELECTIONSTYLE {
                        ase: if interim.as_bool() {
                            TS_AE_NONE
                        } else if snapshot.caret < snapshot.anchor {
                            TS_AE_START
                        } else {
                            TS_AE_END
                        },
                        fInterimChar: interim,
                    },
                },
            )?;
        }
        write_required(fetched, u32::from(count != 0))
    }

    fn SetSelection(&self, count: u32, selection: *const TS_SELECTION_ACP) -> Result<()> {
        let state = self.state()?;
        state.check_lock(TS_LF_READWRITE.0)?;
        if count != 1 || selection.is_null() {
            return Err(E_INVALIDARG.into());
        }
        let selection = unsafe { *selection };
        let mut snapshot = state.snapshot.borrow_mut();
        let range = acp_range(&snapshot.text, selection.acpStart, selection.acpEnd)?;
        state.capture_before_native_edit(&snapshot);
        (snapshot.anchor, snapshot.caret) = if selection.style.ase == TS_AE_START {
            (range.end, range.start)
        } else {
            (range.start, range.end)
        };
        drop(snapshot);
        state.interim_selection.set(selection.style.fInterimChar);
        state.publish_to_view();
        Ok(())
    }

    fn GetText(
        &self,
        start: i32,
        end: i32,
        plain: PWSTR,
        plain_capacity: u32,
        plain_count: *mut u32,
        runs: *mut TS_RUNINFO,
        run_capacity: u32,
        run_count: *mut u32,
        next: *mut i32,
    ) -> Result<()> {
        let state = self.state()?;
        state.check_lock(TS_LF_READ.0)?;
        let units: Vec<u16> = state.snapshot.borrow().text.encode_utf16().collect();
        let end = if end == -1 { units.len() as i32 } else { end };
        if start < 0 || end < start || end as usize > units.len() {
            return Err(TS_E_INVALIDPOS.into());
        }
        let remaining = (end - start) as u32;
        let plain_len = remaining.min(plain_capacity);
        if plain_len != 0 {
            if plain.is_null() {
                return Err(E_INVALIDARG.into());
            }
            // A plain-text buffer is exactly cchPlainReq UTF-16 units, with no terminator.
            unsafe {
                plain.0.copy_from_nonoverlapping(
                    units.as_ptr().add(start as usize),
                    plain_len as usize,
                )
            };
        }
        let run_len = if run_capacity == 0 {
            0
        } else if plain_capacity == 0 {
            remaining
        } else {
            plain_len
        };
        if run_len != 0 {
            write_required(
                runs,
                TS_RUNINFO {
                    uCount: run_len,
                    r#type: TS_RT_PLAIN,
                },
            )?;
        }
        write_optional(plain_count, plain_len);
        write_optional(run_count, u32::from(run_len != 0));
        write_optional(next, start + plain_len.max(run_len) as i32);
        Ok(())
    }

    fn SetText(
        &self,
        _: u32,
        start: i32,
        end: i32,
        text: &PCWSTR,
        count: u32,
    ) -> Result<TS_TEXTCHANGE> {
        let state = self.state()?;
        state.check_lock(TS_LF_READWRITE.0)?;
        let range = acp_range(&state.snapshot.borrow().text, start, end)?;
        state.replace(range, input_units(text, count)?)
    }

    fn GetFormattedText(&self, _: i32, _: i32) -> Result<IDataObject> {
        Err(E_NOTIMPL.into())
    }

    fn GetEmbedded(&self, _: i32, _: *const GUID, _: *const GUID) -> Result<IUnknown> {
        Err(TS_E_NOOBJECT.into())
    }

    fn QueryInsertEmbedded(&self, _: *const GUID, _: *const FORMATETC) -> Result<BOOL> {
        Ok(false.into())
    }

    fn InsertEmbedded(
        &self,
        _: u32,
        _: i32,
        _: i32,
        _: Ref<'_, IDataObject>,
    ) -> Result<TS_TEXTCHANGE> {
        Err(TS_E_FORMAT.into())
    }

    fn InsertTextAtSelection(
        &self,
        flags: u32,
        text: &PCWSTR,
        count: u32,
        start: *mut i32,
        end: *mut i32,
        change: *mut TS_TEXTCHANGE,
    ) -> Result<()> {
        let state = self.state()?;
        if flags == (TS_IAS_QUERYONLY | TS_IAS_NOQUERY) {
            return Err(E_INVALIDARG.into());
        }
        let query = flags & TS_IAS_QUERYONLY != 0;
        state.check_lock(if query {
            TS_LF_READ.0
        } else {
            TS_LF_READWRITE.0
        })?;
        let snapshot = state.snapshot.borrow();
        let range = snapshot.anchor.min(snapshot.caret)..snapshot.anchor.max(snapshot.caret);
        let first = byte_to_acp(&snapshot.text, range.start);
        let last = byte_to_acp(&snapshot.text, range.end);
        drop(snapshot);
        if query {
            write_required(start, first)?;
            return write_required(end, last);
        }
        if change.is_null() {
            return Err(E_INVALIDARG.into());
        }
        let replaced = state.replace(range, input_units(text, count)?)?;
        if flags & TS_IAS_NOQUERY == 0 {
            write_optional(start, first);
            write_optional(end, replaced.acpNewEnd);
        }
        write_required(change, replaced)
    }

    fn InsertEmbeddedAtSelection(
        &self,
        _: u32,
        _: Ref<'_, IDataObject>,
        _: *mut i32,
        _: *mut i32,
        _: *mut TS_TEXTCHANGE,
    ) -> Result<()> {
        Err(TS_E_FORMAT.into())
    }

    fn RequestSupportedAttrs(&self, _: u32, _: u32, _: *const GUID) -> Result<()> {
        Ok(())
    }

    fn RequestAttrsAtPosition(&self, _: i32, _: u32, _: *const GUID, _: u32) -> Result<()> {
        Ok(())
    }

    fn RequestAttrsTransitioningAtPosition(
        &self,
        _: i32,
        _: u32,
        _: *const GUID,
        _: u32,
    ) -> Result<()> {
        Ok(())
    }

    fn FindNextAttrTransition(
        &self,
        _: i32,
        halt: i32,
        _: u32,
        _: *const GUID,
        _: u32,
        next: *mut i32,
        found: *mut BOOL,
        offset: *mut i32,
    ) -> Result<()> {
        write_required(next, halt)?;
        write_required(found, false.into())?;
        write_required(offset, 0)
    }

    fn RetrieveRequestedAttrs(&self, _: u32, _: *mut TS_ATTRVAL, fetched: *mut u32) -> Result<()> {
        write_required(fetched, 0)
    }

    fn GetEndACP(&self) -> Result<i32> {
        let state = self.state()?;
        state.check_lock(TS_LF_READ.0)?;
        let length = state.snapshot.borrow().text.encode_utf16().count();
        Ok(length as i32)
    }

    fn GetActiveView(&self) -> Result<u32> {
        Ok(VIEW_COOKIE)
    }

    fn GetACPFromPoint(&self, view: u32, screen: *const POINT, flags: u32) -> Result<i32> {
        let state = self.state()?;
        check_view(view)?;
        state.check_lock(TS_LF_READ.0)?;
        if screen.is_null() {
            return Err(E_INVALIDARG.into());
        }
        let geometry = state.geometry.borrow();
        let geometry = geometry.as_ref().ok_or(TS_E_NOLAYOUT)?;
        let index = geometry.index_at(state.hwnd, unsafe { *screen }, flags)?;
        let snapshot = state.snapshot.borrow();
        Ok(byte_to_acp(
            &snapshot.text,
            snapshot.text.floor_char_boundary(index),
        ))
    }

    fn GetTextExt(
        &self,
        view: u32,
        start: i32,
        end: i32,
        rect: *mut RECT,
        clipped: *mut BOOL,
    ) -> Result<()> {
        let state = self.state()?;
        check_view(view)?;
        state.check_lock(TS_LF_READ.0)?;
        let range = acp_range(&state.snapshot.borrow().text, start, end)?;
        let geometry = state.geometry.borrow();
        let geometry = geometry.as_ref().ok_or(TS_E_NOLAYOUT)?;
        let (bounds, is_clipped) = geometry.text_extent(state.hwnd, range)?;
        write_required(rect, bounds)?;
        write_required(clipped, is_clipped.into())
    }

    fn GetScreenExt(&self, view: u32) -> Result<RECT> {
        let state = self.state()?;
        check_view(view)?;
        let geometry = state.geometry.borrow();
        geometry
            .as_ref()
            .ok_or(TS_E_NOLAYOUT)?
            .screen_extent(state.hwnd)
    }

    fn GetWnd(&self, view: u32) -> Result<HWND> {
        let state = self.state()?;
        check_view(view)?;
        Ok(state.hwnd)
    }
}

impl ITfContextOwnerCompositionSink_Impl for TextStore_Impl {
    fn OnStartComposition(&self, view: Ref<'_, ITfCompositionView>) -> Result<BOOL> {
        let state = self.state()?;
        if !state.connected.get() || state.composing() {
            return Ok(false.into());
        }
        let view = view.ok()?;
        state.composition.replace(Some(Composition {
            view: view.clone(),
            before: state
                .before_native_edit
                .take()
                .unwrap_or_else(|| state.snapshot.borrow().clone()),
        }));
        let range = unsafe { view.GetRange() }.ok();
        update_underline(&state, range.as_ref());
        Ok(true.into())
    }

    fn OnUpdateComposition(
        &self,
        view: Ref<'_, ITfCompositionView>,
        range: Ref<'_, ITfRange>,
    ) -> Result<()> {
        let state = self.state()?;
        if state
            .composition
            .borrow()
            .as_ref()
            .map(|composition| &composition.view)
            == view.as_ref()
        {
            update_underline(&state, range.as_ref());
        }
        Ok(())
    }

    fn OnEndComposition(&self, view: Ref<'_, ITfCompositionView>) -> Result<()> {
        let state = self.state()?;
        if state
            .composition
            .borrow()
            .as_ref()
            .map(|composition| &composition.view)
            == view.as_ref()
        {
            state.composition.take();
            state.snapshot.borrow_mut().underlined = None;
            state.publish_to_view();
        }
        Ok(())
    }
}

fn update_underline(state: &State, range: Option<&ITfRange>) {
    let extent = range.and_then(|range| {
        let range = range.cast::<ITfRangeACP>().ok()?;
        let (mut start, mut length) = (0, 0);
        unsafe { range.GetExtent(&mut start, &mut length) }.ok()?;
        Some((start, start.checked_add(length)?))
    });
    if let Some((start, end)) = extent {
        let mut snapshot = state.snapshot.borrow_mut();
        if let Ok(range) = acp_range(&snapshot.text, start, end) {
            snapshot.underlined = Some(range);
        }
    }
    state.publish_to_view();
}

fn check_view(view: u32) -> Result<()> {
    if view != VIEW_COOKIE {
        return Err(E_INVALIDARG.into());
    }
    Ok(())
}

fn write_required<T>(out: *mut T, value: T) -> Result<()> {
    if out.is_null() {
        return Err(E_INVALIDARG.into());
    }
    // The COM caller provides a writable slot for the result.
    unsafe { out.write(value) };
    Ok(())
}

fn write_optional<T>(out: *mut T, value: T) {
    if !out.is_null() {
        // The COM caller provides a writable slot when this output is requested.
        unsafe { out.write(value) };
    }
}

fn input_units(text: &PCWSTR, count: u32) -> Result<&[u16]> {
    if count == 0 {
        return Ok(&[]);
    }
    if count as usize > MAX_QUESTION_BYTES || text.is_null() {
        return Err(E_INVALIDARG.into());
    }
    // The COM caller supplies exactly count UTF-16 units.
    Ok(unsafe { std::slice::from_raw_parts(text.0, count as usize) })
}

fn byte_to_acp(text: &str, byte: usize) -> i32 {
    text[..byte].encode_utf16().count() as i32
}

fn acp_range(text: &str, start: i32, end: i32) -> Result<Range<usize>> {
    if start < 0 || end < start {
        return Err(TS_E_INVALIDPOS.into());
    }
    let range = super::super::utf8_range(text, start as usize..end as usize);
    if byte_to_acp(text, range.start) != start || byte_to_acp(text, range.end) != end {
        return Err(TS_E_INVALIDPOS.into());
    }
    Ok(range)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::E_FAIL;
    use windows::Win32::System::Com::IAgileObject;

    #[implement(ITfCompositionView)]
    struct CompositionView;

    impl ITfCompositionView_Impl for CompositionView_Impl {
        fn GetOwnerClsid(&self) -> Result<GUID> {
            Ok(GUID::default())
        }

        fn GetRange(&self) -> Result<ITfRange> {
            Err(E_NOTIMPL.into())
        }
    }

    #[implement(ITextStoreACPSink, Agile = false)]
    struct LockSink(Sticky<LockContext>);

    #[derive(Clone)]
    struct LockContext {
        store: ITextStoreACP,
        composition: ITfCompositionView,
        grants: Rc<RefCell<Vec<TEXT_STORE_LOCK_FLAGS>>>,
    }

    impl ITextStoreACPSink_Impl for LockSink_Impl {
        fn OnTextChange(
            &self,
            _: TEXT_STORE_TEXT_CHANGE_FLAGS,
            _: *const TS_TEXTCHANGE,
        ) -> Result<()> {
            Err(E_FAIL.into())
        }

        fn OnSelectionChange(&self) -> Result<()> {
            Ok(())
        }

        fn OnLayoutChange(&self, _: TsLayoutCode, _: u32) -> Result<()> {
            Ok(())
        }

        fn OnStatusChange(&self, _: u32) -> Result<()> {
            Ok(())
        }

        fn OnAttrsChange(&self, _: i32, _: i32, _: u32, _: *const GUID) -> Result<()> {
            Ok(())
        }

        fn OnLockGranted(&self, flags: TEXT_STORE_LOCK_FLAGS) -> Result<()> {
            let context = self
                .0
                .try_with(Clone::clone)
                .map_err(|_| RPC_E_WRONG_THREAD)?;
            context.grants.borrow_mut().push(flags);
            unsafe {
                if flags == TS_LF_READ {
                    if context.store.GetEndACP()? != 1
                        || context.store.RequestLock(TS_LF_READWRITE.0)? != TS_S_ASYNC
                    {
                        return Err(E_FAIL.into());
                    }
                } else {
                    context.store.SetText(0, 0, 1, &[0x3042])?;
                    let sink: ITfContextOwnerCompositionSink = context.store.cast()?;
                    if !sink.OnStartComposition(&context.composition)?.as_bool() {
                        return Err(E_FAIL.into());
                    }
                }
            }
            Ok(())
        }

        fn OnStartEditTransaction(&self) -> Result<()> {
            Ok(())
        }

        fn OnEndEditTransaction(&self) -> Result<()> {
            Ok(())
        }
    }

    #[test]
    fn native_lock_upgrade_and_composition_hold_the_original_draft_until_commit() {
        let state = State::new(
            HWND::default(),
            Snapshot {
                text: "a".into(),
                anchor: 1,
                caret: 1,
                underlined: None,
            },
        );
        let store: ITextStoreACP = TextStore::new(state.clone()).into();
        let composition: ITfCompositionView = CompositionView.into();
        let grants = Rc::new(RefCell::new(Vec::new()));
        let listener: ITextStoreACPSink = LockSink(Sticky::new(LockContext {
            store: store.clone(),
            composition: composition.clone(),
            grants: grants.clone(),
        }))
        .into();
        assert_eq!(
            listener.cast::<IAgileObject>().unwrap_err().code(),
            E_NOINTERFACE
        );
        unsafe {
            assert_eq!(store.GetEndACP().unwrap_err().code(), TS_E_NOLOCK);
            store
                .AdviseSink(&ITextStoreACPSink::IID, &listener, TS_AS_TEXT_CHANGE)
                .unwrap();
            assert_eq!(store.RequestLock(TS_LF_READ.0 | TS_LF_SYNC).unwrap(), S_OK);
            store.UnadviseSink(&listener).unwrap();
        }
        assert_eq!(*grants.borrow(), [TS_LF_READ, TS_LF_READWRITE]);
        assert!(state.composing());
        assert_eq!(state.retained_draft().text, "a");
        assert_eq!(state.take_pending().unwrap().text, "あ");
        let sink: ITfContextOwnerCompositionSink = store.cast().unwrap();
        unsafe { sink.OnEndComposition(&composition) }.unwrap();
        assert!(!state.composing());
        assert_eq!(state.retained_draft().text, "あ");
    }

    #[test]
    fn text_store_rejects_off_thread_state_access() {
        let state = State::new(HWND::default(), Snapshot::default());
        let store = TextStore::new(state.clone());
        let code = std::thread::scope(|scope| {
            scope
                .spawn(|| store.state().err().unwrap().code())
                .join()
                .unwrap()
        });
        assert_eq!(code, RPC_E_WRONG_THREAD);
        assert!(Rc::ptr_eq(&store.state().unwrap(), &state));
    }

    #[test]
    fn text_store_requires_marshaling_between_apartments() {
        let store: ITextStoreACP =
            TextStore::new(State::new(HWND::default(), Snapshot::default())).into();
        assert_eq!(
            store.cast::<IAgileObject>().unwrap_err().code(),
            E_NOINTERFACE
        );
    }

    #[test]
    fn writable_ranges_reject_surrogate_splits_and_out_of_bounds_positions() {
        let text = "a🌲日";
        assert_eq!(acp_range(text, 1, 3).unwrap(), 1..5);
        assert_eq!(acp_range(text, 3, 4).unwrap(), 5..8);
        assert_eq!(acp_range(text, 1, 2).unwrap_err().code(), TS_E_INVALIDPOS);
        assert_eq!(acp_range(text, 0, 5).unwrap_err().code(), TS_E_INVALIDPOS);
    }

    #[test]
    fn replacement_offsets_and_limits_use_utf16_acp_and_utf8_storage() {
        let mut text = "x".repeat(MAX_QUESTION_BYTES - 4);
        text.push('🌲');
        let end = text.len();
        let state = State::new(
            HWND::default(),
            Snapshot {
                text,
                anchor: end,
                caret: end,
                ..Snapshot::default()
            },
        );
        assert_eq!(
            state.replace(end..end, &[0x3042]).unwrap_err().code(),
            TS_E_INVALIDPOS
        );
        let replacement = state.replace(end - 4..end, &[0x3042]).unwrap();
        assert_eq!(replacement.acpOldEnd - replacement.acpStart, 2);
        assert_eq!(replacement.acpNewEnd - replacement.acpStart, 1);
        assert!(state.take_pending().unwrap().text.ends_with('あ'));
    }
}
