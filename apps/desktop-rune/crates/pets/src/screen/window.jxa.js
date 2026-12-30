ObjC.import("AppKit");
ObjC.import("CoreGraphics");
ObjC.import("ApplicationServices");

// Only static labels in the focused window. Never request a text field's value.
function labels(pid, title) {
  if (!$.AXIsProcessTrusted()) return null;
  function read(element, name) {
    const value = Ref();
    return $.AXUIElementCopyAttributeValue(element, $(name), value) === 0 ? value[0] : null;
  }
  const window = read($.AXUIElementCreateApplication(pid), "AXFocusedWindow");
  if (!window || ObjC.unwrap(read(window, "AXTitle")) !== title) return null;
  const queue = [window];
  let text = "";
  for (let i = 0; i < queue.length && text.length < 6000; i++) {
    const item = queue[i];
    if (ObjC.unwrap(read(item, "AXRole")) === "AXStaticText") {
      const value = ObjC.unwrap(read(item, "AXValue"));
      if (typeof value === "string") text += value + "\n";
    }
    const children = read(item, "AXVisibleChildren") || read(item, "AXChildren");
    if (!children) continue;
    const count = $.CFArrayGetCount(children);
    for (let j = 0; j < count && queue.length < 100; j++) {
      queue.push(ObjC.castRefToObject($.CFArrayGetValueAtIndex(children, j)));
    }
  }
  return text.trim().slice(0, 6000) || null;
}

function run(args) {
  const app = $.NSWorkspace.sharedWorkspace.frontmostApplication;
  if (app.isNil()) return "";
  const pid = app.processIdentifier;
  if (pid === Number(args[1])) return "";
  const list = $.CGWindowListCopyWindowInfo($.kCGWindowListOptionOnScreenOnly | $.kCGWindowListExcludeDesktopElements, $.kCGNullWindowID);
  $.CFMakeCollectable(list);
  for (let i = 0; i < $.CFArrayGetCount(list); i++) {
    const window = ObjC.castRefToObject($.CFArrayGetValueAtIndex(list, i));
    if (window.objectForKey("kCGWindowOwnerPID").js !== pid ||
        window.objectForKey("kCGWindowLayer").js !== 0 ||
        window.objectForKey("kCGWindowAlpha").js <= 0) continue;
    const rect = ObjC.deepUnwrap(window.objectForKey("kCGWindowBounds"));
    if (rect.Width <= 0 || rect.Height <= 0) continue;
    const title = String(ObjC.unwrap(window.objectForKey("kCGWindowName")) || "");
    let text = null;
    if (args[0] === "text") {
      try { text = labels(pid, title); } catch (_) { /* Some apps expose no accessible text. */ }
    }
    return JSON.stringify({ pid, id: window.objectForKey("kCGWindowNumber").js,
      title: title.slice(0, 300), text, bounds: [rect.X, rect.Y, rect.Width, rect.Height] });
  }
  return "";
}
