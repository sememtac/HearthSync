const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const $ = (id) => document.getElementById(id);

let state = null;
// Each game client's own icon by flavour, read from its program by the app.
let clientIcons = {};

function setClientIcon(node, flavour) {
  const icon = node.querySelector(".client-icon");
  const url = clientIcons[flavour];
  icon.hidden = !url;
  if (url) icon.src = url;
}

function show(el, visible) {
  el.hidden = !visible;
}

// Puts an error in its line (an element id) and shows it.
function showError(id, e) {
  $(id).textContent = String(e);
  show($(id), true);
}

// Runs `fn` on a click, or on Enter or Space when the element has focus.
function onActivate(el, fn) {
  el.addEventListener("click", fn);
  el.addEventListener("keydown", (e) => {
    if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      fn();
    }
  });
}

function renderFlavour(flavour) {
  const node = $("flavour-template").content.firstElementChild.cloneNode(true);
  node.dataset.name = flavour.name;
  node.querySelector(".label").textContent = flavour.found ? flavour.label : `${flavour.label} (not found)`;
  setClientIcon(node, flavour.name);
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
    const icon = document.createElement("img");
    icon.className = "addon-icon";
    icon.alt = "";
    icon.dataset.addon = name;
    // Long names are cut short with an ellipsis; the full name shows on hover.
    const text = document.createElement("span");
    text.className = "addon-name";
    text.textContent = name;
    label.title = name;
    label.append(box, icon, text);
    items.append(label);
  }
  // Two columns, filled top to bottom.
  const balance = () => {
    const shown = [...items.children].filter((label) => !label.hidden).length;
    items.style.gridTemplateRows = `repeat(${Math.max(1, Math.ceil(shown / 2))}, auto)`;
  };
  balance();
  const count = () => {
    const boxes = [...items.querySelectorAll("input")];
    node.querySelector(".addon-count").textContent =
      `${boxes.filter((b) => b.checked).length} of ${boxes.length} synced`;
  };
  items.addEventListener("change", count);
  count();

  // Act on the addons shown, so a Search narrows them first. Saved with Save, like ticking by hand.
  const tickShown = (checked) => {
    for (const label of items.children) {
      if (!label.hidden) label.querySelector("input").checked = checked;
    }
    count();
  };
  node.querySelector(".select-all").addEventListener("click", () => tickShown(true));
  node.querySelector(".select-none").addEventListener("click", () => tickShown(false));

  node.querySelector(".filter").addEventListener("input", (e) => {
    const text = e.target.value.toLowerCase();
    for (const label of items.children) {
      label.hidden = !label.textContent.toLowerCase().includes(text);
    }
    balance();
  });
  loadIcons(flavour.name, items);
  const refresh = () => {
    node.classList.toggle("off", !enabled.checked);
    node.querySelector(".addon-list").hidden = !addons.checked;
  };
  enabled.addEventListener("change", refresh);
  addons.addEventListener("change", refresh);
  refresh();
  return node;
}

// Addons without an icon get the game's question mark, as in WoW's own addon list.
const NO_ICON = "https://render.worldofwarcraft.com/us/icons/56/inv_misc_questionmark.jpg";

async function loadIcons(flavour, items) {
  let urls = {};
  try {
    urls = (await invoke("addon_icons", { flavour })) || {};
  } catch {}
  for (const icon of items.querySelectorAll(".addon-icon")) {
    icon.addEventListener("error", () => {
      if (icon.src !== NO_ICON) icon.src = NO_ICON;
      else icon.style.visibility = "hidden";
    });
    icon.src = urls[icon.dataset.addon] || NO_ICON;
  }
}

function ago(seconds) {
  const s = Math.max(0, Math.floor(Date.now() / 1000) - seconds);
  if (s < 60) return "just now";
  if (s < 3600) return `${Math.floor(s / 60)} min ago`;
  if (s < 86400) return `${Math.floor(s / 3600)} h ago`;
  return new Date(seconds * 1000).toLocaleDateString();
}

// Puts each piece of text on its own row (instead of joining them with dots).
function rows(el, lines) {
  el.replaceChildren(
    ...lines.filter(Boolean).map((text) => {
      const row = document.createElement("span");
      row.className = "row";
      row.textContent = text;
      return row;
    }),
  );
}

