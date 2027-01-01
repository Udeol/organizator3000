// Unit tests of ui/logic.js, for the orderings the acceptance tests do not reach.
import assert from "node:assert/strict";
import { test } from "node:test";

import { cameraWanted, createApp, shortcut, shortcutHint } from "../ui/logic.js";

const answers = { shop_list: [], peers: [], device: { name: "A", sync_error: null }, invite_cancel: null };

function launch(commands) {
  const sent = [];
  const app = createApp({
    invoke: async (command) => {
      sent.push(command);
      const answer = { ...answers, ...commands }[command];
      return typeof answer === "function" ? answer() : answer;
    },
    listen: async () => {},
    confirm: async () => true,
  });
  return { app, sent };
}

test("an invite that arrives after its screen was left is cancelled", async () => {
  let ready;
  const { app, sent } = launch({ invite_start: () => new Promise((resolve) => (ready = resolve)) });
  const opening = app.open("invite");
  await new Promise(setImmediate);
  await app.open("devices");
  assert.equal(sent.includes("invite_cancel"), false);
  ready({ text: "orgzr1:x" });
  await opening;
  assert.equal(sent.filter((c) => c === "invite_cancel").length, 1);
  assert.equal(app.state.invite, null);
});

test("an empty item is not sent", async () => {
  const { app, sent } = launch({});
  assert.equal(await app.add("  :2"), false);
  assert.deepEqual(sent, []);
});

// receive-sync IF-16: a local edit does not change the dot.
test("an edit made during a reception does not change the dot", async () => {
  let finish;
  const { app } = launch({
    peers: [{ id: "b", name: "B", paired_at: 1 }],
    sync_now: () => new Promise((resolve) => (finish = resolve)),
    shop_add: [],
  });
  await app.start();
  const syncing = app.pressSync();
  await app.add("milk");
  finish([{ id: "b", name: "B", status: "ok" }]);
  await syncing;
  assert.equal(app.state.synced, true);
});

// On a French keyboard, the keys of the digit row answer "&" and "é" unless Shift is held.
test("a digit shortcut is the key, whatever the layout writes on it", () => {
  const press = (key, code) => shortcut({ key, code, metaKey: true });
  assert.equal(press("&", "Digit1"), "list");
  assert.equal(press("é", "Digit2"), "devices");
  assert.equal(press("é", "KeyE"), null);
});

test("the camera is for the join screen, while no pairing runs", () => {
  assert.equal(cameraWanted({ screen: "join", joining: false }), true);
  assert.equal(cameraWanted({ screen: "join", joining: true }), false);
  assert.equal(cameraWanted({ screen: "devices", joining: false }), false);
});

test("a tooltip names the key of the system, and Android has none", () => {
  const hint = (userAgent, platform) => shortcutHint("N", { userAgent, platform });
  assert.equal(hint("Mozilla/5.0 (Macintosh)", "MacIntel"), "⌘N");
  assert.equal(hint("Mozilla/5.0 (X11; Linux x86_64)", "Linux x86_64"), "Ctrl+N");
  assert.equal(hint("Mozilla/5.0 (Linux; Android 16)", "Linux armv8l"), "");
});
