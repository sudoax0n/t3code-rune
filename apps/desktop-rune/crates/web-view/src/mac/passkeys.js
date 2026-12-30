// Only installed in Mac browser tabs built without the browser passkey entitlement.
(() => {
  if (typeof CredentialsContainer !== "function" || typeof PublicKeyCredential !== "function") return;
  const message =
    "This version of T3 Code Rune can’t use passkeys. Open the site in Safari or choose another sign-in method.";
  const container = CredentialsContainer.prototype;
  let notified = false;
  for (const name of ["create", "get"]) {
    const native = container[name];
    if (typeof native !== "function") continue;
    container[name] = function (options) {
      // Passwords and background autofill must keep working as the page loads.
      if (!options?.publicKey || options.mediation === "conditional" || options.signal?.aborted) {
        return Reflect.apply(native, this, arguments);
      }
      // Sites often replace the error with “Cancelled”. Show the reason once on a user gesture,
      // after the rejection, so the request never waits for the person to dismiss the sheet.
      if (!notified && navigator.userActivation?.isActive) {
        notified = true;
        setTimeout(() => window.alert(message), 0);
      }
      return Promise.reject(new DOMException(message, "NotAllowedError"));
    };
  }
})();