function renderCard(flavour) {
  const s = flavour.status;
  const node = $("card-template").content.firstElementChild.cloneNode(true);
  node.dataset.name = flavour.name;
  node.querySelector(".label").textContent = flavour.label;
  setClientIcon(node, flavour.name);
  const badge = node.querySelector(".badge");
  // Whoever is playing now is the source; otherwise whoever uploaded last.
  if (s.playingHere || s.playingOn) {
    badge.textContent = "Source";
    badge.classList.add("source");
    const playing = document.createElement("span");
    playing.className = "badge";
    playing.textContent = s.playingHere ? "Playing here" : `Playing on ${s.playingOn}`;
    badge.after(playing);
  } else if (s.sourceIsMe) {
    badge.textContent = "Source";
    badge.classList.add("source");
  }
  rows(
    node.querySelector(".last-upload"),
    !s.source ? ["Nothing uploaded"] : [`Last upload: ${s.sourceIsMe ? "this computer" : s.source}`, ago(s.sourceTime)],
  );
  const detail = node.querySelector(".detail");
  detail.textContent = s.text;
  detail.classList.toggle("error", s.text.startsWith("Couldn't"));
  const p = s.progress;
  if (p) {
    node.querySelector(".progress").hidden = false;
    const within = p.total > 0 ? p.bytes / p.total : 0;
    node.querySelector("progress").value = Math.round(((p.piece - 1 + within) / Math.max(p.pieces, 1)) * 100);
    const mb = (n) => (n / 1e6).toFixed(n >= 1e7 ? 0 : 1);
    const verb = { Checking: "Checking files", Uploading: "Uploading", Downloading: "Downloading" }[p.step];
    node.querySelector(".progress-text").textContent = `${verb} ${p.piece} of ${p.pieces}`;
    rows(node.querySelector(".progress-detail"), [
      p.step === "Checking" ? "" : p.name,
      p.total > 0 ? `${mb(p.bytes)} of ${mb(p.total)} MB` : "",
    ]);
    node.querySelector(".detail").hidden = true;
  }
  const approve = node.querySelector(".approve");
  if (s.pendingSmaller) {
    // The settings guard: a reset UI or a fresh install shouldn't replace the settings everywhere unasked.
    const [files, previous] = s.pendingSmaller;
    approve.hidden = false;
    rows(node.querySelector(".approve-text"), [
      `This computer's settings are much smaller than the last upload (${files} files, was ${previous}).`,
      "Upload them to every computer, or download the latest instead?",
    ]);
    const upload = node.querySelector(".approve-button");
    const download = node.querySelector(".approve-other");
    upload.textContent = "Upload anyway";
    download.textContent = "Download instead";
    download.hidden = false;
    upload.addEventListener("click", () => {
      upload.disabled = download.disabled = true;
      invoke("approve", { flavour: flavour.name });
    });
    download.addEventListener("click", () => {
      upload.disabled = download.disabled = true;
      invoke("keep_remote", { flavour: flavour.name });
    });
  } else if (s.pendingUpload || s.pendingDownload) {
    approve.hidden = false;
    rows(node.querySelector(".approve-text"), [
      s.pendingUpload ? "Ready to upload" : `${s.pendingDownload} has newer settings`,
      s.pendingChanges?.length ? `Changes: ${changesSummary(s.pendingChanges)}` : "",
    ]);
    const button = node.querySelector(".approve-button");
    button.textContent = s.pendingUpload ? "Upload" : "Download";
    button.addEventListener("click", () => {
      button.disabled = true;
      invoke("approve", { flavour: flavour.name });
    });
  }
  // Nothing on Drive yet for this client: recommend a backup before the first upload.
  if (s.suggestBackup && !s.progress) {
    node.querySelector(".suggest").hidden = false;
    rows(node.querySelector(".suggest-text"), ["We recommend backing up this computer's files first."]);
    node.querySelector(".suggest-backup").addEventListener("click", (e) => {
      e.target.disabled = true;
      invoke("make_backup", { flavour: flavour.name });
    });
    node.querySelector(".suggest-skip").addEventListener("click", (e) => {
      e.target.disabled = true;
      invoke("skip_backup_suggestion", { flavour: flavour.name });
    });
  }
  renderBackup(node, flavour);
  return node;
}

