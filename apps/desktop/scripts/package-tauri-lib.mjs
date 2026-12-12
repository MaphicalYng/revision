/**
 * Packaging rules for the Tauri desktop bundles, kept free of side effects so
 * they can be tested without running `tauri build`.
 *
 * Everything that used to be an assumption is a check here:
 *
 * - the host and `--target` must be a platform/architecture the npm package
 *   actually declares (`optionalDependencies`), never an arbitrary triple;
 * - `tauri.conf.json` must exist, parse, carry the same version as
 *   `package.json` and still bundle the redistribution notices;
 * - the bundle directory must be the cargo *workspace* target directory, not
 *   `apps/desktop/src-tauri/target` (this crate is a workspace member, so the
 *   old path never existed);
 * - a missing expected bundle is a hard error, not a warning;
 * - a macOS `.app` must be signed *as a bundle*: the linker signature cargo/ld
 *   leaves on the main Mach-O binds no `Info.plist` and seals no resources, so
 *   `codesign --verify --deep --strict` rejects it with "code has no resources
 *   but signature indicates they must be present". Building the app and signing
 *   it are two different steps, and the second one used to be missing.
 *
 * macOS code signing policy (see `resolveSigningIdentity`):
 *
 * 1. `APPLE_SIGNING_IDENTITY` — the variable Tauri itself reads, and it wins
 *    over the config file inside the CLI.
 * 2. `bundle.macOS.signingIdentity` in `tauri.conf.json`.
 * 3. otherwise the local default, ad-hoc (`-`): a self-signature that binds the
 *    bundle and satisfies `codesign --verify`, but carries no Team ID and is
 *    **not** Apple notarization or a distributable release signature.
 *
 * The ad-hoc default is delivered as a `--config` merge, and only when neither
 * of the first two sources supplied an identity: a `--config` merge overwrites
 * keys, so it must never be used to shadow a real identity.
 */

import { existsSync, mkdtempSync, readFileSync, readdirSync, rmdirSync, statSync } from "node:fs";
import { createHash } from "node:crypto";
import os from "node:os";
import path from "node:path";

/** A packaging precondition failed; the message is shown to the user verbatim. */
export class PackageError extends Error {
  constructor(message) {
    super(message);
    this.name = "PackageError";
  }
}

/**
 * Tauri build targets this project knows how to name, with the bundle types
 * that are published for them. The published set is deliberately narrower than
 * Tauri's "all": no MSI, deb or rpm artifact is ever shipped.
 */
export const TAURI_TARGETS = {
  "aarch64-apple-darwin": { platform: "darwin", arch: "arm64", bundles: ["app", "dmg"] },
  "x86_64-apple-darwin": { platform: "darwin", arch: "x64", bundles: ["app", "dmg"] },
  "x86_64-pc-windows-msvc": { platform: "win32", arch: "x64", bundles: ["nsis"] },
  "x86_64-unknown-linux-gnu": { platform: "linux", arch: "x64", bundles: ["appimage"] },
};

/** Bundle type -> directory name Tauri writes it to. */
export const BUNDLE_DIRECTORIES = {
  app: "macos",
  dmg: "dmg",
  nsis: "nsis",
  appimage: "appimage",
};

/** Files every bundle must ship for licence compliance. */
export const REQUIRED_RESOURCES = ["THIRD_PARTY_NOTICES.md", "LICENSE"];

/**
 * Platform/architecture pairs the npm package declares support for, as
 * `"<platform>/<arch>"`, derived from the optional platform dependencies.
 */
export function declaredPlatforms(manifest) {
  const names = Object.keys(manifest?.optionalDependencies ?? {});
  const pairs = new Set();
  for (const name of names) {
    const match = /^@[^/]+\/revision-(darwin|win32|linux)-(arm64|x64)$/.exec(name);
    if (match) pairs.add(`${match[1]}/${match[2]}`);
  }
  return [...pairs].sort();
}

/** The rust target triple for a host triple, or `null` when unsupported. */
export function hostTriple(platform, arch) {
  for (const [triple, info] of Object.entries(TAURI_TARGETS)) {
    if (info.platform === platform && info.arch === arch) return triple;
  }
  return null;
}

