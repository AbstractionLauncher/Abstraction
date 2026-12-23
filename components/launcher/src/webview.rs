use std::{path::PathBuf, sync::mpsc};

use webview2_com::{
    CompletedClosure, CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, DownloadStartingEventHandler,
    LaunchingExternalUriSchemeEventHandler, Microsoft::Web::WebView2::Win32::*,
    NavigationStartingEventHandler, NewWindowRequestedEventHandler,
    PermissionRequestedEventHandler, take_pwstr, wait_with_pump,
};
use windows::{
    Win32::{
        Foundation::{E_POINTER, HWND, RECT},
        UI::WindowsAndMessaging::GetClientRect,
    },
    core::{Error, HRESULT, HSTRING, Interface, PCWSTR, PWSTR, Result},
};

fn initialize<T: Interface + 'static>(
    start: impl FnOnce(CompletedClosure<HRESULT, Option<T>>) -> Result<()>,
) -> webview2_com::Result<T> {
    let (tx, rx) = mpsc::channel();
    start(Box::new(move |status, value| {
        let _ = tx.send(status.and_then(|_| value.ok_or_else(|| Error::from(E_POINTER))));
        Ok(())
    }))?;
    Ok(wait_with_pump(rx)??)
}

pub fn create(
    hwnd: HWND,
    url: String,
) -> std::result::Result<ICoreWebView2Controller, Box<dyn std::error::Error>> {
    let data = std::env::var_os("LOCALAPPDATA").ok_or("Не найден каталог LOCALAPPDATA.")?;
    let folder = PathBuf::from(data).join("Abstraction").join("WebView2");
    std::fs::create_dir_all(&folder)?;
    let environment: ICoreWebView2Environment = initialize(|callback| unsafe {
        CreateCoreWebView2EnvironmentWithOptions(
            PCWSTR::null(),
            &HSTRING::from(folder.as_os_str()),
            None,
            &CreateCoreWebView2EnvironmentCompletedHandler::create(callback),
        )
    })
    .map_err(|error| {
        format!(
            "Не удалось запустить Microsoft Edge WebView2 Runtime. Проверьте установку.\n{error}"
        )
    })?;
    let controller: ICoreWebView2Controller = initialize(|callback| unsafe {
        environment.CreateCoreWebView2Controller(
            hwnd,
            &CreateCoreWebView2ControllerCompletedHandler::create(callback),
        )
    })?;
    if let Err(error) = configure(hwnd, &controller, url) {
        unsafe {
            let _ = controller.Close();
        }
        return Err(error.into());
    }
    Ok(controller)
}

fn configure(hwnd: HWND, controller: &ICoreWebView2Controller, url: String) -> Result<()> {
    unsafe {
        let controller = controller.cast::<ICoreWebView2Controller4>()?;
        controller.SetAllowExternalDrop(false)?;
        controller.SetDefaultBackgroundColor(COREWEBVIEW2_COLOR {
            A: 255,
            R: 12,
            G: 12,
            B: 14,
        })?;
        let mut bounds = RECT::default();
        GetClientRect(hwnd, &mut bounds)?;
        controller.SetBounds(bounds)?;
        let webview = controller.CoreWebView2()?.cast::<ICoreWebView2_18>()?;
        let settings = webview.Settings()?.cast::<ICoreWebView2Settings4>()?;
        settings.SetAreHostObjectsAllowed(false)?;
        settings.SetIsWebMessageEnabled(url.starts_with("https://"))?;
        settings.SetIsPasswordAutosaveEnabled(false)?;
        settings.SetIsGeneralAutofillEnabled(false)?;
        settings.SetAreDefaultContextMenusEnabled(false)?;
        settings.SetAreDevToolsEnabled(cfg!(debug_assertions))?;
        settings.SetAreBrowserAcceleratorKeysEnabled(cfg!(debug_assertions))?;
        settings.SetIsStatusBarEnabled(false)?;
        let target = HSTRING::from(url.as_str());
        crate::bridge::install(hwnd, &webview, &url)?;
        restrict_navigation(&webview, url)?;
        webview.Navigate(&target)?;
        controller.SetIsVisible(true)
    }
}

fn restrict_navigation(webview: &ICoreWebView2_18, base: String) -> Result<()> {
    unsafe {
        let mut token = 0;
        let navigation = NavigationStartingEventHandler::create(Box::new(move |_, args| {
            let args = args.ok_or(E_POINTER)?;
            let mut uri = PWSTR::null();
            let allowed = args.Uri(&mut uri).is_ok()
                && crate::embedded::allows_navigation(&base, &take_pwstr(uri));
            args.SetCancel(!allowed)
        }));
        webview.add_NavigationStarting(&navigation, &mut token)?;
        webview.add_FrameNavigationStarting(&navigation, &mut token)?;
        webview.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(|_, args| {
                args.ok_or(E_POINTER)?.SetHandled(true)
            })),
            &mut token,
        )?;
        webview.add_LaunchingExternalUriScheme(
            &LaunchingExternalUriSchemeEventHandler::create(Box::new(|_, args| {
                args.ok_or(E_POINTER)?.SetCancel(true)
            })),
            &mut token,
        )?;
        webview.add_DownloadStarting(
            &DownloadStartingEventHandler::create(Box::new(|_, args| {
                args.ok_or(E_POINTER)?.SetCancel(true)
            })),
            &mut token,
        )?;
        webview.add_PermissionRequested(
            &PermissionRequestedEventHandler::create(Box::new(|_, args| {
                args.ok_or(E_POINTER)?
                    .SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)
            })),
            &mut token,
        )
    }
}
