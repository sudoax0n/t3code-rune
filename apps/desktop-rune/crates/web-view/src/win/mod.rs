//! WebView2, drawn beneath Rune's own drawing.
//!
//! The page has no window of its own that the pointer could be over. It draws into a visual Rune
//! keeps in place, and `input` hands it the pointer. Everything here starts late: the page is asked
//! for at once and what is asked of it before it is there waits.

mod events;
mod host;
mod input;
mod pick;
mod popup;
mod proxy;
pub use proxy::{client_pid, owns};

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

use rune::raw_window_handle::RawWindowHandle;
use rune::{Color, El, NativeView, el};
use serde_json::{Value, json};
use t3_core::App;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    CallDevToolsProtocolMethodCompletedHandler, CapturePreviewCompletedHandler,
    ClearBrowsingDataCompletedHandler, CoreWebView2EnvironmentOptions,
    CreateCoreWebView2CompositionControllerCompletedHandler,
    CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler,
    ExecuteScriptCompletedHandler, take_pwstr,
};
use windows::Win32::Foundation::{E_FAIL, HWND, RECT};
use windows::Win32::Graphics::DirectComposition::IDCompositionDevice;
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, CoInitializeEx, STREAM_SEEK_END, STREAM_SEEK_SET,
};
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::Win32::UI::WindowsAndMessaging::HWND_MESSAGE;
use windows::core::{BOOL, HSTRING, IUnknown, Interface, PCWSTR, PWSTR, Result};

use crate::framed::{FramedPage, browser_arguments};
use crate::{Content, Cookie, CookieSameSite, Emit, Event, Profile, Stored, WantsKey};
pub use popup::forget_popup;

/// The first runtime with everything asked of it here. It updates itself, so older ones are rare.
const OLDEST: u32 = 121;

/// Rune draws this app without the compositor, as on a computer without a graphics driver, so a
/// page would not show.
static CANNOT_DRAW: AtomicBool = AtomicBool::new(false);
/// The runtime here does not keep framed pages to their rules.
static WITHOUT_RULES: AtomicBool = AtomicBool::new(false);

pub fn supported() -> bool {
    static INSTALLED: OnceLock<bool> = OnceLock::new();
    let installed = || {
        // SAFETY: a null folder asks for the runtime Windows has.
        let version = text(|out| unsafe {
            GetAvailableCoreWebView2BrowserVersionString(PCWSTR::null(), out)
        });
        let major = version.split('.').next().and_then(|major| major.parse::<u32>().ok());
        major.is_some_and(|major| major >= OLDEST)
    };
    *INSTALLED.get_or_init(installed) && !CANNOT_DRAW.load(Ordering::Relaxed)
}

pub fn frames_supported() -> bool {
    supported() && !WITHOUT_RULES.load(Ordering::Relaxed)
}

/// The web view, once it is there.
#[derive(Clone)]
struct View {
    environment: ICoreWebView2Environment,
    composition: ICoreWebView2CompositionController,
    controller: ICoreWebView2Controller,
    web: ICoreWebView2,
}

/// Something asked of the web view before it is there.
type Later = Box<dyn FnOnce(&View)>;

/// A web view on its way, also when it never comes.
struct Making(Weak<Shared>);

impl Drop for Making {
    fn drop(&mut self) {
        if let Some(shared) = self.0.upgrade() {
            shared.making.set(false);
        }
    }
}

/// Where a web view is made.
#[derive(Clone)]
struct Home {
    window: HWND,
    profile: Option<String>,
    private: bool,
    proxy: Option<crate::Proxy>,
}

/// What the page's callbacks share with it.
struct Shared {
    /// Empty until a window the page opened is shown. What it says before waits.
    emit: RefCell<Option<Emit>>,
    early: RefCell<Vec<Event>>,
    slot: RefCell<NativeView>,
    home: Home,
    window: HWND,
    /// Takes the focus from whatever has it in Rune's part of the window.
    blur: Rc<dyn Fn()>,
    view: RefCell<Option<View>>,
    making: Cell<bool>,
    waiting: RefCell<Vec<Later>>,
    framed: Option<Rc<FramedPage>>,
    wants_key: RefCell<Option<WantsKey>>,
    last_used: Cell<Option<Instant>>,
    last_opened: RefCell<String>,
    loading: Cell<bool>,
    /// A load that turned into a download did not fail.
    downloads: Cell<bool>,
    /// How many files are still on their way.
    downloading: Cell<usize>,
    /// The page's place in the window, in the window's own pixels, and how many make a point.
    place: Cell<RECT>,
    scale: Cell<f32>,
    zoom: Cell<f32>,
    dark: Cell<Option<bool>>,
    background: Cell<Option<Color>>,
    /// How many elements show it. A page that moves in the tree has two for a moment.
    shown: Cell<i32>,
    /// Which of Rune's visuals it draws into, and how long it was on screen without one.
    visual: Cell<u64>,
    turns_without: Cell<u32>,
    input: input::Input,
}

