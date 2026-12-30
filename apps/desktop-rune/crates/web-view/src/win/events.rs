//! What the page asks of the app: where it may go, what it may use, and what it tells us. The
//! browser asks the person itself for what is left: a page's dialogs, files and permissions.

use std::rc::Rc;
use std::time::Instant;

use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    AcceleratorKeyPressedEventHandler, BasicAuthenticationRequestedEventHandler,
    ContextMenuRequestedEventHandler, DocumentTitleChangedEventHandler,
    DownloadStartingEventHandler, HistoryChangedEventHandler,
    LaunchingExternalUriSchemeEventHandler, NavigationCompletedEventHandler,
    NavigationStartingEventHandler, NewWindowRequestedEventHandler,
    PermissionRequestedEventHandler, ProcessFailedEventHandler, SourceChangedEventHandler,
    StateChangedEventHandler, WindowCloseRequestedEventHandler,
};
use windows::core::{BOOL, HSTRING, Interface, Result};

use super::{Shared, View, input, popup, text, value};
use crate::{Event, State, free_download_path};

pub fn settings(view: &View, framed: bool) -> Result<()> {
    // SAFETY: plain setters on live objects, on their thread. So is every call below.
    unsafe {
        let settings = view.web.Settings()?;
        // The app shows its own words for a page that does not load, and has its own zoom.
        settings.SetIsBuiltInErrorPageEnabled(false)?;
        settings.SetIsZoomControlEnabled(false)?;
        settings.SetIsStatusBarEnabled(false)?;
        // No page has the app's bridge. Framed ones have one of their own.
        settings.SetIsWebMessageEnabled(false)?;
        settings.SetAreHostObjectsAllowed(false)?;
        settings.SetAreDevToolsEnabled(!framed)?;
        // Its keys for finding, printing and loading again belong to the app.
        settings.cast::<ICoreWebView2Settings3>()?.SetAreBrowserAcceleratorKeysEnabled(false)?;
        settings.cast::<ICoreWebView2Settings5>()?.SetIsPinchZoomEnabled(!framed)?;
        settings.cast::<ICoreWebView2Settings6>()?.SetIsSwipeNavigationEnabled(!framed)
    }
}

pub fn listen(shared: &Rc<Shared>, view: &View) -> Result<()> {
    let token = &mut 0;
    let web = &view.web;
    /// A handler that has the page and what the browser says.
    macro_rules! on {
        ($handler:ident, |$shared:ident, $args:ident| $body:expr) => {{
            let later = Rc::downgrade(shared);
            $handler::create(Box::new(move |_, args| {
                let (Some($shared), Some($args)) = (later.upgrade(), args) else { return Ok(()) };
                $body
            }))
        }};
    }
    let is_framed = shared.framed.is_some();
    unsafe {
        let starting = on!(NavigationStartingEventHandler, |shared, args| starts(&shared, &args));
        web.add_NavigationStarting(&starting, token)?;
        let completed = on!(NavigationCompletedEventHandler, |shared, args| ends(&shared, &args));
        web.add_NavigationCompleted(&completed, token)?;
        let window =
            on!(NewWindowRequestedEventHandler, |shared, args| popup::open(&shared, &args));
        web.add_NewWindowRequested(&window, token)?;
        let permission = on!(PermissionRequestedEventHandler, |shared, args| {
            // The frame's own list leaves out what the page did not say it needs.
            let kind = value(|out| args.PermissionKind(out));
            let may_ask =
                shared.framed.is_none() || kind == COREWEBVIEW2_PERMISSION_KIND_GEOLOCATION;
            if !may_ask {
                args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)?;
            }
            Ok(())
        });
        web.add_PermissionRequested(&permission, token)?;
        let failed = on!(ProcessFailedEventHandler, |shared, args| {
            let kind = value(|out| args.ProcessFailedKind(out));
            let browser = COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED;
            let page = COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED;
            let frame = COREWEBVIEW2_PROCESS_FAILED_KIND_FRAME_RENDER_PROCESS_EXITED;
            if kind == browser {
                shared.lost();
            }
            if [browser, page].contains(&kind) || (shared.framed.is_some() && kind == frame) {
                shared.tell(Event::Crashed);
            }
            Ok(())
        });
        web.add_ProcessFailed(&failed, token)?;
        let key = on!(AcceleratorKeyPressedEventHandler, |shared, args| {
            let kind = value(|out| args.KeyEventKind(out));
            let down =
                [COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN, COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN];
            if !down.contains(&kind) {
                return Ok(());
            }
            let Some(key) = input::key_event(value(|out| args.VirtualKey(out))) else {
                return Ok(());
            };
            let wants = shared.wants_key.borrow().clone();
            if wants.is_some_and(|wants| wants(&key)) {
                args.SetHandled(true)?;
                shared.tell(Event::Key(key));
            }
            Ok(())
        });
        view.controller.add_AcceleratorKeyPressed(&key, token)?;
        let external = on!(LaunchingExternalUriSchemeEventHandler, |shared, args| {
            args.SetCancel(true)?;
            let pressed = value::<BOOL>(|out| args.IsUserInitiated(out)).as_bool();
            leaves(&shared, text(|out| args.Uri(out)), pressed);
            Ok(())
        });
        web.cast::<ICoreWebView2_18>()?.add_LaunchingExternalUriScheme(&external, token)?;
        let download = on!(DownloadStartingEventHandler, |shared, args| downloads(&shared, &args));
        web.cast::<ICoreWebView2_4>()?.add_DownloadStarting(&download, token)?;
        if is_framed {
            let sign_in = BasicAuthenticationRequestedEventHandler::create(Box::new(|_, args| {
                args.map_or(Ok(()), |args| args.SetCancel(true))
            }));
            web.cast::<ICoreWebView2_10>()?.add_BasicAuthenticationRequested(&sign_in, token)?;
            let menu = ContextMenuRequestedEventHandler::create(Box::new(|_, args| {
                args.map_or(Ok(()), |args| only_editing(&args))
            }));
            return web.cast::<ICoreWebView2_11>()?.add_ContextMenuRequested(&menu, token);
        }
        let later = Rc::downgrade(shared);
        let closed = WindowCloseRequestedEventHandler::create(Box::new(move |_, _| {
            if let Some(shared) = later.upgrade() {
                shared.tell(Event::Closed);
            }
            Ok(())
        }));
        web.add_WindowCloseRequested(&closed, token)?;
        // What the address bar and the tab show.
        let source = on!(SourceChangedEventHandler, |shared, _args| tell_state(&shared));
        web.add_SourceChanged(&source, token)?;
        let later = Rc::downgrade(shared);
        let title = DocumentTitleChangedEventHandler::create(Box::new(move |_, _| {
            later.upgrade().map_or(Ok(()), |shared| tell_state(&shared))
        }));
        web.add_DocumentTitleChanged(&title, token)?;
        let later = Rc::downgrade(shared);
        let history = HistoryChangedEventHandler::create(Box::new(move |_, _| {
            later.upgrade().map_or(Ok(()), |shared| tell_state(&shared))
        }));
        web.add_HistoryChanged(&history, token)
    }
}