// The flavour whose backup confirmation is open, and which one ("make" or "load"). Kept outside the cards,
// which are redrawn on every status change.
let confirming = null;

function refreshCards() {
  const cards = state.flavours.filter((f) => f.enabled && f.status);
  $("sync-cards").replaceChildren(...cards.map(renderCard));
  renderBackupModal();
}

// The backup popup lists every client with nothing on Drive yet. "Later" hides it until the window is
// opened again; the cards keep the recommendation meanwhile.
let backupModalLater = false;

function renderBackupModal() {
  const list = state.flavours.filter((f) => f.enabled && f.status && f.status.suggestBackup && !f.status.progress);
  const open = list.length > 0 && !backupModalLater;
  show($("backup-modal"), open);
  if (!open) return;
  $("backup-modal-list").replaceChildren(
    ...list.map((flavour) => {
      const row = document.createElement("div");
      row.className = "modal-row";
      const name = document.createElement("strong");
      name.textContent = flavour.label;
      const backup = document.createElement("button");
      backup.className = "primary";
      backup.textContent = "Back up";
      backup.addEventListener("click", () => {
        backup.disabled = true;
        skip.disabled = true;
        invoke("make_backup", { flavour: flavour.name });
      });
      const skip = document.createElement("button");
      skip.textContent = "Skip";
      skip.addEventListener("click", () => {
        backup.disabled = true;
        skip.disabled = true;
        invoke("skip_backup_suggestion", { flavour: flavour.name });
      });
      row.append(name, backup, skip);
      return row;
    }),
  );
}

$("backup-modal-later").addEventListener("click", () => {
  backupModalLater = true;
  renderBackupModal();
});

function renderBackup(node, flavour) {
  const s = flavour.status;
  const has = s.backupTime != null;
  // "PC 3 min ago", or "PC on 12/23/2026" once ago() gives a date.
  const old = has && Date.now() / 1000 - s.backupTime >= 86400;
  const made = has ? `${s.backupMachine} ${old ? "on " : ""}${ago(s.backupTime)}` : "";
  rows(node.querySelector(".backup-text"), has ? [`Backup: ${s.backupMachine}`, ago(s.backupTime)] : ["No backup found"]);
  const busy = !!s.progress;
  const make = node.querySelector(".backup-make");
  const load = node.querySelector(".backup-load");
  make.disabled = busy;
  load.disabled = busy || !has || s.playingHere || !!s.playingOn;
  load.title = !has
    ? "No backup found"
    : s.playingHere
      ? "Quit WoW on this computer first"
      : s.playingOn
        ? `${s.playingOn} is playing`
        : "";
  // Remove: only when something is uploaded, and not mid-transfer.
  const remove = node.querySelector(".backup-remove");
  remove.hidden = (!s.source && !has) || busy;
  remove.addEventListener("click", () => askRemove(flavour, "all"));
  const history = node.querySelector(".history-open");
  history.hidden = busy;
  history.addEventListener("click", () => openHistory(flavour));
  const removeBackup = node.querySelector(".backup-remove-backup");
  removeBackup.hidden = !has;
  removeBackup.disabled = busy;
  removeBackup.addEventListener("click", () => askRemove(flavour, "backup"));
  const run = (what) => {
    confirming = null;
    invoke(what === "make" ? "make_backup" : "load_backup", { flavour: flavour.name });
    refreshCards();
  };
  make.addEventListener("click", () => {
    if (!has) return run("make");
    confirming = { flavour: flavour.name, what: "make" };
    refreshCards();
  });
  load.addEventListener("click", () => {
    confirming = { flavour: flavour.name, what: "load" };
    refreshCards();
  });

  // Inline confirmation (no browser dialog: it would block the window).
  const open = confirming?.flavour === flavour.name ? confirming.what : null;
  if (!open || (open === "make" && !has) || (open === "load" && load.disabled)) return;
  const confirm = node.querySelector(".confirm");
  confirm.hidden = false;
  confirm.classList.toggle("danger", open === "load");
  node.querySelector(".backup-row").hidden = true;
  node.querySelector(".confirm-text").textContent = open === "make"
    ? `A backup already exists, made on ${made}. Replace it with this computer's files?`
    : `Load backup made on ${s.backupMachine} from ${new Date(s.backupTime * 1000).toLocaleString([], {
        dateStyle: "medium",
        timeStyle: "short",
      })}
It will overwrite this computer's ${flavour.label} settings and addons.
` +
      "Your other computers will synchronize to this change.";
  const yes = node.querySelector(".confirm-yes");
  yes.textContent = open === "make" ? "Replace" : "Load backup";
  yes.addEventListener("click", () => run(open));
  node.querySelector(".confirm-no").addEventListener("click", () => {
    confirming = null;
    refreshCards();
  });
}