impl Shared {
    fn new(
        slot: NativeView,
        home: Home,
        blur: Rc<dyn Fn()>,
        framed: Option<Rc<FramedPage>>,
    ) -> Self {
        Self {
            emit: RefCell::default(),
            early: RefCell::default(),
            slot: RefCell::new(slot),
            window: home.window,
            home,
            blur,
            view: RefCell::default(),
            making: Cell::new(false),
            waiting: RefCell::default(),
            framed,
            wants_key: RefCell::default(),
            last_used: Cell::new(None),
            last_opened: RefCell::default(),
            loading: Cell::new(false),
            downloads: Cell::new(false),
            downloading: Cell::new(0),
            place: Cell::default(),
            scale: Cell::new(1.0),
            zoom: Cell::new(1.0),
            dark: Cell::new(None),
            background: Cell::new(None),
            shown: Cell::new(0),
            visual: Cell::new(0),
            turns_without: Cell::new(0),
            input: input::Input::default(),
        }
    }

    fn tell(&self, event: Event) {
        let emit = self.emit.borrow().clone();
        match emit {
            Some(emit) => emit(event),
            None => self.early.borrow_mut().push(event),
        }
    }

    fn listen(&self, emit: Emit) {
        self.early.take().into_iter().for_each(&*emit);
        *self.emit.borrow_mut() = Some(emit);
    }

    /// Does it now, or once the web view is there.
    fn with(&self, run: impl FnOnce(&View) + 'static) {
        let view = self.view.borrow().clone();
        match view {
            Some(view) => run(&view),
            None => self.waiting.borrow_mut().push(Box::new(run)),
        }
    }

    /// Does it if the web view is there. One that comes later starts with how things are by then.
    fn now(&self, run: impl FnOnce(&View)) {
        let view = self.view.borrow().clone();
        if let Some(view) = view {
            run(&view);
        }
    }

    /// Makes the web view, unless there is one or one on its way. What fails is tried again with
    /// the next load.
    fn make(self: &Rc<Self>) {
        if self.view.borrow().is_some() || self.making.replace(true) {
            return;
        }
        let making = Making(Rc::downgrade(self));
        make(self.framed.is_some(), self.home.clone(), move |made| {
            let shared = making.0.upgrade();
            drop(making);
            let Some(shared) = shared else {
                if let Ok(view) = made {
                    let _ = unsafe { view.controller.Close() };
                }
                return;
            };
            match made.and_then(|view| begin(&shared, &view).map(|()| view)) {
                Ok(view) => shared.became(view),
                Err(error) => {
                    shared.waiting.borrow_mut().clear();
                    shared.fail(&error.message());
                }
            }
        });
    }

    /// The browser ended and took the web view with it. The next load makes another, in another
    /// browser.
    fn lost(&self) {
        let Some(view) = self.view.take() else { return };
        forget_environment(&view.environment);
        self.visual.set(0);
        self.loading.set(false);
        self.downloading.set(0);
        self.input.forget();
    }

    fn fail(&self, message: &str) {
        let url = self.last_opened.borrow().clone();
        self.tell(Event::Failed { url, message: message.to_owned() });
    }

    /// Draws into the visual Rune has for it now. It gets a new one with a new graphics device.
    fn follow_visual(&self) {
        let now = self.slot.borrow().dcomp_generation();
        if self.visual.get() == now {
            return;
        }
        let Some(view) = self.view.borrow().clone() else { return };
        self.visual.set(now);
        let slot = self.slot.borrow();
        let (visual, device) = (slot.dcomp_visual(), slot.dcomp_device());
        // SAFETY: Rune keeps both alive while they have this number, on this thread.
        unsafe {
            let visual = visual.as_ref().and_then(|visual| IUnknown::from_raw_borrowed(visual));
            let set = view.composition.SetRootVisualTarget(visual);
            let device =
                device.as_ref().and_then(|device| IDCompositionDevice::from_raw_borrowed(device));
            if let (Ok(()), Some(device)) = (set, device) {
                let _ = device.Commit();
            }
        }
    }

    /// A page that is still transparent or scrolled away has no visual, and needs none.
    fn set_on_screen(&self, on: bool) {
        self.turns_without.set(0);
        if on && self.slot.borrow().dcomp_generation() == 0 {
            self.input.start_waiting(self.window);
        } else {
            self.input.stop_waiting(self.window);
        }
    }

