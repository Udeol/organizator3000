// Draws the state of logic.js and forwards what the user does. No rule of the app lives here.
import { refused, scan } from "./camera.js";
import {
  cameraWanted,
  createApp,
  describeChanges,
  pickLanguage,
  shortcut,
  shortcutHint,
  translate,
  when,
} from "./logic.js";
import { openCamera } from "./viewfinder.js";

const { core, event, app: tauriApp } = window.__TAURI__;
const language = pickLanguage(navigator.language);
const texts = await (await fetch(`i18n/${language}.json`)).json();
const t = (key, params) => translate(texts, key, params);

const $ = (id) => document.getElementById(id);
const app = createApp({ invoke: core.invoke, listen: event.listen, confirm: ask });
// What is on screen, to redraw only what changed: a redraw loses the focus and the selection.
const drawn = {};
let ticking;
// The two columns of style.css, with a mouse: on a tablet, typing would open the keyboard.
const typingLayout = matchMedia("(min-width: 700px) and (min-height: 480px) and (hover: hover)");

function element(tag, props, ...children) {
  const node = Object.assign(document.createElement(tag), props);
  node.append(...children);
  return node;
}

function ask(key, params) {
  const dialog = $("confirm");
  $("question").textContent = t(key, params);
  dialog.returnValue = "";
  dialog.showModal();
  return new Promise((resolve) =>
    dialog.addEventListener("close", () => resolve(dialog.returnValue === "yes"), { once: true }),
  );
}

const said = (ms) => when(ms, Date.now(), language);

function lineText({ key, params }) {
  if (key.startsWith("error.") && params.name) {
    return t("sync.named", { name: params.name, message: t(key) });
  }
  return t(key, params.received_at ? { ...params, when: said(params.received_at) } : params);
}

function itemRow(item) {
  const toggle = element(
    "button",
    { type: "button", className: "item" },
    element("span", { className: "name", textContent: item.name }),
    element("span", { className: "muted", textContent: item.quantity ?? "" }),
  );
  toggle.dataset.focus = `check ${item.id}`;
  toggle.setAttribute("aria-pressed", item.checked);
  toggle.addEventListener("click", () => app.check(item.id, !item.checked));
  const remove = element("button", { type: "button", className: "remove", textContent: "×" });
  remove.setAttribute("aria-label", t("list.remove", { name: item.name }));
  remove.addEventListener("click", () => app.remove(item.id));
  return element("li", { className: item.checked ? "checked" : "" }, toggle, remove);
}

// A few changes are named; above, pressing the line shows the names.
function changeRow(entry) {
  const { summary, detail } = describeChanges(entry, t);
  if (detail === null) return element("li", {}, element("span", { textContent: summary }));
  const focus = `changes ${entry.id}`;
  // The line being replaced says whether it was open; an emptied list leaves none.
  const open = $("changes").querySelector(`[data-focus="${focus}"][aria-expanded="true"]`) !== null;
  const names = element("span", { textContent: detail, hidden: !open });
  const toggle = element("button", { type: "button", textContent: summary });
  toggle.dataset.focus = focus;
  toggle.setAttribute("aria-expanded", open);
  toggle.addEventListener("click", () => {
    names.hidden = !names.hidden;
    toggle.setAttribute("aria-expanded", !names.hidden);
  });
  return element("li", {}, toggle, names);
}

function peerRow(peer) {
  const received = peer.received_at
    ? t("devices.received", { when: said(peer.received_at) })
    : t("devices.never_received");
  const remove = element("button", { type: "button", textContent: t("devices.remove") });
  remove.dataset.focus = `peer ${peer.id}`;
  remove.setAttribute("aria-label", t("devices.remove_label", { name: peer.name }));
  remove.addEventListener("click", () => app.removePeer(peer.id));
  return element(
    "li",
    {},
    element("span", { className: "name", textContent: peer.name }),
    element("span", { className: "muted", textContent: received }),
    remove,
  );
}

function redraw(list, values, row) {
  if (drawn[list] === values) return;
  drawn[list] = values;
  const focused = document.activeElement?.dataset.focus;
  $(list).replaceChildren(...values.map(row));
  if (focused) $(list).querySelector(`[data-focus="${focused}"]`)?.focus();
}

function drawMessages({ messages, received, syncing, joining }) {
  const lines = messages.map(lineText);
  if (syncing) lines.push(t("sync.running"));
  if (joining) lines.push(t("join.running"));
  const text = lines.join("\n");
  const changes = received.map((entry) => describeChanges(entry, t).summary);
  const spoken = [...lines, ...changes].join("\n");
  // Rewriting the same text would make a screen reader say it again.
  if ($("announce").textContent !== spoken) $("announce").textContent = spoken;
  for (const line of document.querySelectorAll(".messages")) line.textContent = text;
}

