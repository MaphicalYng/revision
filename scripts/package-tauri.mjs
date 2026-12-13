#!/usr/bin/env node
/**
 * Build the Tauri desktop bundles with explicit, per-platform bundle targets.
 *
 * The config asks Tauri for "all" targets so the same file is valid on every
 * OS, but a release must not silently gain MSI/deb/rpm artifacts that the
 * project does not publish. This script pins the published set:
 *
 * - macOS:  `app` + `dmg`
 * - Windows: `nsis`
 * - Linux:  `appimage`
 *
 * Optional arguments:
 *   --target <triple>   cross-arch build (e.g. x86_64-apple-darwin)
 *   --debug             debug profile bundle
 *   --dev               run `tauri dev` instead of building a bundle
 *   --check             validate config/target and exit without building
 *
 * The host and `--target` are validated against the platforms the npm package
 * declares; an unknown or unpublished combination is a hard error. The bundle
 * directory is read from `cargo metadata`, because `apps/desktop/src-tauri` is a
 * workspace member and its bundles land in the workspace `target/`.
 *
 * On macOS the build is not finished when the bundler exits. Tauri leaves the
 * `.app` carrying nothing but the linker's ad-hoc Mach-O signature unless a
 * signing identity is configured, and that bundle fails `codesign --verify`
 * with "code has no resources but signature indicates they must be present".
 * This script picks the identity (see `resolveSigningIdentity` in
 * `package-tauri-lib.mjs`), then verifies the sealed bundle and the app inside
 * the finished DMG before reporting success. A verification that the platform
 * rejects exits nonzero; the error text is never softened.
 *
 * The script prints the real artifact paths, sizes and DMG checksum, and never
 * reports a bundle that does not exist.
 */

