// Unit tests of ui/logic.js, for the orderings the acceptance tests do not reach.
import assert from "node:assert/strict";
import { test } from "node:test";

import { cameraWanted, createApp, shortcut, shortcutHint } from "../ui/logic.js";

const answers = { shop_list: [], peers: [], device: { name: "A", sync_error: null }, invite_cancel: null };

function launch(commands) {
  const sent = [];
  const listeners = {};
  const app = createApp({
    invoke: async (command, args) => {
      sent.push(command);
      const answer = { ...answers, ...commands }[command];
      return typeof answer === "function" ? answer(args) : answer;
    },
    listen: async (event, handler) => void (listeners[event] = handler),
    confirm: async () => true,
  });
  return { app, sent, listeners };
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

const BOB = { id: "b", name: "B", paired_at: 1 };
const OK = [{ ...BOB, status: "ok", changes: [] }];
const settle = () => new Promise(setImmediate);

/** An app whose `sync_now` calls stay pending: `pending` holds one resolver per call. */
async function receiving(settings, commands = {}) {
  const pending = [];
  const listeners = {};
  const app = createApp({
    invoke: async (command, args) => {
      if (command === "sync_now") return new Promise((resolve) => pending.push(resolve));
      if (command === "set_settings") return args.settings;
      return { ...answers, peers: [BOB], settings, ...commands }[command];
    },
    listen: async (event, handler) => (listeners[event] = handler),
    confirm: async () => true,
  });
  await app.start();
  await settle();
  const announce = () => listeners.peer_changed({ payload: { id: BOB.id } });
  return { app, pending, announce };
}

test("an announcement made during a reception leaves the dot hollow", async () => {
  const { app, pending, announce } = await receiving({ auto_sync: false, sidebar_labels: false });
  const pressed = app.pressSync();
  await settle();
  announce();
  pending[0](OK);
  await pressed;
  assert.equal(app.state.synced, false);
});

test("turning automatic off drops the receptions that wait", async () => {
  const { app, pending, announce } = await receiving({ auto_sync: true, sidebar_labels: false });
  announce();
  await app.setSetting("auto_sync", false);
  pending[0](OK);
  await settle();
  assert.equal(pending.length, 1);
  assert.equal(app.state.syncing, false);
});

test("two settings chosen at once are both kept", async () => {
  const { app } = await receiving({ auto_sync: false, sidebar_labels: false }, { peers: [] });
  await Promise.all([app.setSetting("sidebar_labels", true), app.setSetting("auto_sync", true)]);
  assert.deepEqual(app.state.settings, { auto_sync: true, sidebar_labels: true });
});

// receive-sync IF-16: a reception replaces only the lines of the devices it received. Names do
// not tell devices apart, and one line may stand for several of them.
for (const [status, key] of [
  ["unreachable", "sync.unreachable"],
  ["version_skipped", "sync.version"],
]) {
  test(`a ${status} line stays until each device it is about is received`, async () => {
    const ids = ["b", "c"];
    let answer = status;
    const { app, listeners } = launch({
      settings: { auto_sync: true, sidebar_labels: false },
      peers: ids.map((id) => ({ id, name: "Phone", paired_at: 1 })),
      sync_now: (args) => (args ? [args.id] : ids).map((id) => ({ id, name: "Phone", status: answer })),
    });
    const settled = () => new Promise(setImmediate);
    const said = () => app.state.messages.map((line) => line.key);
    await app.start();
    await settled();
    assert.deepEqual(said(), [key]);

    answer = "ok";
    for (const [id, left] of [["b", [key]], ["c", []]]) {
      listeners.peer_changed({ payload: { id } });
      await settled();
      assert.deepEqual(said(), left);
    }
  });
}