unsafe fn starts(shared: &Shared, args: &ICoreWebView2NavigationStartingEventArgs) -> Result<()> {
    let url = text(|out| unsafe { args.Uri(out) });
    if let Some(framed) = &shared.framed {
        return if framed.may_open(&url) { Ok(()) } else { unsafe { args.SetCancel(true) } };
    }
    if !shows(&url) {
        let pressed = value::<BOOL>(|out| unsafe { args.IsUserInitiated(out) }).as_bool();
        leaves(shared, url, pressed);
        return unsafe { args.SetCancel(true) };
    }
    shared.last_opened.replace(url);
    shared.downloads.set(false);
    shared.loading.set(true);
    tell_state(shared)
}

unsafe fn ends(shared: &Shared, args: &ICoreWebView2NavigationCompletedEventArgs) -> Result<()> {
    if shared.framed.is_some() {
        return Ok(());
    }
    shared.loading.set(false);
    tell_state(shared)?;
    let success = value::<BOOL>(|out| unsafe { args.IsSuccess(out) }).as_bool();
    let answer = args.cast::<ICoreWebView2NavigationCompletedEventArgs2>()?;
    // A page that says it is missing is a page all the same.
    let status = value(|out| unsafe { answer.HttpStatusCode(out) });
    let error = value(|out| unsafe { args.WebErrorStatus(out) });
    let cancelled = error == COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED;
    if success || status != 0 {
        shared.tell(Event::Loaded);
    } else if !cancelled && !shared.downloads.take() {
        shared.fail(problem(error));
    }
    Ok(())
}

fn problem(error: COREWEBVIEW2_WEB_ERROR_STATUS) -> &'static str {
    match error {
        COREWEBVIEW2_WEB_ERROR_STATUS_HOST_NAME_NOT_RESOLVED => "The server could not be found",
        COREWEBVIEW2_WEB_ERROR_STATUS_CANNOT_CONNECT
        | COREWEBVIEW2_WEB_ERROR_STATUS_SERVER_UNREACHABLE => "Could not connect to the server",
        COREWEBVIEW2_WEB_ERROR_STATUS_TIMEOUT => "The request timed out",
        COREWEBVIEW2_WEB_ERROR_STATUS_DISCONNECTED => "The internet connection is offline",
        COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_ABORTED
        | COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_RESET => "The connection was lost",
        COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_COMMON_NAME_IS_INCORRECT
        | COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_EXPIRED
        | COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_REVOKED
        | COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_IS_INVALID
        | COREWEBVIEW2_WEB_ERROR_STATUS_CLIENT_CERTIFICATE_CONTAINS_ERRORS => {
            "The certificate for this server is not valid"
        }
        _ => "The page could not be loaded",
    }
}

