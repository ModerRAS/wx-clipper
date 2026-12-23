use std::mem::size_of;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DispatchMessageW,
    GetCursorPos, GetMessageW, LoadImageW, MessageBoxW, PostMessageW, PostQuitMessage,
    RegisterClassExW, RegisterWindowMessageW, SetForegroundWindow, TrackPopupMenu,
    TranslateMessage, UnregisterClassW, IMAGE_ICON, LR_DEFAULTSIZE, LR_SHARED, MB_ICONERROR, MB_OK,
    MF_CHECKED, MF_SEPARATOR, MF_STRING, MSG, SW_SHOWNORMAL, TPM_BOTTOMALIGN, TPM_RIGHTBUTTON,
    WM_APP, WM_COMMAND, WM_CONTEXTMENU, WM_DESTROY, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP,
    WNDCLASSEXW, WNDCLASS_STYLES, WS_OVERLAPPED,
};

use crate::server::AppState;

const TRAY_ID: u32 = 1;
const WM_TRAY: u32 = WM_APP + 1;
const WM_REFRESH: u32 = WM_APP + 2;
const WM_RESTART_FOR_UPDATE: u32 = WM_APP + 3;
const TRAY_CLASS: PCWSTR = w!("WxClipperTrayHost");

const ID_HOME: usize = 101;
const ID_FOLDER: usize = 102;
const ID_AUTO_CLIP: usize = 201;
const ID_POPOUT: usize = 202;
const ID_AUTOSTART: usize = 203;
const ID_AUTO_UPDATE: usize = 205;
const ID_EXIT: usize = 204;

static APP: OnceLock<Arc<AppState>> = OnceLock::new();
static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);
static TRAY_ICON: AtomicIsize = AtomicIsize::new(0);
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

fn state() -> Option<&'static Arc<AppState>> {
    APP.get()
}

fn refresh_icon() {
    if let Some(raw) = TRAY_HWND.load(Ordering::Relaxed).checked_nonzero() {
        update_icon(hwnd_from_raw(raw));
    }
}

fn hwnd_from_raw(raw: isize) -> HWND {
    HWND(raw as *mut core::ffi::c_void)
}

/// 由 HTTP 设置接口调用：配置变化后刷新托盘提示。
pub fn notify_changed() {
    let raw = TRAY_HWND.load(Ordering::Relaxed);
    if raw != 0 {
        unsafe {
            let _ = PostMessageW(Some(hwnd_from_raw(raw)), WM_REFRESH, WPARAM(0), LPARAM(0));
        }
    }
}

fn tip_text(state: &AppState) -> String {
    let auto = state.auto_clip_enabled.load(Ordering::Relaxed);
    let pop = state.popout_enabled.load(Ordering::Relaxed);
    if pop {
        format!(
            "wx-clipper · 网页外弹：开（自动剪藏{}）",
            if auto { "暂停" } else { "关闭" }
        )
    } else {
        format!(
            "wx-clipper · 自动剪藏：{} · 网页外弹：关",
            if auto { "开" } else { "关" }
        )
    }
}

fn fill_notify(hwnd: HWND, flags: u32) -> NOTIFYICONDATAW {
    let mut data = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ID,
        uFlags: windows::Win32::UI::Shell::NOTIFY_ICON_DATA_FLAGS(flags),
        uCallbackMessage: WM_TRAY,
        ..Default::default()
    };
    data.hIcon = windows::Win32::UI::WindowsAndMessaging::HICON(
        TRAY_ICON.load(Ordering::Relaxed) as *mut core::ffi::c_void
    );
    if let Some(state) = state() {
        let tip = tip_text(state);
        for (slot, unit) in data.szTip.iter_mut().zip(tip.encode_utf16()) {
            *slot = unit;
        }
    }
    data
}

fn add_icon(hwnd: HWND) -> bool {
    let data = fill_notify(hwnd, NIF_MESSAGE.0 | NIF_ICON.0 | NIF_TIP.0);
    unsafe { Shell_NotifyIconW(NIM_ADD, &data).as_bool() }
}