function dotLabel({ syncing, synced, peers }) {
  if (syncing) return t("sync.running");
  if (peers.length === 0) return t("sync.unpaired");
  return synced ? t("sync.done") : t("sync.press");
}

function drawList(state) {
  redraw("items", state.items, itemRow);
  $("empty").hidden = state.items.length > 0;
  $("clear").hidden = !state.items.some((item) => item.checked);
}

// The button of the phone header and the one of the sidebar, which also writes the state.
function drawSync(state) {
  const label = dotLabel(state);
  const title = [label, shortcutHint("S", navigator)].filter(Boolean).join(" ");
  for (const button of document.querySelectorAll(".sync")) {
    button.disabled = state.syncing;
    button.classList.toggle("synced", state.synced);
    button.setAttribute("aria-label", label);
    button.title = title;
    const words = button.querySelector(".state");
    if (words) words.textContent = label;
  }
}

function drawSettings({ settings }) {
  $("sidebar").classList.toggle("labelled", settings.sidebar_labels);
  for (const radio of document.querySelectorAll("#screen-settings input")) {
    radio.checked = String(settings[radio.name]) === radio.value;
  }
}

function drawDevices(state) {
  redraw("peers", state.peers, peerRow);
  if (drawn.device === state.device) return;
  drawn.device = state.device;
  $("name").value = state.device.name;
}

function countDown() {
  const invite = drawn.invite;
  const left = invite ? Math.max(0, Math.ceil((invite.expires_at - Date.now()) / 1000)) : 0;
  const time = `${Math.floor(left / 60)}:${String(left % 60).padStart(2, "0")}`;
  const over = Boolean(invite) && left === 0;
  $("time-left").textContent = invite && !over ? time : "";
  $("time-left").setAttribute("aria-label", t("invite.time_left", { time }));
  $("expired").hidden = !over;
  $("qr").hidden = !invite || over;
  $("copy").hidden = !invite || over;
}

function drawInvite({ invite }) {
  if (drawn.invite === invite) return;
  drawn.invite = invite;
  // The only HTML built from a string: the SVG made by our own backend.
  $("qr").innerHTML = invite?.svg ?? "";
  $("preparing").hidden = Boolean(invite);
  $("link").hidden = true;
  $("link").value = invite?.text ?? "";
  clearInterval(ticking);
  if (invite) ticking = setInterval(countDown, 1000);
  countDown();
}

// Each scan has its number: leaving the camera moves on, and the older scan closes it.
let scanNumber = 0;
const pause = () => new Promise((resolve) => setTimeout(resolve, 100));
// The camera is open, or was stopped because the app went to the background.
let live = false;
let suspended = false;

function showCamera(on) {
  $("viewfinder").hidden = !on;
  $("paste").hidden = on;
  $("paste-instead").hidden = !on;
  if (!on) live = false;
}

function stopScan() {
  scanNumber += 1;
  suspended = false;
  showCamera(false);
}

function suspend() {
  stopScan();
  suspended = true;
}

// Only an open camera is stopped: Android's permission dialog may hide the page too, and stopping
// the opening would lose a refusal, then ask again on every return.
function followVisibility() {
  if (document.hidden) {
    if (live) suspend();
  } else if (suspended && cameraWanted(app.state)) {
    scanInvite();
  }
}

async function openViewfinder(wanted) {
  const camera = await openCamera($("viewfinder"), wanted);
  if (!wanted()) return camera;
  // Opened after the app went to the background.
  if (document.hidden) suspend();
  else live = true;
  return camera;
}

async function scanInvite() {
  const mine = ++scanNumber;
  const wanted = () => mine === scanNumber;
  suspended = false;
  showCamera(true);
  let text;
  try {
    text = await scan({
      open: () => openViewfinder(wanted),
      read: (image) => core.invoke("read_code", image),
      pause,
      wanted,
    });
  } catch (error) {
    if (!wanted()) return;
    // The video may refuse to play in the background. A refusal is never asked again.
    if (document.hidden && !refused(error)) return suspend();
    showCamera(false);
    app.notice(refused(error) ? "join.camera_denied" : "join.camera_failed");
    return;
  }
  if (text === null) return;
  showCamera(false);
  await app.join(text);
}

// The screens of a pairing belong to Appareils.
function markSection(screen) {
  const current = screen === "list" || screen === "settings" ? screen : "devices";
  for (const button of document.querySelectorAll("#sidebar [data-open]")) {
    if (button.dataset.open === current) button.setAttribute("aria-current", "page");
    else button.removeAttribute("aria-current");
  }
}

