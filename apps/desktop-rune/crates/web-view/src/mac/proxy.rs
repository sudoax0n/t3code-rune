//! WebKit's proxy settings apply to the whole data store. Give each remote profile its own
//! in-memory store, never the default one. A failed setup must not load the URL directly.

use crate::Proxy;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{MainThreadMarker, msg_send, sel};
use objc2_foundation::{NSArray, NSObjectProtocol};
use objc2_web_kit::WKWebsiteDataStore;
use std::ffi::{CString, c_char, c_void};
use std::sync::OnceLock;

#[link(name = "Network", kind = "framework")]
unsafe extern "C" {
    fn nw_endpoint_create_host(host: *const c_char, port: *const c_char) -> *mut AnyObject;
    fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
}

type Make = unsafe extern "C" fn(*const AnyObject) -> *mut AnyObject;
type Credentials = unsafe extern "C" fn(*const AnyObject, *const c_char, *const c_char);

// Rune also runs on macOS 13. Resolve the Network.framework APIs added in 14 only if available.
fn functions() -> Option<(Make, Credentials)> {
    static API: OnceLock<Option<(Make, Credentials)>> = OnceLock::new();
    *API.get_or_init(|| {
        let all = -2isize as *mut c_void; // RTLD_DEFAULT on Darwin
        // SAFETY: symbol names and signatures from Network/proxy_config.h.
        unsafe {
            let make = dlsym(all, c"nw_proxy_config_create_socksv5".as_ptr());
            let auth = dlsym(all, c"nw_proxy_config_set_username_and_password".as_ptr());
            if make.is_null() || auth.is_null() {
                return None;
            }
            Some((
                std::mem::transmute::<*mut c_void, Make>(make),
                std::mem::transmute::<*mut c_void, Credentials>(auth),
            ))
        }
    })
}

pub fn proxy_supported() -> bool {
    functions().is_some() && objc2::available!(macos = 14.0)
}

pub fn store(
    mtm: MainThreadMarker,
    proxy: &Proxy,
    profile: &crate::Profile,
) -> Option<Retained<WKWebsiteDataStore>> {
    let (make, credentials) = functions()?;
    let port = CString::new(proxy.port.to_string()).ok()?;
    let password = CString::new(proxy.password.as_str()).ok()?;
    let partition = crate::Profile::Private(format!("remote:{}:{profile:?}", proxy.password));
    let data = super::data_store(mtm, &partition);
    if !data.respondsToSelector(sel!(setProxyConfigurations:)) {
        return None;
    }
    // SAFETY: Network objects are retained Objective-C objects. The strings live through
    // the calls that copy them, and WebKit retains the configuration. Failover defaults off.
    unsafe {
        let endpoint =
            Retained::from_raw(nw_endpoint_create_host(c"127.0.0.1".as_ptr(), port.as_ptr()))?;
        let config = Retained::from_raw(make(&*endpoint))?;
        credentials(&*config, c"rune".as_ptr(), password.as_ptr());
        let proxies = NSArray::from_retained_slice(&[config]);
        let _: () = msg_send![&*data, setProxyConfigurations: &*proxies];
    }
    Some(data)
}