// The storage picker: which provider, and for a synced folder, which folder.
// Each provider's icon, used only to identify the service (Google, Dropbox and Microsoft allow that unmodified).
const PROVIDER_ICONS = {
  "google-drive": "img/providers/google-drive.png",
  onedrive: "img/providers/onedrive.png",
  dropbox: "img/providers/dropbox.png",
  icloud: "img/providers/icloud.svg",
  folder: "img/providers/folder.svg",
};

// iCloud Drive has no API for Windows apps; its tile is the synced folder set to the iCloud Drive folder.
const ICLOUD = { id: "icloud", name: "iCloud Drive" };

// The tile that shows as chosen: iCloud Drive when the synced folder is the iCloud Drive folder.
function chosenTile() {
  const icloud = state.icloudPath;
  const inIcloud = icloud && state.folderPath && state.folderPath.toLowerCase() === icloud.toLowerCase();
  return state.providerId === "folder" && inIcloud ? ICLOUD.id : state.providerId;
}

// The line under the storage tiles: what the chosen storage needs, or that it's ready.
function accountText(provider) {
  // With no directory chosen yet, the picker's "No directory chosen" already says it.
  if (state.providerId === "folder" && !state.folderPath) return "";
  if (state.unavailable) return `Can't use ${provider}: ${state.unavailable}.`;
  if (!state.needsSignIn) {
    return chosenTile() === ICLOUD.id
      ? "iCloud carries your settings to your other computers."
      : "Your other computers use this same directory.";
  }
  if (state.signedIn) return "Signed in.";
  return `Sign in to keep settings on your own ${provider}. HearthSync sees only files it creates.`;
}

// The storage's name as people know it ("iCloud Drive" rather than "Shared Directory" for the iCloud Drive directory).
function storageName() {
  return chosenTile() === ICLOUD.id ? ICLOUD.name : state.providerName;
}

function chooseIcloud() {
  const path = state.icloudPath;
  if (path) return setStorage("folder", path);
  $("storage-error").textContent = navigator.userAgent.includes("Mac")
    ? "iCloud Drive is off on this Mac. Turn it on in System Settings, under your name, iCloud, then choose it again."
    : "iCloud Drive isn't on this computer. Install iCloud for Windows from the Microsoft Store, sign in and turn on iCloud Drive, then choose it again.";
  show($("storage-error"), true);
}

function renderStorage() {
  const chosen = chosenTile();
  const tiles = state.providers.flatMap((p) => (p.id === "folder" ? [ICLOUD, p] : [p]));
  $("provider-tiles").replaceChildren(
    ...tiles.map((p) => {
      const tile = document.createElement("button");
      tile.className = "provider-tile";
      tile.setAttribute("role", "radio");
      tile.setAttribute("aria-checked", String(p.id === chosen));
      tile.classList.toggle("selected", p.id === chosen);
      tile.title = p.id === "folder" ? "Keep settings in a directory all your computers can reach, like a network share" : `Keep settings in ${p.name}`;
      const icon = document.createElement("img");
      icon.alt = "";
      icon.src = PROVIDER_ICONS[p.id] || "";
      icon.addEventListener("error", () => (icon.hidden = true));
      const name = document.createElement("span");
      name.textContent = p.name;
      tile.append(icon, name);
      tile.addEventListener("click", () => {
        if (p.id === chosen) return;
        if (p.id === ICLOUD.id) chooseIcloud();
        else setStorage(p.id);
      });
      return tile;
    }),
  );
  const folder = chosen === "folder";
  show($("folder-pick"), folder);
  $("folder-path").textContent = state.folderPath || "No directory chosen";
}