/**
 * Resolve and validate the build target.
 *
 * Hard errors (never warnings): an unknown host, an unknown triple, a triple
 * the npm package does not publish, and a triple for another operating system.
 */
export function resolveBuildTarget({ platform, arch, target, manifest }) {
  const declared = declaredPlatforms(manifest);
  if (declared.length === 0) {
    throw new PackageError(
      "package.json declares no platform packages; refusing to guess which platforms are supported",
    );
  }
  const host = hostTriple(platform, arch);
  if (!host) {
    throw new PackageError(
      `unsupported host ${platform}/${arch}; the package declares ${declared.join(", ")}`,
    );
  }
  const triple = target ?? host;
  const info = TAURI_TARGETS[triple];
  if (!info) {
    throw new PackageError(
      `unknown target ${triple}; known targets: ${Object.keys(TAURI_TARGETS).join(", ")}`,
    );
  }
  const key = `${info.platform}/${info.arch}`;
  if (!declared.includes(key)) {
    throw new PackageError(
      `target ${triple} (${key}) is not published by this package; declared: ${declared.join(", ")}`,
    );
  }
  if (info.platform !== platform) {
    throw new PackageError(
      `target ${triple} is a ${info.platform} build and cannot be produced on ${platform}`,
    );
  }
  return {
    triple,
    bundles: info.bundles,
    platform: info.platform,
    arch: info.arch,
    crossArch: info.arch !== arch,
    key,
  };
}

/**
 * Validate the Tauri config before any build starts.
 *
 * Four distinct outcomes, each with its own message: missing, unreadable /
 * invalid JSON, wrong version, and success. Every failure is fatal.
 */
export function validateTauriConfig({ configPath, version, resources = REQUIRED_RESOURCES }) {
  if (!existsSync(configPath)) {
    throw new PackageError(`missing Tauri config ${configPath}`);
  }
  let raw;
  try {
    raw = readFileSync(configPath, "utf8");
  } catch (error) {
    throw new PackageError(`cannot read ${configPath}: ${error.message}`);
  }
  let config;
  try {
    config = JSON.parse(raw);
  } catch (error) {
    throw new PackageError(`${configPath} is not valid JSON: ${error.message}`);
  }
  if (config === null || typeof config !== "object" || Array.isArray(config)) {
    throw new PackageError(`${configPath} is not a JSON object`);
  }
  if (config.version !== version) {
    throw new PackageError(
      `${configPath} is version ${String(config.version)}, package.json is ${version}; run "node scripts/sync-version.mjs"`,
    );
  }
  if (typeof config.identifier !== "string" || config.identifier.length === 0) {
    throw new PackageError(`${configPath} has no bundle identifier`);
  }
  // An empty `signingIdentity` is not "unset" to the bundler: it is passed
  // straight to `codesign -s`, which fails. Reject it here instead of at the
  // end of a long build.
  const configuredIdentity = config.bundle?.macOS?.signingIdentity;
  if (
    configuredIdentity !== undefined &&
    (typeof configuredIdentity !== "string" || configuredIdentity.trim().length === 0)
  ) {
    throw new PackageError(
      `${configPath} has an empty bundle.macOS.signingIdentity; remove the key or set an identity`,
    );
  }
  const bundled = resourceEntries(config.bundle?.resources);
  for (const resource of resources) {
    if (!bundled.some((entry) => path.basename(entry) === resource)) {
      throw new PackageError(
        `${configPath} does not bundle ${resource}; it belongs in bundle.resources`,
      );
    }
  }
  return config;
}

/**
 * Flatten `bundle.resources`, which Tauri accepts either as a list of paths or
 * as a map of source -> destination.
 */
function resourceEntries(bundled) {
  if (Array.isArray(bundled)) return bundled;
  if (bundled && typeof bundled === "object") {
    return [...Object.keys(bundled), ...Object.values(bundled)];
  }
  return [];
}