    /// Looks again for the visual, which comes with the first frame that shows the page.
    fn wait_for_visual(&self) {
        const TURNS: u32 = 16;
        self.follow_visual();
        if self.visual.get() != 0 {
            return self.input.stop_waiting(self.window);
        }
        if self.view.borrow().is_none() {
            return;
        }
        self.turns_without.set(self.turns_without.get() + 1);
        if self.turns_without.get() == TURNS {
            CANNOT_DRAW.store(true, Ordering::Relaxed);
            self.input.stop_waiting(self.window);
            self.fail("This computer cannot show the page in the app");
        }
    }

    fn set_place(&self, [x, y, width, height]: [f32; 4], scale: f32) {
        let pixels = |points: f32| (points * scale).round() as i32;
        let place = RECT {
            left: pixels(x),
            top: pixels(y),
            right: pixels(x + width),
            bottom: pixels(y + height),
        };
        let moved = self.place.replace(place) != place;
        if self.scale.replace(scale) != scale || moved {
            self.now(|view| fit(view, place, scale));
        }
    }

    fn set_shown(&self, change: i32) {
        let before = self.shown.get();
        self.shown.set(before + change);
        let is_shown = before + change > 0;
        if (before > 0) != is_shown {
            if !is_shown {
                self.set_on_screen(false);
                self.input.leave(self);
            }
            self.now(|view| {
                // SAFETY: plain call on a live object, on its thread. So are all below without a
                // note of their own.
                let _ = unsafe { view.controller.SetIsVisible(is_shown) };
            });
        }
    }
}

fn fit(view: &View, place: RECT, scale: f32) {
    unsafe {
        if let Ok(controller) = view.controller.cast::<ICoreWebView2Controller3>() {
            let _ = controller.SetShouldDetectMonitorScaleChanges(false);
            let _ = controller.SetRasterizationScale(scale.into());
        }
        let _ = view.controller.SetBounds(place);
    }
}

pub struct Page {
    shared: Rc<Shared>,
}

impl Page {
    pub fn new(app: &App, slot: &NativeView, content: Content, emit: Emit) -> Option<Self> {
        let is_framed = matches!(content, Content::Framed(_));
        if !(if is_framed { frames_supported() } else { supported() }) {
            return None;
        }
        let window = app.native_window()?.with_raw_handle(|handle| match handle.as_raw() {
            RawWindowHandle::Win32(handle) => Some(HWND(handle.hwnd.get() as *mut c_void)),
            _ => None,
        });
        let window = window.ok()??;
        let handle = app.handle.clone()?;
        start_com();
        let (profile, private) = match &content {
            Content::Framed(_) => (Some(name_for_one()), true),
            Content::Browser(browser) => profile_name(&browser.profile),
        };
        let proxy = match &content {
            Content::Browser(browser) => browser.proxy.clone(),
            Content::Framed(_) => None,
        };
        let shared = Rc::new_cyclic(|shared| {
            let framed = match &content {
                Content::Framed(framed) => {
                    let host = host::Host::new(shared.clone());
                    FramedPage::new(Box::new(host), framed, input::waker(window))
                }
                Content::Browser(_) => None,
            };
            let blur = Rc::new(move || handle.update(|_: &mut App, tx| tx.blur()));
            Shared::new(
                slot.clone(),
                Home { window, profile, private: private || proxy.is_some(), proxy },
                blur,
                framed,
            )
        });
        shared.listen(emit);
        if is_framed && shared.framed.is_none() {
            return None;
        }
        input::watch(&shared);
        let page = Self { shared };
        match content {
            Content::Framed(framed) => {
                page.shared.last_opened.replace(framed.url);
                page.set_background(app.colors.canvas);
                page.shared.make();
            }
            Content::Browser(browser) => page.open(&browser.url),
        }
        Some(page)
    }

    /// Runs a script where the page cannot see it.
    pub fn run(&self, script: &str) {
        if let Some(framed) = &self.shared.framed {
            framed.run(script);
        }
    }

    pub fn open(&self, url: &str) {
        url.clone_into(&mut self.shared.last_opened.borrow_mut());
        let (shared, url) = (Rc::downgrade(&self.shared), HSTRING::from(url));
        self.shared.with(move |view| {
            if unsafe { view.web.Navigate(&url) }.is_err()
                && let Some(shared) = shared.upgrade()
            {
                shared.fail("The address is not valid");
            }
        });
        self.shared.make();
    }

    pub fn back(&self) {
        self.shared.with(|view| drop(unsafe { view.web.GoBack() }));
    }

    pub fn forward(&self) {
        self.shared.with(|view| drop(unsafe { view.web.GoForward() }));
    }