function arrive(screen) {
  for (const section of document.querySelectorAll(".screen")) {
    section.hidden = section.id !== `screen-${screen}`;
  }
  stopScan();
  markSection(screen);
  $(`screen-${screen}`).querySelector(".messages").after($("changes"));
  // On a computer, the list is ready to type; on a phone that would open the keyboard.
  const typing = screen === "list" && typingLayout.matches;
  (typing ? $("item") : $(`screen-${screen}`).querySelector("h1")).focus();
  if (screen !== "join") return;
  $("invite-text").value = "";
  if (android && cameraWanted(app.state)) scanInvite();
}

function render(state) {
  if (drawn.screen !== state.screen) {
    drawn.screen = state.screen;
    arrive(state.screen);
    if (android) followBack(state.screen);
  }
  drawList(state);
  redraw("changes", state.received, changeRow);
  drawSettings(state);
  drawSync(state);
  drawDevices(state);
  drawInvite(state);
  drawMessages(state);
  $("paste").querySelector("button").disabled = state.joining;
}

function translatePage() {
  document.documentElement.lang = language;
  for (const node of document.querySelectorAll("[data-i18n]")) {
    node.textContent = t(node.dataset.i18n);
  }
  for (const node of document.querySelectorAll("[data-i18n-placeholder]")) {
    node.placeholder = t(node.dataset.i18nPlaceholder);
  }
  for (const node of document.querySelectorAll("[data-i18n-aria-label]")) {
    node.setAttribute("aria-label", t(node.dataset.i18nAriaLabel));
  }
  // An icon says its name in the tooltip; the sync button's one follows its state.
  for (const node of document.querySelectorAll("[data-shortcut]:not(.sync)")) {
    const key = node.matches("button") ? node.dataset.i18nAriaLabel : undefined;
    const hint = shortcutHint(node.dataset.shortcut, navigator);
    node.title = [key && t(key), hint].filter(Boolean).join(" ");
  }
}

function onSubmit(form, action) {
  $(form).addEventListener("submit", (submitted) => {
    submitted.preventDefault();
    action();
  });
}

async function add() {
  const text = $("item").value;
  if ((await app.add(text)) && $("item").value === text) $("item").value = "";
}

// A refused name leaves the old one in the field.
async function rename() {
  if ($("name").value === app.state.device.name) return;
  await app.setName($("name").value);
  $("name").value = app.state.device.name;
}

async function copyLink() {
  try {
    await navigator.clipboard.writeText($("link").value);
    app.notice("invite.copied");
  } catch {
    $("link").hidden = false;
    $("link").select();
  }
}

async function goBack() {
  if ($("confirm").open) $("confirm").close();
  else await app.back();
}

// Opening the screen already shown would drop its message.
function show(screen) {
  if (app.state.screen !== screen) app.open(screen);
}

const ACTIONS = {
  add() {
    show("list");
    $("item").focus();
  },
  sync: () => app.pressSync(),
  list: () => show("list"),
  devices: () => show("devices"),
  settings: () => show("settings"),
  back() {
    // A name being typed is dropped: leaving the field would send it.
    $("name").value = app.state.device.name;
    app.back();
  },
};

// While the confirmation is open, Escape is its own and closes it.
function onKey(event) {
  const action = shortcut(event);
  if (!action || $("confirm").open) return;
  event.preventDefault();
  ACTIONS[action]();
}

// Listening takes the back button over from the system, which must keep it on the list:
// there it leaves the app.
let backTurn = Promise.resolve();
let backListener;
function followBack(screen) {
  backTurn = backTurn.then(async () => {
    if (screen !== "list") {
      backListener ??= await tauriApp.onBackButtonPress(goBack);
    } else if (backListener) {
      await backListener.unregister();
      backListener = undefined;
    }
  });
}

const android = /Android/.test(navigator.userAgent);
translatePage();

for (const button of document.querySelectorAll("[data-open]")) {
  const open = button.closest("#sidebar") ? show : app.open;
  button.addEventListener("click", () => open(button.dataset.open));
}
for (const button of document.querySelectorAll(".sync")) {
  button.addEventListener("click", ACTIONS.sync);
}
document.addEventListener("keydown", onKey);
document.addEventListener("visibilitychange", followVisibility);
document.addEventListener("visibilitychange", () => {
  if (document.visibilityState === "visible") app.returned();
});
for (const radio of document.querySelectorAll("#screen-settings input")) {
  radio.addEventListener("change", () => app.setSetting(radio.name, radio.value === "true"));
}
$("clear").addEventListener("click", () => app.clearChecked());
$("from-plan").addEventListener("click", () => app.addFromPlan());
$("copy").addEventListener("click", copyLink);
$("paste-instead").addEventListener("click", stopScan);
onSubmit("add", add);
onSubmit("rename", () => $("name").blur());
$("name").addEventListener("change", rename);
onSubmit("paste", () => app.join($("invite-text").value));

app.onChange(render);
render(app.state);
await app.start();
