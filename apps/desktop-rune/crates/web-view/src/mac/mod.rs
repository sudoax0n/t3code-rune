//! WKWebView, held in the empty view Rune keeps in place.

mod certificate;
mod delegate;
mod panels;
mod proxy;
pub use proxy::proxy_supported;
mod view;

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Instant;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{MainThreadMarker, MainThreadOnly, msg_send, sel};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua,
    NSBitmapImageFileType, NSBitmapImageRep, NSImage, NSView,
};
use objc2_foundation::{
    NSArray, NSBundle, NSDate, NSDictionary, NSError, NSHTTPCookie, NSHTTPCookieDomain,
    NSHTTPCookieExpires, NSHTTPCookieName, NSHTTPCookiePath, NSHTTPCookieSameSiteLax,
    NSHTTPCookieSameSitePolicy, NSHTTPCookieSameSiteStrict, NSHTTPCookieSecure, NSHTTPCookieValue,
    NSKeyValueObservingOptions, NSObjectNSKeyValueObserverRegistration, NSObjectProtocol, NSRect,
    NSSet, NSString, NSURL, NSURLRequest, NSUUID, ns_string,
};
use objc2_web_kit::{
    WKContentRuleList, WKContentRuleListStore, WKContentWorld, WKFindConfiguration, WKFindResult,
    WKMediaPlaybackState, WKSnapshotConfiguration, WKUserScript, WKUserScriptInjectionTime,
    WKWebView, WKWebViewConfiguration, WKWebsiteDataStore, WKWebsiteDataTypeCookies,
    WKWebsiteDataTypeDiskCache, WKWebsiteDataTypeFetchCache, WKWebsiteDataTypeIndexedDBDatabases,
    WKWebsiteDataTypeLocalStorage, WKWebsiteDataTypeMemoryCache,
    WKWebsiteDataTypeOfflineWebApplicationCache, WKWebsiteDataTypeServiceWorkerRegistrations,
};
use rune::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use rune::{El, NativeView};

use crate::{
    Content, Cookie, CookieSameSite, Emit, Event, Framed, Popup, Profile, Stored, WantsKey, origin,
    picked, rules,
};
use delegate::Delegate;
use view::PageView;

/// The name our scripts post to, in the world only they run in.
const NOTES: &str = "t3";
/// What the address bar and the tab show, watched for changes the page makes by itself.
const WATCHED: [&str; 5] = ["URL", "title", "loading", "canGoBack", "canGoForward"];
/// Sites that turn away browsers they do not know look for this at the end of the name.
const BROWSER_NAME: &str = "Version/18.0 Safari/605.1.15";

pub fn supported() -> bool {
    MainThreadMarker::new().is_some()
}

/// Use Safari explicitly even when this app is the default browser. Keep the URL out of
/// process arguments and let Launch Services report whether it opened.
pub fn open_in_safari(url: &str, done: impl Fn(bool) + Send + Sync + 'static) {
    use objc2_app_kit::{NSRunningApplication, NSWorkspace, NSWorkspaceOpenConfiguration};

    let workspace = NSWorkspace::sharedWorkspace();
    let safari = workspace.URLForApplicationWithBundleIdentifier(ns_string!("com.apple.Safari"));
    let address = NSURL::URLWithString(&NSString::from_str(url));
    let (Some(safari), Some(address)) = (safari, address) else {
        return done(false);
    };
    let opened = RcBlock::new(move |_: *mut NSRunningApplication, error: *mut NSError| {
        done(error.is_null());
    });
    workspace.openURLs_withApplicationAtURL_configuration_completionHandler(
        &NSArray::from_slice(&[&*address]),
        &safari,
        &NSWorkspaceOpenConfiguration::configuration(),
        Some(&opened),
    );
}

