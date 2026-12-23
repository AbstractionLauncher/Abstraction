use std::cell::{Cell, RefCell};

use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC, ICoreWebView2Controller,
};
use windows::{
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::{
            Dwm::{
                DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
                DwmSetWindowAttribute,
            },
            Gdi::{BLACK_BRUSH, GetStockObject, HBRUSH},
        },
        System::{
            Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
            LibraryLoader::GetModuleHandleW,
        },
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
            WindowsAndMessaging::*,
        },
    },
    core::{Error, HSTRING, PCWSTR, Result, w},
};

const ICON: PCWSTR = PCWSTR(std::ptr::without_provenance(1));

thread_local! {
    static VIEW: RefCell<Option<ICoreWebView2Controller>> = const { RefCell::new(None) };
    static MIN_SIZE: Cell<(i32, i32)> = const { Cell::new((0, 0)) };
}

pub fn show_error(message: &str) {
    unsafe {
        let _ = MessageBoxW(
            None,
            &HSTRING::from(message),
            w!("Abstraction"),
            MB_ICONERROR | MB_OK,
        );
    }
}

pub fn run() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let config = crate::embedded::load()?;
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
    }
    let result = open(config);
    unsafe { CoUninitialize() };
    result
}

fn open(config: crate::embedded::Config) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let hwnd = create_window(&config)?;
    let result = crate::webview::create(hwnd, config.url).and_then(|view| {
        VIEW.set(Some(view));
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        dispatch()?;
        Ok(())
    });
    unsafe {
        if IsWindow(Some(hwnd)).as_bool() {
            let _ = DestroyWindow(hwnd);
        }
    }
    result
}

fn create_window(config: &crate::embedded::Config) -> Result<HWND> {
    unsafe {
        let instance = HINSTANCE(GetModuleHandleW(None)?.0);
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            hIcon: LoadIconW(Some(instance), ICON).unwrap_or_default(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            lpszClassName: w!("AbstractionLauncher"),
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return Err(Error::from_thread());
        }
        let mut area = RECT::default();
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some((&raw mut area).cast()),
            Default::default(),
        )?;
        let width = (area.right - area.left).clamp(config.min_width, config.width);
        let height = (area.bottom - area.top).clamp(config.min_height, config.height);
        MIN_SIZE.set((config.min_width, config.min_height));
        let style = if config.resizable {
            WS_OVERLAPPEDWINDOW
        } else {
            WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX
        };
        let hwnd = CreateWindowExW(
            Default::default(),
            class.lpszClassName,
            &HSTRING::from(config.title.as_str()),
            style | WS_CLIPCHILDREN,
            area.left + (area.right - area.left - width) / 2,
            area.top + (area.bottom - area.top - height) / 2,
            width,
            height,
            None,
            None,
            Some(instance),
            None,
        )?;
        for (attribute, value) in [
            (DWMWA_USE_IMMERSIVE_DARK_MODE, 1u32),
            (DWMWA_CAPTION_COLOR, 0x000e0c0c),
            (DWMWA_TEXT_COLOR, 0x00f5f5f5),
        ] {
            let _ = DwmSetWindowAttribute(
                hwnd,
                attribute,
                (&raw const value).cast(),
                size_of_val(&value) as u32,
            );
        }
        Ok(hwnd)
    }
}

fn dispatch() -> Result<()> {
    let mut msg = MSG::default();
    unsafe {
        loop {
            match GetMessageW(&mut msg, None, 0, 0).0 {
                -1 => return Err(Error::from_thread()),
                0 => return Ok(()),
                _ => {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
    }
}

fn with_view(update: impl FnOnce(&ICoreWebView2Controller) -> Result<()>) {
    if let Some(view) = VIEW.with_borrow(Clone::clone) {
        let _ = update(&view);
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_GETMINMAXINFO => {
                let info = &mut *(lp.0 as *mut MINMAXINFO);
                (info.ptMinTrackSize.x, info.ptMinTrackSize.y) = MIN_SIZE.get();
            }
            WM_SIZE => with_view(|view| {
                let visible = wp.0 != SIZE_MINIMIZED as usize;
                if visible {
                    let mut bounds = RECT::default();
                    GetClientRect(hwnd, &mut bounds)?;
                    view.SetBounds(bounds)?;
                }
                view.SetIsVisible(visible)
            }),
            WM_MOVE => with_view(|view| view.NotifyParentWindowPositionChanged()),
            WM_SETFOCUS => {
                with_view(|view| view.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC))
            }
            crate::bridge::GAME_EVENT => {
                with_view(|view| crate::bridge::deliver(&view.CoreWebView2()?))
            }
            WM_DESTROY => {
                crate::bridge::disconnect();
                if let Some(view) = VIEW.take() {
                    let _ = view.Close();
                }
                PostQuitMessage(0);
            }
            _ => return DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
    LRESULT(0)
}
