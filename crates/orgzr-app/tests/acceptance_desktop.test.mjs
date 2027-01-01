// spec: docs/specs/desktop-and-camera.md
// Acceptance tests of the keyboard shortcuts (IF-11, `shortcut` from ui/logic.js) and of the build
// files. Run with `node --test`.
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