async function setStorage(provider, folder) {
  show($("storage-error"), false);
  try {
    await invoke("set_storage", { provider, folder: folder ?? null });
    show($("storage-hint"), true);
    await load();
  } catch (e) {
    showError("storage-error", e);
    renderStorage();
  }
}

$("folder-browse").addEventListener("click", async () => {
  const path = await window.__TAURI__.dialog.open({ directory: true, title: "Shared directory" });
  if (path) setStorage("folder", path);
});

// The Drive folder line, and its inline rename (no browser prompt: dialogs block the webview).
let editingFolder = false;

function renderFolder() {
  // A folder name in online storage reads as /HearthSync; a synced folder shows its full path.
  $("account-folder").textContent = state.canRename ? `/${state.location}` : state.location;
  show($("folder-row"), state.signedIn && !editingFolder);
  show($("folder-edit"), state.signedIn && editingFolder);
  show($("folder-hint"), state.signedIn && editingFolder);
}

function editFolder(on) {
  editingFolder = on;
  show($("folder-error"), false);
  renderFolder();
  if (on) {
    $("folder-name").value = state.location;
    $("folder-name").select();
  }
}

async function saveFolder() {
  const save = $("folder-save");
  save.disabled = true;
  try {
    state.location = await invoke("rename_location", { name: $("folder-name").value });
    editFolder(false);
  } catch (e) {
    showError("folder-error", e);
  }
  save.disabled = false;
}

$("rename-folder").addEventListener("click", () => editFolder(true));
$("open-folder").addEventListener("click", async () => {
  show($("folder-error"), false);
  try {
    await invoke("open_location");
  } catch (e) {
    showError("folder-error", e);
  }
});
$("folder-cancel").addEventListener("click", () => editFolder(false));
$("folder-save").addEventListener("click", saveFolder);
$("folder-name").addEventListener("keydown", (e) => {
  if (e.key === "Enter") saveFolder();
  if (e.key === "Escape") editFolder(false);
});

// The worker's line reads "Forever: Up to date · source: Mac (playing)"; the header shows the source on
// its own row.
function setStatus(text) {
  const [what, ...rest] = text.split(" · ");
  const source = rest.join(" · ");
  $("status").textContent = what;
  $("status-source").textContent = source.charAt(0).toUpperCase() + source.slice(1);
  show($("status-source"), source !== "");
}

function render() {
  setStatus(state.status);
  const cards = state.flavours.filter((f) => f.enabled && f.status);
  show($("sync-state"), cards.length > 0);
  $("sync-cards").replaceChildren(...cards.map(renderCard));
  renderBackupModal();
  $("ask-download").checked = state.askBeforeDownload;
  $("ask-upload").checked = state.askBeforeUpload;
  $("auto-update").checked = state.autoUpdate;
  $("version").textContent = `HearthSync ${state.version}`;
  renderStorage();
  const provider = storageName();
  $("account-text").textContent = accountText(provider);
  $("sign-in").textContent = `Sign in to ${provider}`;
  document.querySelectorAll(".provider-name").forEach((el) => (el.textContent = provider));
  renderFolder();
  show($("rename-folder"), state.canRename);
  show($("sign-in"), !state.unavailable && state.needsSignIn && !state.signedIn);
  show($("sign-out"), state.needsSignIn && state.signedIn);
  $("game-root").textContent = state.gameRoot || "Not found. Choose a directory containing _retail_, _classic_, etc.";
  $("machine-name").value = state.machineName;
  $("autostart").checked = state.autostart;
  const list = $("flavours");
  list.replaceChildren(...state.flavours.map(renderFlavour));
  if (!state.flavours.length) {
    list.textContent = "No game directories found.";
  }
}

async function load() {
  state = await invoke("get_state");
  restoreFolds();
  render();
  try {
    clientIcons = (await invoke("client_icons")) || {};
  } catch {}
  for (const node of document.querySelectorAll(".flavour[data-name], .card[data-name]")) {
    setClientIcon(node, node.dataset.name);
  }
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
  button.textContent = "Finish in your browser…";
  show($("account-error"), false);
  try {
    await invoke("sign_in");
  } catch (e) {
    showError("account-error", e);
  }
  button.disabled = false;
  button.textContent = `Sign in to ${state.providerName}`;
  await load();
});