/**
 * Where Tauri writes the bundles.
 *
 * `apps/desktop/src-tauri` is a workspace member, so cargo's target directory is
 * the workspace root's `target/`; `--target` adds the triple segment.
 */
export function resolveBundleRoot({ targetDirectory, triple, profile = "release" }) {
  if (!targetDirectory) throw new PackageError("cannot determine the cargo target directory");
  const parts = [targetDirectory];
  if (triple) parts.push(triple);
  parts.push(profile, "bundle");
  return path.join(...parts);
}

/** Directory size in bytes, recursive. */
export function directorySize(directory) {
  let total = 0;
  for (const entry of readdirSync(directory, { withFileTypes: true })) {
    const full = path.join(directory, entry.name);
    total += entry.isDirectory() ? directorySize(full) : statSync(full).size;
  }
  return total;
}

/**
 * Collect the bundle artifacts that must exist after a build.
 *
 * A bundle type that produced no directory is an error: it means Tauri did not
 * build what the release claims to publish.
 */
export function collectArtifacts({ bundleRoot, bundles, exists = existsSync }) {
  const found = [];
  for (const bundle of bundles) {
    const directoryName = BUNDLE_DIRECTORIES[bundle];
    if (!directoryName) throw new PackageError(`unknown bundle type ${bundle}`);
    const directory = path.join(bundleRoot, directoryName);
    if (!exists(directory)) {
      throw new PackageError(`expected bundle directory missing: ${directory}`);
    }
    for (const entry of readdirSync(directory)) {
      const full = path.join(directory, entry);
      const stat = statSync(full);
      if (stat.isDirectory()) {
        found.push({ bundle, path: full, size: directorySize(full) });
      } else if (/\.(dmg|app|exe|AppImage)$/.test(entry)) {
        found.push({ bundle, path: full, size: stat.size });
      }
    }
  }
  if (found.length === 0) {
    throw new PackageError(`no artifacts found under ${bundleRoot}`);
  }
  return found;
}

/**
 * The identity `codesign` treats as ad-hoc: no certificate, no Team ID.
 *
 * Tauri 2.13 recognises this exact value: `tauri-bundler`'s macOS app bundler
 * signs the bundle with `codesign --force -s -` (plus `--options runtime` when
 * `hardenedRuntime` is on), and its DMG bundler skips signing the disk image
 * itself for this identity (tauri#12288). Ad-hoc signing binds `Info.plist` and
 * seals `Resources`, which is what makes `codesign --verify --deep --strict`
 * pass — but it is not notarization and not a distributable release signature.
 */
export const ADHOC_SIGNING_IDENTITY = "-";

/**
 * Which macOS code-signing identity the bundler will use, and where it came
 * from.
 *
 * Precedence matches the Tauri CLI, which reads `APPLE_SIGNING_IDENTITY` and
 * falls back to `bundle.macOS.signingIdentity` (tauri-cli 2.13,
 * `interface/rust.rs`: the environment value replaces the configured one). Only
 * when neither is present does this packager fall back to ad-hoc signing.
 */
export function resolveSigningIdentity({ platform, config, env = process.env }) {
  if (platform !== "darwin") {
    return { identity: null, source: "not-needed", adhoc: false, needsOverride: false };
  }
  const fromEnvironment =
    typeof env?.APPLE_SIGNING_IDENTITY === "string" ? env.APPLE_SIGNING_IDENTITY.trim() : "";
  if (fromEnvironment) {
    return {
      identity: fromEnvironment,
      source: "APPLE_SIGNING_IDENTITY",
      adhoc: fromEnvironment === ADHOC_SIGNING_IDENTITY,
      needsOverride: false,
    };
  }
  const configured = config?.bundle?.macOS?.signingIdentity;
  if (typeof configured === "string" && configured.trim()) {
    return {
      identity: configured.trim(),
      source: "bundle.macOS.signingIdentity",
      adhoc: configured.trim() === ADHOC_SIGNING_IDENTITY,
      needsOverride: false,
    };
  }
  return {
    identity: ADHOC_SIGNING_IDENTITY,
    source: "local default (no Developer ID configured)",
    adhoc: true,
    needsOverride: true,
  };
}

