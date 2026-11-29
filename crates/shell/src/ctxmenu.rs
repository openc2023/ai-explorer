//! Windows 系统右键菜单（资源管理器同款：已安装的外壳扩展、发送到、打开方式、共享……）
//! 与系统属性对话框。
//!
//! 移植来源：Keel `crates/keel-vfs/src/shell/context_menu.rs`
//! （https://github.com/Runitupshawty/keel ，提交 83d4b92，MIT OR Apache-2.0，
//! 见 docs/REFERENCES.md 与 NOTICE）。改动：去掉 anyhow 与 winit 窗口查找，改为由宿主传入
//! 主窗口句柄；错误统一为 [`ShellError`]；增加按规范动词直接调用（属性）。
//!
//! 防卡死 / 防闪退（三层）：
//! 1. **子进程隔离**：桌面程序以 `--shell-menu` 参数拉起自身的一个短命子进程来弹菜单
//!    （思路参考 Kestrel 的 Shell 扩展隔离与 MTT 的 shell_menu_worker；Kestrel 无许可证，
//!    只借思路不复制代码）。第三方扩展崩溃或挂死只杀掉子进程，主窗口与 WebView 不受影响。
//! 2. **异常护栏**：`native/guard.cpp` 以 `/EHa + catch(...)` 包住 IContextMenu 调用；
//!    本机实测有扩展在 `QueryContextMenu` 里抛未处理异常，不加护栏 Rust 会直接中止。
//! 3. **单实例 + 独立 STA 线程 + 隐藏所属窗口**：不把主窗口当 owner（跨线程 owner 会合并
//!    输入队列）；同时只允许一个菜单。菜单只在用户请求时构建，从不预取。

use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use std::ffi::c_void;

use windows::core::{w, Interface, BOOL, HRESULT, PCSTR, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    DefSubclassProc, IContextMenu, IContextMenu2, IContextMenu3, ILFindLastID, ILFree,
    IShellFolder, RemoveWindowSubclass, SHBindToParent, SHParseDisplayName, SetWindowSubclass,
    CMF_EXTENDEDVERBS, CMF_NORMAL, CMIC_MASK_PTINVOKE, CMINVOKECOMMANDINFO,
    CMINVOKECOMMANDINFOEX, GCS_VERBW, SEE_MASK_UNICODE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, CreateWindowExW, DestroyWindow, DispatchMessageW, EnumThreadWindows,
    IsWindowVisible, MsgWaitForMultipleObjects, PeekMessageW, SetWindowPos, TranslateMessage,
    MSG, PM_REMOVE, QS_ALLINPUT, SWP_NOACTIVATE, SWP_NOZORDER, WM_QUIT, WS_EX_TOOLWINDOW,
    WS_POPUP, DeleteMenu, DestroyMenu, GetCursorPos, GetMenuItemCount, GetMenuItemInfoW,
    SetForegroundWindow, TrackPopupMenuEx, HMENU, MENUITEMINFOW, MENU_ITEM_MASK, MFT_SEPARATOR,
    MF_BYPOSITION, MIIM_FTYPE, MIIM_ID, MIIM_STATE, MIIM_SUBMENU, SW_SHOWNORMAL, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, WM_DRAWITEM, WM_INITMENUPOPUP, WM_MEASUREITEM, WM_MENUCHAR,
};

use crate::ShellError;

#[link(name = "aie_shell_guard", kind = "static")]
extern "C" {
    fn aie_cm_query(cm: *mut c_void, m: HMENU, idx: u32, first: u32, last: u32, flags: u32) -> HRESULT;
    fn aie_cm_invoke(cm: *mut c_void, info: *const CMINVOKECOMMANDINFO) -> HRESULT;
    fn aie_cm_verb(cm: *mut c_void, id: usize, ty: u32, buf: *mut u8, cch: u32) -> HRESULT;
    fn aie_cm3_msg(cm: *mut c_void, msg: u32, w: WPARAM, l: LPARAM, r: *mut LRESULT) -> HRESULT;
    fn aie_cm2_msg(cm: *mut c_void, msg: u32, w: WPARAM, l: LPARAM) -> HRESULT;
}

