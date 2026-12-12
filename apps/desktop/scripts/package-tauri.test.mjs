/**
 * Tests for the Tauri packaging rules.
 *
 * These cover the parts that used to be unchecked: the bundle directory (the
 * crate-local `apps/desktop/src-tauri/target` never exists — this crate is a
 * workspace member), the platform/architecture matrix declared by
 * `package.json`, and the `tauri.conf.json` preconditions.
 */

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { test } from "node:test";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

import {
  ADHOC_SIGNING_IDENTITY,
  BUNDLE_DIRECTORIES,
  PackageError,
  REQUIRED_RESOURCES,
  TAURI_TARGETS,
  collectArtifacts,
  declaredPlatforms,
  hostTriple,
  parseCodeSignature,
  resolveBuildTarget,
  resolveBundleRoot,
  resolveSigningIdentity,
  signingArguments,
  validateTauriConfig,
  verifyDMG,
  verifyMacOSArtifacts,
  verifyMacOSBundle,
} from "./package-tauri-lib.mjs";

const root = fileURLToPath(new URL("../../../", import.meta.url));
const manifest = JSON.parse(readFileSync(path.join(root, "package.json"), "utf8"));

const temporaryDirectories = [];
test.after(() => {
  for (const directory of temporaryDirectories) {
    rmSync(directory, { recursive: true, force: true });
  }
});

function temporaryDirectory() {
  const directory = mkdtempSync(path.join(os.tmpdir(), "revision-package-tauri-"));
  temporaryDirectories.push(directory);
  return directory;
}

test("the declared platform matrix comes from package.json", () => {
  assert.deepEqual(declaredPlatforms(manifest), [
    "darwin/arm64",
    "darwin/x64",
    "linux/x64",
    "win32/x64",
  ]);
  assert.deepEqual(declaredPlatforms({}), []);
});

test("the host maps to a known triple", () => {
  assert.equal(hostTriple("darwin", "arm64"), "aarch64-apple-darwin");
  assert.equal(hostTriple("darwin", "x64"), "x86_64-apple-darwin");
  assert.equal(hostTriple("win32", "x64"), "x86_64-pc-windows-msvc");
  assert.equal(hostTriple("linux", "x64"), "x86_64-unknown-linux-gnu");
  assert.equal(hostTriple("linux", "arm64"), null);
});

test("the host build picks its own bundles", () => {
  const darwin = resolveBuildTarget({ platform: "darwin", arch: "arm64", manifest });
  assert.equal(darwin.triple, "aarch64-apple-darwin");
  assert.deepEqual(darwin.bundles, ["app", "dmg"]);
  assert.equal(darwin.crossArch, false);

  const windows = resolveBuildTarget({ platform: "win32", arch: "x64", manifest });
  assert.deepEqual(windows.bundles, ["nsis"]);

  const linux = resolveBuildTarget({ platform: "linux", arch: "x64", manifest });
  assert.deepEqual(linux.bundles, ["appimage"]);
});

test("an explicit cross-architecture target on the same OS is allowed", () => {
  const cross = resolveBuildTarget({
    platform: "darwin",
    arch: "arm64",
    target: "x86_64-apple-darwin",
    manifest,
  });
  assert.equal(cross.triple, "x86_64-apple-darwin");
  assert.equal(cross.crossArch, true);
  assert.deepEqual(cross.bundles, ["app", "dmg"]);
});