/// What the page's callbacks share with it.
struct Shared {
    /// None while a window a page opened waits to be shown. What it says is kept in `early`.
    emit: RefCell<Option<Emit>>,
    early: RefCell<Vec<Event>>,
    framed: bool,
    last_used: Cell<Option<Instant>>,
    /// Whether what is under the pointer scrolls or zooms with the wheel.
    takes_wheel: Cell<bool>,
    wants_key: RefCell<Option<WantsKey>>,
}

impl Shared {
    fn new(framed: bool) -> Rc<Self> {
        Rc::new(Self {
            emit: RefCell::new(None),
            early: RefCell::default(),
            framed,
            last_used: Cell::new(None),
            takes_wheel: Cell::new(false),
            wants_key: RefCell::new(None),
        })
    }

    fn tell(&self, event: Event) {
        match &*self.emit.borrow() {
            Some(emit) => emit(event),
            None => self.early.borrow_mut().push(event),
        }
    }

    fn listen(&self, emit: Emit) {
        self.early.take().into_iter().for_each(&*emit);
        *self.emit.borrow_mut() = Some(emit);
    }
}

thread_local! {
    /// Windows pages opened that are not shown yet, by the number of their [`Popup`].
    static WAITING: RefCell<HashMap<u64, Page>> = RefCell::default();
}

/// Makes the window a page asked for. WebKit loads its address, and links the two.
fn open_popup(
    mtm: MainThreadMarker,
    config: &WKWebViewConfiguration,
    url: &str,
) -> (Popup, Retained<WKWebView>) {
    let shared = Shared::new(false);
    let delegate = Delegate::new(mtm, Rc::clone(&shared), None);
    delegate.opening(url);
    let page = Page::build(mtm, NSRect::ZERO, config, delegate, shared);
    let view = page.view.clone().into_super();
    let popup = Popup::next();
    WAITING.with_borrow_mut(|waiting| waiting.insert(popup.0.0, page));
    (popup, view)
}

pub fn forget_popup(id: u64) {
    // Ending the page runs WebKit's code, which must not find this borrowed.
    let page = WAITING.with_borrow_mut(|waiting| waiting.remove(&id));
    drop(page);
}

/// The view Rune keeps in place for a page.
fn host(slot: &NativeView) -> Option<&NSView> {
    let RawWindowHandle::AppKit(handle) = slot.window_handle().ok()?.as_raw() else { return None };
    // SAFETY: Rune keeps the slot's view alive while the slot lives, and pages are made on the main
    // thread.
    Some(unsafe { handle.ns_view.cast().as_ref() })
}

pub struct Page {
    view: Retained<PageView>,
    delegate: Retained<Delegate>,
    shared: Rc<Shared>,
    dark: Cell<Option<bool>>,
}

impl Page {
    pub fn new(slot: &NativeView, content: Content, emit: Emit) -> Option<Self> {
        let mtm = MainThreadMarker::new()?;
        let host = host(slot)?;
        let shared = Shared::new(matches!(content, Content::Framed(_)));
        shared.listen(emit);
        let delegate = Delegate::new(mtm, Rc::clone(&shared), Some(&content));
        let config = configuration(mtm, &content, &delegate)?;
        let page = Self::build(mtm, host.bounds(), &config, delegate, shared);
        if page.shared.framed {
            clear_background(&page.view);
        }
        host.addSubview(&page.view);
        match content {
            Content::Framed(framed) => page.load_framed(mtm, &framed)?,
            Content::Browser(browser) => page.open(&browser.url),
        }
        Some(page)
    }

    /// The window a page opened, now shown.
    pub fn popup(slot: &NativeView, id: u64, emit: Emit) -> Option<Self> {
        let host = host(slot)?;
        let page = WAITING.with_borrow_mut(|waiting| waiting.remove(&id))?;
        page.view.setFrame(host.bounds());
        host.addSubview(&page.view);
        page.shared.listen(emit);
        Some(page)
    }