/**
 * The `tauri build` arguments that carry the ad-hoc default into the bundler.
 *
 * Empty unless the identity came from the local default: `--config` merges and
 * overwrites keys, so using it for anything else would silently replace a real
 * signing identity.
 */
export function signingArguments(resolved) {
  if (!resolved?.needsOverride || !resolved.identity) return [];
  return ["--config", JSON.stringify({ bundle: { macOS: { signingIdentity: resolved.identity } } })];
}

/**
 * The fields of `codesign --display --verbose=4` that say whether the bundle is
 * actually sealed.
 *
 * A signed app bundle prints `Info.plist entries=<n>` and
 * `Sealed Resources version=<n> rules=<n> files=<n>`. A bundle that only
 * carries the linker's ad-hoc Mach-O signature prints `Info.plist=not bound`
 * and `Sealed Resources=none` — those are the two lines this looks for.
 */
export function parseCodeSignature(output) {
  const text = typeof output === "string" ? output : "";
  const signature = /^Signature=(.+)$/m.exec(text)?.[1]?.trim() ?? null;
  const infoPlist = /^Info\.plist entries=(\d+)$/m.exec(text);
  const sealed = /^Sealed Resources version=\d+ rules=\d+ files=(\d+)$/m.exec(text);
  const identifier = /^Identifier=(.+)$/m.exec(text)?.[1]?.trim() ?? null;
  return {
    identifier,
    signature,
    infoPlistBound: infoPlist !== null,
    infoPlistEntries: infoPlist ? Number(infoPlist[1]) : 0,
    resourcesSealed: sealed !== null,
    sealedFiles: sealed ? Number(sealed[1]) : 0,
    // The exact lines a linker-signed-only bundle prints.
    unsealed: /^Info\.plist=not bound$/m.test(text) || /^Sealed Resources=none$/m.test(text),
  };
}

/** Last lines of captured command output, for error messages that stay short. */
function tail(output, lines = 20) {
  const text = typeof output === "string" ? output.trim() : "";
  if (!text) return "(no output)";
  return text.split("\n").slice(-lines).join("\n");
}

/**
 * Verify one macOS app bundle: the deep, strict signature check plus the two
 * bundle-sealing fields it does not report in enough detail.
 *
 * Throws `PackageError` — never a warning — so the caller exits nonzero.
 */
export function verifyMacOSBundle({ appPath, run }) {
  if (!existsSync(appPath)) {
    throw new PackageError(`expected app bundle missing: ${appPath}`);
  }
  const verify = run("codesign", ["--verify", "--deep", "--strict", appPath]);
  if (verify.status !== 0) {
    throw new PackageError(
      `codesign --verify --deep --strict failed for ${appPath} (exit ${verify.status}):\n${tail(verify.output)}`,
    );
  }
  const display = run("codesign", ["--display", "--verbose=4", appPath]);
  const signature = parseCodeSignature(display.output);
  if (display.status !== 0) {
    throw new PackageError(
      `codesign --display failed for ${appPath} (exit ${display.status}):\n${tail(display.output)}`,
    );
  }
  if (!signature.infoPlistBound || !signature.resourcesSealed) {
    throw new PackageError(
      `${appPath} is not sealed as a bundle: Info.plist bound=${signature.infoPlistBound}, ` +
        `Sealed Resources=${signature.resourcesSealed}, Signature=${signature.signature ?? "none"}`,
    );
  }
  return signature;
}

/** A fresh, empty directory to mount a DMG on. */
function defaultMountPoint() {
  return mkdtempSync(path.join(os.tmpdir(), "revision-dmg-"));
}

/** Remove the mount point directory, tolerating a detach that already removed it. */
function defaultRemoveMountPoint(directory) {
  try {
    rmdirSync(directory);
    return null;
  } catch (error) {
    // ENOENT: detach already removed it. ENOTEMPTY: the volume is gone and only
    // leftover files remain, which is not a mounted-volume failure.
    if (error.code === "ENOENT" || error.code === "ENOTEMPTY") return null;
    return error.message;
  }
}