$("sign-out").addEventListener("click", async () => {
  await invoke("sign_out");
  await load();
});

$("browse").addEventListener("click", async () => {
  const path = await window.__TAURI__.dialog.open({ directory: true, title: "Game directory" });
  if (!path) return;
  show($("root-error"), false);
  try {
    await invoke("set_game_root", { path });
    await load();
  } catch (e) {
    showError("root-error", e);
  }
});

$("save").addEventListener("click", async () => {
  await invoke("save_settings", { settings: collect() });
  show($("saved"), true);
  setTimeout(() => show($("saved"), false), 2000);
});

$("sync-now").addEventListener("click", () => invoke("sync_now"));

listen("status", (event) => {
  setStatus(event.payload);
});

// The worker's picture changed: refresh only the status cards, so unsaved edits below stay put.
listen("state", async () => {
  const fresh = await invoke("get_state");
  state.flavours.forEach((f) => {
    const match = fresh.flavours.find((g) => g.name === f.name);
    if (match) f.status = match.status;
  });
  state.status = fresh.status;
  setStatus(state.status);
  // Picks up a rename made here, on another computer, or on Drive's website.
  state.location = fresh.location;
  renderFolder();
  const cards = state.flavours.filter((f) => f.enabled && f.status);
  show($("sync-state"), cards.length > 0);
  $("sync-cards").replaceChildren(...cards.map(renderCard));
  renderBackupModal();
});

// Keep "3 min ago" current.
setInterval(() => {
  if (!state) return;
  const cards = state.flavours.filter((f) => f.enabled && f.status);
  $("sync-cards").replaceChildren(...cards.map(renderCard));
  renderBackupModal();
}, 30000);

load();

// The window draws its own title strip, so it needs its own close box.
$("close").addEventListener("click", () => window.__TAURI__.window.getCurrentWindow().close());

// Sections fold from their title bars; which ones are folded is kept in the settings, so it lasts when the
// window closes and when HearthSync restarts.
const sections = [...document.querySelectorAll("section[data-section]")];
let foldsRestored = false;

function setFolded(section, folded) {
  section.classList.toggle("collapsed", folded);
  section.querySelector(":scope > h2").setAttribute("aria-expanded", String(!folded));
}

// Takes the saved folds from the first state the window gets.
function restoreFolds() {
  if (foldsRestored) return;
  foldsRestored = true;
  const folded = new Set(state.foldedSections || []);
  sections.forEach((section) => setFolded(section, folded.has(section.dataset.section)));
}

sections.forEach((section) => {
  const title = section.querySelector(":scope > h2");
  title.setAttribute("role", "button");
  title.tabIndex = 0;
  setFolded(section, false);
  onActivate(title, () => {
    setFolded(section, !section.classList.contains("collapsed"));
    const folded = sections.filter((s) => s.classList.contains("collapsed")).map((s) => s.dataset.section);
    invoke("set_folded_sections", { sections: folded }).catch(() => {});
  });
});

// No browser menu on right-click (Back, Refresh, Print...); text boxes keep theirs for copy and paste.
document.addEventListener("contextmenu", (e) => {
  if (!e.target.closest("input, textarea")) e.preventDefault();
});

// The hearthstone portrait opens the product page; the Settings footer links the privacy policy.
const openPage = (page) => invoke("open_page", { page }).catch(() => {});
onActivate(document.querySelector(".portrait"), () => openPage("site"));
$("privacy-link").addEventListener("click", (e) => {
  e.preventDefault();
  openPage("privacy");
});

// Remove and Remove backup: a popup asks before deleting a client's uploaded files or its backup.
let removing = null;

function askRemove(flavour, what) {
  removing = { flavour: flavour.name, what };
  const all = what === "all";
  $("remove-modal-title").textContent = all ? "Remove uploaded files?" : "Remove backup?";
  $("remove-modal-yes").textContent = all ? "Remove" : "Remove backup";
  $("remove-modal-text").textContent = all
    ? `This deletes everything HearthSync uploaded for ${flavour.label} from ${storageName()}, including the backup. ` +
      "Files on your computers stay, and your other computers running HearthSync upload theirs again. " +
      "HearthSync can't undo this."
    : `This deletes the ${flavour.label} backup from ${storageName()}. Synced files stay. HearthSync can't undo this.`;
  show($("remove-modal"), true);
  $("remove-modal-cancel").focus();
}