    fn build(
        mtm: MainThreadMarker,
        frame: NSRect,
        config: &WKWebViewConfiguration,
        delegate: Retained<Delegate>,
        shared: Rc<Shared>,
    ) -> Self {
        let view = PageView::new(mtm, frame, config, Rc::clone(&shared));
        // SAFETY: the view holds its delegates weakly, and `Page` keeps them until it lets go.
        unsafe {
            view.setNavigationDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            view.setUIDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            if !shared.framed {
                for name in WATCHED {
                    view.addObserver_forKeyPath_options_context(
                        &delegate,
                        &NSString::from_str(name),
                        NSKeyValueObservingOptions::empty(),
                        std::ptr::null_mut(),
                    );
                }
                view.setAllowsBackForwardNavigationGestures(true);
                view.setAllowsMagnification(true);
                if view.respondsToSelector(sel!(setInspectable:)) {
                    view.setInspectable(true);
                }
            }
        }
        Self { view, delegate, shared, dark: Cell::new(None) }
    }

    /// The page only loads once the rules about local addresses are in place.
    fn load_framed(&self, mtm: MainThreadMarker, framed: &Framed) -> Option<()> {
        let base = NSURL::URLWithString(&NSString::from_str(&origin(&framed.url)?))?;
        let view = self.view.clone();
        let shared = Rc::clone(&self.shared);
        let page_url = framed.url.clone();
        with_rules(mtm, origin(&framed.url)?, move |rules| {
            let Some(rules) = rules else {
                let message = "The rules for this page could not be set up".to_owned();
                shared.tell(Event::Failed { url: page_url.clone(), message });
                return;
            };
            // SAFETY: plain calls on live objects, on the main thread.
            unsafe {
                view.configuration().userContentController().addContentRuleList(rules);
                view.loadHTMLString_baseURL(&NSString::from_str(crate::SHELL), Some(&base));
            }
        });
        Some(())
    }

    /// Runs a script where the page cannot see it.
    pub fn run(&self, script: &str) {
        let Some(mtm) = MainThreadMarker::new() else { return };
        // SAFETY: plain call on a live object, on the main thread.
        unsafe {
            self.view.evaluateJavaScript_inFrame_inContentWorld_completionHandler(
                &NSString::from_str(script),
                None,
                &our_world(mtm),
                None,
            );
        }
    }

    /// Like [`Self::run`], for a script that gives back text.
    pub fn evaluate(&self, request: std::sync::Arc<str>, script: &str) {
        let Some(mtm) = MainThreadMarker::new() else { return };
        let shared = Rc::clone(&self.shared);
        let done = RcBlock::new(move |answer: *mut AnyObject, _: *mut NSError| {
            // SAFETY: WebKit passes a live object or null.
            let answer = unsafe { answer.as_ref() }.and_then(|it| it.downcast_ref::<NSString>());
            shared.tell(picked(request.clone(), answer.map(NSString::to_string)));
        });
        // SAFETY: plain call on a live object, on the main thread.
        unsafe {
            self.view.evaluateJavaScript_inFrame_inContentWorld_completionHandler(
                &NSString::from_str(script),
                None,
                &our_world(mtm),
                Some(&done),
            );
        }
    }

    pub fn retry(&self, url: &str, certificate: crate::Certificate) {
        self.delegate.retry(certificate);
        self.open(url);
    }

    pub fn open(&self, url: &str) {
        let Some(address) = NSURL::URLWithString(&NSString::from_str(url)) else {
            let message = "The address is not valid".to_owned();
            self.shared.tell(Event::Failed { url: url.to_owned(), message });
            return;
        };
        self.delegate.opening(url);
        unsafe { self.view.loadRequest(&NSURLRequest::requestWithURL(&address)) };
    }

    pub fn back(&self) {
        unsafe { self.view.goBack() };
    }

    pub fn forward(&self) {
        unsafe { self.view.goForward() };
    }

    pub fn reload(&self, fresh: bool) {
        unsafe {
            // A page that never loaded has no address to load again.
            if self.view.URL().is_none() {
                self.open(&self.delegate.last_opened());
            } else if fresh {
                self.view.reloadFromOrigin();
            } else {
                self.view.reload();
            }
        }
    }

