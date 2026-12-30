import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { runInNewContext } from "node:vm";

const script = readFileSync(new URL("./passkeys.js", import.meta.url), "utf8");

test("only explicit public key requests fail, without waiting for a dialog", async () => {
  const notices = [];
  const pending = [];
  class CredentialsContainer {
    get(options) { return options; }
    create(options) { return options; }
  }
  const userActivation = { isActive: false };
  runInNewContext(script, {
    CredentialsContainer, PublicKeyCredential: class {}, DOMException,
    navigator: { userActivation },
    window: { alert: message => notices.push(message) },
    setTimeout: callback => pending.push(callback),
  });
  const credentials = new CredentialsContainer();
  for (const options of [{ password: true }, { publicKey: {}, mediation: "conditional" }]) {
    assert.equal(credentials.get(options), options);
    assert.equal(credentials.create(options), options);
  }
  assert.equal(pending.length, 0);
  userActivation.isActive = true;
  const request = { publicKey: { get challenge() { assert.fail("read a challenge"); } } };
  for (const name of ["get", "create"]) {
    await assert.rejects(credentials[name](request), { name: "NotAllowedError", message: /Safari/ });
  }
  assert.equal(pending.length, 1);
  pending[0]();
  assert.match(notices[0], /Safari/);
});
