// Builds the `hearthsync-cli` command-line tool for the target Tauri is building and puts it where Tauri's
// externalBin expects it (crates/hearthsync-app/binaries/hearthsync-cli-<target triple>[.exe]), so the installer
// and the macOS app ship it next to HearthSync. (Not plain "hearthsync": on Windows that is the same file
// name as HearthSync.exe.) Run by Tauri as the beforeBuildCommand.
import { execFileSync } from "node:child_process";
import { copyFileSync, mkdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const repo = join(dirname(fileURLToPath(import.meta.url)), "..");
const run = (cmd, args) => execFileSync(cmd, args, { cwd: repo, stdio: ["ignore", "inherit", "inherit"] });
const host = /host: (\S+)/.exec(execFileSync("rustc", ["-vV"]).toString())[1];
const triple = process.env.TAURI_ENV_TARGET_TRIPLE || host;
const exe = triple.includes("windows") ? ".exe" : "";
const targetDir = JSON.parse(execFileSync("cargo", ["metadata", "--format-version", "1", "--no-deps"], { cwd: repo }))
  .target_directory;
const outDir = join(repo, "crates", "hearthsync-app", "binaries");
mkdirSync(outDir, { recursive: true });
const out = join(outDir, `hearthsync-cli-${triple}${exe}`);
const build = (t) => {
  run("cargo", ["build", "--release", "--locked", "-p", "hearthsync-cli", "--target", t]);
  return join(targetDir, t, "release", `hearthsync-cli${exe}`);
};

if (triple === "universal-apple-darwin") {
  // One binary for both Mac architectures, as the universal app needs; Tauri also builds each architecture
  // on its own first, and wants that architecture's copy for it.
  const arches = ["aarch64-apple-darwin", "x86_64-apple-darwin"];
  const parts = arches.map(build);
  arches.forEach((arch, i) => copyFileSync(parts[i], join(outDir, `hearthsync-cli-${arch}`)));
  run("lipo", ["-create", "-output", out, ...parts]);
} else {
  copyFileSync(build(triple), out);
}
console.log(`hearthsync-cli for ${triple}: ${out}`);