/// 本程序自己接管的规范动词：删除（回收站 + 确认）、重命名、剪切/复制/粘贴（冲突策略与传输引擎）。
/// 属性保留给系统。
pub const FILTERED_VERBS: &[&str] = &["delete", "rename", "cut", "copy", "paste", "pastelink"];

pub fn filtered(verb: &str) -> bool {
    FILTERED_VERBS.iter().any(|v| v.eq_ignore_ascii_case(verb))
}

const FIRST: u32 = 1;
const LAST: u32 = 0x7FFF;
const SUBCLASS_ID: usize = 0x4149_4531; // "AIE1"

fn os(e: impl std::fmt::Display) -> ShellError {
    ShellError::Os(e.to_string())
}

struct Pidl(*mut ITEMIDLIST);
impl Drop for Pidl {
    fn drop(&mut self) {
        unsafe { ILFree(Some(self.0)) };
    }
}

fn wide(p: &Path) -> Result<Vec<u16>, ShellError> {
    let w: Vec<u16> = p.as_os_str().encode_wide().chain([0]).collect();
    if w[..w.len() - 1].contains(&0) {
        return Err(os("路径包含 NUL"));
    }
    Ok(w)
}

/// 外壳解析路径时会裁掉名字末尾的点和空格，`foo.` 会被当成兄弟 `foo`：拒绝。
fn trimmed_by_shell(p: &Path) -> bool {
    p.components().any(|c| {
        matches!(c, std::path::Component::Normal(n) if n.to_string_lossy().ends_with(['.', ' ']))
    })
}

struct ShellMenu {
    cm: IContextMenu,
    menu: HMENU,
    dir: Vec<u16>,
}

impl Drop for ShellMenu {
    fn drop(&mut self) {
        let _ = unsafe { DestroyMenu(self.menu) };
    }
}

