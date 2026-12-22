//! OLE drag and drop. Shelf entries are references to paths on disk.
use std::cell::{Cell, RefCell};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use windows::core::{implement, Error, Result, HRESULT};
use windows::Win32::Foundation::{BOOL, E_NOTIMPL, HWND, POINTL, S_OK, DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS};
use windows::Win32::System::Com::*;
use windows::Win32::System::Ole::*;
use windows::Win32::System::SystemServices::{MODIFIERKEYS_FLAGS, MK_LBUTTON};
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

const HDROP_FORMAT: u16 = 15;
#[derive(Default)]
struct ShelfStore {
    items: Option<Vec<PathBuf>>,
    error: Option<&'static str>,
}

impl ShelfStore {
    fn open(&mut self, path: &Path) {
        match crate::kept::load(path) {
            Ok(items) => {
                self.items = Some(items);
                self.error = None;
            }
            Err(err) => {
                crate::logger::warn(format!("file_shelf: {err}"));
                self.items = None;
                self.error = Some("Could not read File Shelf");
            }
        }
    }

    fn update(&mut self, path: &Path, change: impl FnOnce(&mut Vec<PathBuf>)) -> bool {
        let Some(current) = self.items.as_ref() else {
            self.error = Some("Could not read File Shelf");
            return false;
        };
        let mut next = current.clone();
        change(&mut next);
        if let Err(err) = crate::kept::save(path, &next) {
            crate::logger::warn(format!("file_shelf: {err}"));
            self.error = Some("Could not save File Shelf");
            return false;
        }
        self.items = Some(next);
        self.error = None;
        true
    }
}

thread_local! {
    static SHELF: RefCell<ShelfStore> = const { RefCell::new(ShelfStore { items: None, error: None }) };
    static WINDOW: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
    static OLE_READY: Cell<bool> = const { Cell::new(false) };
}
fn path() -> PathBuf { crate::config::config_dir().join("shelf.json") }
pub fn items() -> Vec<PathBuf> { SHELF.with(|s| s.borrow().items.clone().unwrap_or_default()) }
pub fn error() -> Option<&'static str> { SHELF.with(|s| s.borrow().error) }

pub fn init() {
    OLE_READY.set(unsafe { OleInitialize(None) }.is_ok());
}
pub fn shutdown() {
    close();
    if OLE_READY.replace(false) { unsafe { OleUninitialize(); } }
}

fn load_from(file: &Path) {
    SHELF.with(|s| s.borrow_mut().open(file));
}

pub fn open(hwnd: HWND) {
    load_from(&path());
    if OLE_READY.get() && WINDOW.get().is_invalid() {
        let target: IDropTarget = ShelfTarget { accept: Cell::new(false) }.into();
        if unsafe { RegisterDragDrop(hwnd, &target) }.is_ok() { WINDOW.set(hwnd); }
    }
}

pub fn close() {
    let hwnd = WINDOW.replace(HWND::default());
    if !hwnd.is_invalid() { let _ = unsafe { RevokeDragDrop(hwnd) }; }
    SHELF.with(|s| *s.borrow_mut() = ShelfStore::default());
}

fn format(kind: u16) -> FORMATETC {
    FORMATETC { cfFormat: kind, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0,
        lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 }
}

pub fn dropped_paths(data: &IDataObject) -> Vec<PathBuf> {
    let Ok(mut medium) = (unsafe { data.GetData(&format(HDROP_FORMAT)) }) else { return Vec::new() };
    let mut paths = Vec::new();
    unsafe {
        if medium.tymed == TYMED_HGLOBAL.0 as u32 {
            let drop = HDROP(medium.u.hGlobal.0);
            let count = DragQueryFileW(drop, u32::MAX, None).min(128);
            for i in 0..count {
                let len = DragQueryFileW(drop, i, None).min(32_767);
                let mut value = vec![0; len as usize + 1];
                let read = DragQueryFileW(drop, i, Some(&mut value));
                if read > 0 && read <= len {
                    let path = PathBuf::from(std::ffi::OsString::from_wide(&value[..read as usize]));
                    if path.is_absolute() { paths.push(path); }
                }
            }
        }
        ReleaseStgMedium(&mut medium);
    }
    paths
}

#[implement(IDropTarget)]
struct ShelfTarget { accept: Cell<bool> }
impl IDropTarget_Impl for ShelfTarget_Impl {
    fn DragEnter(&self, data: Option<&IDataObject>, _: MODIFIERKEYS_FLAGS, _: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        let ready = SHELF.with(|s| s.borrow().items.is_some());
        self.accept.set(ready && data.is_some_and(|d| unsafe { d.QueryGetData(&format(HDROP_FORMAT)).is_ok() }));
        self.DragOver(MODIFIERKEYS_FLAGS(0), &POINTL::default(), effect)
    }
    fn DragOver(&self, _: MODIFIERKEYS_FLAGS, _: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        if let Some(effect) = unsafe { effect.as_mut() } {
            *effect = if self.accept.get() && effect.0 & DROPEFFECT_COPY.0 != 0 { DROPEFFECT_COPY } else { DROPEFFECT_NONE };
        }
        Ok(())
    }
    fn DragLeave(&self) -> Result<()> { self.accept.set(false); Ok(()) }
    fn Drop(&self, data: Option<&IDataObject>, _: MODIFIERKEYS_FLAGS, _: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        let paths = data.map(dropped_paths).unwrap_or_default();
        let saved = !paths.is_empty() && update(|list| {
            for path in paths {
                if list.len() == 200 { break; }
                if !list.contains(&path) { list.push(path); }
            }
        });
        if let Some(effect) = unsafe { effect.as_mut() } {
            *effect = if saved { DROPEFFECT_COPY } else { DROPEFFECT_NONE };
        }
        self.accept.set(false);
        crate::island::redraw_tab();
        Ok(())
    }
}

