// Acceptance tests of the app screen logic (docs/specs/release-0.1.md, IF-5 and IF-6):
// `createApp` from ui/logic.js driven with a fake `invoke`, `listen` and `confirm`, and the
// language files. Run with `node --test`.
import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";
import { test } from "node:test";

const ui = new URL("../ui/", import.meta.url);
const logic = () => import(new URL("logic.js", ui));
const texts = (language) => JSON.parse(readFileSync(new URL(`i18n/${language}.json`, ui), "utf8"));

// The codes of IF-6: one per `NetError` variant, then the app's own.
const CODES = [
  "io", "timeout", "key_file", "unreachable", "invalid_invite", "invite_refused", "own_invite",
  "unknown_peer", "untrusted_peer", "incompatible_protocol", "message_too_large", "protocol",
  "remote", "core", "database", "invalid_name", "invalid_id", "no_plan",
];

const item = (id, name, checked = false) => ({ id, name, quantity: null, checked, from_plan: false });
const peer = (id, name, paired_at) => ({ id, name, paired_at });
const BOB = peer("id-bob", "Bob", 1);
const ME = { name: "Alice", sync_error: null };
const INVITE = { svg: "<svg></svg>", text: "orgzr1:abc", expires_at: 1_700_000_300_000 };

const fail = (code) => () => Promise.reject({ code });
const spaces = (text) => text.replace(/[\u00a0\u202f]/g, " ");

async function settle() {
  for (let i = 0; i < 20; i++) await new Promise((resolve) => setImmediate(resolve));
}

/** A started app. `commands` maps a command name to its answer, or to a function of its args. */
async function launch(commands = {}, { confirmed = true } = {}) {
  const { createApp, translate } = await logic();
  const fr = texts("fr");
  const answers = { shop_list: [], peers: [], device: ME, invite_cancel: null, ...commands };
  const calls = [];
  const listeners = {};
  const questions = [];
  const app = createApp({
    invoke: async (command, args) => {
      calls.push({ command, args });
      if (!(command in answers)) throw new Error(`unexpected command ${command}`);
      const answer = answers[command];
      return structuredClone(await (typeof answer === "function" ? answer(args) : answer));
    },
    listen: async (event, handler) => {
      listeners[event] = handler;
      return () => {};
    },
    confirm: async (key, params) => {
      questions.push({ key, params });
      return confirmed;
    },
  });
  const render = ({ key, params }) => spaces(translate(fr, key, params));
  const seen = [];
  app.onChange(() => seen.push(...app.state.messages.map(render)));
  await app.start();
  await settle();
  return {
    app,
    fr,
    answers,
    questions,
    seen,
    calls,
    listeners,
    lines: () => app.state.messages.map(render),
    sent: (command) => calls.filter((call) => call.command === command),
    async emit(event, payload) {
      assert.ok(listeners[event], `nothing listens to ${event}`);
      await listeners[event]({ event, payload });
      await settle();
    },
  };
}

const UNREACHABLE = (name) =>
  `${name} injoignable. Ouvrir l'application sur cet appareil et vérifier sa connexion.`;
const FORGOTTEN = (name) =>
  `${name} ne reconnaît plus cet appareil. Le retirer ici, puis appairer à nouveau.`;

/** The app after one sync whose answer is `statuses`, given as [name, status] in pairing order. */
async function synced(...statuses) {
  const answer = statuses.map(([name, status]) => ({ id: `id-${name}`, name, status }));
  const run = await launch({
    peers: answer.map(({ id, name }, i) => peer(id, name, i)),
    sync_now: answer,
  });
  await run.app.pressSync();
  await settle();
  assert.equal(run.sent("sync_now").length, 1);
  assert.equal(run.app.state.syncing, false);
  return run;
}

test("ac_26_sync_without_a_paired_device_opens_devices_and_sends_nothing", async () => {
  const run = await launch();
  assert.equal(run.app.state.screen, "list");
  await run.app.pressSync();
  await settle();
  assert.equal(run.app.state.screen, "devices");
  assert.equal(run.sent("sync_now").length, 0);
});

test("ac_27_the_message_names_the_unreachable_device_then_those_up_to_date", async () => {
  const run = await synced(["Bob", "ok"], ["Phone", "unreachable"]);
  assert.deepEqual(run.lines(), [UNREACHABLE("Phone"), "À jour avec Bob"]);
});

