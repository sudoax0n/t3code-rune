// The host supplies the editor contents as data in its isolated script world.
// oxlint-disable-next-line no-unused-expressions
({ title, html }) => {
  const frame = document.createElement("iframe");
  frame.setAttribute("sandbox", "");
  frame.referrerPolicy = "no-referrer";
  frame.title = title;
  // Native frames are transparent over the app, even for pages with default black text.
  frame.style.backgroundColor = "white";
  frame.srcdoc =
    `<!doctype html><meta http-equiv="Content-Security-Policy" content="default-src 'none'; base-uri 'none'; form-action 'none'; style-src 'unsafe-inline'; img-src data:; font-src data:">` +
    html;
  frame.addEventListener("load", () => {
    webkit.messageHandlers.t3.postMessage(JSON.stringify({ kind: "loaded" }));
  });
  document.body.append(frame);
};