fn update_at(file: &Path, change: impl FnOnce(&mut Vec<PathBuf>)) -> bool {
    SHELF.with(|s| s.borrow_mut().update(file, change))
}

fn update(change: impl FnOnce(&mut Vec<PathBuf>)) -> bool {
    update_at(&path(), change)
}

pub fn clear() {
    update(Vec::clear);
}

pub fn remove(index: usize) {
    update(|list| { if index < list.len() { list.remove(index); } });
}

#[implement(IDropSource)]
struct Source;
impl IDropSource_Impl for Source_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        if escape.as_bool() { DRAGDROP_S_CANCEL }
        else if keys.0 & MK_LBUTTON.0 == 0 { DRAGDROP_S_DROP }
        else { S_OK }
    }
    fn GiveFeedback(&self, _: DROPEFFECT) -> HRESULT { DRAGDROP_S_USEDEFAULTCURSORS }
}

#[implement(IDataObject)]
struct Data { kind: u16, bytes: Vec<u8> }
impl IDataObject_Impl for Data_Impl {
    fn GetData(&self, fmt: *const FORMATETC) -> Result<STGMEDIUM> {
        self.QueryGetData(fmt).ok()?;
        let handle = crate::clipboard::global_bytes(&self.bytes).ok_or_else(|| Error::from(E_NOTIMPL))?;
        Ok(STGMEDIUM { tymed: TYMED_HGLOBAL.0 as u32, u: STGMEDIUM_0 { hGlobal: handle }, ..STGMEDIUM::default() })
    }
    fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> Result<()> { E_NOTIMPL.ok() }
    fn QueryGetData(&self, fmt: *const FORMATETC) -> HRESULT {
        if unsafe { fmt.as_ref() }.is_some_and(|f| f.cfFormat == self.kind && f.tymed & TYMED_HGLOBAL.0 as u32 != 0) {
            S_OK
        } else { E_NOTIMPL }
    }
    fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, _: *mut FORMATETC) -> HRESULT { E_NOTIMPL }
    fn SetData(&self, _: *const FORMATETC, _: *const STGMEDIUM, _: BOOL) -> Result<()> { E_NOTIMPL.ok() }
    fn EnumFormatEtc(&self, direction: u32) -> Result<IEnumFORMATETC> {
        if direction != 1 { return Err(Error::from(E_NOTIMPL)); }
        unsafe { windows::Win32::UI::Shell::SHCreateStdEnumFmtEtc(&[format(self.kind)]) }
    }
    fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Option<&IAdviseSink>) -> Result<u32> { Err(Error::from(E_NOTIMPL)) }
    fn DUnadvise(&self, _: u32) -> Result<()> { E_NOTIMPL.ok() }
    fn EnumDAdvise(&self) -> Result<IEnumSTATDATA> { Err(Error::from(E_NOTIMPL)) }
}

pub fn drag_bytes(kind: u32, bytes: Vec<u8>, move_files: bool) {
    if !OLE_READY.get() { return; }
    let Ok(kind) = u16::try_from(kind) else { return };
    let data: IDataObject = Data { kind, bytes }.into();
    let source: IDropSource = Source.into();
    let mut performed = DROPEFFECT_NONE;
    let allowed = if move_files { DROPEFFECT_MOVE } else { DROPEFFECT_COPY };
    let _ = unsafe { DoDragDrop(&data, &source, allowed, &mut performed) };
}

pub fn drag_files(files: &[PathBuf], move_files: bool) {
    let files: Vec<&PathBuf> = files.iter().filter(|path| path.exists()).collect();
    if files.is_empty() { return; }
    // DROPFILES: a header, then the absolute paths, each and the list NUL terminated, in UTF-16.
    let mut bytes = Vec::new();
    for word in [20u32, 0, 0, 0, 1] { bytes.extend(word.to_le_bytes()); }
    for file in files {
        bytes.extend(file.as_os_str().encode_wide().chain([0]).flat_map(u16::to_le_bytes));
    }
    bytes.extend([0, 0]);
    drag_bytes(u32::from(HDROP_FORMAT), bytes, move_files);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;

    #[test]
    fn transient_read_error_does_not_overwrite_existing_shelf() {
        let dir = std::env::temp_dir().join(format!("margin-shelf-a1-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("shelf.json");
        let existing = vec![PathBuf::from(r"C:\keep.txt")];
        crate::kept::save(&file, &existing).unwrap();

        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&file)
            .unwrap();
        load_from(&file);
        drop(lock);

        assert_eq!(error(), Some("Could not read File Shelf"));
        assert!(!update_at(&file, |list| list.push(PathBuf::from(r"C:\new.txt"))));
        let on_disk: Vec<PathBuf> = crate::kept::load(&file).unwrap();
        assert_eq!(on_disk, existing);

        load_from(&file);
        assert_eq!(error(), None);
        assert_eq!(items(), existing);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