test("ac_27_one_line_per_device_needing_action_in_pairing_order_then_the_others", async () => {
  const run = await synced(
    ["Phone", "unreachable"],
    ["Bob", "ok"],
    ["Carol", "untrusted_peer"],
    ["Dan", "ok"],
  );
  assert.deepEqual(run.lines(), [UNREACHABLE("Phone"), FORGOTTEN("Carol"), "À jour avec Bob, Dan"]);
});

// `logic.js` has no texts: the line is the key of the code plus the device's name, and `app.js`
// writes `<name> : <message>`.
test("ac_27_any_other_error_is_the_name_and_the_message_of_the_code", async () => {
  const run = await synced(["Bob", "timeout"]);
  assert.equal(run.app.state.messages.length, 1);
  const [{ key, params }] = run.app.state.messages;
  assert.equal(key, "error.timeout");
  assert.equal(params.name, "Bob");
});

test("ac_27_a_skipped_plug_asks_to_update_both_devices", async () => {
  const run = await synced(["Bob", "version_skipped"]);
  assert.deepEqual(run.lines(), [
    "Versions différentes : mettre à jour l'application sur les deux appareils.",
  ]);
});

test("ac_28_while_syncing_the_button_is_disabled_and_the_list_stays_usable", async () => {
  let finish;
  const run = await launch({
    peers: [BOB],
    sync_now: () => new Promise((resolve) => (finish = resolve)),
    shop_add: [item("1", "milk")],
    shop_set_checked: [item("1", "milk", true)],
  });
  const syncing = run.app.pressSync();
  await settle();
  assert.equal(run.app.state.syncing, true);
  assert.ok(Object.values(run.fr).includes("Synchronisation…"), "no text for the running state");

  await run.app.add("milk:2");
  assert.deepEqual(run.sent("shop_add")[0].args, { name: "milk", quantity: "2" });
  assert.equal(run.app.state.items[0].name, "milk");
  await run.app.check("1", true);
  assert.deepEqual(run.sent("shop_set_checked")[0].args, { id: "1", checked: true });
  assert.equal(run.app.state.items[0].checked, true);

  const again = run.app.pressSync();
  await settle();
  assert.equal(run.sent("sync_now").length, 1, "a disabled button must not send a second sync");

  finish([{ id: BOB.id, name: "Bob", status: "ok" }]);
  await Promise.all([syncing, again]);
  await settle();
  assert.equal(run.app.state.syncing, false);
  assert.deepEqual(run.lines(), ["À jour avec Bob"]);
});

test("ac_29_data_changed_reloads_the_open_list", async () => {
  const run = await launch({ shop_list: [item("1", "bread")] });
  assert.deepEqual(run.app.state.items.map((i) => i.name), ["bread"]);
  run.answers.shop_list = [item("1", "bread"), item("2", "eggs")];
  await run.emit("data_changed");
  assert.deepEqual(run.app.state.items.map((i) => i.name), ["bread", "eggs"]);
});

for (const next of ["devices", "list"]) {
  test(`ac_30_leaving_the_qr_screen_for_${next}_cancels_the_invite`, async () => {
    const run = await launch({ invite_start: INVITE });
    await run.app.open("devices");
    await run.app.open("invite");
    await settle();
    assert.equal(run.app.state.screen, "invite");
    assert.deepEqual(run.app.state.invite, INVITE);
    assert.equal(run.sent("invite_cancel").length, 0);
    await run.app.open(next);
    await settle();
    assert.equal(run.app.state.screen, next);
    assert.equal(run.sent("invite_cancel").length, 1);
  });
}

test("ac_31_a_foreign_code_gives_its_message_and_stores_nothing", async () => {
  const run = await launch({ join: fail("invalid_invite") });
  await run.app.open("join");
  await run.app.join("https://example.org/menu");
  await settle();
  assert.equal(run.sent("join")[0].args.text, "https://example.org/menu");
  assert.deepEqual(run.lines(), ["Ce code ne vient pas d'orgzr."]);
  assert.deepEqual(run.app.state.peers, []);
  assert.equal(run.sent("sync_now").length, 0);
});

test("ac_32_a_device_is_removed_after_a_confirmation", async () => {
  const run = await launch({ peers: [BOB], peer_remove: [] });
  await run.app.open("devices");
  await run.app.removePeer(BOB.id);
  await settle();
  assert.equal(run.questions.length, 1);
  const { key } = run.questions[0];
  assert.ok(run.fr[key], `the confirmation text ${key} is missing`);
  assert.deepEqual(run.sent("peer_remove").map((c) => c.args), [{ id: BOB.id }]);
  assert.deepEqual(run.app.state.peers, []);
});

