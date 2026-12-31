// The visitor's own platform gets the gold download buttons (and goes first in the hero); Windows when unsure.
const platform = navigator.userAgentData?.platform || navigator.platform || navigator.userAgent;
const linux = /linux/i.test(platform) && !/android/i.test(navigator.userAgent);
const own = /mac|iphone|ipad/i.test(platform) ? "mac" : linux ? "linux" : null;
if (own) {
  document.querySelectorAll(`.download-${own}`).forEach((a) => a.classList.replace("btn-steel", "btn-gold"));
  document.querySelectorAll(".download-win").forEach((a) => a.classList.replace("btn-gold", "btn-steel"));
  const actions = document.querySelector(".hero .actions");
  actions.prepend(actions.querySelector(`.download-${own}`));
}

// Points the download buttons straight at the latest published release's installers, and says which version
// that is and when it came out, with a link to its notes. Without this (or if GitHub's API is unreachable) the
// buttons open the release page instead and no version shows, so a stale one never does.
fetch("https://api.github.com/repos/sememtac/HearthSync/releases/latest")
  .then((r) => (r.ok ? r.json() : Promise.reject()))
  .then((release) => {
    const asset = (test) => release.assets.find((a) => test(a.name))?.browser_download_url;
    const win = asset((n) => n.endsWith("-setup.exe"));
    const mac = asset((n) => n.endsWith(".dmg"));
    const appImage = asset((n) => n.endsWith(".AppImage"));
    if (win) document.querySelectorAll(".download-win").forEach((a) => (a.href = win));
    if (mac) document.querySelectorAll(".download-mac").forEach((a) => (a.href = mac));
    if (appImage) document.querySelectorAll(".download-linux").forEach((a) => (a.href = appImage));
    if (release.tag_name) {
      const version = document.getElementById("version");
      const day = new Date(release.published_at).toLocaleDateString(undefined, { dateStyle: "long" });
      const notes = Object.assign(document.createElement("a"), { href: release.html_url, textContent: "What's new" });
      version.append(`Version ${release.tag_name.replace(/^v/, "")} · ${day} · `, notes);
      version.hidden = false;
    }
  })
  .catch(() => {});

// How many times HearthSync has been downloaded: the installers of every release, as GitHub counts them (on Windows
// the app's own updates come through the same installer, so they count too; the update checks don't). Shown only
// when GitHub's API answers.
(async () => {
  let count = 0;
  for (let page = 1; page <= 10; page++) {
    const r = await fetch(`https://api.github.com/repos/sememtac/HearthSync/releases?per_page=100&page=${page}`);
    if (!r.ok) return;
    const releases = await r.json();
    for (const release of releases) {
      for (const a of release.assets) {
        if (/\.(dmg|msi|AppImage)$|-setup\.exe$/.test(a.name)) count += a.download_count;
      }
    }
    if (releases.length < 100) break;
  }
  if (count > 0) {
    const downloads = document.getElementById("downloads");
    downloads.textContent = `${count.toLocaleString()} download${count === 1 ? "" : "s"}`;
    downloads.hidden = false;
  }
})().catch(() => {});

// Install steps pop-up: closes with its X, Esc, or a click outside it.
const install = document.getElementById("install");
document.getElementById("open-install").addEventListener("click", () => install.showModal());
document.getElementById("close-install").addEventListener("click", () => install.close());
install.addEventListener("click", (e) => {
  const r = install.getBoundingClientRect();
  const outside = e.clientX < r.left || e.clientX > r.right || e.clientY < r.top || e.clientY > r.bottom;
  if (outside) install.close();
});

// The FAQ as structured data for search engines, built from the questions on the page so the two always match.
const text = (el) => el.textContent.replace(/\s+/g, " ").trim();
const faq = {
  "@context": "https://schema.org",
  "@type": "FAQPage",
  mainEntity: [...document.querySelectorAll(".faq details")].map((d) => ({
    "@type": "Question",
    name: text(d.querySelector("summary")),
    acceptedAnswer: { "@type": "Answer", text: text(d.querySelector("p")) },
  })),
};
document.head.append(Object.assign(document.createElement("script"), { type: "application/ld+json", textContent: JSON.stringify(faq) }));
