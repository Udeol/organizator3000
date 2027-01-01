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

/** One line per device that needs an action, in the given order, then those up to date. */
function syncLines(statuses) {
  const lines = statuses
    .filter(({ status }) => status !== "ok")
    .map(({ name, status }) => ({
      key: STATUS_LINES[status]?.key ?? `error.${status}`,
      params: { name },
    }))
    // The version line names no device: it is said once.
    .filter(({ key }, i, all) => key !== "sync.version" || all.findIndex((l) => l.key === key) === i);
  const upToDate = statuses.filter(({ status }) => status === "ok").map(({ name }) => name);
  if (upToDate.length) {
    lines.push({ key: "sync.up_to_date", params: { names: upToDate.join(", ") } });
  }
  return lines;
}

// Where `back` leads; the list has no parent.
const PARENTS = { devices: "list", invite: "devices", join: "devices" };

const COMMAND_KEYS = { n: "add", s: "sync", 1: "list", 2: "devices" };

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
    syncing: false,
    // Every device was reached and nothing was edited here since.
    synced: false,
    joining: false,
    messages: [],
  };
  let changed = () => {};
  let edits = 0;
  let invites = 0;
  let running = Promise.resolve();
  // Each list command answers with the whole list: in order, no older answer comes last.
  const listTurn = serial();
  // One invite at a time on the node: the previous one is cancelled before the next is made.
  const inviteTurn = serial();

  function set(patch) {
    Object.assign(state, patch);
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

  async function load(field, command) {
    const value = await call(command);
    if (value) set({ [field]: value });
  }

  const loadItems = () => load("items", "shop_list");
  const loadPeers = () => load("peers", "peers");
  const loadDevice = () => load("device", "device");

  function edited(items) {
    edits += 1;
    set({ items, synced: false });
  }

  async function edit(command, args) {
    say();
    const items = await call(command, args);
    if (items) edited(items);
    return Boolean(items);
  }

  // A pairing announced during a sync stays above its result.
  const pairings = () => state.messages.filter((line) => line.key === "pair.done");

  async function runSync() {
    const before = edits;
    try {
      const statuses = await invoke("sync_now");
      const reached = statuses.every(({ status }) => status === "ok");
      set({
        syncing: false,
        synced: reached && edits === before,
        messages: [...pairings(), ...syncLines(statuses)],
      });
    } catch (error) {
      set({ syncing: false, synced: false, messages: [...pairings(), errorLine(error)] });
    }
  }

  function sync(messages) {
    set({ syncing: true, messages });
    running = runSync();
    return running;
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
    set({ screen, invite: null, messages: [] });
    if (leftOpen) await inviteTurn(cancelInvite);
    await arrivals[screen]?.();
  }

  const pairedLine = (name) => ({ key: "pair.done", params: { name } });

  // The new device has nothing of ours yet: a sync running now does not make the dot full.
  function paired(name, patch) {
    edits += 1;
    set({ ...patch, synced: false, messages: [pairedLine(name)] });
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
      await Promise.all([loadItems(), loadPeers(), loadDevice()]);
    },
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
      if (state.peers.length > 0) await sync([]);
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
      edited(report.items);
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
      if (peers) set({ peers, synced: false });
    },
    async setName(name) {
      say();
      const device = await call("set_device_name", { name });
      if (device) set({ device });
    },
    /** `text` is what was scanned or pasted; the joining device runs the first sync. */
    async join(text) {
      if (state.joining) return;
      set({ joining: true, messages: [] });
      const peer = await call("join", { text });
      set({ joining: false });
      if (!peer) return;
      // A screen chosen while joining stays.
      paired(peer.name, state.screen === "join" ? { screen: "list" } : {});
      await loadPeers();
      await running;
      await sync([pairedLine(peer.name)]);
    },
  };
}