test("ac_32_a_refused_confirmation_keeps_the_device", async () => {
  const run = await launch({ peers: [BOB], peer_remove: [] }, { confirmed: false });
  await run.app.open("devices");
  await run.app.removePeer(BOB.id);
  await settle();
  assert.equal(run.questions.length, 1);
  assert.equal(run.sent("peer_remove").length, 0);
  assert.deepEqual(run.app.state.peers, [BOB]);
});

test("ac_33_a_refused_name_says_why_and_the_old_one_stays", async () => {
  for (const name of ["", "x".repeat(64)]) {
    const run = await launch({ set_device_name: fail("invalid_name") });
    await run.app.open("devices");
    await run.app.setName(name);
    await settle();
    assert.deepEqual(run.sent("set_device_name")[0].args, { name });
    assert.deepEqual(run.lines(), [spaces(run.fr["error.invalid_name"])]);
    assert.equal(run.app.state.device.name, "Alice");
  }
});

test("ac_33_an_accepted_name_is_shown", async () => {
  const run = await launch({ set_device_name: { name: "Kitchen", sync_error: null } });
  await run.app.open("devices");
  await run.app.setName("Kitchen");
  await settle();
  assert.equal(run.app.state.device.name, "Kitchen");
  assert.deepEqual(run.lines(), []);
});

test("ac_34_with_sync_off_the_list_works_and_devices_says_why", async () => {
  const run = await launch({
    device: { name: "Alice", sync_error: "key_file" },
    shop_list: [item("1", "bread")],
    shop_add: [item("1", "bread"), item("2", "eggs")],
  });
  await run.app.add("eggs");
  assert.equal(run.app.state.items.length, 2);
  await run.app.open("devices");
  await settle();
  assert.equal(run.app.state.device.sync_error, "key_file");
  const why = spaces(run.fr["error.key_file"]);
  assert.ok(why);
  assert.ok(run.lines().some((line) => line.includes(why)), `no message says why: ${run.lines()}`);
});

test("ac_35_a_failed_command_shows_the_translated_message_of_its_code", async () => {
  for (const code of CODES) {
    const run = await launch({ join: fail(code) });
    await run.app.open("join");
    await run.app.join("orgzr1:abc");
    await settle();
    assert.deepEqual(run.app.state.messages.map((m) => m.key), [`error.${code}`]);
    assert.ok(run.lines()[0] && run.lines()[0] !== `error.${code}`, `no text for ${code}`);
  }
});

test("ac_37_both_languages_have_the_same_keys_and_no_empty_text", () => {
  const fr = texts("fr");
  const en = texts("en");
  assert.ok(Object.keys(fr).length > 0);
  assert.deepEqual(Object.keys(fr).sort(), Object.keys(en).sort());
  for (const [language, table] of Object.entries({ fr, en })) {
    for (const [key, text] of Object.entries(table)) {
      assert.ok(typeof text === "string" && text.trim() !== "", `${language} ${key} is empty`);
    }
  }
});

