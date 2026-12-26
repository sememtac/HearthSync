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
    document.querySelector(".version").textContent = `· ${release.tag_name}`;
  })
  .catch(() => {});
