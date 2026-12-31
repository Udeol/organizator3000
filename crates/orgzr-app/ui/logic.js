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
    }));
  const upToDate = statuses.filter(({ status }) => status === "ok").map(({ name }) => name);
  if (upToDate.length) {
    lines.push({ key: "sync.up_to_date", params: { names: upToDate.join(", ") } });
  }
  return lines;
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

  function set(patch) {
    Object.assign(state, patch);
    changed(state);
  }

  const say = (...messages) => set({ messages });

  /** The answer of a command, or `undefined` once its error is shown. */
  async function call(command, args) {
    try {
      return await invoke(command, args);
    } catch (error) {
      say(errorLine(error));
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

  async function runSync(kept) {
    const before = edits;
    try {
      const statuses = await invoke("sync_now");
      const reached = statuses.every(({ status }) => status === "ok");
      set({
        syncing: false,
        synced: reached && edits === before,
        messages: [...kept, ...syncLines(statuses)],
      });
    } catch (error) {
      set({ syncing: false, synced: false, messages: [...kept, errorLine(error)] });
    }
  }

  function sync(kept) {
    set({ syncing: true, messages: kept });
    running = runSync(kept);
    return running;
  }

  async function showDevices() {
    await Promise.all([loadPeers(), loadDevice()]);
    const code = state.device.sync_error;
    if (code) say({ key: "sync.off", params: {} }, errorLine({ code }));
  }

  async function showInvite() {
    const mine = ++invites;
    const invite = await call("invite_start");
    if (state.screen !== "invite") {
      // Left while it was being made: it must not stay open.
      if (invite) await call("invite_cancel");
    } else if (mine === invites) {
      set(invite ? { invite } : { screen: "devices" });
    }
  }

  const arrivals = { devices: showDevices, invite: showInvite };

  async function open(screen) {
    const leftOpen = screen !== "invite" && state.invite;
    set({ screen, invite: null, messages: [] });
    if (leftOpen) await call("invite_cancel");
    await arrivals[screen]?.();
  }

  const pairedLine = (name) => ({ key: "pair.done", params: { name } });

  // The invite is used up: there is nothing left to cancel.
  async function onPaired({ payload }) {
    set({ screen: "list", invite: null, synced: false, messages: [pairedLine(payload.name)] });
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
    /** A line that comes from the window itself: clipboard, camera. */
    notice(key) {
      say({ key, params: {} });
    },
    async pressSync() {
      if (state.syncing) return;
      if (state.peers.length === 0) await open("devices");
      else await sync([]);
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
      const paired = pairedLine(peer.name);
      set({ screen: "list", synced: false, messages: [paired] });
      await loadPeers();
      await running;
      await sync([paired]);
    },
  };
}