test("ac_37_every_key_used_by_the_ui_exists", () => {
  // IF-6: keys appear only as literals in these three forms; `error.<code>` is computed.
  const forms = [
    /\bt\(\s*(["'`])([\w.-]+)\1\s*[,)]/g,
    /\bkey\s*:\s*(["'`])([\w.-]+)\1\s*[,}\n]/g,
    /\bdata-i18n(?:-[a-z-]+)?=(["'])([\w.-]+)\1/g,
  ];
  const used = new Set(CODES.map((code) => `error.${code}`));
  const literals = [];
  for (const file of readdirSync(ui).filter((name) => /\.(js|html)$/.test(name))) {
    const source = readFileSync(new URL(file, ui), "utf8");
    for (const form of forms) {
      for (const match of source.matchAll(form)) literals.push(match[2]);
    }
  }
  assert.ok(literals.length > 0, "the UI names no text key");
  for (const key of literals) used.add(key);
  for (const language of ["fr", "en"]) {
    const table = texts(language);
    const missing = [...used].filter((key) => !Object.hasOwn(table, key));
    assert.deepEqual(missing, [], `keys missing from ${language}.json`);
  }
});

for (const [tag, language] of [["fr-FR", "fr"], ["fr-CA", "fr"], ["en-US", "en"], ["de-DE", "en"]]) {
  test(`ac_38_system_language_${tag}_shows_${language}`, async () => {
    const { pickLanguage } = await logic();
    assert.equal(pickLanguage(tag), language);
  });
}

test("ac_38_translate_replaces_the_named_parameters", async () => {
  const { translate } = await logic();
  assert.equal(translate({ hello: "Hello {name}." }, "hello", { name: "Bob" }), "Hello Bob.");
});

test("ac_39_the_joining_device_says_so_and_runs_the_first_sync", async () => {
  const run = await launch({
    join: () => {
      run.answers.peers = [BOB];
      return BOB;
    },
    sync_now: [{ id: BOB.id, name: "Bob", status: "ok" }],
  });
  await run.app.open("join");
  await run.app.join("orgzr1:abc");
  await settle();
  assert.deepEqual(run.sent("join").map((c) => c.args), [{ text: "orgzr1:abc" }]);
  assert.equal(run.sent("sync_now").length, 1);
  assert.ok(run.seen.includes("Appairé avec Bob"), `messages shown: ${run.seen}`);
  assert.deepEqual(run.app.state.peers, [BOB]);
});

test("ac_39_the_inviting_device_says_so_and_leaves_the_sync_to_the_other", async () => {
  const run = await launch({ invite_start: INVITE });
  await run.app.open("devices");
  await run.app.open("invite");
  run.answers.peers = [BOB];
  await run.emit("paired", { name: "Bob" });
  assert.ok(run.seen.includes("Appairé avec Bob"), `messages shown: ${run.seen}`);
  assert.deepEqual(run.app.state.peers, [BOB]);
  assert.equal(run.sent("sync_now").length, 0);
});

// --- Answers given by the test, in the order it chooses ---

/** A command answer that stays pending: `answer` goes in `commands`, `calls` holds one entry per call. */
function held() {
  const calls = [];
  const answer = () => new Promise((resolve, reject) => calls.push({ resolve, reject }));
  return { answer, calls };
}

const names = (items) => items.map((i) => i.name);
const commandsAfter = (run, start) => run.calls.slice(start).map((call) => call.command);
const INVITE_2 = { svg: "<svg id=\"2\"></svg>", text: "orgzr1:def", expires_at: 1_700_000_600_000 };
const VERSIONS = "Versions différentes : mettre à jour l'application sur les deux appareils.";

for (const [action, command, act] of [
  ["remove", "shop_remove", (app) => app.remove("1")],
  ["check", "shop_set_checked", (app) => app.check("1", true)],
]) {
  test(`test_ac47_${action}_of_a_vanished_item_shows_why_and_reloads_the_list`, async () => {
    const run = await launch({
      shop_list: [item("1", "bread"), item("2", "eggs")],
      [command]: fail("invalid_id"),
    });
    run.answers.shop_list = [item("2", "eggs")];

    await act(run.app);
    await settle();

    assert.equal(run.sent(command).length, 1);
    assert.deepEqual(names(run.app.state.items), ["eggs"]);
    assert.deepEqual(run.app.state.messages.map((m) => m.key), ["error.invalid_id"]);
  });
}

for (const [way, leave, screen] of [
  ["devices", (app) => app.open("devices"), "devices"],
  ["the_list", (app) => app.open("list"), "list"],
  ["back", (app) => app.back(), "devices"],
]) {
  test(`test_ac49_a_join_that_succeeds_after_leaving_for_${way}_keeps_that_screen`, async () => {
    const join = held();
    const run = await launch({
      join: join.answer,
      sync_now: [{ id: BOB.id, name: "Bob", status: "ok" }],
    });
    await run.app.open("join");
    const joining = run.app.join("orgzr1:abc");
    await settle();
    await leave(run.app);
    await settle();
    assert.equal(run.app.state.screen, screen);

    run.answers.peers = [BOB];
    join.calls[0].resolve(BOB);
    await joining;
    await settle();

    assert.equal(run.app.state.screen, screen);
    assert.ok(run.seen.includes("Appairé avec Bob"), `messages shown: ${run.seen}`);
    assert.equal(run.sent("sync_now").length, 1);
    assert.deepEqual(run.app.state.peers, [BOB]);
  });
}

test("test_ac49_an_invite_opened_during_a_join_stays_valid", async () => {
  const join = held();
  const run = await launch({
    join: join.answer,
    invite_start: INVITE,
    sync_now: [{ id: BOB.id, name: "Bob", status: "ok" }],
  });
  await run.app.open("join");
  const joining = run.app.join("orgzr1:abc");
  await settle();
  await run.app.open("devices");
  await run.app.open("invite");
  await settle();

  run.answers.peers = [BOB];
  join.calls[0].resolve(BOB);
  await joining;
  await settle();

  assert.equal(run.app.state.screen, "invite");
  assert.deepEqual(run.app.state.invite, INVITE);
  assert.equal(run.sent("invite_cancel").length, 0);
  assert.ok(run.seen.includes("Appairé avec Bob"), `messages shown: ${run.seen}`);
  assert.equal(run.sent("sync_now").length, 1);
});

test("test_ac50_a_reopened_qr_screen_waits_for_the_first_invite_to_be_cancelled", async () => {
  const start = held();
  const cancel = held();
  const run = await launch({ invite_start: start.answer, invite_cancel: cancel.answer });
  await run.app.open("devices");
  const before = run.calls.length;
  const invites = () => commandsAfter(run, before).filter((c) => c.startsWith("invite_"));

  const opened = [run.app.open("invite")];
  await settle();
  opened.push(run.app.open("devices"));
  await settle();
  opened.push(run.app.open("invite"));
  await settle();
  // A cancel sent before the first answer is harmless as long as another follows it.
  assert.equal(run.sent("invite_start").length, 1, `sent: ${invites()}`);
  const early = cancel.calls.length;
  for (const call of cancel.calls) call.resolve(null);
  await settle();

  start.calls[0].resolve(INVITE);
  await settle();
  assert.equal(run.sent("invite_start").length, 1, "the first invite is not cancelled yet");
  assert.equal(cancel.calls.length, early + 1, `sent: ${invites()}`);

  cancel.calls.at(-1).resolve(null);
  await settle();
  assert.equal(run.sent("invite_start").length, 2, `sent: ${invites()}`);
  start.calls[1].resolve(INVITE_2);
  await Promise.all(opened);
  await settle();

  assert.equal(run.app.state.screen, "invite");
  assert.deepEqual(run.app.state.invite, INVITE_2);
  assert.equal(cancel.calls.length, early + 1, "the second invite must stay open");
});

test("test_ac51_a_second_list_command_waits_for_the_first_answer", async () => {
  const add = held();
  const check = held();
  const run = await launch({ shop_add: add.answer, shop_set_checked: check.answer });

  const first = run.app.add("milk");
  const second = run.app.check("1", true);
  await settle();
  assert.equal(add.calls.length, 1);
  assert.equal(check.calls.length, 0, "sent before the first one answered");

  add.calls[0].resolve([item("1", "milk")]);
  await settle();
  assert.equal(check.calls.length, 1);
  check.calls[0].resolve([item("1", "milk", true)]);
  await Promise.all([first, second]);
  await settle();
  assert.deepEqual(run.app.state.items, [item("1", "milk", true)]);
});

test("test_ac51_remove_and_add_from_plan_are_sent_one_at_a_time", async () => {
  const remove = held();
  const plan = held();
  const run = await launch({
    shop_list: [item("1", "milk")],
    shop_remove: remove.answer,
    shop_from_latest_plan: plan.answer,
  });

  const first = run.app.remove("1");
  const second = run.app.addFromPlan();
  await settle();
  assert.equal(remove.calls.length, 1);
  assert.equal(plan.calls.length, 0, "sent before the first one answered");

  remove.calls[0].resolve([]);
  await settle();
  assert.equal(plan.calls.length, 1);
  plan.calls[0].resolve({ added: 1, skipped: [], items: [item("2", "rice")] });
  await Promise.all([first, second]);
});

test("test_ac51_a_command_waits_for_the_reload_after_data_changed", async () => {
  const reload = held();
  const add = held();
  const run = await launch({ shop_add: add.answer });
  run.answers.shop_list = reload.answer;

  const reloaded = run.listeners.data_changed({ event: "data_changed" });
  await settle();
  const added = run.app.add("milk");
  await settle();
  assert.equal(reload.calls.length, 1);
  assert.equal(add.calls.length, 0, "sent while the reload was pending");

  reload.calls[0].resolve([item("2", "eggs")]);
  await settle();
  assert.equal(add.calls.length, 1);
  add.calls[0].resolve([item("2", "eggs"), item("3", "milk")]);
  await Promise.all([reloaded, added]);
  await settle();
  assert.deepEqual(names(run.app.state.items), ["eggs", "milk"]);
});

test("test_ac51_the_reload_after_data_changed_waits_for_a_pending_command", async () => {
  const reload = held();
  const add = held();
  const run = await launch({ shop_add: add.answer });
  run.answers.shop_list = reload.answer;

  const added = run.app.add("milk");
  await settle();
  const reloaded = run.listeners.data_changed({ event: "data_changed" });
  await settle();
  assert.equal(add.calls.length, 1);
  assert.equal(reload.calls.length, 0, "reloaded while a command was pending");

  add.calls[0].resolve([item("1", "milk")]);
  await settle();
  assert.equal(reload.calls.length, 1);
  reload.calls[0].resolve([item("1", "milk"), item("2", "eggs")]);
  await Promise.all([added, reloaded]);
  await settle();
  assert.deepEqual(names(run.app.state.items), ["milk", "eggs"]);
});

test("test_ac51_a_failed_command_does_not_hold_the_next_one_back", async () => {
  const add = held();
  const check = held();
  const run = await launch({ shop_add: add.answer, shop_set_checked: check.answer });

  const first = run.app.add("milk");
  const second = run.app.check("1", true);
  await settle();
  assert.equal(check.calls.length, 0, "sent before the first one answered");
  add.calls[0].reject({ code: "database" });
  await settle();
  assert.equal(check.calls.length, 1);
  check.calls[0].resolve([item("1", "milk", true)]);
  await Promise.all([first, second]);
});

// `state.synced` is the full dot of docs/design.md.
test("test_ac52_a_device_that_pairs_during_a_sync_keeps_its_message_and_a_hollow_dot", async () => {
  const sync = held();
  const run = await launch({ peers: [BOB], sync_now: sync.answer });
  const syncing = run.app.pressSync();
  await settle();

  run.answers.peers = [BOB, peer("id-carol", "Carol", 2)];
  await run.emit("paired", { name: "Carol" });
  sync.calls[0].resolve([{ id: BOB.id, name: "Bob", status: "ok" }]);
  await syncing;
  await settle();

  assert.ok(run.lines().includes("Appairé avec Carol"), `messages: ${run.lines()}`);
  assert.equal(run.app.state.synced, false);
});

test("test_ac52_a_join_that_succeeds_during_a_sync_keeps_its_message_and_a_hollow_dot", async () => {
  const sync = held();
  const carol = peer("id-carol", "Carol", 2);
  const run = await launch({ peers: [BOB], sync_now: sync.answer, join: carol });
  const syncing = run.app.pressSync();
  await settle();

  await run.app.open("devices");
  await run.app.open("join");
  run.answers.peers = [BOB, carol];
  const joining = run.app.join("orgzr1:abc");
  await settle();
  sync.calls[0].resolve([{ id: BOB.id, name: "Bob", status: "ok" }]);
  await settle();

  // The first sync of the new pairing, if already sent, is still pending here.
  assert.ok(run.lines().includes("Appairé avec Carol"), `messages: ${run.lines()}`);
  assert.equal(run.app.state.synced, false);
  for (const call of sync.calls.slice(1)) call.resolve([]);
  await Promise.all([syncing, joining]);
});

for (const [from, parent] of [["invite", "devices"], ["join", "devices"], ["devices", "list"]]) {
  test(`test_ac54_back_from_${from}_goes_to_${parent}`, async () => {
    const run = await launch({ invite_start: INVITE });
    await run.app.open("devices");
    await run.app.open(from);
    await settle();

    assert.equal(await run.app.back(), true);
    await settle();

    assert.equal(run.app.state.screen, parent);
    assert.equal(run.sent("invite_cancel").length, from === "invite" ? 1 : 0);
  });
}

test("test_ac54_back_on_the_list_answers_false_and_does_nothing", async () => {
  const run = await launch({ shop_list: [item("1", "bread")] });
  const before = structuredClone(run.app.state);
  const sent = run.calls.length;

  assert.equal(await run.app.back(), false);
  await settle();

  assert.deepEqual(run.app.state, before);
  assert.equal(run.calls.length, sent);
});

test("test_ac55_several_devices_with_another_version_give_one_line", async () => {
  const run = await synced(["Bob", "version_skipped"], ["Carol", "version_skipped"]);
  assert.deepEqual(run.lines(), [VERSIONS]);
});

test("test_ac55_the_single_line_keeps_the_other_devices_lines", async () => {
  const run = await synced(
    ["Phone", "unreachable"],
    ["Bob", "version_skipped"],
    ["Carol", "version_skipped"],
    ["Dan", "ok"],
  );
  assert.deepEqual(run.lines(), [UNREACHABLE("Phone"), VERSIONS, "À jour avec Dan"]);
});