test("unsupported and unpublished combinations are hard errors", () => {
  // Unknown host.
  assert.throws(
    () => resolveBuildTarget({ platform: "linux", arch: "arm64", manifest }),
    /unsupported host linux\/arm64/,
  );
  // Unknown triple.
  assert.throws(
    () =>
      resolveBuildTarget({
        platform: "darwin",
        arch: "arm64",
        target: "aarch64-unknown-linux-musl",
        manifest,
      }),
    /unknown target/,
  );
  // A triple the npm package does not publish (linux/arm64 has no package).
  assert.throws(
    () =>
      resolveBuildTarget({
        platform: "linux",
        arch: "x64",
        target: "aarch64-apple-darwin",
        manifest,
      }),
    /cannot be produced on linux|cannot be produced/,
  );
  // Cross-OS is refused before tauri is spawned.
  assert.throws(
    () =>
      resolveBuildTarget({
        platform: "darwin",
        arch: "arm64",
        target: "x86_64-pc-windows-msvc",
        manifest,
      }),
    /is a win32 build and cannot be produced on darwin/,
  );
  // No declared platform packages at all: refuse to guess.
  assert.throws(
    () => resolveBuildTarget({ platform: "darwin", arch: "arm64", manifest: {} }),
    /declares no platform packages/,
  );
});

test("the bundle directory is the cargo workspace target directory", () => {
  const targetDirectory = path.join("/tmp", "revision-workspace", "target");
  // Host build: cargo writes straight into <target>/<profile>.
  assert.equal(
    resolveBundleRoot({ targetDirectory, profile: "release" }),
    path.join(targetDirectory, "release", "bundle"),
  );
  // `--target` adds the triple segment.
  assert.equal(
    resolveBundleRoot({ targetDirectory, triple: "x86_64-apple-darwin", profile: "release" }),
    path.join(targetDirectory, "x86_64-apple-darwin", "release", "bundle"),
  );
  // The crate-local directory is never used.
  assert.ok(
    !resolveBundleRoot({ targetDirectory, profile: "release" }).includes("src-tauri"),
    "must not point inside apps/desktop/src-tauri",
  );
  assert.throws(() => resolveBundleRoot({ targetDirectory: "" }), PackageError);
});

test("artifacts are collected from both file and directory bundles", () => {
  const directory = temporaryDirectory();
  const bundleRoot = path.join(directory, "bundle");
  mkdirSync(path.join(bundleRoot, BUNDLE_DIRECTORIES.app), { recursive: true });
  mkdirSync(path.join(bundleRoot, BUNDLE_DIRECTORIES.dmg), { recursive: true });
  mkdirSync(path.join(bundleRoot, BUNDLE_DIRECTORIES.app, "revision.app"), { recursive: true });
  writeFileSync(path.join(bundleRoot, BUNDLE_DIRECTORIES.app, "revision.app", "revision"), "x");
  writeFileSync(path.join(bundleRoot, BUNDLE_DIRECTORIES.dmg, "revision_0.5.1_aarch64.dmg"), "y");

  const found = collectArtifacts({ bundleRoot, bundles: ["app", "dmg"] });
  assert.equal(found.length, 2);
  const app = found.find((artifact) => artifact.bundle === "app");
  const dmg = found.find((artifact) => artifact.bundle === "dmg");
  assert.ok(app.path.endsWith("revision.app"));
  assert.equal(app.size, 1, "the directory size is summed recursively");
  assert.ok(dmg.path.endsWith(".dmg"));
  assert.equal(dmg.size, 1);
});

test("a missing bundle directory is an error, not a warning", () => {
  const directory = temporaryDirectory();
  const bundleRoot = path.join(directory, "bundle");
  mkdirSync(path.join(bundleRoot, BUNDLE_DIRECTORIES.app), { recursive: true });
  assert.throws(
    () => collectArtifacts({ bundleRoot, bundles: ["app", "dmg"] }),
    /expected bundle directory missing/,
  );
  assert.throws(
    () => collectArtifacts({ bundleRoot, bundles: ["msi"] }),
    /unknown bundle type msi/,
  );
  assert.throws(
    () => collectArtifacts({ bundleRoot, bundles: [] }),
    /no artifacts found/,
  );
});