    pub fn stop(&self) {
        unsafe { self.view.stopLoading() };
    }

    pub fn find(&self, text: &str, backwards: bool) {
        let Some(mtm) = MainThreadMarker::new() else { return };
        let shared = Rc::clone(&self.shared);
        let done = RcBlock::new(move |result: std::ptr::NonNull<WKFindResult>| {
            // SAFETY: WebKit passes a live result.
            shared.tell(Event::Found(unsafe { result.as_ref().matchFound() }));
        });
        unsafe {
            let how = WKFindConfiguration::new(mtm);
            how.setBackwards(backwards);
            how.setWraps(true);
            let text = NSString::from_str(text);
            self.view.findString_withConfiguration_completionHandler(&text, Some(&how), &done);
        }
    }

    pub fn set_zoom(&self, zoom: f32) {
        unsafe { self.view.setPageZoom(zoom.into()) };
    }

    /// There is no public way to open them, so this asks first whether the private one is there.
    /// The page's own menu has Inspect Element either way.
    pub fn toggle_developer_tools(&self) {
        // SAFETY: each selector is checked before it is sent, and none takes arguments.
        unsafe {
            if !self.view.respondsToSelector(sel!(_inspector)) {
                return;
            }
            let inspector: Option<Retained<AnyObject>> = msg_send![&*self.view, _inspector];
            let Some(inspector) = inspector else { return };
            let knows = |step| -> bool { msg_send![&*inspector, respondsToSelector: step] };
            let is_open = knows(sel!(isVisible)) && msg_send![&*inspector, isVisible];
            // Attached, they would take part of the page's place, which is Rune's to give.
            let steps: &[_] = if is_open { &[sel!(close)] } else { &[sel!(show), sel!(detach)] };
            for step in steps.iter().filter(|step| knows(**step)) {
                let _: *mut AnyObject = msg_send![&*inspector, performSelector: *step];
            }
        }
    }

    pub fn clear(&self, what: Stored) {
        let store = unsafe { self.view.configuration().websiteDataStore() };
        clear(&store, Some(what), || {});
    }

    pub fn take_picture(&self, request: std::sync::Arc<str>) {
        let Some(mtm) = MainThreadMarker::new() else { return };
        let shared = Rc::clone(&self.shared);
        let done = RcBlock::new(move |image: *mut NSImage, _: *mut NSError| {
            // SAFETY: WebKit passes a live image or null.
            shared.tell(Event::Picture(request.clone(), unsafe { image.as_ref() }.and_then(png)));
        });
        unsafe {
            let how = WKSnapshotConfiguration::new(mtm);
            how.setAfterScreenUpdates(false);
            self.view.takeSnapshotWithConfiguration_completionHandler(Some(&how), &done);
        }
    }

    pub fn focus(&self) {
        if let Some(window) = self.view.window() {
            window.makeFirstResponder(Some(&self.view));
        }
    }

    pub fn ask_busy(&self, request: std::sync::Arc<str>) {
        let later = Rc::downgrade(&self.shared);
        let done = RcBlock::new(move |state: WKMediaPlaybackState| {
            let Some(shared) = later.upgrade() else { return };
            let busy = state == WKMediaPlaybackState::Playing;
            shared.tell(Event::Picked(request.clone(), Some(serde_json::json!({ "busy": busy }))));
        });
        // SAFETY: plain call on a live web view, on the main thread.
        unsafe { self.view.requestMediaPlaybackStateWithCompletionHandler(&done) };
    }

    pub fn is_downloading(&self) -> bool {
        self.delegate.is_downloading()
    }

    pub fn is_focused(&self) -> bool {
        let first = self.view.window().and_then(|window| window.firstResponder());
        let first = first.and_then(|responder| responder.downcast::<NSView>().ok());
        first.is_some_and(|first| first.isDescendantOf(&self.view))
    }

    pub fn last_used(&self) -> Option<Instant> {
        self.shared.last_used.get()
    }