fn update_icon(hwnd: HWND) {
    let data = fill_notify(hwnd, NIF_TIP.0);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
    }
}

fn remove_icon(hwnd: HWND) {
    let data = fill_notify(hwnd, 0);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &data);
    }
}

fn open_home() {
    let Some(state) = state() else { return };
    let url = state.origin.clone();
    let wide: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(wide.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        );
    }
}

pub fn show_error(message: &str) {
    let text: Vec<u16> = message.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        // 顶层错误框只需要短暂提示，不依赖托盘是否已经创建成功。
        let _ = MessageBoxW(
            None,
            PCWSTR(text.as_ptr()),
            w!("wx-clipper"),
            MB_OK | MB_ICONERROR,
        );
    }
}

fn open_folder() {
    let Some(state) = state() else { return };
    let _ = std::process::Command::new("explorer.exe")
        .arg(&state.output)
        .spawn();
}

/// 由更新线程在下载校验完成且剪藏空闲时请求；真正的安装发生在优雅退出之后。
pub fn request_update_restart() -> bool {
    let Some(hwnd) = TRAY_HWND.load(Ordering::Relaxed).checked_nonzero() else {
        return false;
    };
    unsafe {
        PostMessageW(
            Some(hwnd_from_raw(hwnd)),
            WM_RESTART_FOR_UPDATE,
            WPARAM(0),
            LPARAM(0),
        )
        .is_ok()
    }
}

fn show_menu(hwnd: HWND) {
    let Some(state) = state() else { return };
    let auto = state.auto_clip_enabled.load(Ordering::Relaxed);
    let pop = state.popout_enabled.load(Ordering::Relaxed);
    let autostart = crate::autostart::enabled_for(&state.addr, &state.output);
    let auto_update = state.auto_update_enabled.load(Ordering::Relaxed);
    let build = || -> windows::core::Result<()> {
        unsafe {
            let menu = CreatePopupMenu()?;
            let checked = |on: bool| if on { MF_CHECKED } else { MF_STRING };
            let _ = AppendMenuW(menu, MF_STRING, ID_HOME, w!("打开剪藏页面"));
            let _ = AppendMenuW(menu, MF_STRING, ID_FOLDER, w!("打开剪藏文件夹"));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(
                menu,
                checked(auto),
                ID_AUTO_CLIP,
                w!("自动剪藏公众号文章（外弹开启时暂停）"),
            );
            let _ = AppendMenuW(menu, checked(pop), ID_POPOUT, w!("网页外弹到默认浏览器"));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, checked(autostart), ID_AUTOSTART, w!("登录后自动启动"));
            let _ = AppendMenuW(
                menu,
                checked(auto_update),
                ID_AUTO_UPDATE,
                w!("自动更新（后台检查、下载并重启安装）"),
            );
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, ID_EXIT, w!("退出 wx-clipper"));
            let mut point = POINT::default();
            let _ = GetCursorPos(&mut point);
            let _ = SetForegroundWindow(hwnd);
            let _ = TrackPopupMenu(
                menu,
                TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
                point.x,
                point.y,
                None,
                hwnd,
                None,
            );
            let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);
            Ok(())
        }
    };
    let _ = build();
}