test("the repository's own Tauri config passes validation", () => {
  const config = validateTauriConfig({
    configPath: path.join(root, "apps/desktop/src-tauri/tauri.conf.json"),
    version: manifest.version,
  });
  assert.equal(config.version, manifest.version);
  assert.equal(config.identifier, "com.maphicalyng.revision");
  // `bundle.resources` is a source -> destination map here; both the source and
  // the destination names must cover the licence files.
  const resources = config.bundle.resources;
  const destinations = Object.values(resources);
  for (const resource of REQUIRED_RESOURCES) {
    assert.ok(
      destinations.includes(resource),
      `${resource} must be bundled (destinations: ${destinations.join(", ")})`,
    );
  }
  // Every triple the packager can name has a bundle list and a directory.
  for (const [triple, info] of Object.entries(TAURI_TARGETS)) {
    assert.ok(info.bundles.length > 0, `${triple} has no bundles`);
    for (const bundle of info.bundles) {
      assert.ok(BUNDLE_DIRECTORIES[bundle], `${bundle} has no directory`);
    }
  }
});

test("config problems are distinguished: missing, invalid, version, resource", () => {
  const directory = temporaryDirectory();
  const missing = path.join(directory, "missing.json");
  assert.throws(
    () => validateTauriConfig({ configPath: missing, version: "1.0.0" }),
    /missing Tauri config/,
  );

  const invalid = path.join(directory, "invalid.json");
  writeFileSync(invalid, "{ not json");
  assert.throws(
    () => validateTauriConfig({ configPath: invalid, version: "1.0.0" }),
    /is not valid JSON/,
  );

  const versioned = path.join(directory, "versioned.json");
  writeFileSync(
    versioned,
    JSON.stringify({ version: "0.0.1", identifier: "com.example.app", bundle: { resources: [] } }),
  );
  assert.throws(
    () => validateTauriConfig({ configPath: versioned, version: "1.0.0" }),
    /is version 0\.0\.1, package\.json is 1\.0\.0/,
  );

  const noResources = path.join(directory, "no-resources.json");
  writeFileSync(
    noResources,
    JSON.stringify({ version: "1.0.0", identifier: "com.example.app", bundle: { resources: [] } }),
  );
  assert.throws(
    () => validateTauriConfig({ configPath: noResources, version: "1.0.0" }),
    /does not bundle THIRD_PARTY_NOTICES\.md/,
  );

  const noIdentifier = path.join(directory, "no-identifier.json");
  writeFileSync(
    noIdentifier,
    JSON.stringify({ version: "1.0.0", bundle: { resources: ["THIRD_PARTY_NOTICES.md"] } }),
  );
  assert.throws(
    () => validateTauriConfig({ configPath: noIdentifier, version: "1.0.0" }),
    /no bundle identifier/,
  );
});


// --- macOS code signing ----------------------------------------------------
//
// The build used to "succeed" while producing an app bundle whose only
// signature was the linker's ad-hoc Mach-O signature: `Info.plist=not bound`,
// `Sealed Resources=none`, and `codesign --verify --deep --strict` failed with
// "code has no resources but signature indicates they must be present". These
// tests cover the identity choice and the gate that rejects that bundle.

/** A command runner that records argv and answers from scripted handlers. */
function fakeRun(handlers = []) {
  const calls = [];
  const run = (command, args) => {
    calls.push([command, ...args]);
    for (const handler of handlers) {
      const result = handler(command, args);
      if (result) return result;
    }
    return { status: 0, output: "" };
  };
  return { run, calls };
}

/** Real `codesign --display --verbose=4` output for a bundle that is not sealed. */
const LINKER_SIGNED_ONLY = [
  "Executable=revision.app/Contents/MacOS/revision",
  "Identifier=revision",
  "Format=app bundle with Mach-O thin (arm64)",
  "CodeDirectory v=20400 size=123368 flags=0x20002(adhoc,linker-signed) hashes=3852+0 location=embedded",
  "Signature=adhoc",
  "Info.plist=not bound",
  "Sealed Resources=none",
  "Internal requirements=none",
].join("\n");

/** Real output for a bundle signed as a bundle (here, ad-hoc). */
const SEALED = [
  "Executable=revision.app/Contents/MacOS/revision",
  "Identifier=revision",
  "Format=app bundle with Mach-O thin (arm64)",
  "CodeDirectory v=20500 size=31033 flags=0x10002(adhoc,runtime) hashes=963+3 location=embedded",
  "Signature=adhoc",
  "Info.plist entries=15",
  "Sealed Resources version=2 rules=13 files=3",
  "Internal requirements=none",
].join("\n");

