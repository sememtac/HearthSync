const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const $ = (id) => document.getElementById(id);

let state = null;

function show(el, visible) {
  el.hidden = !visible;
}

function renderFlavour(flavour) {
  const node = $("flavour-template").content.firstElementChild.cloneNode(true);
  node.dataset.name = flavour.name;
  node.querySelector(".label").textContent = flavour.found ? flavour.label : `${flavour.label} (not found)`;
  const enabled = node.querySelector(".enabled");
  enabled.checked = flavour.enabled;
  node.querySelector(".settings").checked = flavour.options.settings;
  const addons = node.querySelector(".addons");
  addons.checked = flavour.options.addons;

  const excluded = new Set(flavour.options.excluded_addons);
  const items = node.querySelector(".addon-items");
  for (const name of flavour.addons) {
    const label = document.createElement("label");
    label.className = "check";
    const box = document.createElement("input");
    box.type = "checkbox";
    box.value = name;
    box.checked = !excluded.has(name);
    label.append(box, " ", name);
    items.append(label);
  }
  const count = () => {
    const boxes = [...items.querySelectorAll("input")];
    node.querySelector(".addon-count").textContent =
      `${boxes.filter((b) => b.checked).length} of ${boxes.length} synced`;
  };
  items.addEventListener("change", count);
  count();

  node.querySelector(".filter").addEventListener("input", (e) => {
    const text = e.target.value.toLowerCase();
    for (const label of items.children) {
      label.hidden = !label.textContent.toLowerCase().includes(text);
    }
  });
  const refresh = () => {
    node.classList.toggle("off", !enabled.checked);
    node.querySelector(".addon-list").hidden = !addons.checked;
  };
  enabled.addEventListener("change", refresh);
  addons.addEventListener("change", refresh);
  refresh();
  return node;
}

function render() {
  $("status").textContent = state.status;
  $("account-text").textContent = !state.hasClient
    ? "This build can't sign in: it has no Google client."
    : state.signedIn
      ? "Signed in. Your settings are stored in a HearthSync folder in your Google Drive."
      : "Sign in so HearthSync can keep your settings in your own Google Drive. It can only see the files it creates.";
  show($("sign-in"), state.hasClient && !state.signedIn);
  show($("sign-out"), state.signedIn);
  $("game-root").textContent = state.gameRoot || "Not found. Choose the folder that contains _retail_, _classic_ and so on.";
  $("machine-name").value = state.machineName;
  $("autostart").checked = state.autostart;
  const list = $("flavours");
  list.replaceChildren(...state.flavours.map(renderFlavour));
  if (!state.flavours.length) {
    list.textContent = "No game folders found yet.";
  }
}

async function load() {
  state = await invoke("get_state");
  render();
}

function collect() {
  return {
    machineName: $("machine-name").value,
    autostart: $("autostart").checked,
    flavours: [...document.querySelectorAll(".flavour")].map((node) => ({
      name: node.dataset.name,
      enabled: node.querySelector(".enabled").checked,
      options: {
        settings: node.querySelector(".settings").checked,
        addons: node.querySelector(".addons").checked,
        excluded_addons: [...node.querySelectorAll(".addon-items input")].filter((b) => !b.checked).map((b) => b.value),
      },
    })),
  };
}

$("sign-in").addEventListener("click", async () => {
  const button = $("sign-in");
  button.disabled = true;
  button.textContent = "Finish signing in in your browser…";
  show($("account-error"), false);
  try {
    await invoke("sign_in");
  } catch (e) {
    $("account-error").textContent = String(e);
    show($("account-error"), true);
  }
  button.disabled = false;
  button.textContent = "Sign in with Google";
  await load();
});

$("sign-out").addEventListener("click", async () => {
  await invoke("sign_out");
  await load();
});

$("browse").addEventListener("click", async () => {
  const path = await window.__TAURI__.dialog.open({ directory: true, title: "World of Warcraft folder" });
  if (!path) return;
  show($("root-error"), false);
  try {
    await invoke("set_game_root", { path });
    await load();
  } catch (e) {
    $("root-error").textContent = String(e);
    show($("root-error"), true);
  }
});

$("save").addEventListener("click", async () => {
  await invoke("save_settings", { settings: collect() });
  show($("saved"), true);
  setTimeout(() => show($("saved"), false), 2000);
});

$("sync-now").addEventListener("click", () => invoke("sync_now"));

listen("status", (event) => {
  $("status").textContent = event.payload;
});

load();