    /// What `prefers-color-scheme` and the page's own controls follow.
    pub fn set_dark(&self, dark: bool) {
        if self.dark.replace(Some(dark)) == Some(dark) {
            return;
        }
        // SAFETY: the names are constants of the system's.
        let name = unsafe { if dark { NSAppearanceNameDarkAqua } else { NSAppearanceNameAqua } };
        self.view.setAppearance(NSAppearance::appearanceNamed(name).as_deref());
    }

    pub fn set_wants_key(&self, wants: WantsKey) {
        *self.shared.wants_key.borrow_mut() = Some(wants);
    }

    pub fn stand_in(&self, host: El) -> El {
        host
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        // SAFETY: undoes what `new` did, on the main thread, where `Page` always lives.
        unsafe {
            if !self.shared.framed {
                for name in WATCHED {
                    let name = NSString::from_str(name);
                    self.view.removeObserver_forKeyPath(&self.delegate, &name);
                }
            }
            self.view.setNavigationDelegate(None);
            self.view.setUIDelegate(None);
            self.view.stopLoading();
            // The controller holds the delegate strongly.
            self.view.configuration().userContentController().removeAllScriptMessageHandlers();
        }
        self.view.removeFromSuperview();
    }
}

/// WebKit forgets a named world, and all its scripts stored, once nobody holds it. A browser page has
/// no script or handler that does, so keep it here for state to last between two calls.
fn our_world(mtm: MainThreadMarker) -> Retained<WKContentWorld> {
    thread_local! {
        static WORLD: OnceCell<Retained<WKContentWorld>> = const { OnceCell::new() };
    }
    WORLD.with(|world| {
        // SAFETY: plain call, on the main thread.
        let make = || unsafe { WKContentWorld::worldWithName(ns_string!("t3"), mtm) };
        world.get_or_init(make).clone()
    })
}

fn configuration(
    mtm: MainThreadMarker,
    content: &Content,
    delegate: &Delegate,
) -> Option<Retained<WKWebViewConfiguration>> {
    // SAFETY: plain setters, on the main thread, before the view exists.
    unsafe {
        let config = WKWebViewConfiguration::new(mtm);
        let preferences = config.preferences();
        preferences.setJavaScriptCanOpenWindowsAutomatically(false);
        preferences.setElementFullscreenEnabled(true);
        match content {
            Content::Framed(framed) => {
                config.setWebsiteDataStore(&WKWebsiteDataStore::nonPersistentDataStore(mtm));
                let scripts = config.userContentController();
                let world = our_world(mtm);
                scripts.addScriptMessageHandler_contentWorld_name(
                    ProtocolObject::from_ref(delegate),
                    &world,
                    &NSString::from_str(NOTES),
                );
                let start = WKUserScriptInjectionTime::AtDocumentStart;
                let end = WKUserScriptInjectionTime::AtDocumentEnd;
                let mut activity = include_str!("../activity.js").to_owned();
                if framed.proof.is_none() {
                    activity.push_str(include_str!("../selection.js"));
                }
                let ours = [(activity, start, false), (crate::shell_script(framed), end, true)];
                for (source, when, only_top) in ours {
                    let script =
                        WKUserScript::initWithSource_injectionTime_forMainFrameOnly_inContentWorld(
                            WKUserScript::alloc(mtm),
                            &NSString::from_str(&source),
                            when,
                            only_top,
                            &world,
                        );
                    scripts.addUserScript(&script);
                }
            }
            Content::Browser(browser) => {
                let store = match &browser.proxy {
                    Some(proxy) => proxy::store(mtm, proxy, &browser.profile)?,
                    None => data_store(mtm, &browser.profile),
                };
                config.setWebsiteDataStore(&store);
                config.setApplicationNameForUserAgent(Some(&NSString::from_str(BROWSER_NAME)));
                // The packager adds this key only after checking the profile. Approved
                // builds leave WebAuthn entirely to WebKit.
                if NSBundle::mainBundle()
                    .objectForInfoDictionaryKey(ns_string!("T3BrowserPasskeys"))
                    .is_none()
                {
                    let script = WKUserScript::initWithSource_injectionTime_forMainFrameOnly(
                        WKUserScript::alloc(mtm),
                        &NSString::from_str(include_str!("passkeys.js")),
                        WKUserScriptInjectionTime::AtDocumentStart,
                        false,
                    );
                    config.userContentController().addUserScript(&script);
                }
                // Adds Inspect Element to the page's menu.
                if preferences.respondsToSelector(sel!(_setDeveloperExtrasEnabled:)) {
                    let _: () = msg_send![&*preferences, _setDeveloperExtrasEnabled: true];
                }
            }
        }
        Some(config)
    }
}