/** Handler: report the sealed bundle for `codesign --display`. */
const sealedDisplay = (_command, args) =>
  args.includes("--display") ? { status: 0, output: SEALED } : { status: 0, output: "" };

test("the signing identity prefers the environment, then the config, then ad-hoc", () => {
  const configured = { bundle: { macOS: { signingIdentity: "Developer ID Application: X (TEAM)" } } };

  // APPLE_SIGNING_IDENTITY wins, matching the Tauri CLI.
  assert.deepEqual(
    resolveSigningIdentity({
      platform: "darwin",
      config: configured,
      env: { APPLE_SIGNING_IDENTITY: "Developer ID Application: Y (OTHER)" },
    }),
    {
      identity: "Developer ID Application: Y (OTHER)",
      source: "APPLE_SIGNING_IDENTITY",
      adhoc: false,
      needsOverride: false,
    },
  );
  // A configured identity is used as-is and never needs an override.
  assert.deepEqual(resolveSigningIdentity({ platform: "darwin", config: configured, env: {} }), {
    identity: "Developer ID Application: X (TEAM)",
    source: "bundle.macOS.signingIdentity",
    adhoc: false,
    needsOverride: false,
  });
  // No identity anywhere: local ad-hoc default, delivered as a config merge.
  assert.deepEqual(resolveSigningIdentity({ platform: "darwin", config: {}, env: {} }), {
    identity: ADHOC_SIGNING_IDENTITY,
    source: "local default (no Developer ID configured)",
    adhoc: true,
    needsOverride: true,
  });
  // Blank environment values are not identities.
  assert.equal(
    resolveSigningIdentity({ platform: "darwin", config: {}, env: { APPLE_SIGNING_IDENTITY: "  " } })
      .identity,
    ADHOC_SIGNING_IDENTITY,
  );
  // Other platforms are not signed this way at all.
  assert.deepEqual(resolveSigningIdentity({ platform: "linux", config: {}, env: {} }), {
    identity: null,
    source: "not-needed",
    adhoc: false,
    needsOverride: false,
  });
});

test("the ad-hoc default becomes a --config merge, and nothing else does", () => {
  // Only the local default may be delivered as a merge: `--config` overwrites
  // keys, so passing it for a real identity would silently replace it.
  assert.deepEqual(signingArguments({ identity: ADHOC_SIGNING_IDENTITY, needsOverride: true }), [
    "--config",
    JSON.stringify({ bundle: { macOS: { signingIdentity: "-" } } }),
  ]);
  assert.deepEqual(
    signingArguments({ identity: "Developer ID Application: X", needsOverride: false }),
    [],
  );
  assert.deepEqual(signingArguments({ identity: null, needsOverride: false }), []);
  assert.deepEqual(signingArguments(null), []);
});

test("this repository has no hardcoded identity, so local builds default to ad-hoc", () => {
  const config = validateTauriConfig({
    configPath: path.join(root, "apps/desktop/src-tauri/tauri.conf.json"),
    version: manifest.version,
  });
  assert.equal(config.bundle?.macOS?.signingIdentity, undefined);
  const resolved = resolveSigningIdentity({ platform: "darwin", config, env: {} });
  assert.equal(resolved.identity, "-");
  assert.equal(resolved.adhoc, true);
});

test('an empty signingIdentity is rejected instead of reaching codesign -s ""', () => {
  const directory = temporaryDirectory();
  const configPath = path.join(directory, "empty-identity.json");
  writeFileSync(
    configPath,
    JSON.stringify({
      version: "1.0.0",
      identifier: "com.example.app",
      bundle: { macOS: { signingIdentity: "  " }, resources: ["THIRD_PARTY_NOTICES.md"] },
    }),
  );
  assert.throws(
    () => validateTauriConfig({ configPath, version: "1.0.0" }),
    /empty bundle\.macOS\.signingIdentity/,
  );
});