function closeRemove() {
  removing = null;
  show($("remove-modal"), false);
}

$("remove-modal-cancel").addEventListener("click", closeRemove);
$("remove-modal-yes").addEventListener("click", () => {
  const job = removing;
  closeRemove();
  if (job) invoke(job.what === "all" ? "remove_uploads" : "remove_backup", { flavour: job.flavour }).catch(() => {});
});
document.addEventListener("keydown", (e) => {
  if (e.key === "Escape" && removing) closeRemove();
});

// What a version holds, by count: "Settings and 53 addons", "53 addons, no settings" (some computers sync addons
// without their settings), "Settings, no addons".
function contentsSummary(settings, addons) {
  const count = `${addons} addon${addons === 1 ? "" : "s"}`;
  if (settings) return addons ? `Settings and ${count}` : "Settings, no addons";
  return addons ? `${count}, no settings` : "Nothing";
}

// What a held upload or download changes, by count: "settings and 3 addons", "3 addons", "settings".
function changesSummary(names) {
  const settings = names.includes("settings");
  const addons = names.length - (settings ? 1 : 0);
  const count = `${addons} addon${addons === 1 ? "" : "s"}`;
  return [settings ? "settings" : "", addons ? count : ""].filter(Boolean).join(" and ");
}

// History: every version of a client that can be gone back to, newest first, each loadable after a confirm.
const VERSION_KINDS = {
  latest: "Latest",
  "earlier-upload": "Earlier upload",
  "spare-copy": "Spare copy",
  backup: "Backup",
  "before-download": "This computer before a download",
};
let historyFor = null;
let historyPick = null;
const longDate = (t) => new Date(t * 1000).toLocaleString([], { dateStyle: "medium", timeStyle: "short" });

async function openHistory(flavour) {
  historyFor = flavour;
  historyPick = null;
  $("history-title").textContent = `${flavour.label} history`;
  $("history-text").textContent = "Loading…";
  $("history-list").replaceChildren();
  show($("history-confirm"), false);
  show($("history-modal"), true);
  try {
    const versions = await invoke("history", { flavour: flavour.name });
    if (historyFor !== flavour) return;
    $("history-text").textContent = versions.length
      ? "Load any of these onto this computer; your other computers follow. The version it replaces is kept, so this can be undone."
      : "Nothing to go back to yet.";
    $("history-list").replaceChildren(...versions.map((v) => historyRow(v)));
  } catch (e) {
    $("history-text").textContent = String(e);
  }
}

function historyRow(version) {
  const row = document.createElement("div");
  row.className = "modal-row history-row";
  const info = document.createElement("div");
  info.className = "history-info";
  rows(info, [
    `${VERSION_KINDS[version.kind] || version.kind}: ${version.computer}, ${longDate(version.time)}`,
    contentsSummary(version.settings, version.addons),
  ]);
  row.append(info);
  if (version.kind !== "latest") {
    const load = document.createElement("button");
    load.className = "small";
    load.textContent = "Load";
    load.addEventListener("click", () => {
      historyPick = version;
      $("history-confirm-text").textContent =
        `Load the ${(VERSION_KINDS[version.kind] || "version").toLowerCase()} from ${version.computer} (${longDate(version.time)})? ` +
        `It replaces this computer's ${historyFor.label} settings and addons (they're saved first), and your other computers get it next.`;
      show($("history-confirm"), true);
    });
    row.append(load);
  }
  return row;
}

function closeHistory() {
  historyFor = historyPick = null;
  show($("history-modal"), false);
}

$("history-close").addEventListener("click", closeHistory);
$("history-no").addEventListener("click", () => {
  historyPick = null;
  show($("history-confirm"), false);
});
$("history-yes").addEventListener("click", () => {
  const [flavour, version] = [historyFor, historyPick];
  closeHistory();
  if (flavour && version) invoke("restore_version", { flavour: flavour.name, id: version.id }).catch(() => {});
});
document.addEventListener("keydown", (e) => {
  if (e.key === "Escape" && historyFor) closeHistory();
});
