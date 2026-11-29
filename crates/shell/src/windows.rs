//! Windows 实现：CF_HDROP 剪贴板 + OLE 拖拽。

use std::ffi::{c_void, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use windows::core::{implement, PCWSTR, Ref, Result as WinResult, HRESULT};
use windows::Win32::Foundation::{
    DV_E_FORMATETC, E_NOTIMPL, HANDLE, HGLOBAL, HWND, OLE_E_ADVISENOTSUPPORTED, POINTL, POINT,
    DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS,
};
use windows::Win32::System::Com::{
    IDataObject, IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA, DATADIR_GET, DVASPECT_CONTENT,
    FORMATETC, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::{
    DoDragDrop, IDropSource, IDropSource_Impl, IDropTarget, IDropTarget_Impl, OleInitialize,
    RegisterDragDrop, RevokeDragDrop, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_MOVE, DROPEFFECT_NONE,
};
use windows::Win32::System::SystemServices::{MODIFIERKEYS_FLAGS, MK_LBUTTON, MK_SHIFT};
use windows::Win32::UI::Shell::{DragQueryFileW, SHCreateStdEnumFmtEtc, HDROP, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::{encode_hdrop, ClipboardContent, ShellError, CF_HDROP};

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

const CFSTR_PREFERREDDROPEFFECT: &str = "Preferred DropEffect";

/// "Preferred DropEffect" 的注册格式；0 表示注册失败。
fn preferred_effect_format() -> u16 {
    static FORMAT: OnceLock<u16> = OnceLock::new();
    *FORMAT.get_or_init(|| {
        let wide: Vec<u16> = CFSTR_PREFERREDDROPEFFECT
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let id = unsafe { RegisterClipboardFormatW(PCWSTR(wide.as_ptr())) };
        id as u16
    })
}

fn read_effect_lock() -> bool {
    let format = preferred_effect_format();
    if format == 0 || unsafe { IsClipboardFormatAvailable(format as u32) }.is_err() {
        return false;
    }
    let Ok(handle) = (unsafe { GetClipboardData(format as u32) }) else {
        return false;
    };
    let hglobal = HGLOBAL(handle.0);
    let ptr = unsafe { GlobalLock(hglobal) } as *const u32;
    if ptr.is_null() {
        return false;
    }
    let value = unsafe { *ptr };
    let _ = unsafe { GlobalUnlock(hglobal) };
    value & DROPEFFECT_MOVE.0 != 0
}

pub fn read_clipboard() -> Result<ClipboardContent, ShellError> {
    let _guard = open_clipboard()?;
    if unsafe { IsClipboardFormatAvailable(CF_HDROP as u32) }.is_err() {
        return Ok(ClipboardContent {
            paths: Vec::new(),
            moving: false,
        });
    }
    let handle = unsafe { GetClipboardData(CF_HDROP as u32) }.map_err(win_err)?;
    Ok(ClipboardContent {
        paths: extract_paths(HDROP(handle.0)),
        moving: read_effect_lock(),
    })
}

pub fn read_clipboard_files() -> Result<Vec<PathBuf>, ShellError> {
    Ok(read_clipboard()?.paths)
}

pub fn write_clipboard_files(paths: &[PathBuf]) -> Result<(), ShellError> {
    write_clipboard_files_effect(paths, false)
}

pub fn write_clipboard_files_effect(paths: &[PathBuf], moving: bool) -> Result<(), ShellError> {
    if paths.is_empty() {
        return Err(ShellError::Os("没有要写入剪贴板的文件".into()));
    }
    let bytes = encode_hdrop(paths);
    let _guard = open_clipboard()?;
    unsafe { EmptyClipboard() }.map_err(win_err)?;
    let hglobal = alloc_hglobal(&bytes).map_err(win_err)?;
    if let Err(e) = unsafe { SetClipboardData(CF_HDROP as u32, Some(HANDLE(hglobal.0))) } {
        free_hglobal(hglobal);
        return Err(win_err(e));
    }
    // 最佳努力写入 Preferred DropEffect；即使失败，CF_HDROP 仍然可用。
    let format = preferred_effect_format();
    if format != 0 {
        let effect = if moving {
            DROPEFFECT_MOVE.0
        } else {
            DROPEFFECT_COPY.0
        };
        if let Ok(effect_global) = alloc_hglobal(&effect.to_le_bytes()) {
            if unsafe { SetClipboardData(format as u32, Some(HANDLE(effect_global.0))) }.is_err() {
                free_hglobal(effect_global);
            }
        }
    }
    Ok(())
}

// ---------------- 默认程序打开 ----------------

pub fn open_path(path: &Path) -> Result<(), ShellError> {
    // ShellExecute 会加载文件关联的外壳扩展，可能很慢甚至挂住：放到独立 STA 线程，
    // 最多等 3 秒拿结果，超时就当作已在后台启动，绝不拖住调用方。
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    wide.push(0);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("shell-open".into())
        .spawn(move || {
            unsafe {
                let _ = windows::Win32::System::Com::CoInitializeEx(
                    None,
                    windows::Win32::System::Com::COINIT_APARTMENTTHREADED
                        | windows::Win32::System::Com::COINIT_DISABLE_OLE1DDE,
                );
            }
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
            let _ = tx.send(result.0 as isize);
        })
        .map_err(|e| ShellError::Os(format!("启动打开线程失败：{e}")))?;
    match rx.recv_timeout(Duration::from_secs(3)) {
        Ok(code) if code <= 32 => Err(ShellError::Os(format!(
            "打开文件失败（ShellExecute 返回 {code}）"
        ))),
        _ => Ok(()),
    }
}

// ---------------- 一次性提权子进程 ----------------

/// 以管理员身份运行本程序自身（弹 UAC），等待其退出并返回退出码。
/// 只用于“建立全盘索引”这类一次性任务：主程序始终保持普通权限。
pub fn run_self_elevated(args: &[String], timeout: Duration) -> Result<u32, ShellError> {
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{GetExitCodeProcess, TerminateProcess, WaitForSingleObject};
    use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    let exe = std::env::current_exe().map_err(|e| ShellError::Os(e.to_string()))?;
    let wexe: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
    let line = args
        .iter()
        .map(|a| format!("\"{}\"", a.replace('"', "")))
        .collect::<Vec<_>>()
        .join(" ");
    let wargs: Vec<u16> = line.encode_utf16().chain([0]).collect();
    let verb: Vec<u16> = "runas".encode_utf16().chain([0]).collect();
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(wexe.as_ptr()),
        lpParameters: PCWSTR(wargs.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info) }
        .map_err(|e| ShellError::Os(format!("未获得管理员授权：{e}")))?;
    let h = info.hProcess;
    if h.is_invalid() {
        return Err(ShellError::Os("提权进程句柄无效".into()));
    }
    let ms = timeout.as_millis().min(u32::MAX as u128) as u32;
    let waited = unsafe { WaitForSingleObject(h, ms) };
    let mut code = 1u32;
    if waited == WAIT_OBJECT_0 {
        let _ = unsafe { GetExitCodeProcess(h, &mut code) };
    } else {
        let _ = unsafe { TerminateProcess(h, 1) };
    }
    let _ = unsafe { CloseHandle(h) };
    if waited != WAIT_OBJECT_0 {
        return Err(ShellError::Os("提权任务超时，已结束".into()));
    }
    Ok(code)
}

// ---------------- 在资源管理器中显示 ----------------

pub fn reveal_in_explorer(path: &Path) -> Result<(), ShellError> {
    std::process::Command::new("explorer.exe")
        .arg(format!("/select,{}", path.display()))
        .spawn()
        .map(|_| ())
        .map_err(|e| ShellError::Os(format!("打开资源管理器失败：{e}")))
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

    fn effect_format() -> u16 {
        super::preferred_effect_format()
    }

    fn effect_format_etc() -> Option<FORMATETC> {
        let format = effect_format();
        if format == 0 {
            return None;
        }
        Some(FORMATETC {
            cfFormat: format,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        })
    }

    fn paths_from_object(object: &IDataObject) -> Option<Vec<PathBuf>> {
        let format = hdrop_format();
        let mut medium = unsafe { object.GetData(&format).ok()? };
        let hdrop = HDROP(unsafe { medium.u.hGlobal }.0);
        let paths = extract_paths(hdrop);
        unsafe { ReleaseStgMedium(&mut medium) };
        Some(paths)
    }

    /// 读取拖拽源声明的 Preferred DropEffect；true = 移动。
    fn moving_from_object(object: &IDataObject) -> Option<bool> {
        let format = effect_format_etc()?;
        let mut medium = unsafe { object.GetData(&format).ok()? };
        let hglobal = unsafe { medium.u.hGlobal };
        let ptr = unsafe { GlobalLock(hglobal) } as *const u32;
        let moving = if ptr.is_null() {
            None
        } else {
            Some(unsafe { *ptr } & DROPEFFECT_MOVE.0 != 0)
        };
        if !ptr.is_null() {
            let _ = unsafe { GlobalUnlock(hglobal) };
        }
        unsafe { ReleaseStgMedium(&mut medium) };
        moving
    }

    #[implement(IDataObject)]
    struct FileDataObject {
        paths: Vec<PathBuf>,
        moving: bool,
    }

    impl IDataObject_Impl for FileDataObject_Impl {
        fn GetData(&self, pformatetcin: *const FORMATETC) -> WinResult<STGMEDIUM> {
            let format = unsafe { &*pformatetcin };
            if format.tymed & (TYMED_HGLOBAL.0 as u32) == 0 {
                return Err(DV_E_FORMATETC.into());
            }
            let bytes = if format.cfFormat == CF_HDROP {
                encode_hdrop(&self.paths)
            } else if format.cfFormat == effect_format() && format.cfFormat != 0 {
                let effect = if self.moving {
                    DROPEFFECT_MOVE.0
                } else {
                    DROPEFFECT_COPY.0
                };
                effect.to_le_bytes().to_vec()
            } else {
                return Err(DV_E_FORMATETC.into());
            };
            let hglobal = alloc_hglobal(&bytes)?;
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
            let supported = format.tymed & (TYMED_HGLOBAL.0 as u32) != 0
                && (format.cfFormat == CF_HDROP
                    || (effect_format() != 0 && format.cfFormat == effect_format()));
            if supported {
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
            let mut formats = vec![hdrop_format()];
            if let Some(effect) = effect_format_etc() {
                formats.push(effect);
            }
            unsafe { SHCreateStdEnumFmtEtc(&formats) }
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
        hwnd: HWND,
        handler: Arc<dyn Fn(Vec<PathBuf>, bool, i32, i32) + Send + Sync>,
        pending: Mutex<Vec<PathBuf>>,
    }

    fn client_point(hwnd: HWND, pt: &POINTL) -> (i32, i32) {
        let mut point = POINT { x: pt.x, y: pt.y };
        unsafe {
            let _ = ScreenToClient(hwnd, &mut point);
        }
        (point.x, point.y)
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
            pt: &POINTL,
            pdweffect: *mut DROPEFFECT,
        ) -> WinResult<()> {
            let mut paths = self.take_pending();
            if paths.is_empty() {
                if let Some(object) = pdataobj.as_ref() {
                    paths = paths_from_object(object).unwrap_or_default();
                }
            }

            // 拖拽源声明了 Preferred DropEffect 就按它执行；否则退回 Shift=移动。
            let moving = pdataobj
                .as_ref()
                .and_then(moving_from_object)
                .unwrap_or_else(|| grfkeystate.contains(MK_SHIFT));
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
                let (x, y) = client_point(self.hwnd, pt);
                // 不能把 panic 展开进 OLE 的调用栈。
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    handler(paths, moving, x, y);
                }));
            }
            Ok(())
        }
    }

    pub fn register_drop_target(
        hwnd: isize,
        handler: Arc<dyn Fn(Vec<PathBuf>, bool, i32, i32) + Send + Sync>,
    ) -> Result<DropRegistration, ShellError> {
        let hwnd = HWND(hwnd as *mut c_void);
        let target: IDropTarget = DropTarget {
            hwnd,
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
        moving: bool,
    ) -> Result<DropEffect, ShellError> {
        if paths.is_empty() {
            return Ok(DropEffect::None);
        }
        let data: IDataObject = FileDataObject {
            paths: paths.to_vec(),
            moving,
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