impl ShellMenu {
    fn new(paths: &[PathBuf], extended: bool) -> Result<Self, ShellError> {
        let first = paths.first().ok_or_else(|| os("没有选中项"))?;
        if !paths.iter().all(|p| p.parent() == first.parent()) {
            return Err(os("系统菜单只支持同一文件夹内的项目"));
        }
        if let Some(p) = paths.iter().find(|p| trimmed_by_shell(p)) {
            return Err(os(format!("{}：名称以点或空格结尾，系统菜单无法处理", p.display())));
        }
        let dir = wide(first.parent().unwrap_or(first))?;
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let mut pidls = Vec::with_capacity(paths.len());
            for p in paths {
                let w = wide(p)?;
                let mut pidl = std::ptr::null_mut();
                SHParseDisplayName(PCWSTR(w.as_ptr()), None, &mut pidl, 0, None)
                    .map_err(|e| os(format!("{}：{e}", p.display())))?;
                pidls.push(Pidl(pidl));
            }
            let folder: IShellFolder = SHBindToParent(pidls[0].0, None).map_err(os)?;
            let children: Vec<*const ITEMIDLIST> = pidls
                .iter()
                .map(|p| ILFindLastID(p.0) as *const ITEMIDLIST)
                .collect();
            let cm: IContextMenu = folder
                .GetUIObjectOf(HWND::default(), &children, None)
                .map_err(os)?;
            let me = Self { cm, menu: CreatePopupMenu().map_err(os)?, dir };
            let flags = CMF_NORMAL | if extended { CMF_EXTENDEDVERBS } else { 0 };
            let hr = aie_cm_query(me.cm.as_raw(), me.menu, 0, FIRST, LAST, flags);
            // 扩展抛异常时菜单可能已部分构建：有条目就照常用，没有才报错。
            if hr.is_err() && count(me.menu) == 0 {
                return Err(os(format!("构建系统菜单失败：{}", hr.message())));
            }
            me.strip(me.menu);
            Ok(me)
        }
    }

    fn verb(&self, id: u32) -> Option<String> {
        if !(FIRST..=LAST).contains(&id) {
            return None;
        }
        let mut buf = [0u16; 256];
        unsafe {
            aie_cm_verb(
                self.cm.as_raw(),
                (id - FIRST) as usize,
                GCS_VERBW,
                buf.as_mut_ptr().cast(),
                buf.len() as u32,
            )
        }
        .ok()
        .ok()?;
        let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..n])).filter(|v| !v.is_empty())
    }

    fn strip(&self, menu: HMENU) {
        for i in (0..count(menu)).rev() {
            let Some(info) = item_info(menu, i) else { continue };
            if !info.hSubMenu.is_invalid() {
                self.strip(info.hSubMenu);
            } else if self.verb(info.wID).is_some_and(|v| filtered(&v)) {
                let _ = unsafe { DeleteMenu(menu, i, MF_BYPOSITION) };
            }
        }
        tidy_separators(menu);
    }

    fn popup(&self, hwnd: HWND, pt: POINT) -> Result<Option<u32>, ShellError> {
        let fwd = Forward { menu: self, cm3: self.cm.cast().ok(), cm2: self.cm.cast().ok() };
        let cmd = unsafe {
            if !SetWindowSubclass(hwnd, Some(forward), SUBCLASS_ID, &fwd as *const _ as usize)
                .as_bool()
            {
                return Err(os("SetWindowSubclass 失败"));
            }
            let _ = SetForegroundWindow(hwnd);
            let flags = (TPM_RETURNCMD | TPM_RIGHTBUTTON).0;
            let cmd = TrackPopupMenuEx(self.menu, flags, pt.x, pt.y, hwnd, None).0 as u32;
            let _ = RemoveWindowSubclass(hwnd, Some(forward), SUBCLASS_ID);
            cmd
        };
        Ok((FIRST..=LAST).contains(&cmd).then_some(cmd))
    }

    fn invoke(&self, hwnd: HWND, id: u32, pt: POINT) -> Result<(), ShellError> {
        let offset = (id - FIRST) as usize;
        self.invoke_raw(hwnd, PCSTR(offset as *const u8), PCWSTR(offset as *const u16), pt)
    }

    fn invoke_verb(&self, hwnd: HWND, verb: &str, pt: POINT) -> Result<(), ShellError> {
        let a: Vec<u8> = verb.bytes().chain([0]).collect();
        let w: Vec<u16> = verb.encode_utf16().chain([0]).collect();
        self.invoke_raw(hwnd, PCSTR(a.as_ptr()), PCWSTR(w.as_ptr()), pt)
    }

    fn invoke_raw(
        &self,
        hwnd: HWND,
        verb: PCSTR,
        verb_w: PCWSTR,
        pt: POINT,
    ) -> Result<(), ShellError> {
        let info = CMINVOKECOMMANDINFOEX {
            cbSize: std::mem::size_of::<CMINVOKECOMMANDINFOEX>() as u32,
            fMask: SEE_MASK_UNICODE | CMIC_MASK_PTINVOKE,
            hwnd,
            lpVerb: verb,
            lpVerbW: verb_w,
            lpDirectoryW: PCWSTR(self.dir.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ptInvoke: pt,
            ..Default::default()
        };
        unsafe { aie_cm_invoke(self.cm.as_raw(), &info as *const _ as *const CMINVOKECOMMANDINFO) }
            .ok()
            .map_err(os)
    }
}

struct Forward<'a> {
    menu: &'a ShellMenu,
    cm3: Option<IContextMenu3>,
    cm2: Option<IContextMenu2>,
}

/// 自绘项、延迟填充的子菜单（发送到、打开方式）只有在宿主窗口把这些消息转给扩展时才工作。
unsafe extern "system" fn forward(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    _id: usize,
    data: usize,
) -> LRESULT {
    if matches!(msg, WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR) {
        let fwd = &*(data as *const Forward);
        let mut result = LRESULT(0);
        let handled = if let Some(cm3) = &fwd.cm3 {
            aie_cm3_msg(cm3.as_raw(), msg, w, l, &mut result).is_ok()
        } else if let Some(cm2) = fwd.cm2.as_ref().filter(|_| msg != WM_MENUCHAR) {
            result = LRESULT((msg != WM_INITMENUPOPUP) as isize);
            aie_cm2_msg(cm2.as_raw(), msg, w, l).is_ok()
        } else {
            false
        };
        if msg == WM_INITMENUPOPUP {
            fwd.menu.strip(HMENU(w.0 as *mut _));
        }
        if handled {
            return result;
        }
    }
    DefSubclassProc(hwnd, msg, w, l)
}

