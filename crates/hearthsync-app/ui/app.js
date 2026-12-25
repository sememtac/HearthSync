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

function ago(seconds) {
  const s = Math.max(0, Math.floor(Date.now() / 1000) - seconds);
  if (s < 60) return "just now";
  if (s < 3600) return `${Math.floor(s / 60)} min ago`;
  if (s < 86400) return `${Math.floor(s / 3600)} h ago`;
  return new Date(seconds * 1000).toLocaleDateString();
}

function renderCard(flavour) {
  const s = flavour.status;
  const node = $("card-template").content.firstElementChild.cloneNode(true);
  node.querySelector(".label").textContent = flavour.label;
  const badge = node.querySelector(".badge");
  if (s.playingHere) {
    badge.textContent = "Playing here · sync source";
    badge.classList.add("source");
  } else if (s.playingOn) {
    badge.textContent = `Playing on ${s.playingOn} · sync source`;
  } else if (s.sourceIsMe) {
    badge.textContent = "Sync source";
    badge.classList.add("source");
  }
  const lastUpload = !s.source
    ? "Nothing uploaded yet."
    : s.sourceIsMe
      ? `Last upload: this computer, ${ago(s.sourceTime)}.`
      : `Last upload: ${s.source}, ${ago(s.sourceTime)}.`;
  // Whoever is playing now is the source; otherwise whoever uploaded last.
  node.querySelector(".source").textContent = s.playingHere
    ? "You're playing on this computer. Its settings upload when you quit WoW."
    : s.playingOn
      ? `${s.playingOn} is playing now. Its settings will arrive here when it quits. ${lastUpload}`
      : !s.source
        ? lastUpload
        : s.sourceIsMe
          ? `This computer has the latest settings (uploaded ${ago(s.sourceTime)}).`
          : `Latest settings: ${s.source} · uploaded ${ago(s.sourceTime)}`;
  node.querySelector(".detail").textContent = s.text;
  const p = s.progress;
  if (p) {
    node.querySelector(".progress").hidden = false;
    const within = p.total > 0 ? p.bytes / p.total : 0;
    node.querySelector("progress").value = Math.round(((p.piece - 1 + within) / Math.max(p.pieces, 1)) * 100);
    const mb = (n) => (n / 1e6).toFixed(n >= 1e7 ? 0 : 1);
    const size = p.total > 0 ? ` · ${mb(p.bytes)} of ${mb(p.total)} MB` : "";
    const verb = { Checking: "Checking files", Uploading: "Uploading", Downloading: "Downloading" }[p.step];
    node.querySelector(".progress-text").textContent =
      p.step === "Checking" ? `${verb} ${p.piece} of ${p.pieces}` : `${verb} ${p.piece} of ${p.pieces} · ${p.name}${size}`;
    node.querySelector(".detail").hidden = true;
  }
  const approve = node.querySelector(".approve");
  if (s.pendingUpload || s.pendingDownload) {
    approve.hidden = false;
    node.querySelector(".approve-text").textContent = s.pendingUpload
      ? "Your settings are ready to upload."
      : `${s.pendingDownload} has newer settings.`;
    const button = node.querySelector(".approve-button");
    button.textContent = s.pendingUpload ? "Upload now" : "Download now";
    button.addEventListener("click", () => {
      button.disabled = true;
      invoke("approve", { flavour: flavour.name });
    });
  }
  return node;
}

function render() {
  $("status").textContent = state.status;
  const cards = state.flavours.filter((f) => f.enabled && f.status);
  show($("sync-state"), cards.length > 0);
  $("sync-cards").replaceChildren(...cards.map(renderCard));
  $("ask-download").checked = state.askBeforeDownload;
  $("ask-upload").checked = state.askBeforeUpload;
  $("auto-update").checked = state.autoUpdate;
  $("version").textContent = `HearthSync ${state.version}`;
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
    askBeforeDownload: $("ask-download").checked,
    askBeforeUpload: $("ask-upload").checked,
    autoUpdate: $("auto-update").checked,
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

// The worker's picture changed: refresh only the status cards, so unsaved edits below stay put.
listen("state", async () => {
  const fresh = await invoke("get_state");
  state.flavours.forEach((f) => {
    const match = fresh.flavours.find((g) => g.name === f.name);
    if (match) f.status = match.status;
  });
  state.status = fresh.status;
  $("status").textContent = state.status;
  const cards = state.flavours.filter((f) => f.enabled && f.status);
  show($("sync-state"), cards.length > 0);
  $("sync-cards").replaceChildren(...cards.map(renderCard));
});

// Keep "3 min ago" current.
setInterval(() => {
  if (!state) return;
  const cards = state.flavours.filter((f) => f.enabled && f.status);
  $("sync-cards").replaceChildren(...cards.map(renderCard));
}, 30000);

load();
