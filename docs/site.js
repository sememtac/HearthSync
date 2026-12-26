// The visitor's own platform gets the gold download buttons (and goes first in the hero); Windows when unsure.
const onMac = /mac|iphone|ipad/i.test(navigator.userAgentData?.platform || navigator.platform || navigator.userAgent);
if (onMac) {
  document.querySelectorAll(".download-mac").forEach((a) => a.classList.replace("btn-steel", "btn-gold"));
  document.querySelectorAll(".download-win").forEach((a) => a.classList.replace("btn-gold", "btn-steel"));
  const actions = document.querySelector(".hero .actions");
  actions.prepend(actions.querySelector(".download-mac"));
}

// Points the download buttons straight at the latest published release's installers. Without this (or if
// GitHub's API is unreachable) they open the release page instead.
fetch("https://api.github.com/repos/sememtac/HearthSync/releases/latest")
  .then((r) => (r.ok ? r.json() : Promise.reject()))
  .then((release) => {
    const asset = (test) => release.assets.find((a) => test(a.name))?.browser_download_url;
    const win = asset((n) => n.endsWith("-setup.exe"));
    const mac = asset((n) => n.endsWith(".dmg"));
    if (win) document.querySelectorAll(".download-win").forEach((a) => (a.href = win));
    if (mac) document.querySelectorAll(".download-mac").forEach((a) => (a.href = mac));
  })
  .catch(() => {});

// Install steps pop-up: closes with its X, Esc, or a click outside it.
const install = document.getElementById("install");
document.getElementById("open-install").addEventListener("click", () => install.showModal());
document.getElementById("close-install").addEventListener("click", () => install.close());
install.addEventListener("click", (e) => {
  const r = install.getBoundingClientRect();
  const outside = e.clientX < r.left || e.clientX > r.right || e.clientY < r.top || e.clientY > r.bottom;
  if (outside) install.close();
});
