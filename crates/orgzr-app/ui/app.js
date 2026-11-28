// Shopping list screen. All logic lives in Rust; this file only renders and forwards taps.
const { invoke } = window.__TAURI__.core;

const list = document.getElementById("list");
const empty = document.getElementById("empty");
const message = document.getElementById("message");
const input = document.getElementById("item");
let messageTimer;

if (/Android/.test(navigator.userAgent)) document.body.classList.add("android");

function show(text, isError = false) {
  clearTimeout(messageTimer);
  message.textContent = text;
  message.classList.toggle("error", isError);
  message.hidden = false;
  if (!isError) messageTimer = setTimeout(() => (message.hidden = true), 3000);
}

// Runs a command; renders the returned list, shows errors instead of throwing.
async function call(command, args = {}) {
  try {
    const result = await invoke(command, args);
    render(Array.isArray(result) ? result : result.items);
    return result;
  } catch (error) {
    show(String(error), true);
    return null;
  }
}

function render(items) {
  list.replaceChildren(...items.map(row));
  empty.hidden = items.length > 0;
}

function row(item) {
  const li = document.createElement("li");
  li.classList.toggle("checked", item.checked);

  const check = document.createElement("span");
  check.className = "check";

  const name = document.createElement("span");
  name.className = "name";
  name.textContent = item.name;

  li.append(check, name);
  if (item.quantity) {
    const qty = document.createElement("span");
    qty.className = "qty";
    qty.textContent = item.quantity;
    li.append(qty);
  }

  const remove = document.createElement("button");
  remove.className = "remove";
  remove.type = "button";
  remove.textContent = "×";
  remove.setAttribute("aria-label", `Remove ${item.name}`);
  remove.addEventListener("click", (event) => {
    event.stopPropagation();
    call("shop_remove", { id: item.id });
  });
  li.append(remove);

  li.addEventListener("click", () =>
    call("shop_set_checked", { id: item.id, checked: !item.checked }),
  );
  return li;
}

// "milk:2" -> name "milk", quantity "2" (same syntax as the CLI ingredients).
function parse(text) {
  const [name, ...rest] = text.split(":");
  const quantity = rest.join(":").trim();
  return { name: name.trim(), quantity: quantity || null };
}

document.getElementById("add").addEventListener("submit", async (event) => {
  event.preventDefault();
  const { name, quantity } = parse(input.value);
  if (!name) return;
  if (await call("shop_add", { name, quantity })) input.value = "";
});

document.getElementById("clear").addEventListener("click", () => call("shop_clear_checked"));

document.getElementById("from-plan").addEventListener("click", async () => {
  const report = await call("shop_from_latest_plan");
  if (!report) return;
  const skipped = report.skipped.length ? `, ${report.skipped.length} already on the list` : "";
  show(`${report.added} added from the meal plan${skipped}.`);
});

call("shop_list");