fn handle_command(id: usize) {
    let Some(state) = state() else { return };
    match id {
        ID_HOME => open_home(),
        ID_FOLDER => open_folder(),
        ID_AUTO_CLIP => {
            let new = !state.auto_clip_enabled.load(Ordering::Relaxed);
            match state.persist_settings(new, state.popout_enabled.load(Ordering::Relaxed)) {
                Ok(()) => refresh_icon(),
                Err(err) => show_error(&format!("保存自动剪藏设置失败：{err}")),
            }
        }
        ID_POPOUT => {
            let new = !state.popout_enabled.load(Ordering::Relaxed);
            match state.persist_settings(state.auto_clip_enabled.load(Ordering::Relaxed), new) {
                Ok(()) => refresh_icon(),
                Err(err) => show_error(&format!("保存网页外弹设置失败：{err}")),
            }
        }
        ID_AUTOSTART => {
            let result = if crate::autostart::enabled_for(&state.addr, &state.output) {
                crate::autostart::uninstall().map(|_| ())
            } else {
                crate::autostart::install(&state.addr, &state.output).map(|_| ())
            };
            match result {
                Ok(()) => refresh_icon(),
                Err(err) => show_error(&format!("修改登录后自动启动失败：{err}")),
            }
        }
        ID_AUTO_UPDATE => {
            let new = !state.auto_update_enabled.load(Ordering::Relaxed);
            match state.persist_auto_update(new) {
                Ok(()) => refresh_icon(),
                Err(err) => show_error(&format!("保存自动更新设置失败：{err}")),
            }
        }
        ID_EXIT => unsafe { PostQuitMessage(0) },
        _ => {}
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_TRAY => {
            let mouse = (lparam.0 as u32) & 0xffff;
            if mouse == WM_RBUTTONUP || mouse == WM_CONTEXTMENU {
                show_menu(hwnd);
            } else if mouse == WM_LBUTTONUP {
                open_home();
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            handle_command(wparam.0 & 0xffff);
            LRESULT(0)
        }
        WM_REFRESH => {
            update_icon(hwnd);
            LRESULT(0)
        }
        WM_RESTART_FOR_UPDATE => {
            if crate::update::approve_restart() {
                unsafe { PostQuitMessage(0) };
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            remove_icon(hwnd);
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => {
            let created = TASKBAR_CREATED.load(Ordering::Relaxed);
            if created != 0 && msg == created {
                add_icon(hwnd);
                update_icon(hwnd);
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
    }
}

trait NonZeroIsize {
    fn checked_nonzero(self) -> Option<isize>;
}
impl NonZeroIsize for isize {
    fn checked_nonzero(self) -> Option<isize> {
        if self != 0 {
            Some(self)
        } else {
            None
        }
    }
}

/// 在调用线程运行托盘消息循环；HTTP 服务由调用方放入 tokio runtime。
pub fn run(state: Arc<AppState>) -> Result<(), String> {
    if APP.set(state).is_err() {
        return Err("托盘状态已经初始化".into());
    }
    unsafe {
        let module = GetModuleHandleW(None).map_err(|err| err.to_string())?;
        let instance = HINSTANCE(module.0);
        let icon_handle = LoadImageW(
            Some(instance),
            PCWSTR(std::ptr::without_provenance(1)),
            IMAGE_ICON,
            0,
            0,
            LR_DEFAULTSIZE | LR_SHARED,
        )
        .map_err(|err| format!("无法加载应用图标：{err}"))?;
        let hicon = windows::Win32::UI::WindowsAndMessaging::HICON(icon_handle.0);
        TRAY_ICON.store(hicon.0 as isize, Ordering::Relaxed);
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: WNDCLASS_STYLES(0),
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: instance,
            hIcon: hicon,
            hCursor: Default::default(),
            hbrBackground: Default::default(),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: TRAY_CLASS,
            hIconSm: hicon,
        };
        if RegisterClassExW(&class) == 0 {
            return Err("无法注册托盘窗口类".into());
        }
        let hwnd = CreateWindowExW(
            Default::default(),
            TRAY_CLASS,
            w!("wx-clipper"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        )
        .map_err(|err| format!("无法创建托盘窗口：{err}"))?;
        let taskbar = RegisterWindowMessageW(w!("TaskbarCreated"));
        TASKBAR_CREATED.store(taskbar, Ordering::Relaxed);
        TRAY_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
        if !add_icon(hwnd) {
            return Err("无法添加托盘图标".into());
        }
        let mut message = MSG::default();
        loop {
            let result = GetMessageW(&mut message, None, 0, 0);
            if result.0 <= 0 {
                break;
            }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        remove_icon(hwnd);
        // 图标句柄来自可执行文件的共享资源（LR_SHARED），不应 DestroyIcon。
        TRAY_HWND.store(0, Ordering::Relaxed);
        let _ = UnregisterClassW(TRAY_CLASS, Some(instance));
    }
    Ok(())
}