    pub fn reload(&self, fresh: bool) {
        let source = self.shared.view.borrow().as_ref().map(events::address);
        // A page that never loaded has no address to load again.
        if source.is_none_or(|url| url.is_empty() || url == "about:blank") {
            let last = self.shared.last_opened.borrow().clone();
            return self.open(&last);
        }
        self.shared.with(move |view| {
            if fresh {
                devtools(view, "Page.reload", &json!({ "ignoreCache": true }));
            } else {
                let _ = unsafe { view.web.Reload() };
            }
        });
    }

    pub fn stop(&self) {
        self.shared.with(|view| drop(unsafe { view.web.Stop() }));
    }

    pub fn find(&self, text: &str, backwards: bool) {
        // Selects the match, scrolls to it and starts over at the end, in frames too.
        let script = format!("window.find({}, false, {backwards}, true, false, true)", json!(text));
        let shared = Rc::clone(&self.shared);
        let done = ExecuteScriptCompletedHandler::create(Box::new(move |_, found| {
            shared.tell(Event::Found(found == "true"));
            Ok(())
        }));
        self.shared.with(move |view| {
            let _ = unsafe { view.web.ExecuteScript(&HSTRING::from(script), &done) };
        });
    }

    pub fn set_zoom(&self, zoom: f32) {
        self.shared.zoom.set(zoom);
        self.shared.now(|view| {
            let _ = unsafe { view.controller.SetZoomFactor(zoom.into()) };
        });
    }

    /// There is no way to close them from here. Asked again, they come to the front.
    pub fn toggle_developer_tools(&self) {
        self.shared.with(|view| drop(unsafe { view.web.OpenDevToolsWindow() }));
    }

    pub fn clear(&self, what: Stored) {
        self.shared.with(move |view| {
            let profile = view.web.cast::<ICoreWebView2_13>();
            let profile = profile.and_then(|web| unsafe { web.Profile() });
            if let Ok(profile) = profile {
                clear(&profile, Some(what), |_| {});
            }
        });
    }

    pub fn take_picture(&self, request: std::sync::Arc<str>) {
        let shared = Rc::clone(&self.shared);
        self.shared.with(move |view| {
            // SAFETY: no first bytes, and the stream is only used on this thread.
            let Some(stream) = (unsafe { SHCreateMemStream(None) }) else {
                return shared.tell(Event::Picture(request, None));
            };
            let drawn = stream.clone();
            let done = CapturePreviewCompletedHandler::create(Box::new(move |result| {
                let png = result.ok().and_then(|()| read_all(&drawn).ok());
                shared.tell(Event::Picture(request, png));
                Ok(())
            }));
            let png = COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG;
            let _ = unsafe { view.web.CapturePreview(png, &stream, &done) };
        });
    }

    pub fn focus(&self) {
        let shared = Rc::downgrade(&self.shared);
        self.shared.with(move |_| {
            if let Some(shared) = shared.upgrade() {
                shared.input.focus(&shared);
            }
        });
    }

    pub fn ask_busy(&self, request: std::sync::Arc<str>) {
        self.shared.now(|view| {
            // Audio can come from another frame or Web Audio, outside the document's media tags.
            let Ok(web) = view.web.cast::<ICoreWebView2_8>() else { return };
            let mut playing = BOOL::default();
            if unsafe { web.IsDocumentPlayingAudio(&mut playing) }.is_err() {
                return;
            }
            if playing.as_bool() {
                self.shared.tell(Event::Picked(request, Some(json!({ "busy": true }))));
            } else {
                let video =
                    "[...document.querySelectorAll('audio, video')].some((it) => !it.paused)";
                self.evaluate(request, &format!("JSON.stringify({{ busy: {video} }})"));
            }
        });
    }

    pub fn is_downloading(&self) -> bool {
        self.shared.downloading.get() > 0
    }

    pub fn is_focused(&self) -> bool {
        self.shared.input.has_focus()
    }

    pub fn last_used(&self) -> Option<Instant> {
        let framed = self.shared.framed.as_ref().map(|framed| framed.last_used());
        framed.unwrap_or_else(|| self.shared.last_used.get())
    }

    /// What `prefers-color-scheme` follows.
    pub fn set_dark(&self, dark: bool) {
        if self.shared.dark.replace(Some(dark)) != Some(dark) {
            self.shared.now(|view| paint_dark(view, dark, self.shared.framed.is_some()));
        }
    }

    /// What shows where a framed page paints nothing. Below the page is nothing of the window's.
    pub fn set_background(&self, color: Color) {
        if self.shared.background.replace(Some(color)) != Some(color) {
            self.shared.now(|view| paint_background(view, color));
        }
    }

    pub fn set_wants_key(&self, wants: WantsKey) {
        *self.shared.wants_key.borrow_mut() = Some(wants);
    }

