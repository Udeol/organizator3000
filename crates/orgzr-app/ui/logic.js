// What the screens do (IF-5, IF-6). No DOM here: app.js draws `state`, the tests read it.

export function pickLanguage(tag) {
  return /^fr($|[-_])/i.test(tag ?? "") ? "fr" : "en";
}

export function translate(texts, key, params = {}) {
  return (texts[key] ?? key).replace(/\{(\w+)\}/g, (all, name) => params[name] ?? all);
}

// Sync statuses that have their own line; any other one is an error code.
const STATUS_LINES = {
  unreachable: { key: "sync.unreachable" },
  untrusted_peer: { key: "sync.forgotten" },
  version_skipped: { key: "sync.version" },
};

const errorLine = (error) => ({ key: `error.${error?.code ?? "io"}`, params: {} });

// A device never received has no date to give.
function statusText({ name, status, received_at }) {
  if (status === "unreachable" && received_at) {
    return { key: "sync.unreachable_since", params: { name, received_at } };
  }
  // The version line names no device.
  if (status === "version_skipped") return { key: STATUS_LINES[status].key, params: {} };
  return { key: STATUS_LINES[status]?.key ?? `error.${status}`, params: { name } };
}

/** `from` holds the ids of the devices a line is about: names do not tell them apart. */
const statusLine = (view) => ({ ...statusText(view), from: [view.id] });

/** The same line is said once, about all the devices of its copies. */
function saidOnce(lines) {
  const said = new Map();
  for (const line of lines) {
    const text = JSON.stringify([line.key, line.params]);
    const other = said.get(text);
    said.set(text, other?.from ? { ...line, from: [...other.from, ...line.from] } : line);
  }
  return [...said.values()];
}

/** The lines that a reception of the devices `ids` leaves: those about another one, or about none. */
function untouched(lines, ids) {
  return lines
    .filter(({ key }) => key !== "sync.up_to_date")
    .flatMap((line) => {
      if (!line.from) return [line];
      const from = line.from.filter((id) => !ids.includes(id));
      return from.length ? [{ ...line, from }] : [];
    });
}

/**
 * One line per device that needs an action, in the given order. After a press, then those that had
 * nothing new.
 */
function syncLines(statuses, pressed) {
  const lines = statuses.filter(({ status }) => status !== "ok").map(statusLine);
  const upToDate = statuses
    .filter(({ status, changes = [] }) => status === "ok" && changes.length === 0)
    .map(({ name }) => name);
  if (pressed && upToDate.length) {
    lines.push({ key: "sync.up_to_date", params: { names: upToDate.join(", ") } });
  }
  return lines;
}

// An item changed again keeps its last change; one that was new stays new.
function addChanges(earlier, later) {
  const items = new Map(earlier.map((item) => [item.id, item]));
  for (const item of later) {
    const stillNew = item.change === "updated" && items.get(item.id)?.change === "added";
    items.set(item.id, stillNew ? { ...item, change: "added" } : item);
  }
  return [...items.values()];
}

/** `received` with what `statuses` changed, one entry per device, in the order of the pairings. */
function addReceived(received, statuses, peers) {
  const entries = new Map(received.map((entry) => [entry.id, entry]));
  for (const { id, name, changes = [] } of statuses) {
    if (changes.length === 0) continue;
    entries.set(id, { id, name, changes: addChanges(entries.get(id)?.changes ?? [], changes) });
  }
  return peers.flatMap(({ id }) => entries.get(id) ?? []);
}

// In the order they are said.
const CHANGE_GROUPS = [
  { change: "added", key: "changes.added" },
  { change: "updated", key: "changes.updated" },
  { change: "removed", key: "changes.removed" },
];

// Above this, a line counts the changes and keeps the names for its detail.
const NAMED_CHANGES = 3;

/** What a device changed. `detail` is null up to 3 changes: `summary` then names them all. */
export function describeChanges({ name, changes }, t) {
  const groups = CHANGE_GROUPS.map(({ change, key }) => {
    const names = changes.filter((item) => item.change === change).map((item) => item.name);
    return names.length ? t(key, { names: names.join(", ") }) : "";
  })
    .filter(Boolean)
    .join(t("changes.separator"));
  const counted = changes.length > NAMED_CHANGES;
  const said = counted ? t("changes.count", { count: changes.length }) : groups;
  return { summary: t("changes.line", { name, changes: said }), detail: counted ? groups : null };
}

/** The time for the same local day as `now`, else the date and that time. */
export function when(ms, now, language) {
  const sameDay = new Date(ms).toDateString() === new Date(now).toDateString();
  const day = sameDay ? {} : { day: "numeric", month: "short" };
  const options = { ...day, hour: "2-digit", minute: "2-digit" };
  return new Intl.DateTimeFormat(language, options).format(ms);
}

// Where `back` leads; the list has no parent.
const PARENTS = { devices: "list", settings: "devices", invite: "devices", join: "devices" };

const COMMAND_KEYS = { n: "add", s: "sync", 1: "list", 2: "devices", ",": "settings" };

