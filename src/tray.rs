// SPDX-License-Identifier: MIT

use std::io;
use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::thread;

use windows_sys::Win32::Foundation::{HWND, INVALID_HANDLE_VALUE, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::Console::{
    ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForSystem, GetDpiForWindow,
    GetSystemMetricsForDpi, SetThreadDpiAwarenessContext,
};
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETFOCUS,
    NIM_SETVERSION, NOTIFYICON_VERSION_4, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu,
    DestroyWindow, DispatchMessageW, FindWindowW, GWLP_USERDATA, GetCursorPos, GetMessageW,
    GetWindowLongPtrW, HICON, IMAGE_ICON, LoadImageW, MB_ICONERROR, MB_OK, MF_CHECKED,
    MF_SEPARATOR, MF_STRING, MSG, MessageBoxW, PostMessageW, PostQuitMessage, RegisterClassW,
    RegisterWindowMessageW, SM_CXSMICON, SM_CYSMICON, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
    SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, TPM_NONOTIFY, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WM_APP, WM_CLOSE, WM_CONTEXTMENU,
    WM_DPICHANGED, WM_NULL, WNDCLASSW, WS_OVERLAPPED,
};
use windows_sys::w;

use crate::autostart;

const ICON_ID: u32 = 1;
const APP_ICON_RESOURCE: usize = 101;
const EXIT_COMMAND: usize = 1;
const AUTOSTART_COMMAND: usize = 2;
const TRAY_MESSAGE: u32 = WM_APP + 1;
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

pub fn set_ui_dpi_awareness() {
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

pub fn run(port: u16, service: impl FnOnce() -> io::Result<()> + Send + 'static) -> io::Result<()> {
    let tray = TrayWindow::new(port)?;
    let window_id = tray.0 as usize;
    let (result_tx, result_rx) = mpsc::channel();
    thread::Builder::new()
        .name("http-server".into())
        .spawn(move || {
            let _ = result_tx.send(service());
            // The window owner handles WM_CLOSE on the main thread.
            unsafe { PostMessageW(window_id as HWND, WM_CLOSE, 0, 0) };
        })?;

    tray.wait()?;
    result_rx.try_recv().unwrap_or(Ok(()))
}

pub fn attach_help_console() {
    attach_console(STD_OUTPUT_HANDLE);
}

pub fn report_error(error: &str) {
    if attach_console(STD_ERROR_HANDLE) {
        eprintln!("{error}");
    } else {
        show_error_dialog(null_mut(), error);
    }
}

fn show_error_dialog(window: HWND, error: &str) {
    let message: Vec<u16> = error.encode_utf16().chain([0]).collect();
    unsafe {
        MessageBoxW(
            window,
            message.as_ptr(),
            w!("Listary 翻译插件"),
            MB_OK | MB_ICONERROR,
        );
    }
}

fn attach_console(stream: u32) -> bool {
    unsafe {
        let handle = GetStdHandle(stream);
        (!handle.is_null() && handle != INVALID_HANDLE_VALUE)
            || AttachConsole(ATTACH_PARENT_PROCESS) != 0
    }
}

struct TrayWindow(HWND);

impl TrayWindow {
    fn new(port: u16) -> io::Result<Self> {
        unsafe {
            let instance = GetModuleHandleW(null());
            if instance.is_null() {
                return Err(io::Error::last_os_error());
            }
            let class_name = w!("ListaryTranslatePlugin.Tray");
            let class = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: instance,
                lpszClassName: class_name,
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 {
                return Err(io::Error::last_os_error());
            }
            TASKBAR_CREATED.store(
                RegisterWindowMessageW(w!("TaskbarCreated")),
                Ordering::Relaxed,
            );
            // A hidden top-level window receives the notification when Explorer recreates the tray.
            let window = CreateWindowExW(
                0,
                class_name,
                w!("Listary 翻译插件"),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                instance,
                null(),
            );
            if window.is_null() {
                return Err(io::Error::last_os_error());
            }
            let tray = Self(window);
            SetWindowLongPtrW(window, GWLP_USERDATA, port as isize);
            update_icon(window, NIM_ADD)?;
            Ok(tray)
        }
    }

    fn wait(&self) -> io::Result<()> {
        let mut message = MSG::default();
        loop {
            match unsafe { GetMessageW(&mut message, null_mut(), 0, 0) } {
                -1 => return Err(io::Error::last_os_error()),
                0 => return Ok(()),
                _ => unsafe {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                },
            }
        }
    }
}

impl Drop for TrayWindow {
    fn drop(&mut self) {
        unsafe {
            Shell_NotifyIconW(NIM_DELETE, &icon_data(self.0));
            DestroyWindow(self.0);
        }
    }
}

fn icon_data(window: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: window,
        uID: ICON_ID,
        ..Default::default()
    }
}

fn update_icon(window: HWND, operation: u32) -> io::Result<()> {
    let mut icon = icon_data(window);
    icon.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP;
    icon.uCallbackMessage = TRAY_MESSAGE;
    icon.hIcon = load_icon(taskbar_dpi())?;
    for (destination, unit) in icon.szTip.iter_mut().zip("Listary 翻译插件".encode_utf16()) {
        *destination = unit;
    }
    let success = unsafe {
        let success = Shell_NotifyIconW(operation, &icon);
        DestroyIcon(icon.hIcon);
        success
    };
    if success == 0 {
        return Err(io::Error::other("无法更新 Windows 托盘图标"));
    }
    if operation == NIM_ADD {
        let mut version = icon_data(window);
        version.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        if unsafe { Shell_NotifyIconW(NIM_SETVERSION, &version) } == 0 {
            return Err(io::Error::other("无法启用 Windows 托盘菜单"));
        }
    }
    Ok(())
}