/**
 * Verify the app inside a DMG, not just the copy that stayed on disk.
 *
 * The image is attached read-only at a private mount point, the app bundle
 * inside it is checked with `verifyMacOSBundle`, and the mount is detached even
 * when verification fails. A detach that fails twice (it is retried with
 * `-force`) is reported as an error naming the mount point, because leaving a
 * volume mounted is worse than a red build.
 */
export function verifyDMG({
  dmgPath,
  appName,
  run,
  makeMountPoint = defaultMountPoint,
  removeMountPoint = defaultRemoveMountPoint,
  exists = existsSync,
  readdir = readdirSync,
}) {
  if (!exists(dmgPath)) {
    throw new PackageError(`expected disk image missing: ${dmgPath}`);
  }
  const mountPoint = makeMountPoint();
  let attached = false;
  let signature = null;
  let failure = null;
  try {
    const attach = run("hdiutil", [
      "attach",
      "-readonly",
      "-noverify",
      "-noautoopen",
      "-nobrowse",
      "-mountpoint",
      mountPoint,
      dmgPath,
    ]);
    if (attach.status !== 0) {
      throw new PackageError(
        `hdiutil attach failed for ${dmgPath} (exit ${attach.status}):\n${tail(attach.output)}`,
      );
    }
    attached = true;
    const mountedApp = path.join(mountPoint, appName);
    if (!exists(mountedApp)) {
      let listed;
      try {
        listed = readdir(mountPoint).join(", ");
      } catch (error) {
        listed = `unreadable (${error.message})`;
      }
      throw new PackageError(
        `${appName} not found inside ${dmgPath}; the mount point holds: ${listed}`,
      );
    }
    signature = verifyMacOSBundle({ appPath: mountedApp, run });
  } catch (error) {
    failure = error;
  }

  const detachProblems = [];
  if (attached) {
    let detach = run("hdiutil", ["detach", mountPoint]);
    if (detach.status !== 0) {
      detach = run("hdiutil", ["detach", "-force", mountPoint]);
      if (detach.status !== 0) {
        detachProblems.push(
          `hdiutil detach failed for ${mountPoint} (exit ${detach.status}):\n${tail(detach.output)}`,
        );
      }
    }
  }
  const removeProblem = removeMountPoint(mountPoint);
  if (removeProblem) detachProblems.push(`cannot remove mount point ${mountPoint}: ${removeProblem}`);

  if (detachProblems.length > 0) {
    throw new PackageError(
      `${detachProblems.join("\n")}${failure ? `\n(reported failure was: ${failure.message})` : ""}`,
    );
  }
  if (failure) throw failure;
  return signature;
}

/**
 * Run the macOS part of the packaging gate over the artifacts a build produced.
 *
 * Every app bundle is verified in place, every disk image is verified through
 * its mounted contents. Returns the collected evidence so the caller can print
 * it; throws `PackageError` on the first failure.
 */
export function verifyMacOSArtifacts({ artifacts, appName, run, ...injected }) {
  const apps = artifacts.filter((artifact) => artifact.bundle === "app");
  const diskImages = artifacts.filter((artifact) => artifact.bundle === "dmg");
  if (apps.length === 0) {
    throw new PackageError("macOS build produced no .app bundle to verify");
  }
  const evidence = [];
  for (const app of apps) {
    const signature = verifyMacOSBundle({ appPath: app.path, run });
    evidence.push({
      kind: "app",
      path: app.path,
      signature: signature.signature,
      infoPlistEntries: signature.infoPlistEntries,
      sealedFiles: signature.sealedFiles,
    });
  }
  for (const image of diskImages) {
    const signature = verifyDMG({ dmgPath: image.path, appName, run, ...injected });
    evidence.push({
      kind: "dmg",
      path: image.path,
      signature: signature.signature,
      size: image.size,
      sha256: fileSha256(image.path),
    });
  }
  return evidence;
}

/** SHA-256 of a file, lowercase hex. */
export function fileSha256(file, algorithm = "sha256") {
  return createHash(algorithm).update(readFileSync(file)).digest("hex");
}