test("codesign output tells a sealed bundle from a linker-signed one", () => {
  const unsealed = parseCodeSignature(LINKER_SIGNED_ONLY);
  assert.equal(unsealed.signature, "adhoc");
  assert.equal(unsealed.infoPlistBound, false);
  assert.equal(unsealed.resourcesSealed, false);
  assert.equal(unsealed.unsealed, true);

  const sealed = parseCodeSignature(SEALED);
  assert.equal(sealed.signature, "adhoc");
  assert.equal(sealed.infoPlistBound, true);
  assert.equal(sealed.infoPlistEntries, 15);
  assert.equal(sealed.resourcesSealed, true);
  assert.equal(sealed.sealedFiles, 3);
  assert.equal(sealed.unsealed, false);
  assert.equal(parseCodeSignature("").signature, null);
});

test("verification failure is an error carrying the real codesign text", () => {
  const appPath = path.join(temporaryDirectory(), "revision.app");
  mkdirSync(appPath, { recursive: true });

  const rejected = fakeRun([
    () => ({
      status: 1,
      output: `${appPath}: code has no resources but signature indicates they must be present\n`,
    }),
  ]);
  assert.throws(
    () => verifyMacOSBundle({ appPath, run: rejected.run }),
    (error) =>
      error instanceof PackageError &&
      error.message.includes(
        "code has no resources but signature indicates they must be present",
      ) &&
      error.message.includes("exit 1"),
  );

  // `codesign --verify` passing is not enough: the bundle must be sealed too.
  const notSealed = fakeRun([
    (_command, args) =>
      args.includes("--display") ? { status: 0, output: LINKER_SIGNED_ONLY } : { status: 0, output: "" },
  ]);
  assert.throws(
    () => verifyMacOSBundle({ appPath, run: notSealed.run }),
    /is not sealed as a bundle: Info\.plist bound=false, Sealed Resources=false/,
  );

  // A missing bundle is reported before any command runs.
  const never = fakeRun();
  assert.throws(
    () => verifyMacOSBundle({ appPath: path.join(appPath, "nope.app"), run: never.run }),
    /expected app bundle missing/,
  );
  assert.deepEqual(never.calls, []);

  const sealed = fakeRun([sealedDisplay]);
  const signature = verifyMacOSBundle({ appPath, run: sealed.run });
  assert.equal(signature.sealedFiles, 3);
  assert.deepEqual(sealed.calls, [
    ["codesign", "--verify", "--deep", "--strict", appPath],
    ["codesign", "--display", "--verbose=4", appPath],
  ]);
});