import { execFileSync, spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import path from "node:path";

import {
  PackageError,
  collectArtifacts,
  resolveBuildTarget,
  resolveBundleRoot,
  resolveSigningIdentity,
  signingArguments,
  validateTauriConfig,
  verifyMacOSArtifacts,
} from "../apps/desktop/scripts/package-tauri-lib.mjs";

const root = fileURLToPath(new URL("..", import.meta.url));
const args = process.argv.slice(2);

function option(name) {
  const index = args.indexOf(name);
  return index >= 0 ? args[index + 1] : undefined;
}

function fail(message) {
  console.error(`package-tauri: ${message}`);
  process.exit(1);
}

const debug = args.includes("--debug");
const dev = args.includes("--dev");
const check = args.includes("--check");
const requestedTarget = option("--target");

const manifest = JSON.parse(readFileSync(path.join(root, "package.json"), "utf8"));
const appDirectory = path.join(root, "apps/desktop");
const configPath = path.join(appDirectory, "src-tauri/tauri.conf.json");

let target;
let config;
try {
  target = resolveBuildTarget({
    platform: process.platform,
    arch: process.arch,
    target: requestedTarget,
    manifest,
  });
  config = validateTauriConfig({ configPath, version: manifest.version });
} catch (error) {
  if (error instanceof PackageError) fail(error.message);
  throw error;
}

console.log(
  `package-tauri: ${target.triple} (${target.bundles.join("+")})${
    target.crossArch ? `, cross-arch from ${process.arch}` : ""
  }`,
);

const signing = resolveSigningIdentity({ platform: target.platform, config, env: process.env });
if (signing.identity) {
  console.log(`package-tauri: macOS signing identity ${signing.identity} (from ${signing.source})`);
  if (signing.adhoc) {
    console.log(
      "package-tauri: ad-hoc signature — the bundle is sealed and verifiable locally, but this is " +
        "not Apple notarization and not a distributable release signature",
    );
  }
}

if (check) {
  console.log("package-tauri: configuration and target are valid");
  process.exit(0);
}

// Invoke the package's JS bin entry through the current Node executable.
// Windows npm shims are .CMD files and cannot be execFile'd as Unix binaries.
const tauri = path.join(root, "node_modules/@tauri-apps/cli/tauri.js");
if (!existsTauriCli(tauri)) {
  fail("@tauri-apps/cli is not installed; run npm install");
}

execFileSync(process.execPath, [path.join(root, "scripts/build-tauri-ui.mjs")], {
  stdio: "inherit",
});

const tauriArgs = dev
  ? ["dev"]
  : ["build", "--bundles", target.bundles.join(","), ...signingArguments(signing)];
if (debug) tauriArgs.push("--debug");
// Always build for an explicit triple. Without `--target` cargo links the desktop
// binary to `target/release/revision`, which is also the CLI binary's path: the
// GUI app would overwrite the CLI and silently break `npm test` and the npm
// package. With `--target` the desktop artifacts live under
// `target/<triple>/...` and the two never collide.
tauriArgs.push("--target", target.triple);

console.log(`package-tauri: ${tauri} ${tauriArgs.join(" ")} (cwd apps/desktop)`);
try {
  execFileSync(process.execPath, [tauri, ...tauriArgs], { stdio: "inherit", cwd: appDirectory });
} catch (error) {
  console.error(`package-tauri: ${dev ? "dev" : "build"} failed (${error.status ?? error.message})`);
  process.exit(error.status ?? 1);
}

if (dev) {
  process.exit(0);
}

let bundleRoot;
let found;
try {
  bundleRoot = resolveBundleRoot({
    targetDirectory: cargoTargetDirectory(),
    triple: target.triple,
    profile: debug ? "debug" : "release",
  });
  found = collectArtifacts({ bundleRoot, bundles: target.bundles });
} catch (error) {
  if (error instanceof PackageError) {
    console.error(`package-tauri: ${error.message}`);
    process.exit(1);
  }
  throw error;
}

for (const artifact of found) {
  console.log(`package-tauri: ${artifact.bundle} ${formatSize(artifact.size)} ${artifact.path}`);
}

if (target.platform === "darwin") {
  let evidence;
  try {
    evidence = verifyMacOSArtifacts({
      artifacts: found,
      appName: `${config.productName ?? manifest.name}.app`,
      run: runCommand,
    });
  } catch (error) {
    if (error instanceof PackageError) {
      console.error(`package-tauri: signature verification failed\n${error.message}`);
      process.exit(1);
    }
    throw error;
  }
  for (const item of evidence) {
    if (item.kind === "app") {
      console.log(
        `package-tauri: codesign --verify --deep --strict OK ${item.path} ` +
          `(Signature=${item.signature}, Info.plist entries=${item.infoPlistEntries}, ` +
          `sealed files=${item.sealedFiles})`,
      );
    } else {
      console.log(
        `package-tauri: DMG contents verified ${item.path} ` +
          `(${formatSize(item.size)}, sha256 ${item.sha256})`,
      );
    }
  }
}

console.log("package-tauri: no updater artifacts are produced (this app has no updater)");

/** Run a command without throwing, keeping the exit status and both streams. */
function runCommand(command, commandArgs) {
  const result = spawnSync(command, commandArgs, { encoding: "utf8" });
  const output = `${result.stdout ?? ""}${result.stderr ?? ""}`;
  if (result.error) return { status: result.status ?? 127, output: `${output}${result.error.message}\n` };
  return { status: result.status ?? 1, output };
}

function formatSize(bytes) {
  const mib = bytes / (1024 * 1024);
  return `${mib.toFixed(1)} MiB (${bytes} bytes)`;
}

function existsTauriCli(file) {
  try {
    readFileSync(file);
    return true;
  } catch {
    return false;
  }
}

/** The cargo workspace target directory — not the crate-local one. */
function cargoTargetDirectory() {
  let printed;
  try {
    printed = execFileSync("cargo", ["metadata", "--no-deps", "--format-version", "1"], {
      cwd: root,
      encoding: "utf8",
      stdio: ["ignore", "pipe", "inherit"],
    });
  } catch (error) {
    throw new PackageError(`cannot read cargo metadata: ${error.message}`);
  }
  let metadata;
  try {
    metadata = JSON.parse(printed);
  } catch (error) {
    throw new PackageError(`cargo metadata is not valid JSON: ${error.message}`);
  }
  if (typeof metadata.target_directory !== "string") {
    throw new PackageError("cargo metadata has no target_directory");
  }
  return metadata.target_directory;
}