/** The action of a keyboard event (IF-11), or null. */
export function shortcut({ key, code, metaKey, ctrlKey, altKey, shiftKey }) {
  if (altKey || shiftKey) return null;
  if (!metaKey && !ctrlKey) return key === "Escape" ? "back" : null;
  // A French keyboard writes "&" on the key of "1": the digit row counts by its position.
  const digit = /^Digit(\d)$/.exec(code)?.[1];
  return COMMAND_KEYS[digit ?? key.toLowerCase()] ?? null;
}

/** The tooltip of the shortcut on `key`; none on Android, where there is no keyboard to count on. */
export function shortcutHint(key, { userAgent, platform }) {
  if (/Android/.test(userAgent)) return "";
  return (/Mac/.test(platform) ? "⌘" : "Ctrl+") + key;
}

/** Whether the camera is for what the app shows: joining, while no pairing runs. */
export const cameraWanted = ({ screen, joining }) => screen === "join" && !joining;

/** Runs tasks one at a time, each once the one before has settled. */
function serial() {
  let last = Promise.resolve();
  return (task) => (last = last.then(task, task));
}

// "milk:2" is the item "milk" in quantity "2", as in the CLI.
function parseItem(text) {
  const [name, ...rest] = text.split(":");
  return { name: name.trim(), quantity: rest.join(":").trim() || null };
}

