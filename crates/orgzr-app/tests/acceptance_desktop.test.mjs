// spec: docs/specs/receive-sync.md
// Also: docs/specs/desktop-and-camera.md.
// Acceptance tests of the keyboard shortcuts (IF-11, `shortcut` from ui/logic.js), of sync without a
// paired device (`createApp` with a fake `invoke`) and of the build files. Run with `node --test`.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

const app = new URL("../", import.meta.url);
const root = new URL("../../", app);
const read = (path, base = app) => readFileSync(new URL(path, base), "utf8");

async function shortcuts() {
  const { shortcut } = await import(new URL("ui/logic.js", app));
  assert.equal(typeof shortcut, "function", "ui/logic.js exports no `shortcut`");
  return (key, ...held) =>
    shortcut({
      key,
      metaKey: held.includes("meta"),
      ctrlKey: held.includes("ctrl"),
      altKey: held.includes("alt"),
      shiftKey: held.includes("shift"),
    });
}

const TABLE = [
  ["n", "add"],
  ["N", "add"],
  ["s", "sync"],
  ["S", "sync"],
  ["1", "list"],
  ["2", "devices"],
];

for (const modifier of ["meta", "ctrl"]) {
  test(`test_ac62_shortcuts_with_${modifier}`, async () => {
    const press = await shortcuts();
    for (const [key, answer] of TABLE) {
      assert.equal(press(key, modifier), answer, `${modifier} + ${key}`);
    }
  });
}

test("test_ac62_escape_alone_goes_back", async () => {
  const press = await shortcuts();
  assert.equal(press("Escape"), "back");
});

test("test_ac62_anything_else_answers_null", async () => {
  const press = await shortcuts();
  for (const keys of [
    ["n"],
    ["s"],
    ["1"],
    ["N", "meta", "shift"],
    ["s", "meta", "alt"],
    ["Escape", "meta"],
    ["p", "meta"],
    ["N", "ctrl", "shift"],
    ["s", "ctrl", "alt"],
    ["Escape", "ctrl"],
    ["p", "ctrl"],
    ["Escape", "shift"],
    ["Escape", "alt"],
  ]) {
    assert.equal(press(...keys), null, keys.join(" + "));
  }
});

async function settle() {
  for (let i = 0; i < 20; i++) await new Promise((resolve) => setImmediate(resolve));
}

/** A started app with no paired device, on the list, and the commands it has invoked. */
async function unpaired() {
  const { createApp } = await import(new URL("ui/logic.js", app));
  const answers = {
    shop_list: [],
    peers: [],
    device: { name: "Alice", sync_error: null },
    invite_start: { svg: "<svg></svg>", text: "orgzr1:abc", expires_at: 1_700_000_300_000 },
    invite_cancel: null,
    settings: { auto_sync: false, sidebar_labels: false },
  };
  const invoked = [];
  const started = createApp({
    invoke: async (command) => {
      invoked.push(command);
      if (!(command in answers)) throw new Error(`unexpected command ${command}`);
      return structuredClone(answers[command]);
    },
    listen: async () => () => {},
    confirm: async () => true,
  });
  await started.start();
  await settle();
  return { app: started, invoked };
}

for (const screen of ["devices", "invite", "join", "settings"]) {
  test(`test_ac65_sync_without_a_paired_device_stays_on_${screen}`, async () => {
    const run = await unpaired();
    await run.app.open(screen);
    await settle();
    assert.equal(run.app.state.screen, screen);
    const before = run.invoked.length;
    await run.app.pressSync();
    await settle();
    assert.equal(run.app.state.screen, screen);
    assert.deepEqual(run.invoked.slice(before), []);
  });
}

test("test_ac65_sync_without_a_paired_device_opens_devices_from_the_list", async () => {
  const run = await unpaired();
  assert.equal(run.app.state.screen, "list");
  await run.app.pressSync();
  await settle();
  assert.equal(run.app.state.screen, "devices");
  assert.ok(!run.invoked.includes("sync_now"));
});

test("test_ac63_the_window_is_960_by_680_and_at_least_720_by_480", () => {
  const { windows } = JSON.parse(read("tauri.conf.json")).app;
  assert.equal(windows.length, 1);
  const { width, height, minWidth, minHeight } = windows[0];
  assert.deepEqual(
    { width, height, minWidth, minHeight },
    { width: 960, height: 680, minWidth: 720, minHeight: 480 },
  );
});

test("test_ac64_the_android_manifest_declares_an_optional_camera", () => {
  const manifest = read("gen/android/app/src/main/AndroidManifest.xml").replace(/<!--[\s\S]*?-->/g, "");
  const tags = (name) => manifest.match(new RegExp(`<${name}\\s[^>]*>`, "g")) ?? [];
  const attribute = (tag, name) => tag.match(new RegExp(`android:${name}="([^"]*)"`))?.[1];
  assert.ok(
    tags("uses-permission").some((tag) => attribute(tag, "name") === "android.permission.CAMERA"),
    "no CAMERA permission",
  );
  const features = tags("uses-feature").filter((tag) =>
    attribute(tag, "name")?.startsWith("android.hardware.camera"),
  );
  assert.ok(features.length > 0, "no camera feature declared");
  for (const tag of features) {
    assert.equal(attribute(tag, "required"), "false", tag);
  }
});

test("test_ac64_no_crate_depends_on_the_barcode_scanner_plugin", () => {
  const members = read("Cargo.toml", root)
    .match(/members\s*=\s*\[([^\]]*)\]/)[1]
    .match(/(?<=")[^",]+(?=")/g);
  assert.ok(members.includes("crates/orgzr-app"), "workspace members not read");
  const manifests = ["Cargo.toml", ...members.map((member) => `${member}/Cargo.toml`)];
  const depending = manifests.filter((path) =>
    /^[^#\n]*tauri-plugin-barcode-scanner/m.test(read(path, root)),
  );
  assert.deepEqual(depending, []);
});

test("test_ac103_every_sidebar_button_is_an_icon_or_the_sync_dot", () => {
  const html = read("ui/index.html").replace(/<!--[\s\S]*?-->/g, "");
  const sidebar = html.match(/<nav\s[^>]*id="sidebar"[^>]*>([\s\S]*?)<\/nav>/)?.[1];
  assert.ok(sidebar, "no nav#sidebar");
  const buttons = [...sidebar.matchAll(/<button\b([^>]*)>([\s\S]*?)<\/button>/g)].map(
    ([, attributes, content]) => ({ attributes, content }),
  );
  const sync = buttons.filter(({ attributes }) => /class="[^"]*\bsync\b/.test(attributes));
  assert.equal(sync.length, 1, "one sync button");
  assert.match(sync[0].content, /class="[^"]*\bdot\b/);
  const others = buttons.filter((button) => button !== sync[0]);
  assert.deepEqual(
    others.map(({ attributes }) => attributes.match(/data-open="([^"]*)"/)?.[1]),
    ["list", "devices", "settings"],
  );
  for (const { attributes, content } of others) {
    assert.match(content, /<svg[\s>]/, attributes);
    assert.match(attributes, /data-i18n-aria-label="/, attributes);
  }
  // The label of the sync button is its state, which only the script knows.
  assert.match(read("ui/app.js"), /aria-label|ariaLabel/);
});