/// Whether a named profile keeps a store of its own, which needs macOS 14.
pub fn keeps_named_profiles() -> bool {
    identifier(&Profile::Named("any".into())).is_some()
}

fn identifier(profile: &Profile) -> Option<Retained<NSUUID>> {
    let Profile::Named(id) = profile else { return None };
    let class = <WKWebsiteDataStore as objc2::ClassType>::class();
    let knows: bool =
        unsafe { msg_send![class, respondsToSelector: sel!(dataStoreForIdentifier:)] };
    if !knows {
        return None;
    }
    NSUUID::from_string(&NSString::from_str(&uuid_for(id)))
}

fn data_store(mtm: MainThreadMarker, profile: &Profile) -> Retained<WKWebsiteDataStore> {
    if *profile == Profile::Main {
        return unsafe { WKWebsiteDataStore::defaultDataStore(mtm) };
    }
    if let Some(id) = identifier(profile) {
        return unsafe { WKWebsiteDataStore::dataStoreForIdentifier(&id, mtm) };
    }
    // macOS 13 can only keep named profiles in memory.
    thread_local! {
        static PRIVATE: RefCell<HashMap<Profile, objc2::rc::Weak<WKWebsiteDataStore>>> =
            RefCell::default();
    }
    PRIVATE.with_borrow_mut(|kept| {
        if let Some(store) = kept.get(profile).and_then(objc2::rc::Weak::load) {
            return store;
        }
        kept.retain(|_, store| store.load().is_some());
        let store = unsafe { WKWebsiteDataStore::nonPersistentDataStore(mtm) };
        kept.insert(profile.clone(), objc2::rc::Weak::from_retained(&store));
        store
    })
}

fn clear(store: &WKWebsiteDataStore, what: Option<Stored>, done: impl Fn() + 'static) {
    // Match the storage types in desktop's BrowserSession.clearCookies.
    unsafe {
        let cookies = [
            WKWebsiteDataTypeCookies,
            WKWebsiteDataTypeLocalStorage,
            WKWebsiteDataTypeIndexedDBDatabases,
            WKWebsiteDataTypeServiceWorkerRegistrations,
            WKWebsiteDataTypeFetchCache,
        ];
        let cache = [
            WKWebsiteDataTypeDiskCache,
            WKWebsiteDataTypeMemoryCache,
            WKWebsiteDataTypeOfflineWebApplicationCache,
        ];
        let names = match what {
            Some(Stored::Cookies) => NSSet::from_slice(&cookies),
            Some(Stored::Cache) => NSSet::from_slice(&cache),
            None => NSSet::from_slice(&[cookies.as_slice(), cache.as_slice()].concat()),
        };
        store.removeDataOfTypes_modifiedSince_completionHandler(
            &names,
            &NSDate::distantPast(),
            &RcBlock::new(done),
        );
    }
}

pub fn clear_profile(profile: &Profile, remove: bool, done: impl Fn(bool) + 'static) {
    let Some(mtm) = MainThreadMarker::new() else { return done(false) };
    if remove && let Some(id) = identifier(profile) {
        let removed = RcBlock::new(move |error: *mut NSError| done(error.is_null()));
        // A profile which has never run has no store to delete.
        let found = RcBlock::new(move |ids: std::ptr::NonNull<NSArray<NSUUID>>| unsafe {
            if ids.as_ref().containsObject(&id) {
                WKWebsiteDataStore::removeDataStoreForIdentifier_completionHandler(
                    &id, &removed, mtm,
                );
            } else {
                removed.call((std::ptr::null_mut(),));
            }
        });
        unsafe { WKWebsiteDataStore::fetchAllDataStoreIdentifiers(&found, mtm) };
    } else {
        clear(&data_store(mtm, profile), None, move || done(true));
    }
}