fn count(menu: HMENU) -> u32 {
    unsafe { GetMenuItemCount(Some(menu)) }.max(0) as u32
}

fn item_info(menu: HMENU, pos: u32) -> Option<MENUITEMINFOW> {
    let mut info = MENUITEMINFOW {
        cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
        fMask: MENU_ITEM_MASK(MIIM_FTYPE.0 | MIIM_STATE.0 | MIIM_ID.0 | MIIM_SUBMENU.0),
        dwTypeData: PWSTR::null(),
        ..Default::default()
    };
    unsafe { GetMenuItemInfoW(menu, pos, true, &mut info) }.ok()?;
    Some(info)
}

fn is_separator(menu: HMENU, pos: u32) -> bool {
    item_info(menu, pos).is_some_and(|i| i.fType.0 & MFT_SEPARATOR.0 != 0)
}

fn tidy_separators(menu: HMENU) {
    let mut after_sep = true;
    for i in (0..count(menu)).rev() {
        let sep = is_separator(menu, i);
        if sep && after_sep {
            let _ = unsafe { DeleteMenu(menu, i, MF_BYPOSITION) };
            continue;
        }
        after_sep = sep;
    }
    if count(menu) > 0 && is_separator(menu, 0) {
        let _ = unsafe { DeleteMenu(menu, 0, MF_BYPOSITION) };
    }
}

fn point(at: Option<(i32, i32)>) -> POINT {
    match at {
        Some((x, y)) => POINT { x, y },
        None => {
            let mut pt = POINT::default();
            let _ = unsafe { GetCursorPos(&mut pt) };
            pt
        }
    }
}

/// 同一时刻只允许一个系统菜单线程；某个外壳扩展挂住时，后续请求直接报错而不是越堆越多。
static BUSY: AtomicBool = AtomicBool::new(false);

struct BusyGuard;
impl Drop for BusyGuard {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::Release);
    }
}

/// 在独立 STA 线程里执行 `job`：线程自带隐藏的所属窗口，不挂到主窗口上
/// （跨线程 owner 会合并输入队列，扩展卡住就会把主界面一起卡住）。
/// 调用方阻塞等待结果；扩展真挂死时这个线程被遗弃，主界面不受影响。
fn isolated<T: Send + 'static>(
    job: impl FnOnce(HWND) -> Result<T, ShellError> + Send + 'static,
) -> Result<T, ShellError> {
    if BUSY.swap(true, Ordering::AcqRel) {
        return Err(os("上一个系统菜单仍未结束（可能某个外壳扩展无响应）"));
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("shell-menu".into())
        .spawn(move || {
            let _guard = BusyGuard;
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            }
            let owner = unsafe {
                CreateWindowExW(
                    WS_EX_TOOLWINDOW,
                    w!("STATIC"),
                    w!(""),
                    WS_POPUP,
                    0,
                    0,
                    0,
                    0,
                    None,
                    None,
                    None,
                    None,
                )
            };
            let owner = match owner {
                Ok(h) => h,
                Err(e) => {
                    let _ = tx.send(Err(os(format!("创建菜单窗口失败：{e}"))));
                    return;
                }
            };
            let _ = tx.send(job(owner));
            // 有些扩展（打开方式、共享、压缩工具）在调用返回后才往本线程投递消息或弹窗：
            // 继续泵消息，直到本线程没有可见窗口且静默 2 秒，最长 10 分钟。
            pump_until_idle(owner);
            unsafe {
                let _ = DestroyWindow(owner);
            }
        })
        .map_err(|e| {
            BUSY.store(false, Ordering::Release);
            os(format!("启动菜单线程失败：{e}"))
        })?;
    rx.recv().map_err(|_| os("系统菜单线程异常退出"))?
}