    /// Covers the page's place with an element that knows where it is and whether the pointer is
    /// over it and nothing else. A menu above the page takes the pointer from it, as from any
    /// element.
    pub fn stand_in(&self, host: El) -> El {
        let on = |run: fn(&Rc<Shared>)| {
            let shared = Rc::clone(&self.shared);
            move |tx: &mut rune::Tx| {
                run(&shared);
                tx.live_only();
            }
        };
        let (placed, hovered) = (Rc::clone(&self.shared), Rc::clone(&self.shared));
        let seen = Rc::clone(&self.shared);
        let cover = el()
            .key("web-view")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .hit()
            .on_layout_any_exact(move |rect, tx| {
                placed.set_place(rect, tx.scale());
                tx.live_only();
            })
            .on_hover_change_any(move |over, tx| {
                hovered.input.set_over(&hovered, over);
                tx.live_only();
            })
            .on_visible_any(move |on, tx| {
                seen.set_on_screen(on);
                tx.live_only();
            })
            .on_mount_any(on(|shared| shared.set_shown(1)))
            .on_unmount_any(on(|shared| shared.set_shown(-1)));
        host.child(cover)
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        input::unwatch(&self.shared);
        self.shared.waiting.borrow_mut().clear();
        if let Some(view) = self.shared.view.take() {
            let _ = unsafe { view.controller.Close() };
        }
    }
}

impl Shared {
    fn became(&self, view: View) {
        fit(&view, self.place.get(), self.scale.get());
        unsafe {
            let _ = view.controller.SetIsVisible(self.shown.get() > 0);
            let _ = view.controller.SetZoomFactor(self.zoom.get().into());
        }
        if let Some(dark) = self.dark.get() {
            paint_dark(&view, dark, self.framed.is_some());
        }
        if let Some(color) = self.background.get() {
            paint_background(&view, color);
        }
        *self.view.borrow_mut() = Some(view.clone());
        self.follow_visual();
        if let Some(framed) = &self.framed {
            framed.start();
        }
        loop {
            // Each may ask for more.
            let waiting = std::mem::take(&mut *self.waiting.borrow_mut());
            if waiting.is_empty() {
                break;
            }
            waiting.into_iter().for_each(|run| run(&view));
        }
    }
}

fn begin(shared: &Rc<Shared>, view: &View) -> Result<()> {
    events::settings(view, shared.framed.is_some())?;
    events::listen(shared, view)?;
    if shared.framed.is_some() {
        host::listen(shared, view)?;
    }
    input::listen(shared, view)
}

/// The profile has a setting for this too, but the browser's pages share their profile.
fn paint_dark(view: &View, dark: bool, framed: bool) {
    if !framed {
        let scheme = json!({ "name": "prefers-color-scheme", "value": name(dark) });
        devtools(view, "Emulation.setEmulatedMedia", &json!({ "features": [scheme] }));
        return;
    }
    let profile = view.web.cast::<ICoreWebView2_13>();
    if let Ok(profile) = profile.and_then(|web| unsafe { web.Profile() }) {
        let scheme = if dark {
            COREWEBVIEW2_PREFERRED_COLOR_SCHEME_DARK
        } else {
            COREWEBVIEW2_PREFERRED_COLOR_SCHEME_LIGHT
        };
        let _ = unsafe { profile.SetPreferredColorScheme(scheme) };
    }
}

fn paint_background(view: &View, color: Color) {
    let hex = color.hex();
    let part = |at: usize| {
        hex.get(at..at + 2).and_then(|part| u8::from_str_radix(part, 16).ok()).unwrap_or(0)
    };
    let color = COREWEBVIEW2_COLOR { A: 255, R: part(1), G: part(3), B: part(5) };
    if let Ok(controller) = view.controller.cast::<ICoreWebView2Controller2>() {
        let _ = unsafe { controller.SetDefaultBackgroundColor(color) };
    }
}

fn name(dark: bool) -> &'static str {
    if dark { "dark" } else { "light" }
}

