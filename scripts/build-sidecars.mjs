// Builds the programs shipped next to HearthSync for the target Tauri is building, and puts them where Tauri's
// externalBin expects them (crates/hearthsync-app/binaries/<name>-<target triple>[.exe]): `hearthsync-cli`, the
// command-line tool (not plain "hearthsync": on Windows that is the same file name as HearthSync.exe), and
// `hearthsync-window`, the settings window. Run by Tauri as the beforeBuildCommand.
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
const programs = ["hearthsync-cli", "hearthsync-window"];
const build = (t) => {
  run("cargo", ["build", "--release", "--locked", "--target", t, ...programs.flatMap((p) => ["-p", p])]);
  return (program) => join(targetDir, t, "release", `${program}${exe}`);
};

if (triple === "universal-apple-darwin") {
  // One binary for both Mac architectures, as the universal app needs; Tauri also builds each architecture
  // on its own first, and wants that architecture's copy for it.
  const arches = ["aarch64-apple-darwin", "x86_64-apple-darwin"];
  const built = arches.map(build);
  for (const program of programs) {
    arches.forEach((arch, i) => copyFileSync(built[i](program), join(outDir, `${program}-${arch}`)));
    run("lipo", ["-create", "-output", join(outDir, `${program}-${triple}`), ...built.map((b) => b(program))]);
  }
} else {
  const built = build(triple);
  for (const program of programs) copyFileSync(built(program), join(outDir, `${program}-${triple}${exe}`));
}
console.log(`${programs.join(", ")} for ${triple}: ${outDir}`);