fn taskbar_dpi() -> u32 {
    unsafe {
        let taskbar = FindWindowW(w!("Shell_TrayWnd"), null());
        let dpi = if taskbar.is_null() {
            0
        } else {
            GetDpiForWindow(taskbar)
        };
        if dpi == 0 { GetDpiForSystem() } else { dpi }
    }
}

fn load_icon(dpi: u32) -> io::Result<HICON> {
    let instance = unsafe { GetModuleHandleW(null()) };
    if instance.is_null() {
        return Err(io::Error::last_os_error());
    }
    let icon = unsafe {
        LoadImageW(
            instance,
            APP_ICON_RESOURCE as *const u16,
            IMAGE_ICON,
            GetSystemMetricsForDpi(SM_CXSMICON, dpi),
            GetSystemMetricsForDpi(SM_CYSMICON, dpi),
            0,
        )
    };
    if icon.is_null() {
        Err(io::Error::last_os_error())
    } else {
        Ok(icon)
    }
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        TRAY_MESSAGE => {
            let notification = (lparam & 0xffff) as u32;
            if notification == WM_CONTEXTMENU {
                show_menu(window);
            }
            0
        }
        WM_CLOSE => {
            unsafe { PostQuitMessage(0) };
            0
        }
        WM_DPICHANGED => {
            let _ = update_icon(window, NIM_MODIFY);
            0
        }
        created if created != 0 && created == TASKBAR_CREATED.load(Ordering::Relaxed) => {
            if update_icon(window, NIM_MODIFY).is_err() {
                let _ = update_icon(window, NIM_ADD);
            }
            0
        }
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

fn show_menu(window: HWND) {
    let startup_style = if matches!(autostart::is_enabled(), Ok(true)) {
        MF_CHECKED
    } else {
        0
    };
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        let mut cursor = POINT::default();
        if AppendMenuW(
            menu,
            MF_STRING | startup_style,
            AUTOSTART_COMMAND,
            w!("开机自启"),
        ) == 0
            || AppendMenuW(menu, MF_SEPARATOR, 0, null()) == 0
            || AppendMenuW(menu, MF_STRING, EXIT_COMMAND, w!("退出")) == 0
            || GetCursorPos(&mut cursor) == 0
        {
            DestroyMenu(menu);
            return;
        }
        // The native popup uses the DPI of its owner window's monitor.
        SetWindowPos(
            window,
            null_mut(),
            cursor.x,
            cursor.y,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
        SetForegroundWindow(window);
        let selected = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            cursor.x,
            cursor.y,
            0,
            window,
            null(),
        );
        DestroyMenu(menu);
        PostMessageW(window, WM_NULL, 0, 0);
        match selected as usize {
            EXIT_COMMAND => {
                PostMessageW(window, WM_CLOSE, 0, 0);
            }
            AUTOSTART_COMMAND => {
                let port = GetWindowLongPtrW(window, GWLP_USERDATA) as u16;
                let result = autostart::is_enabled()
                    .and_then(|enabled| autostart::set_enabled(!enabled, port));
                if let Err(error) = result {
                    show_error_dialog(window, &format!("无法更改开机自启设置\n{error}"));
                }
            }
            _ => {}
        }
        Shell_NotifyIconW(NIM_SETFOCUS, &icon_data(window));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Graphics::Gdi::{BITMAP, DeleteObject, GetObjectW};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetIconInfo, ICONINFO, PM_REMOVE, PeekMessageW, WM_QUIT,
    };

    #[test]
    fn tray_icon_bitmaps_scale_with_dpi() {
        let widths = [96, 144, 192].map(|dpi| {
            let icon = load_icon(dpi).unwrap();
            let mut info = ICONINFO::default();
            let got_info = unsafe { GetIconInfo(icon, &mut info) };
            unsafe { DestroyIcon(icon) };
            assert_ne!(got_info, 0);

            let handle = if info.hbmColor.is_null() {
                info.hbmMask
            } else {
                info.hbmColor
            };
            let mut bitmap = BITMAP::default();
            let bytes = unsafe {
                let bytes = GetObjectW(
                    handle,
                    size_of::<BITMAP>() as i32,
                    (&mut bitmap as *mut BITMAP).cast(),
                );
                DeleteObject(info.hbmMask);
                if !info.hbmColor.is_null() {
                    DeleteObject(info.hbmColor);
                }
                bytes
            };
            assert_eq!(bytes, size_of::<BITMAP>() as i32);
            assert_eq!(bitmap.bmWidth, unsafe {
                GetSystemMetricsForDpi(SM_CXSMICON, dpi)
            });
            bitmap.bmWidth
        });
        assert!(widths[0] < widths[1] && widths[1] < widths[2]);
    }

    #[test]
    fn close_message_quits_the_tray_message_loop() {
        assert_eq!(unsafe { window_proc(null_mut(), WM_CLOSE, 0, 0) }, 0);
        let mut message = MSG::default();
        assert_ne!(
            unsafe { PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) },
            0
        );
        assert_eq!(message.message, WM_QUIT);
    }
}