fn start_com() {
    thread_local! {
        static STARTED: () = {
            // SAFETY: Rune's thread takes window messages, which this kind of COM needs. It stays on
            // until the app ends.
            let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        };
    }
    STARTED.with(|()| {});
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum Partition {
    Local,
    Framed,
    Remote(crate::Proxy),
}

pub fn forget_proxy(proxy: &crate::Proxy) {
    RUNNING.with_borrow_mut(|running| {
        running.remove(&Partition::Remote(proxy.clone()));
    });
}

thread_local! {
    /// The browser's own pages and the framed ones run in browsers apart, since the rules are for a
    /// whole browser.
    static RUNNING: RefCell<std::collections::HashMap<Partition, ICoreWebView2Environment>> = RefCell::default();
}

/// Its browser has ended, so the next web view gets another.
fn forget_environment(ended: &ICoreWebView2Environment) {
    RUNNING.with_borrow_mut(|running| {
        running.retain(|_, kept| *kept != *ended);
    });
}

fn environment(which: Partition, then: impl FnOnce(Result<ICoreWebView2Environment>) + 'static) {
    if let Some(running) = RUNNING.with_borrow(|running| running.get(&which).cloned()) {
        return then(Ok(running));
    }
    let arguments = match &which {
        Partition::Local => None,
        Partition::Framed => Some(browser_arguments()),
        Partition::Remote(proxy) => Some(Some(crate::framed::relay_arguments(proxy.port))),
    };
    if arguments == Some(None) {
        return then(Err(E_FAIL.into()));
    }
    let folder: PathBuf = t3_prefs::state_dir().join(match &which {
        Partition::Local => "web-view".to_owned(),
        Partition::Framed => "web-view-frames".to_owned(),
        Partition::Remote(proxy) => format!("web-view-remote-{}", hashed(&proxy.environment)),
    });
    let options = CoreWebView2EnvironmentOptions::default();
    // SAFETY: nobody else has the options yet.
    unsafe {
        // Otherwise it asks for a runtime as new as the crate.
        options.set_target_compatible_browser_version(format!("{OLDEST}.0.0.0"));
        if let Some(arguments) = arguments.flatten() {
            options.set_additional_browser_arguments(arguments);
        }
    }
    let options: ICoreWebView2EnvironmentOptions = options.into();
    let then = Rc::new(Cell::new(Some(then)));
    let answer = {
        let then = Rc::clone(&then);
        move |made: Result<ICoreWebView2Environment>| {
            if let Some(then) = then.take() {
                then(made);
            }
        }
    };
    let failed = answer.clone();
    let done =
        CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |result, it| {
            let made = result.and_then(|()| it.ok_or_else(|| E_FAIL.into()));
            if let Ok(made) = &made {
                RUNNING.with_borrow_mut(|running| {
                    running.insert(which.clone(), made.clone());
                });
            }
            answer(made);
            Ok(())
        }));
    // SAFETY: a null folder means the runtime Windows has. The handler runs on this thread.
    let asked = unsafe {
        let folder = HSTRING::from(folder.as_os_str());
        CreateCoreWebView2EnvironmentWithOptions(PCWSTR::null(), &folder, &options, &done)
    };
    if let Err(error) = asked {
        failed(Err(error));
    }
}

fn make(framed: bool, home: Home, then: impl FnOnce(Result<View>) + 'static) {
    let partition = match &home.proxy {
        Some(proxy) => Partition::Remote(proxy.clone()),
        None if framed => Partition::Framed,
        None => Partition::Local,
    };
    environment(partition, move |environment| match environment {
        Ok(environment) => make_in(environment, home, then),
        Err(error) => then(Err(error)),
    });
}

/// Makes a web view in a browser that runs. `then` is dropped uncalled if that ends meanwhile.
fn make_in(
    environment: ICoreWebView2Environment,
    home: Home,
    then: impl FnOnce(Result<View>) + 'static,
) {
    let then = Rc::new(Cell::new(Some(then)));
    let answer = {
        let (then, environment) = (Rc::clone(&then), environment.clone());
        move |made: Result<View>| {
            if made.is_err() {
                forget_environment(&environment);
            }
            if let Some(then) = then.take() {
                then(made);
            }
        }
    };
    let failed = answer.clone();
    let kept = environment.clone();
    let done = CreateCoreWebView2CompositionControllerCompletedHandler::create(Box::new(
        move |result, it| {
            let made = result.and_then(|()| {
                let composition = it.ok_or(E_FAIL)?;
                let controller = composition.cast::<ICoreWebView2Controller>()?;
                let web = unsafe { controller.CoreWebView2()? };
                Ok(View { environment: kept, composition, controller, web })
            });
            answer(made);
            Ok(())
        },
    ));
    let ask = || unsafe {
        let environment: ICoreWebView2Environment10 = environment.cast()?;
        let options = environment.CreateCoreWebView2ControllerOptions()?;
        if let Some(profile) = home.profile {
            options.SetProfileName(&HSTRING::from(profile))?;
        }
        options.SetIsInPrivateModeEnabled(home.private)?;
        let window = home.window;
        environment.CreateCoreWebView2CompositionControllerWithOptions(window, &options, &done)
    };
    if let Err(error) = ask() {
        failed(Err(error));
    }
}