fn thread_has_visible_window(skip: HWND) -> bool {
    unsafe extern "system" fn f(h: HWND, l: LPARAM) -> BOOL {
        let st = &mut *(l.0 as *mut (HWND, bool));
        if h != st.0 && IsWindowVisible(h).as_bool() {
            st.1 = true;
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut st = (skip, false);
    unsafe {
        let _ = EnumThreadWindows(GetCurrentThreadId(), Some(f), LPARAM(&mut st as *mut _ as isize));
    }
    st.1
}

fn pump_until_idle(owner: HWND) {
    let start = Instant::now();
    let mut quiet_since = Instant::now();
    while start.elapsed() < Duration::from_secs(600) {
        unsafe {
            let _ = MsgWaitForMultipleObjects(None, false, 200, QS_ALLINPUT);
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    return;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
                quiet_since = Instant::now();
            }
        }
        if thread_has_visible_window(owner) {
            quiet_since = Instant::now();
        } else if quiet_since.elapsed() > Duration::from_secs(2) {
            return;
        }
    }
}

/// 进程内弹出系统菜单（子进程里调用；也供测试）。
/// `at` 为屏幕物理像素坐标，`None` 表示鼠标位置。返回所选命令的规范动词（用户取消为 `None`）。
pub fn show_context_menu_in_process(
    paths: &[PathBuf],
    at: Option<(i32, i32)>,
    extended: bool,
) -> Result<Option<String>, ShellError> {
    let paths = paths.to_vec();
    isolated(move |owner| {
        let menu = ShellMenu::new(&paths, extended)?;
        let pt = point(at);
        unsafe {
            let _ = SetWindowPos(owner, None, pt.x, pt.y, 0, 0, SWP_NOZORDER | SWP_NOACTIVATE);
        }
        let Some(id) = menu.popup(owner, pt)? else {
            return Ok(None);
        };
        let verb = menu.verb(id);
        menu.invoke(owner, id, pt)?;
        Ok(Some(verb.unwrap_or_default()))
    })
}

/// 进程内打开系统“属性”对话框（子进程里调用）。
pub fn show_properties_in_process(paths: &[PathBuf]) -> Result<(), ShellError> {
    let paths = paths.to_vec();
    isolated(move |owner| {
        let menu = ShellMenu::new(&paths, false)?;
        menu.invoke_verb(owner, "properties", point(None))
    })
}

// ---------------- 子进程隔离 ----------------

/// 子进程参数标记：`<exe> --shell-menu <menu|props> <x|-> <y|-> <0|1> <path>...`
pub const HELPER_FLAG: &str = "--shell-menu";

/// 宿主 `main()` 最先调用：若命令行是子进程模式就执行并返回退出码，否则返回 `None`。
/// 结果写到标准输出一行：`OK <verb>` / `CANCEL` / `ERR <消息>`。
pub fn helper_main() -> Option<i32> {
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    if args.get(1).map(|a| a == HELPER_FLAG) != Some(true) || args.len() < 7 {
        return None;
    }
    let s = |i: usize| args[i].to_string_lossy().into_owned();
    let mode = s(2);
    let at = match (s(3).parse::<i32>(), s(4).parse::<i32>()) {
        (Ok(x), Ok(y)) => Some((x, y)),
        _ => None,
    };
    let extended = s(5) == "1";
    let paths: Vec<PathBuf> = args[6..].iter().map(PathBuf::from).collect();
    let out = if mode == "props" {
        show_properties_in_process(&paths).map(|_| Some("properties".to_string()))
    } else {
        show_context_menu_in_process(&paths, at, extended)
    };
    let line = match out {
        Ok(Some(v)) => format!("OK {v}"),
        Ok(None) => "CANCEL".to_string(),
        Err(e) => format!("ERR {e}"),
    };
    use std::io::Write;
    let mut so = std::io::stdout();
    let _ = writeln!(so, "{line}");
    let _ = so.flush();
    Some(0)
}

static CHILD_BUSY: AtomicBool = AtomicBool::new(false);

fn run_helper(
    mode: &str,
    paths: &[PathBuf],
    at: Option<(i32, i32)>,
    extended: bool,
) -> Result<Option<String>, ShellError> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    if paths.is_empty() {
        return Err(os("没有选中项"));
    }
    if CHILD_BUSY.swap(true, Ordering::AcqRel) {
        return Err(os("系统菜单已打开"));
    }
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            CHILD_BUSY.store(false, Ordering::Release);
        }
    }
    let _reset = Reset;
    let exe = std::env::current_exe().map_err(os)?;
    let (x, y) = at.map(|(x, y)| (x.to_string(), y.to_string())).unwrap_or(("-".into(), "-".into()));
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut child = Command::new(exe)
        .arg(HELPER_FLAG)
        .args([mode, &x, &y, if extended { "1" } else { "0" }])
        .args(paths)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| os(format!("启动菜单子进程失败：{e}")))?;
    // 让子进程的菜单能拿到前台（否则菜单弹出后点外面不消失）。
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(child.id());
    }
    let mut stdout = child.stdout.take().expect("piped");
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        use std::io::BufRead;
        let mut line = String::new();
        let _ = std::io::BufReader::new(&mut stdout).read_line(&mut line);
        let _ = tx.send(line);
    });
    // 用户可能长时间停在菜单上；超过 10 分钟视为挂死，杀掉子进程。
    let line = match rx.recv_timeout(Duration::from_secs(600)) {
        Ok(l) => l,
        Err(_) => {
            let _ = child.kill();
            return Err(os("系统菜单无响应，已结束（某个外壳扩展挂住）"));
        }
    };
    // 子进程回报后可能仍在为扩展泵消息（打开方式等），不等它；后台回收。
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    let line = line.trim();
    if let Some(v) = line.strip_prefix("OK ") {
        Ok(Some(v.to_string()))
    } else if line == "OK" {
        Ok(Some(String::new()))
    } else if line == "CANCEL" {
        Ok(None)
    } else if let Some(e) = line.strip_prefix("ERR ") {
        Err(os(e))
    } else {
        Err(os("系统菜单子进程异常退出（某个外壳扩展崩溃，已隔离）"))
    }
}

