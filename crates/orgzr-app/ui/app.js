// Draws the state of logic.js and forwards what the user does. No rule of the app lives here.
import { createApp, pickLanguage, translate } from "./logic.js";

const { core, event, app: tauriApp, barcodeScanner: scanner } = window.__TAURI__;
const language = pickLanguage(navigator.language);
const texts = await (await fetch(`i18n/${language}.json`)).json();
const t = (key, params) => translate(texts, key, params);

const $ = (id) => document.getElementById(id);
const app = createApp({ invoke: core.invoke, listen: event.listen, confirm: ask });
const dates = new Intl.DateTimeFormat(language, { dateStyle: "medium" });
// What is on screen, to redraw only what changed: a redraw loses the focus and the selection.
const drawn = {};
let scanning = false;
let ticking;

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

function lineText({ key, params }) {
  const named = key.startsWith("error.") && params.name;
  return named ? t("sync.named", { name: params.name, message: t(key) }) : t(key, params);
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

function peerRow(peer) {
  const date = dates.format(peer.paired_at);
  const remove = element("button", { type: "button", textContent: t("devices.remove") });
  remove.dataset.focus = `peer ${peer.id}`;
  remove.setAttribute("aria-label", t("devices.remove_label", { name: peer.name }));
  remove.addEventListener("click", () => app.removePeer(peer.id));
  return element(
    "li",
    {},
    element("span", { className: "name", textContent: peer.name }),
    element("span", { className: "muted", textContent: t("devices.paired_at", { date }) }),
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

function drawMessages({ messages, syncing, joining }) {
  const lines = messages.map(lineText);
  if (syncing) lines.push(t("sync.running"));
  if (joining) lines.push(t("join.running"));
  const text = lines.join("\n");
  // Rewriting the same text would make a screen reader say it again.
  if ($("announce").textContent === text) return;
  for (const line of [$("announce"), ...document.querySelectorAll(".messages")]) {
    line.textContent = text;
  }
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
  const sync = $("sync");
  sync.disabled = state.syncing;
  sync.classList.toggle("synced", state.synced);
  sync.setAttribute("aria-label", dotLabel(state));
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

async function scan() {
  try {
    if ((await scanner.requestPermissions()) !== "granted") {
      app.notice("join.camera_denied");
    } else if (app.state.screen === "join") {
      await readCode();
    }
  } catch (error) {
    if (!String(error).includes("cancelled")) app.notice("join.camera_failed");
  }
}

// The camera shows behind the page, which turns transparent for as long as it reads.
async function readCode() {
  setScanning(true);
  try {
    const { content } = await scanner.scan({ windowed: true, formats: ["QR_CODE"] });
    setScanning(false);
    await app.join(content);
  } finally {
    setScanning(false);
  }
}

function setScanning(on) {
  scanning = on;
  document.body.classList.toggle("scanning", on);
  $("paste").hidden = on;
  $("paste-instead").hidden = !on;
}

function arrive(screen) {
  for (const section of document.querySelectorAll(".screen")) {
    section.hidden = section.id !== `screen-${screen}`;
  }
  if (scanning) scanner.cancel();
  $(`screen-${screen}`).querySelector("h1").focus();
  if (screen !== "join") return;
  $("invite-text").value = "";
  if (scanner) scan();
}

function render(state) {
  if (drawn.screen !== state.screen) {
    drawn.screen = state.screen;
    arrive(state.screen);
  }
  drawList(state);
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

// Listening takes the button over from the system, so leaving the app is ours too.
async function goBack() {
  if ($("confirm").open) $("confirm").close();
  else if (!(await app.back())) await tauriApp.exit(0);
}

// The Android keyboard shrinks only the visual viewport: the page follows it, or the add
// field ends up underneath.
function followKeyboard() {
  const view = window.visualViewport;
  const fit = () => {
    document.body.style.height = `${view.height}px`;
    document.body.style.transform = `translateY(${view.offsetTop}px)`;
  };
  view.addEventListener("resize", fit);
  view.addEventListener("scroll", fit);
}

const android = /Android/.test(navigator.userAgent);
if (android) {
  document.body.classList.add("android");
  followKeyboard();
}
translatePage();

for (const button of document.querySelectorAll("[data-open]")) {
  button.addEventListener("click", () => app.open(button.dataset.open));
}
$("sync").addEventListener("click", () => app.pressSync());
$("clear").addEventListener("click", () => app.clearChecked());
$("from-plan").addEventListener("click", () => app.addFromPlan());
$("copy").addEventListener("click", copyLink);
$("paste-instead").addEventListener("click", () => scanner.cancel());
onSubmit("add", add);
onSubmit("rename", () => $("name").blur());
$("name").addEventListener("change", rename);
onSubmit("paste", () => app.join($("invite-text").value));

app.onChange(render);
render(app.state);
// Absent from the stand-in used to look at the screens in a browser.
if (android) await tauriApp?.onBackButtonPress(goBack);
await app.start();