/// Writes imported cookies into a profile's jar. `done` is told how many were written, on the main
/// thread. A profile that is only ever imported into gets its store made here, which the next page
/// in that profile then shares.
pub fn set_cookies(profile: &Profile, cookies: Vec<Cookie>, done: impl Fn(usize) + 'static) {
    let Some(mtm) = MainThreadMarker::new() else { return done(0) };
    // Never fall back to the default store or a temporary store on older macOS.
    let Some(id) = identifier(profile) else { return done(0) };
    let store = unsafe { WKWebsiteDataStore::dataStoreForIdentifier(&id, mtm) };
    // SAFETY: plain call on a live data store, on the main thread.
    let jar = unsafe { store.httpCookieStore() };

    let built: Vec<Retained<NSHTTPCookie>> = cookies.iter().filter_map(make_cookie).collect();
    let count = built.len();
    if count == 0 {
        return done(0);
    }
    // One by one: the call for a whole list only exists since macOS 26.
    let left = Cell::new(count);
    // WebKit throws away cookies it has not saved yet when the last hold on their store goes, so
    // keep the store until they are written.
    let finished = RcBlock::new(move || {
        let _held = &store;
        left.set(left.get() - 1);
        if left.get() == 0 {
            done(count);
        }
    });
    for cookie in &built {
        // SAFETY: a live cookie store and a live cookie, on the main thread.
        unsafe { jar.setCookie_completionHandler(cookie, Some(&finished)) };
    }
}

/// Builds an `NSHTTPCookie` from an imported one. `None` when the system rejects the properties, or
/// would let a page's scripts read a cookie that its site keeps from them.
fn make_cookie(cookie: &Cookie) -> Option<Retained<NSHTTPCookie>> {
    let name = NSString::from_str(&cookie.name);
    let value = NSString::from_str(&cookie.value);
    let path = NSString::from_str(if cookie.path.is_empty() { "/" } else { &cookie.path });
    // A host-only cookie takes the bare host as its domain, so it is not widened to subdomains.
    let domain =
        NSString::from_str(cookie.domain.as_deref().unwrap_or_else(|| host_of(&cookie.url)));
    let truth = NSString::from_str("TRUE");
    let expires = cookie.expiration.map(|secs| NSDate::dateWithTimeIntervalSince1970(secs as f64));

    let mut keys: Vec<&NSString> = Vec::new();
    let mut values: Vec<&AnyObject> = Vec::new();
    // SAFETY: the property-key names are constants of the system's; the values live to the call.
    unsafe {
        keys.push(NSHTTPCookieName);
        values.push(&*name);
        keys.push(NSHTTPCookieValue);
        values.push(&*value);
        keys.push(NSHTTPCookiePath);
        values.push(&*path);
        keys.push(NSHTTPCookieDomain);
        values.push(&*domain);
        if cookie.secure {
            keys.push(NSHTTPCookieSecure);
            values.push(&*truth);
        }
        if cookie.http_only {
            // The system has no constant for it. WebKit writes the same name for its own cookies.
            keys.push(ns_string!("HttpOnly"));
            values.push(&*truth);
        }
        if let Some(expires) = &expires {
            keys.push(NSHTTPCookieExpires);
            values.push(&**expires);
        }
        match cookie.same_site {
            CookieSameSite::Lax => {
                keys.push(NSHTTPCookieSameSitePolicy);
                values.push(NSHTTPCookieSameSiteLax);
            }
            CookieSameSite::Strict => {
                keys.push(NSHTTPCookieSameSitePolicy);
                values.push(NSHTTPCookieSameSiteStrict);
            }
            _ => {}
        }
    }
    let properties: Retained<NSDictionary<NSString, AnyObject>> =
        NSDictionary::from_slices(&keys, &values);
    // SAFETY: the dictionary holds only the property types the system expects.
    let made = unsafe { NSHTTPCookie::cookieWithProperties(&properties) }?;
    (made.isHTTPOnly() == cookie.http_only).then_some(made)
}