/// 在隔离子进程里弹出系统右键菜单并执行所选命令（阻塞，调用方放后台线程）。
pub fn show_context_menu(
    paths: &[PathBuf],
    at: Option<(i32, i32)>,
    extended: bool,
) -> Result<Option<String>, ShellError> {
    run_helper("menu", paths, at, extended)
}

/// 在隔离子进程里打开系统属性对话框。
pub fn show_properties(paths: &[PathBuf]) -> Result<(), ShellError> {
    run_helper("props", paths, None, false).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_own_verbs_case_insensitively() {
        assert!(filtered("Delete"));
        assert!(filtered("PASTE"));
        assert!(!filtered("properties"));
        assert!(!filtered("open"));
    }

    #[test]
    fn rejects_names_shell_would_trim() {
        assert!(trimmed_by_shell(Path::new(r"C:\a\foo.")));
        assert!(trimmed_by_shell(Path::new(r"C:\a \b")));
        assert!(!trimmed_by_shell(Path::new(r"C:\a\foo.txt")));
    }

    #[test]
    fn builds_real_menu_for_temp_file() {
        let dir = std::env::temp_dir().join("aie_ctxmenu_test");
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("probe.txt");
        std::fs::write(&f, b"x").unwrap();
        let menu = ShellMenu::new(&[f.clone()], false).expect("构建系统菜单");
        assert!(count(menu.menu) > 0, "系统菜单应有条目");
        // 被接管的动词已移除
        for i in 0..count(menu.menu) {
            if let Some(info) = item_info(menu.menu, i) {
                if let Some(v) = menu.verb(info.wID) {
                    assert!(!filtered(&v), "未过滤：{v}");
                }
            }
        }
        drop(menu);
        let _ = std::fs::remove_file(&f);
    }
}