/// Whether a page can go to `url`, as opposed to another app.
pub fn shows(url: &str) -> bool {
    let scheme = url.split(':').next().unwrap_or_default().to_ascii_lowercase();
    ["http", "https", "about", "blob", "data"].contains(&scheme.as_str())
}

/// Mail, phone and other apps' links, only when the person pressed one.
pub fn leaves(shared: &Shared, url: String, pressed: bool) {
    let scheme = url.split(':').next().unwrap_or_default().to_ascii_lowercase();
    let ours = ["file", "edge", "chrome", "devtools", "view-source", "javascript"];
    if shared.framed.is_none() && pressed && !ours.contains(&scheme.as_str()) {
        shared.last_used.set(Some(Instant::now()));
        shared.tell(Event::OpenElsewhere(url));
    }
}

unsafe fn downloads(
    shared: &Rc<Shared>,
    args: &ICoreWebView2DownloadStartingEventArgs,
) -> Result<()> {
    if shared.framed.is_some() {
        return unsafe { args.SetCancel(true) };
    }
    shared.downloads.set(true);
    let suggested = text(|out| unsafe { args.ResultFilePath(out) });
    let name = suggested.rsplit(['\\', '/']).next().unwrap_or_default().to_owned();
    let Some(path) = free_download_path(&name) else {
        shared.tell(Event::DownloadFailed(name));
        return unsafe { args.SetCancel(true) };
    };
    let later = Rc::downgrade(shared);
    let changed = StateChangedEventHandler::create(Box::new({
        let path = path.clone();
        // WebView2 can resume an interrupted download on its own.
        let mut running = true;
        move |download, _| {
            let (Some(shared), Some(download)) = (later.upgrade(), download) else { return Ok(()) };
            let mut state = COREWEBVIEW2_DOWNLOAD_STATE::default();
            unsafe { download.State(&mut state)? };
            let active = state == COREWEBVIEW2_DOWNLOAD_STATE_IN_PROGRESS;
            if active != running {
                running = active;
                if active {
                    shared.downloading.update(|count| count + 1);
                } else {
                    shared.downloading.update(|count| count.saturating_sub(1));
                }
            }
            match state {
                COREWEBVIEW2_DOWNLOAD_STATE_COMPLETED => {
                    shared.tell(Event::Downloaded(path.clone()));
                }
                COREWEBVIEW2_DOWNLOAD_STATE_INTERRUPTED => {
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    shared.tell(Event::DownloadFailed(name.into_owned()));
                }
                _ => {}
            }
            Ok(())
        }
    }));
    unsafe {
        args.SetResultFilePath(&HSTRING::from(path.as_os_str()))?;
        // The app tells of it, so the browser's own list stays away.
        args.SetHandled(true)?;
        args.DownloadOperation()?.add_StateChanged(&changed, &mut 0)?;
    }
    shared.downloading.update(|count| count + 1);
    Ok(())
}

/// A page in the chat has nowhere else to go, so its menu does not offer it.
unsafe fn only_editing(args: &ICoreWebView2ContextMenuRequestedEventArgs) -> Result<()> {
    const KEPT: [&str; 7] =
        ["copy", "cut", "paste", "pasteAndMatchStyle", "selectAll", "undo", "redo"];
    unsafe {
        let items = args.MenuItems()?;
        for at in (0..value(|out| items.Count(out))).rev() {
            let item = items.GetValueAtIndex(at)?;
            let name = text(|out| item.Name(out));
            if !KEPT.contains(&name.as_str()) {
                items.RemoveValueAtIndex(at)?;
            }
        }
    }
    Ok(())
}

pub fn address(view: &View) -> String {
    text(|out| unsafe { view.web.Source(out) })
}

fn tell_state(shared: &Shared) -> Result<()> {
    let Some(View { web, .. }) = shared.view.borrow().clone() else { return Ok(()) };
    let mut url = text(|out| unsafe { web.Source(out) });
    let loading = shared.loading.get();
    if loading || url.is_empty() || url == "about:blank" {
        url.clone_from(&shared.last_opened.borrow());
    }
    shared.tell(Event::State(State {
        url,
        title: text(|out| unsafe { web.DocumentTitle(out) }),
        loading,
        can_go_back: value::<BOOL>(|out| unsafe { web.CanGoBack(out) }).as_bool(),
        can_go_forward: value::<BOOL>(|out| unsafe { web.CanGoForward(out) }).as_bool(),
    }));
    Ok(())
}