test("the DMG is verified through its mounted contents and always detached", () => {
  const dmgPath = path.join(temporaryDirectory(), "revision_0.5.1_aarch64.dmg");
  writeFileSync(dmgPath, "dmg");

  const mounted = [];
  const makeMountPoint = () => {
    const directory = temporaryDirectory();
    mounted.push(directory);
    return directory;
  };
  /** Put the app inside the mount point the gate is about to inspect. */
  const withAppInside = (inner) => (command, args) => {
    mkdirSync(path.join(mounted.at(-1), "revision.app"), { recursive: true });
    return inner(command, args);
  };

  // Success: the app inside the image is sealed, and the mount is detached.
  const ok = fakeRun([sealedDisplay]);
  const signature = verifyDMG({
    dmgPath,
    appName: "revision.app",
    run: withAppInside(ok.run),
    makeMountPoint,
  });
  assert.equal(signature.signature, "adhoc");
  const detach = ok.calls.filter((call) => call[1] === "detach");
  assert.equal(detach.length, 1, "exactly one detach");
  assert.equal(detach[0][2], mounted[0], "the mount point this run created is the one detached");

  // A failure inside the image still detaches, then propagates unchanged.
  const failing = fakeRun([
    (_command, args) => {
      if (args[0] === "attach") return { status: 0, output: "" };
      if (args[0] === "detach") return { status: 0, output: "" };
      if (args.includes("--display")) return { status: 0, output: SEALED };
      return {
        status: 1,
        output: "revision.app: code has no resources but signature indicates they must be present",
      };
    },
  ]);
  assert.throws(
    () => verifyDMG({ dmgPath, appName: "revision.app", run: withAppInside(failing.run), makeMountPoint }),
    /code has no resources but signature indicates they must be present/,
  );
  assert.equal(
    failing.calls.filter((call) => call[1] === "detach").length,
    1,
    "detach runs even when verification fails",
  );

  // An image without the expected app is an error naming what is there.
  const wrongContents = fakeRun();
  assert.throws(
    () =>
      verifyDMG({
        dmgPath,
        appName: "revision.app",
        run: wrongContents.run,
        makeMountPoint: () => {
          const directory = temporaryDirectory();
          writeFileSync(path.join(directory, "README.txt"), "nope");
          return directory;
        },
      }),
    /revision\.app not found inside .*README\.txt/,
  );
  assert.equal(wrongContents.calls.filter((call) => call[1] === "detach").length, 1);

  // A failed attach reports hdiutil's own output and detaches nothing.
  const attachFails = fakeRun([
    (_command, args) =>
      args[0] === "attach"
        ? { status: 1, output: "hdiutil: attach failed - no mountable file systems" }
        : { status: 0, output: "" },
  ]);
  assert.throws(
    () =>
      verifyDMG({
        dmgPath,
        appName: "revision.app",
        run: attachFails.run,
        makeMountPoint: () => temporaryDirectory(),
      }),
    /hdiutil attach failed for [\s\S]*no mountable file systems/,
  );
  assert.deepEqual(
    attachFails.calls.filter((call) => call[1] === "detach"),
    [],
    "nothing is detached when nothing was attached",
  );

  // A detach that fails twice is a hard error naming the mount point.
  const stuck = fakeRun([
    (_command, args) => {
      if (args[0] === "attach") return { status: 0, output: "" };
      if (args[0] === "detach") return { status: 1, output: "hdiutil: detach failed - Resource busy" };
      if (args.includes("--display")) return { status: 0, output: SEALED };
      return { status: 0, output: "" };
    },
  ]);
  assert.throws(
    () =>
      verifyDMG({
        dmgPath,
        appName: "revision.app",
        run: withAppInside(stuck.run),
        makeMountPoint,
      }),
    /hdiutil detach failed for [\s\S]*Resource busy/,
  );
  assert.equal(
    stuck.calls.filter((call) => call[1] === "detach").length,
    2,
    "detach is retried with -force",
  );
});

test("the macOS gate verifies every app and every image, and needs an app", () => {
  const directory = temporaryDirectory();
  const appPath = path.join(directory, "revision.app");
  mkdirSync(appPath, { recursive: true });
  const dmgPath = path.join(directory, "revision_0.5.1_aarch64.dmg");
  writeFileSync(dmgPath, "dmg-data");

  const artifacts = [
    { bundle: "app", path: appPath, size: 1 },
    { bundle: "dmg", path: dmgPath, size: 9 },
  ];
  const run = fakeRun([sealedDisplay]);
  const evidence = verifyMacOSArtifacts({
    artifacts,
    appName: "revision.app",
    run: run.run,
    // The mock mount point is a plain directory, not a real volume.
    makeMountPoint: () => {
      const mountPoint = path.join(temporaryDirectory(), "mount");
      mkdirSync(path.join(mountPoint, "revision.app"), { recursive: true });
      return mountPoint;
    },
  });

  assert.deepEqual(
    evidence.map((item) => item.kind),
    ["app", "dmg"],
  );
  assert.equal(evidence[0].infoPlistEntries, 15);
  assert.equal(evidence[1].sha256, createHash("sha256").update("dmg-data").digest("hex"));

  // A macOS build that produced no .app cannot be claimed as packaged.
  assert.throws(
    () =>
      verifyMacOSArtifacts({
        artifacts: [{ bundle: "dmg", path: dmgPath, size: 9 }],
        appName: "revision.app",
        run,
      }),
    /macOS build produced no \.app bundle to verify/,
  );
});
