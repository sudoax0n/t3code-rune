//! WebKit's authentication challenge does not identify the frame. Only offer a self-signed
//! certificate matching the exact origin of the current top-level navigation.

use crate::{Certificate, Profile};
use block2::DynBlock;
use objc2::{
    ClassType,
    encode::{Encoding, RefEncode},
    msg_send,
    rc::Retained,
    runtime::AnyObject,
};
use objc2_foundation::{
    NSArray, NSData, NSError, NSOSStatusErrorDomain, NSURLAuthenticationChallenge,
    NSURLAuthenticationMethodServerTrust, NSURLCredential,
    NSURLSessionAuthChallengeDisposition as Disposition,
};
use std::ptr;

// Security exposes SecTrustRef as an opaque pointer, not an Objective-C object.
#[repr(C)]
struct SecTrust {
    _private: [u8; 0],
}

// SAFETY: the type encoding of the SecTrustRef used by both Foundation methods below.
unsafe impl RefEncode for SecTrust {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("__SecTrust", &[]));
}

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    fn SecTrustGetCertificateCount(trust: *mut SecTrust) -> isize;
    fn SecTrustGetCertificateAtIndex(trust: *mut SecTrust, index: isize) -> *const AnyObject;
    fn SecCertificateCopyData(cert: *const AnyObject) -> *mut NSData;
    fn SecTrustEvaluateWithError(trust: *mut SecTrust, error: *mut *mut NSError) -> bool;
    fn SecTrustSetAnchorCertificates(
        trust: *mut SecTrust,
        anchors: *const NSArray<AnyObject>,
    ) -> i32;
    fn SecTrustSetAnchorCertificatesOnly(trust: *mut SecTrust, only: u8) -> i32;
    fn SecTrustGetTrustResult(trust: *mut SecTrust, result: *mut u32) -> i32;
}

pub fn answer(
    profile: Option<&Profile>,
    url: &str,
    challenge: &NSURLAuthenticationChallenge,
    done: &DynBlock<dyn Fn(Disposition, *mut NSURLCredential)>,
    retry: Option<Certificate>,
    offer: impl FnOnce(Certificate),
    rejected: impl FnOnce(),
) {
    let fallback = || done.call((Disposition::PerformDefaultHandling, ptr::null_mut()));
    let Some(profile) = profile else { return fallback() };
    if matches!(profile, Profile::Private(_)) || !crate::certificate::local(url) {
        return fallback();
    }
    let space = challenge.protectionSpace();
    // SAFETY: the constant is provided by Foundation on every supported macOS release.
    let method = unsafe { NSURLAuthenticationMethodServerTrust };
    if space.isProxy() || &*space.authenticationMethod() != method {
        return fallback();
    }
    // SAFETY: serverTrust is borrowed from the protection space. Security returns borrowed
    // certificates and a retained CFData (toll-free bridged to NSData) for the DER bytes.
    let trust = unsafe {
        let trust: *mut SecTrust = msg_send![&*space, serverTrust];
        let mut error = ptr::null_mut();
        if trust.is_null() || SecTrustEvaluateWithError(trust, &mut error) {
            return fallback();
        }
        // SecTrustEvaluateWithError returns a retained CFError, bridged to NSError.
        let Some(error) = Retained::from_raw(error) else { return fallback() };
        const NOT_TRUSTED: isize = -67843;
        const CREATE_CHAIN_FAILED: isize = -25318;
        if &*error.domain() != NSOSStatusErrorDomain
            || !matches!(error.code(), NOT_TRUSTED | CREATE_CHAIN_FAILED)
        {
            return fallback();
        }
        let mut result = 0;
        // kSecTrustResultRecoverableTrustFailure. Never override a fatal failure or a denial.
        if SecTrustGetTrustResult(trust, &mut result) != 0
            || result != 5
            || SecTrustGetCertificateCount(trust) != 1
        {
            return fallback();
        }
        let leaf = SecTrustGetCertificateAtIndex(trust, 0);
        if leaf.is_null() {
            return fallback();
        }
        let Some(data) = Retained::from_raw(SecCertificateCopyData(leaf)) else {
            return fallback();
        };
        let Some(cert) = Certificate::checked(
            profile,
            url,
            &space.host().to_string(),
            space.port(),
            &data.to_vec(),
        ) else {
            return fallback();
        };
        if retry.as_ref() != Some(&cert) {
            done.call((Disposition::CancelAuthenticationChallenge, ptr::null_mut()));
            return offer(cert);
        }
        // Limit the change to this trust object. Require WebKit's original policies to
        // pass with only this certificate as an anchor, including on every later visit.
        let anchors = NSArray::from_slice(&[&*leaf]);
        if SecTrustSetAnchorCertificates(trust, Retained::as_ptr(&anchors)) != 0
            || SecTrustSetAnchorCertificatesOnly(trust, 1) != 0
            || !SecTrustEvaluateWithError(trust, ptr::null_mut())
        {
            done.call((Disposition::CancelAuthenticationChallenge, ptr::null_mut()));
            return rejected();
        }
        trust
    };
    // SAFETY: use this challenge's live trust only after checking its leaf.
    let credential: Retained<NSURLCredential> =
        unsafe { msg_send![NSURLCredential::class(),credentialForTrust:trust] };
    done.call((Disposition::UseCredential, Retained::as_ptr(&credential).cast_mut()));
}
