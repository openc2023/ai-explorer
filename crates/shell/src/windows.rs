//! Windows 实现：CF_HDROP 剪贴板 + OLE 拖拽。

use std::ffi::{c_void, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use windows::core::{implement, PCWSTR, Ref, Result as WinResult, HRESULT};
use windows::Win32::Foundation::{
    DV_E_FORMATETC, E_NOTIMPL, HANDLE, HGLOBAL, HWND, OLE_E_ADVISENOTSUPPORTED, POINTL,
    DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS,
};
use windows::Win32::System::Com::{
    IDataObject, IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA, DATADIR_GET, DVASPECT_CONTENT,
    FORMATETC, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::{
    DoDragDrop, IDropSource, IDropSource_Impl, IDropTarget, IDropTarget_Impl, OleInitialize,
    RegisterDragDrop, RevokeDragDrop, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_MOVE, DROPEFFECT_NONE,
};
use windows::Win32::System::SystemServices::{MODIFIERKEYS_FLAGS, MK_LBUTTON, MK_SHIFT};
use windows::Win32::UI::Shell::{DragQueryFileW, SHCreateStdEnumFmtEtc, HDROP, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::{encode_hdrop, ShellError, CF_HDROP};

fn win_err(e: windows::core::Error) -> ShellError {
    ShellError::Os(format!("{e}"))
}

// `GlobalFree` / `ReleaseStgMedium` 未在 windows crate 的已启用 API 里生成，这里直接声明。
#[link(name = "kernel32")]
extern "system" {
    fn GlobalFree(hmem: *mut c_void) -> *mut c_void;
}

#[link(name = "ole32")]
extern "system" {
    fn ReleaseStgMedium(pmedium: *mut STGMEDIUM);
}

fn alloc_hglobal(bytes: &[u8]) -> WinResult<HGLOBAL> {
    unsafe {
        let hglobal = GlobalAlloc(GMEM_MOVEABLE, bytes.len())?;
        let ptr = GlobalLock(hglobal);
        if ptr.is_null() {
            return Err(windows::core::Error::from_thread());
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr as *mut u8, bytes.len());
        // GlobalUnlock 在计数归零时返回 FALSE 且 GetLastError 为 0，属正常情况。
        let _ = GlobalUnlock(hglobal);
        Ok(hglobal)
    }
}

fn free_hglobal(hglobal: HGLOBAL) {
    unsafe {
        let _ = GlobalFree(hglobal.0);
    }
}

// ---------------- 剪贴板 ----------------

struct ClipboardGuard;

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

fn open_clipboard() -> Result<ClipboardGuard, ShellError> {
    for _ in 0..10 {
        if unsafe { OpenClipboard(None) }.is_ok() {
            return Ok(ClipboardGuard);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Err(ShellError::ClipboardBusy)
}

fn extract_paths(hdrop: HDROP) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let count = unsafe { DragQueryFileW(hdrop, u32::MAX, None) };
    for index in 0..count {
        let len = unsafe { DragQueryFileW(hdrop, index, None) } as usize;
        if len == 0 {
            continue;
        }
        let mut buf = vec![0u16; len + 1];
        let got = unsafe { DragQueryFileW(hdrop, index, Some(&mut buf)) } as usize;
        if got > 0 {
            out.push(PathBuf::from(OsString::from_wide(&buf[..got])));
        }
    }
    out
}

pub fn read_clipboard_files() -> Result<Vec<PathBuf>, ShellError> {
    let _guard = open_clipboard()?;
    if unsafe { IsClipboardFormatAvailable(CF_HDROP as u32) }.is_err() {
        return Ok(Vec::new());
    }
    let handle = unsafe { GetClipboardData(CF_HDROP as u32) }.map_err(win_err)?;
    Ok(extract_paths(HDROP(handle.0)))
}

pub fn write_clipboard_files(paths: &[PathBuf]) -> Result<(), ShellError> {
    if paths.is_empty() {
        return Err(ShellError::Os("没有要写入剪贴板的文件".into()));
    }
    let bytes = encode_hdrop(paths);
    let _guard = open_clipboard()?;
    unsafe { EmptyClipboard() }.map_err(win_err)?;
    let hglobal = alloc_hglobal(&bytes).map_err(win_err)?;
    match unsafe { SetClipboardData(CF_HDROP as u32, Some(HANDLE(hglobal.0))) } {
        // 成功后所有权归系统剪贴板，不能自己释放。
        Ok(_) => Ok(()),
        Err(e) => {
            free_hglobal(hglobal);
            Err(win_err(e))
        }
    }
}

// ---------------- 默认程序打开 ----------------

pub fn open_path(path: &Path) -> Result<(), ShellError> {
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    wide.push(0);
    let result = unsafe {
        ShellExecuteW(
            None,
            PCWSTR::null(),
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if (result.0 as isize) <= 32 {
        Err(ShellError::Os(format!(
            "打开文件失败（ShellExecute 返回 {}）",
            result.0 as isize
        )))
    } else {
        Ok(())
    }
}

// ---------------- OLE 拖拽 ----------------

pub mod drag {
    use super::*;
    use std::sync::Arc;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum DropEffect {
        None,
        Copy,
        Move,
    }

    pub struct DropRegistration {
        hwnd: HWND,
        /// 注册期间由 OLE 持有引用；保留一份确保对象不被提前释放。
        _target: IDropTarget,
    }

    impl Drop for DropRegistration {
        fn drop(&mut self) {
            unsafe {
                let _ = RevokeDragDrop(self.hwnd);
            }
        }
    }

    pub fn init_ole() -> Result<(), ShellError> {
        unsafe { OleInitialize(None) }.map_err(win_err)
    }

    fn hdrop_format() -> FORMATETC {
        FORMATETC {
            cfFormat: CF_HDROP,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        }
    }

    fn paths_from_object(object: &IDataObject) -> Option<Vec<PathBuf>> {
        let format = hdrop_format();
        let mut medium = unsafe { object.GetData(&format).ok()? };
        let hdrop = HDROP(unsafe { medium.u.hGlobal }.0);
        let paths = extract_paths(hdrop);
        unsafe { ReleaseStgMedium(&mut medium) };
        Some(paths)
    }

    #[implement(IDataObject)]
    struct FileDataObject {
        paths: Vec<PathBuf>,
    }

    impl IDataObject_Impl for FileDataObject_Impl {
        fn GetData(&self, pformatetcin: *const FORMATETC) -> WinResult<STGMEDIUM> {
            let format = unsafe { &*pformatetcin };
            if format.cfFormat != CF_HDROP || format.tymed & (TYMED_HGLOBAL.0 as u32) == 0 {
                return Err(DV_E_FORMATETC.into());
            }
            let hglobal = alloc_hglobal(&encode_hdrop(&self.paths))?;
            Ok(STGMEDIUM {
                tymed: TYMED_HGLOBAL.0 as u32,
                u: STGMEDIUM_0 { hGlobal: hglobal },
                pUnkForRelease: std::mem::ManuallyDrop::new(None),
            })
        }

        fn GetDataHere(
            &self,
            _pformatetc: *const FORMATETC,
            _pmedium: *mut STGMEDIUM,
        ) -> WinResult<()> {
            Err(E_NOTIMPL.into())
        }

        fn QueryGetData(&self, pformatetc: *const FORMATETC) -> HRESULT {
            let format = unsafe { &*pformatetc };
            if format.cfFormat == CF_HDROP && format.tymed & (TYMED_HGLOBAL.0 as u32) != 0 {
                HRESULT(0)
            } else {
                DV_E_FORMATETC
            }
        }

        fn GetCanonicalFormatEtc(
            &self,
            _pformatectin: *const FORMATETC,
            _pformatetcout: *mut FORMATETC,
        ) -> HRESULT {
            E_NOTIMPL
        }

        fn SetData(
            &self,
            _pformatetc: *const FORMATETC,
            _pmedium: *const STGMEDIUM,
            _frelease: windows::core::BOOL,
        ) -> WinResult<()> {
            Err(E_NOTIMPL.into())
        }

        fn EnumFormatEtc(&self, dwdirection: u32) -> WinResult<IEnumFORMATETC> {
            if dwdirection != DATADIR_GET.0 as u32 {
                return Err(E_NOTIMPL.into());
            }
            unsafe { SHCreateStdEnumFmtEtc(&[hdrop_format()]) }
        }

        fn DAdvise(
            &self,
            _pformatetc: *const FORMATETC,
            _advf: u32,
            _padvsink: Ref<windows::Win32::System::Com::IAdviseSink>,
        ) -> WinResult<u32> {
            Err(OLE_E_ADVISENOTSUPPORTED.into())
        }

        fn DUnadvise(&self, _dwconnection: u32) -> WinResult<()> {
            Err(E_NOTIMPL.into())
        }

        fn EnumDAdvise(&self) -> WinResult<IEnumSTATDATA> {
            Err(OLE_E_ADVISENOTSUPPORTED.into())
        }
    }

    #[implement(IDropSource)]
    struct FileDropSource;

    impl IDropSource_Impl for FileDropSource_Impl {
        fn QueryContinueDrag(
            &self,
            fescapepressed: windows::core::BOOL,
            grfkeystate: MODIFIERKEYS_FLAGS,
        ) -> HRESULT {
            if fescapepressed.as_bool() {
                DRAGDROP_S_CANCEL
            } else if !grfkeystate.contains(MK_LBUTTON) {
                DRAGDROP_S_DROP
            } else {
                HRESULT(0)
            }
        }

        fn GiveFeedback(&self, _dweffect: DROPEFFECT) -> HRESULT {
            DRAGDROP_S_USEDEFAULTCURSORS
        }
    }

    #[implement(IDropTarget)]
    struct DropTarget {
        handler: Arc<dyn Fn(Vec<PathBuf>, bool) + Send + Sync>,
        pending: Mutex<Vec<PathBuf>>,
    }

    impl DropTarget {
        fn take_pending(&self) -> Vec<PathBuf> {
            self.pending.lock().map(|mut p| std::mem::take(&mut *p)).unwrap_or_default()
        }
    }

    impl IDropTarget_Impl for DropTarget_Impl {
        fn DragEnter(
            &self,
            pdataobj: Ref<IDataObject>,
            _grfkeystate: MODIFIERKEYS_FLAGS,
            _pt: &POINTL,
            pdweffect: *mut DROPEFFECT,
        ) -> WinResult<()> {
            let paths = pdataobj
                .as_ref()
                .and_then(paths_from_object)
                .unwrap_or_default();
            let usable = !paths.is_empty();
            if let Ok(mut pending) = self.pending.lock() {
                *pending = paths;
            }
            unsafe {
                *pdweffect = if usable {
                    DROPEFFECT_COPY | DROPEFFECT_MOVE
                } else {
                    DROPEFFECT_NONE
                };
            }
            Ok(())
        }

        fn DragOver(
            &self,
            _grfkeystate: MODIFIERKEYS_FLAGS,
            _pt: &POINTL,
            pdweffect: *mut DROPEFFECT,
        ) -> WinResult<()> {
            let usable = self
                .pending
                .lock()
                .map(|p| !p.is_empty())
                .unwrap_or(false);
            unsafe {
                *pdweffect = if usable {
                    DROPEFFECT_COPY | DROPEFFECT_MOVE
                } else {
                    DROPEFFECT_NONE
                };
            }
            Ok(())
        }

        fn DragLeave(&self) -> WinResult<()> {
            let _ = self.take_pending();
            Ok(())
        }

        fn Drop(
            &self,
            pdataobj: Ref<IDataObject>,
            grfkeystate: MODIFIERKEYS_FLAGS,
            _pt: &POINTL,
            pdweffect: *mut DROPEFFECT,
        ) -> WinResult<()> {
            let mut paths = self.take_pending();
            if paths.is_empty() {
                if let Some(object) = pdataobj.as_ref() {
                    paths = paths_from_object(object).unwrap_or_default();
                }
            }

            // 默认复制；按住 Shift 改为移动（与资源管理器习惯一致）。
            let moving = grfkeystate.contains(MK_SHIFT);
            let effect = if paths.is_empty() {
                DROPEFFECT_NONE
            } else if moving {
                DROPEFFECT_MOVE
            } else {
                DROPEFFECT_COPY
            };
            unsafe {
                *pdweffect = effect;
            }

            if !paths.is_empty() {
                let handler = self.handler.clone();
                // 不能把 panic 展开进 OLE 的调用栈。
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    handler(paths, moving);
                }));
            }
            Ok(())
        }
    }

    pub fn register_drop_target(
        hwnd: isize,
        handler: Arc<dyn Fn(Vec<PathBuf>, bool) + Send + Sync>,
    ) -> Result<DropRegistration, ShellError> {
        let hwnd = HWND(hwnd as *mut c_void);
        let target: IDropTarget = DropTarget {
            handler,
            pending: Mutex::new(Vec::new()),
        }
        .into();
        unsafe { RegisterDragDrop(hwnd, &target) }.map_err(win_err)?;
        Ok(DropRegistration {
            hwnd,
            _target: target,
        })
    }

    pub fn do_drag(
        _hwnd: isize,
        paths: &[PathBuf],
        allow_move: bool,
    ) -> Result<DropEffect, ShellError> {
        if paths.is_empty() {
            return Ok(DropEffect::None);
        }
        let data: IDataObject = FileDataObject {
            paths: paths.to_vec(),
        }
        .into();
        let source: IDropSource = FileDropSource.into();
        let allowed = if allow_move {
            DROPEFFECT_COPY | DROPEFFECT_MOVE
        } else {
            DROPEFFECT_COPY
        };
        let mut effect = DROPEFFECT_NONE;
        unsafe { DoDragDrop(&data, &source, allowed, &mut effect) }
            .ok()
            .map_err(win_err)?;

        Ok(if effect.0 == DROPEFFECT_MOVE.0 {
            DropEffect::Move
        } else if effect.0 == DROPEFFECT_COPY.0 {
            DropEffect::Copy
        } else {
            DropEffect::None
        })
    }
}