/// The bare host of a cookie's URL, used as a host-only cookie's domain.
fn host_of(url: &str) -> &str {
    let after = url.split_once("://").map_or(url, |(_, rest)| rest);
    after.split(['/', '?', '#']).next().unwrap_or(after)
}

/// A profile's id is a UUID already, or a word that always gives the same one.
fn uuid_for(id: &str) -> String {
    if NSUUID::from_string(&NSString::from_str(id)).is_some() {
        return id.to_owned();
    }
    // FNV-1a, twice with different starts.
    let hash = |start: u64| {
        id.bytes().fold(start, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3))
    };
    let (high, low) = (hash(0xcbf2_9ce4_8422_2325), hash(0x8422_2325_cbf2_9ce4));
    let hex = format!("{high:016x}{low:016x}");
    [&hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..]].join("-")
}

/// Lets what the window draws behind the page show until the page paints.
fn clear_background(view: &PageView) {
    if view.respondsToSelector(sel!(_setDrawsBackground:)) {
        let _: () = unsafe { msg_send![view, _setDrawsBackground: false] };
    }
}

type Rules = Retained<WKContentRuleList>;

/// The rules for pages of one server, made once and kept while the app runs.
fn with_rules(
    mtm: MainThreadMarker,
    server: String,
    then: impl Fn(Option<&WKContentRuleList>) + 'static,
) {
    thread_local! {
        static READY: RefCell<HashMap<String, Rules>> = RefCell::default();
    }
    if let Some(rules) = READY.with_borrow(|ready| ready.get(&server).cloned()) {
        then(Some(&rules));
        return;
    }
    let source = rules::local_addresses(&format!("{server}api/assets/"));
    let Some(store) = (unsafe { WKContentRuleListStore::defaultStore(mtm) }) else {
        then(None);
        return;
    };
    let name = format!("t3-pages-{}", uuid_for(&server));
    let done = RcBlock::new(move |rules: *mut WKContentRuleList, _: *mut NSError| {
        // SAFETY: WebKit passes a live list or null.
        let rules = unsafe { Retained::retain(rules) };
        if let Some(rules) = &rules {
            READY.with_borrow_mut(|ready| ready.insert(server.clone(), rules.clone()));
        }
        then(rules.as_deref());
    });
    unsafe {
        store.compileContentRuleListForIdentifier_encodedContentRuleList_completionHandler(
            Some(&NSString::from_str(&name)),
            Some(&NSString::from_str(&source)),
            Some(&done),
        );
    }
}

fn png(image: &NSImage) -> Option<Vec<u8>> {
    let bitmap = NSBitmapImageRep::imageRepWithData(&*image.TIFFRepresentation()?)?;
    let options = NSDictionary::new();
    // SAFETY: no options, so none of a wrong type.
    let data =
        unsafe { bitmap.representationUsingType_properties(NSBitmapImageFileType::PNG, &options)? };
    Some(data.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_imported_cookie_keeps_its_protections() {
        for on in [true, false] {
            let cookie = Cookie {
                url: "https://example.test/".into(),
                name: "sid".into(),
                value: "made-up".into(),
                domain: None,
                path: "/".into(),
                secure: on,
                http_only: on,
                expiration: Some(4_000_000_000),
                same_site: CookieSameSite::Lax,
            };
            let made = make_cookie(&cookie).unwrap();
            assert_eq!((made.isHTTPOnly(), made.isSecure()), (on, on));
            assert_eq!(made.domain().to_string(), "example.test");
        }
    }
}
