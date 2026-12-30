// Polled only while recording this page. Keep at most the last press between frames, and
// detach even if recording stops on another tab or the document goes into the back cache.
((id, keys, clicks) => {
  let state = window.__t3RecordingInput;
  if (state?.id !== id) {
    state?.stop();
    const controller = new AbortController();
    const options = { capture: true, signal: controller.signal };
    state = {
      id, pending: {},
      stop() {
        controller.abort();
        clearTimeout(state.timer);
        delete window.__t3RecordingInput;
      },
    };
    window.__t3RecordingInput = state;
    if (keys) {
      addEventListener("keydown", event => {
        if (!event.isTrusted || event.isComposing) return;
        let field = document.activeElement;
        while (field?.shadowRoot?.activeElement) field = field.shadowRoot.activeElement;
        if (!field || field.tagName === "IFRAME" || field.tagName.includes("-") ||
            field.getAttribute("type")?.toLowerCase() === "password" ||
            field.type === "password" ||
            /(?:^|\s)(?:one-time-code|current-password|new-password|cc-number|cc-csc)(?:\s|$)/i
              .test(field.getAttribute("autocomplete"))) {
          delete state.pending.key;
          return;
        }
        const key = event.key === " " ? "Space" : event.key;
        const parts = [];
        if (event.metaKey && key !== "Meta") parts.push("Meta");
        if (event.ctrlKey && key !== "Control") parts.push("Ctrl");
        if (event.altKey && key !== "Alt") parts.push("Alt");
        if (event.shiftKey && key !== "Shift") parts.push("Shift");
        parts.push(key.length === 1 ? key.toUpperCase() : key);
        state.pending.key = parts.join(" + ");
      }, options);
    }
    if (clicks) {
      addEventListener("pointerdown", event => {
        if (!event.isTrusted) return;
        state.pending.x = event.clientX / innerWidth;
        state.pending.y = event.clientY / innerHeight;
      }, options);
    }
    addEventListener("pagehide", state.stop, options);
  }
  clearTimeout(state.timer);
  state.timer = setTimeout(state.stop, 1500);
  const result = JSON.stringify(state.pending);
  state.pending = {};
  return result;
})