/// Makes a web view that never shows, as only a web view leads to its profile. It cannot be one of
/// [`make`]'s: Windows refuses to compose into a message window.
fn make_hidden(
    profile: &Profile,
    then: impl FnOnce(Result<(ICoreWebView2Controller, ICoreWebView2)>) + 'static,
) {
    let (name, private) = profile_name(profile);
    environment(Partition::Local, move |environment| {
        let environment = match environment {
            Ok(environment) => environment,
            Err(error) => return then(Err(error)),
        };
        let then = Rc::new(Cell::new(Some(then)));
        let answer = {
            let (then, environment) = (Rc::clone(&then), environment.clone());
            move |made: Result<(ICoreWebView2Controller, ICoreWebView2)>| {
                if made.is_err() {
                    forget_environment(&environment);
                }
                if let Some(then) = then.take() {
                    then(made);
                }
            }
        };
        let failed = answer.clone();
        let done =
            CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |result, it| {
                answer(result.and_then(|()| {
                    let controller = it.ok_or(E_FAIL)?;
                    let web = unsafe { controller.CoreWebView2()? };
                    Ok((controller, web))
                }));
                Ok(())
            }));
        let ask = || unsafe {
            let environment: ICoreWebView2Environment10 = environment.cast()?;
            let options = environment.CreateCoreWebView2ControllerOptions()?;
            if let Some(name) = name {
                options.SetProfileName(&HSTRING::from(name))?;
            }
            options.SetIsInPrivateModeEnabled(private)?;
            environment.CreateCoreWebView2ControllerWithOptions(HWND_MESSAGE, &options, &done)
        };
        if let Err(error) = ask() {
            failed(Err(error));
        }
    });
}

/// Nothing a framed page keeps is there for another.
fn name_for_one() -> String {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    format!("page-{}", COUNT.fetch_add(1, Ordering::Relaxed))
}

/// The browser's name for a profile, and whether it forgets all of it.
fn profile_name(profile: &Profile) -> (Option<String>, bool) {
    // Folder names here do not tell upper case from lower, and few letters are allowed.
    let safe = |id: &str| -> String { id.bytes().map(|byte| format!("{byte:02x}")).collect() };
    // As long as a name may be, with room for its first letters.
    let short = |id: &str| if id.len() <= 28 { safe(id) } else { hashed(id) };
    match profile {
        Profile::Main => (None, false),
        Profile::Named(id) => (Some(format!("named-{}", short(id))), false),
        Profile::Private(id) => (Some(format!("private-{}", short(id))), true),
    }
}

/// Always the same word for an id (FNV-1a, twice with different starts).
fn hashed(id: &str) -> String {
    let hash = |start: u64| {
        id.bytes().fold(start, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3))
    };
    format!("{:016x}{:016x}", hash(0xcbf2_9ce4_8422_2325), hash(0x8422_2325_cbf2_9ce4))
}

fn clear(profile: &ICoreWebView2Profile, what: Option<Stored>, done: impl FnOnce(bool) + 'static) {
    // Match the storage types in desktop's BrowserSession.clearCookies.
    let cookies = COREWEBVIEW2_BROWSING_DATA_KINDS_COOKIES
        | COREWEBVIEW2_BROWSING_DATA_KINDS_LOCAL_STORAGE
        | COREWEBVIEW2_BROWSING_DATA_KINDS_INDEXED_DB
        | COREWEBVIEW2_BROWSING_DATA_KINDS_SERVICE_WORKERS
        | COREWEBVIEW2_BROWSING_DATA_KINDS_CACHE_STORAGE;
    let cache = COREWEBVIEW2_BROWSING_DATA_KINDS_DISK_CACHE;
    let kinds = match what {
        Some(Stored::Cookies) => cookies,
        Some(Stored::Cache) => cache,
        None => cookies | cache,
    };
    let done = Rc::new(Cell::new(Some(done)));
    let answer = {
        let done = Rc::clone(&done);
        move |cleared: bool| {
            if let Some(done) = done.take() {
                done(cleared);
            }
        }
    };
    let failed = answer.clone();
    let cleared = ClearBrowsingDataCompletedHandler::create(Box::new(move |result| {
        answer(result.is_ok());
        Ok(())
    }));
    let profile = profile.cast::<ICoreWebView2Profile2>();
    let asked = profile.and_then(|it| unsafe { it.ClearBrowsingData(kinds, &cleared) });
    if asked.is_err() {
        failed(false);
    }
}

pub fn clear_profile(profile: &Profile, remove: bool, done: impl Fn(bool) + 'static) {
    if !supported() {
        return done(true);
    }
    start_com();
    let remove = remove && matches!(profile, Profile::Named(_));
    make_hidden(profile, move |view| {
        let found = view.and_then(|(controller, web)| {
            let profile = unsafe { web.cast::<ICoreWebView2_13>()?.Profile()? };
            Ok((controller, profile))
        });
        let Ok((controller, profile)) = found else { return done(false) };
        if remove {
            // Its web views close with it.
            let removed = profile.cast::<ICoreWebView2Profile8>();
            return done(removed.and_then(|it| unsafe { it.Delete() }).is_ok());
        }
        clear(&profile, None, move |cleared| {
            let _ = unsafe { controller.Close() };
            done(cleared);
        });
    });
}