export function createApp({ invoke, listen, confirm }) {
  const state = {
    screen: "list",
    items: [],
    peers: [],
    device: { name: "", sync_error: null },
    invite: null,
    settings: { auto_sync: false, sidebar_labels: false },
    // What the other devices changed here, until it is seen.
    received: [],
    syncing: false,
    // Every paired device was received and has announced nothing since.
    synced: false,
    joining: false,
    messages: [],
  };
  let changed = () => {};
  let invites = 0;
  // The devices whose last reception is still all they have, by id.
  const fresh = new Set();
  // Those that announced something since the running reception started: it may have missed it.
  const late = new Set();
  // How many pairings were announced since the start.
  let pairings = 0;
  // Until they are, what is shown may not be what is stored.
  let settingsLoaded = false;
  // The devices still to receive from, by id; `undefined` stands for all of them.
  const asked = new Set();
  // Each list command answers with the whole list: in order, no older answer comes last.
  const listTurn = serial();
  // One invite at a time on the node: the previous one is cancelled before the next is made.
  const inviteTurn = serial();
  // Each change of a setting sends both: one at a time, so that none undoes the other.
  const settingsTurn = serial();

  function set(patch) {
    Object.assign(state, patch);
    state.synced = state.peers.length > 0 && state.peers.every(({ id }) => fresh.has(id));
    changed(state);
  }

  const say = (...messages) => set({ messages });

  /** The answer of a command, or `undefined` once its error is shown. */
  async function call(command, args) {
    const listed = command.startsWith("shop_");
    const send = () => invoke(command, args);
    try {
      return await (listed ? listTurn(send) : send());
    } catch (error) {
      say(errorLine(error));
      // The item is gone (removed by a sync): show what is there now.
      if (listed && error?.code === "invalid_id") await loadItems();
      return undefined;
    }
  }

  /** Whether the command answered, and `field` shows its answer. */
  async function load(field, command) {
    const value = await call(command);
    if (value) set({ [field]: value });
    return Boolean(value);
  }

  const loadItems = () => load("items", "shop_list");
  const loadPeers = () => load("peers", "peers");
  const loadDevice = () => load("device", "device");
  const loadSettings = async () => (settingsLoaded = await load("settings", "settings"));

  async function edit(command, args) {
    say();
    const items = await call(command, args);
    if (items) set({ items });
    return Boolean(items);
  }

  /** One reception, from the device `id`, or from all of them. */
  async function receiveFrom(id, pressed) {
    late.clear();
    const pairingsBefore = pairings;
    let statuses;
    try {
      statuses = await invoke("sync_now", id ? { id } : undefined);
    } catch (error) {
      if (id) fresh.delete(id);
      else fresh.clear();
      const from = id ? [id] : state.peers.map((peer) => peer.id);
      set({ messages: saidOnce([...state.messages, { ...errorLine(error), from }]) });
      return;
    }
    for (const view of statuses) {
      // A pairing made meanwhile: this answer may be older than what it brought.
      if (view.status === "ok" && !late.has(view.id) && pairings === pairingsBefore) {
        fresh.add(view.id);
      }
      else fresh.delete(view.id);
    }
    await loadPeers();
    const ids = statuses.map((view) => view.id);
    set({
      received: addReceived(state.received, statuses, state.peers),
      messages: saidOnce([...untouched(state.messages, ids), ...syncLines(statuses, pressed)]),
    });
  }

  function nextAsked() {
    const id = asked.has(undefined) ? undefined : asked.values().next().value;
    if (id === undefined) asked.clear();
    else asked.delete(id);
    return id;
  }

  /** Never two receptions at a time: what is asked during one is received after it. */
  async function receive(id, { pressed = false } = {}) {
    asked.add(id);
    if (state.syncing) return;
    set({ syncing: true });
    while (asked.size) {
      await receiveFrom(nextAsked(), pressed);
      pressed = false;
      // Turned to manual meanwhile: what waits was not asked by a press.
      if (!state.settings.auto_sync) asked.clear();
    }
    set({ syncing: false });
  }

  function receiveAll() {
    if (state.settings.auto_sync && state.peers.length > 0) receive();
  }

  function onPeerChanged({ payload }) {
    fresh.delete(payload.id);
    late.add(payload.id);
    set({});
    if (state.settings.auto_sync) receive(payload.id);
  }

  async function showDevices() {
    await Promise.all([loadPeers(), loadDevice()]);
    const code = state.device.sync_error;
    if (code) say({ key: "sync.off", params: {} }, errorLine({ code }));
  }

  const cancelInvite = () => call("invite_cancel");

  async function showInvite() {
    const mine = ++invites;
    const wanted = () => state.screen === "invite" && mine === invites;
    await inviteTurn(async () => {
      if (!wanted()) return;
      const invite = await call("invite_start");
      if (wanted()) set(invite ? { invite } : { screen: "devices" });
      // Left while it was being made: it must not stay open.
      else if (invite) await cancelInvite();
    });
  }

  const arrivals = { devices: showDevices, invite: showInvite };

  async function open(screen) {
    const leftOpen = screen !== "invite" && state.invite;
    const leftList = state.screen === "list" && screen !== "list";
    set({ screen, invite: null, messages: [], ...(leftList && { received: [] }) });
    if (leftOpen) await inviteTurn(cancelInvite);
    await arrivals[screen]?.();
  }

  const pairedLine = (name) => ({ key: "pair.done", params: { name } });

  // A pairing receives nothing: there may be something to receive again.
  function paired(name, patch) {
    pairings += 1;
    fresh.clear();
    set({ ...patch, messages: [pairedLine(name)] });
  }

  // The invite is used up: there is nothing left to cancel.
  async function onPaired({ payload }) {
    paired(payload.name, { screen: "list", invite: null });
    await loadPeers();
  }

  return {
    state,
    onChange(callback) {
      changed = callback;
    },
    async start() {
      await listen("paired", onPaired);
      await listen("data_changed", loadItems);
      await listen("peer_changed", onPeerChanged);
      await Promise.all([loadItems(), loadPeers(), loadDevice(), loadSettings()]);
      receiveAll();
    },
    /** The page is visible again: what was announced meanwhile may have been lost. */
    returned: receiveAll,
    open,
    /** To the parent screen; false on the list, which has none. */
    async back() {
      const parent = PARENTS[state.screen];
      if (parent) await open(parent);
      return Boolean(parent);
    },
    /** A line that comes from the window itself: clipboard, camera. */
    notice(key) {
      say({ key, params: {} });
    },
    async pressSync() {
      if (state.syncing) return;
      if (state.peers.length > 0) {
        set({ messages: [], received: [] });
        await receive(undefined, { pressed: true });
      }
      // Elsewhere the user is already in Appareils: opening it again would drop what is there.
      else if (state.screen === "list") await open("devices");
    },
    async add(text) {
      const item = parseItem(text);
      return item.name ? edit("shop_add", item) : false;
    },
    async check(id, checked) {
      await edit("shop_set_checked", { id, checked });
    },
    async remove(id) {
      await edit("shop_remove", { id });
    },
    async clearChecked() {
      await edit("shop_clear_checked");
    },
    async addFromPlan() {
      say();
      const report = await call("shop_from_latest_plan");
      if (!report) return;
      set({ items: report.items });
      const params = { added: report.added, skipped: report.skipped.length };
      say(
        params.skipped
          ? { key: "list.from_plan_skipped", params }
          : { key: "list.from_plan", params },
      );
    },
    async removePeer(id) {
      const peer = state.peers.find((p) => p.id === id);
      if (!peer) return;
      say();
      const question = { key: "devices.confirm_remove", params: { name: peer.name } };
      if (!(await confirm(question.key, question.params))) return;
      const peers = await call("peer_remove", { id });
      if (peers) set({ peers, received: state.received.filter((entry) => entry.id !== id) });
    },
    async setName(name) {
      say();
      const device = await call("set_device_name", { name });
      if (device) set({ device });
    },
    setSetting(name, value) {
      return settingsTurn(async () => {
        say();
        const wasOn = state.settings.auto_sync;
        // Both are sent: one that never loaded would overwrite what is stored.
        if (!settingsLoaded && !(await loadSettings())) return;
        const settings = { ...state.settings, [name]: value };
        const kept = await call("set_settings", { settings });
        if (!kept) return;
        const turnedOn = kept.auto_sync && !wasOn;
        set({ settings: kept });
        if (turnedOn) receiveAll();
      });
    },
    /** `text` is what was scanned or pasted. */
    async join(text) {
      if (state.joining) return;
      set({ joining: true, messages: [] });
      const peer = await call("join", { text });
      set({ joining: false });
      if (!peer) return;
      // A screen chosen while joining stays.
      paired(peer.name, state.screen === "join" ? { screen: "list" } : {});
      await loadPeers();
    },
  };
}