/// Writes imported cookies into a profile's jar. Like [`clear_profile`], this makes a web view that
/// never shows, because only a web view leads to a profile's cookie manager. `done` is told how many
/// cookies were written.
pub fn set_cookies(profile: &Profile, cookies: Vec<Cookie>, done: impl Fn(usize) + 'static) {
    if !supported() || !matches!(profile, Profile::Named(_)) {
        return done(0);
    }
    start_com();
    make_hidden(profile, move |view| {
        let Ok((controller, web)) = view else { return done(0) };
        let written = write_cookies(&web, &cookies);
        let _ = unsafe { controller.Close() };
        done(written);
    });
}

fn write_cookies(web: &ICoreWebView2, cookies: &[Cookie]) -> usize {
    let manager = unsafe { web.cast::<ICoreWebView2_2>().and_then(|web| web.CookieManager()) };
    let Ok(manager) = manager else { return 0 };
    cookies.iter().filter(|cookie| add_cookie(&manager, cookie).is_ok()).count()
}

fn add_cookie(manager: &ICoreWebView2CookieManager, cookie: &Cookie) -> Result<()> {
    // A host-only cookie takes the bare host as its domain, so it is not widened to subdomains.
    let domain = cookie.domain.clone().unwrap_or_else(|| host_of(&cookie.url).to_owned());
    let path = if cookie.path.is_empty() { "/" } else { &cookie.path };
    unsafe {
        let made = manager.CreateCookie(
            &HSTRING::from(&cookie.name),
            &HSTRING::from(&cookie.value),
            &HSTRING::from(&domain),
            &HSTRING::from(path),
        )?;
        made.SetIsSecure(cookie.secure)?;
        made.SetIsHttpOnly(cookie.http_only)?;
        if let Some(secs) = cookie.expiration {
            made.SetExpires(secs as f64)?;
        }
        made.SetSameSite(same_site_kind(cookie.same_site))?;
        manager.AddOrUpdateCookie(&made)
    }
}

fn same_site_kind(same_site: CookieSameSite) -> COREWEBVIEW2_COOKIE_SAME_SITE_KIND {
    match same_site {
        CookieSameSite::NoRestriction => COREWEBVIEW2_COOKIE_SAME_SITE_KIND_NONE,
        CookieSameSite::Strict => COREWEBVIEW2_COOKIE_SAME_SITE_KIND_STRICT,
        // Chromium defaults an unspecified cookie to Lax.
        CookieSameSite::Lax | CookieSameSite::Unspecified => COREWEBVIEW2_COOKIE_SAME_SITE_KIND_LAX,
    }
}

/// The bare host of a cookie's URL, used as a host-only cookie's domain.
fn host_of(url: &str) -> &str {
    let after = url.split_once("://").map_or(url, |(_, rest)| rest);
    after.split(['/', '?', '#']).next().unwrap_or(after)
}

fn devtools(view: &View, method: &str, params: &Value) {
    let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| Ok(())));
    let (method, params) = (HSTRING::from(method), HSTRING::from(params.to_string()));
    let _ = unsafe { view.web.CallDevToolsProtocolMethod(&method, &params, &done) };
}

fn read_all(stream: &windows::Win32::System::Com::IStream) -> Result<Vec<u8>> {
    let mut length = 0;
    let mut read = 0;
    unsafe {
        stream.Seek(0, STREAM_SEEK_END, Some(&raw mut length))?;
        stream.Seek(0, STREAM_SEEK_SET, None)?;
        let mut bytes = vec![0; usize::try_from(length).unwrap_or(0)];
        // SAFETY: there is room for as many bytes as it is told.
        let into = bytes.as_mut_ptr().cast();
        stream.Read(into, bytes.len() as u32, Some(&raw mut read)).ok()?;
        bytes.truncate(read as usize);
        Ok(bytes)
    }
}

/// Text WebView2 hands over. Empty when it has none.
fn text(read: impl FnOnce(*mut PWSTR) -> Result<()>) -> String {
    let mut out = PWSTR::null();
    if read(&raw mut out).is_err() || out.is_null() {
        return String::new();
    }
    take_pwstr(out)
}

/// A plain value WebView2 writes to a place it is given.
fn value<T: Default>(read: impl FnOnce(*mut T) -> Result<()>) -> T {
    let mut out = T::default();
    if read(&raw mut out).is_err() {
        return T::default();
    }
    out
}
