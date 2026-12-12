#!/usr/bin/env node
/**
 * Native launcher for @maphicalyng/revision.
 *
 * The npm package only chooses the pre-built binary from the matching
 * optional platform package and hands the process over to it. There is no
 * postinstall download, no Node backend fallback and no shell: arguments,
 * stdio, signals and the exit code belong to the native process.
 */

import { spawn } from "node:child_process";
import { accessSync, constants, existsSync, readFileSync, statSync } from "node:fs";
import { createRequire } from "node:module";
import { constants as osConstants } from "node:os";
import path from "node:path";

const require = createRequire(import.meta.url);

const PACKAGE = "@maphicalyng/revision";
const SUPPORTED = ["darwin-arm64", "darwin-x64", "win32-x64", "linux-x64"];
const TARGET = `${process.platform}-${process.arch}`;

function supportedPlatforms() {
  return SUPPORTED.join(", ");
}

function fail(message) {
  console.error(`revision: ${message}`);
  process.exit(1);
}

function readJson(file) {
  return JSON.parse(readFileSync(file, "utf8"));
}

if (!SUPPORTED.includes(TARGET)) {
  fail(
    `no native build for ${process.platform}/${process.arch}. ` +
      `Supported targets: ${supportedPlatforms()}.`,
  );
}

// The first Linux release is glibc x64 only. Detect musl instead of failing
// later with an opaque ELF loader error.
if (TARGET === "linux-x64") {
  try {
    const report = process.report?.getReport?.();
    if (report && report.header && report.header.glibcVersionRuntime === undefined) {
      fail(
        "this Linux build requires glibc x64; musl/Alpine is not supported in this release. " +
          `Supported targets: ${supportedPlatforms()}.`,
      );
    }
  } catch {
    // No report API: let the loader decide.
  }
}

const packageName = `${PACKAGE}-${TARGET}`;
const reinstall = `npm install -g ${PACKAGE} --include=optional`;

let platformManifest;
try {
  platformManifest = require.resolve(`${packageName}/package.json`);
} catch {
  fail(
    `missing optional platform package ${packageName} for ${process.platform}/${process.arch}.\n` +
      `  Supported targets: ${supportedPlatforms()}\n` +
      `  Reinstall with: ${reinstall}\n` +
      "  Installing with --omit=optional (or npm config omit=optional) produces this state.",
  );
}

const ownVersion = readJson(new URL("../package.json", import.meta.url)).version;
const platformPackage = readJson(platformManifest);
if (platformPackage.version !== ownVersion) {
  fail(
    `version mismatch: ${PACKAGE} is ${ownVersion} but ${packageName} is ${platformPackage.version}.\n` +
      `  Reinstall with: ${reinstall}`,
  );
}

const platformRoot = path.dirname(platformManifest);
const binary = path.join(
  platformRoot,
  "bin",
  process.platform === "win32" ? "revision.exe" : "revision",
);

if (!existsSync(binary) || !statSync(binary).isFile()) {
  fail(
    `corrupt installation: missing native binary ${binary}.\n` +
      `  Reinstall with: ${reinstall}`,
  );
}
if (process.platform !== "win32") {
  try {
    accessSync(binary, constants.X_OK);
  } catch {
    fail(
      `corrupt installation: ${binary} is not executable.\n` +
        `  Reinstall with: ${reinstall}`,
    );
  }
}

// Signals this launcher relays to the native process. Installing a listener
// stops Node from performing its default action, so the launcher outlives the
// signal just long enough to forward it and reap the child. Without this, a
// process manager that signals only the launcher PID (systemd, docker stop,
// kill -TERM) would leave the native server listening on the old port, still
// serving the old root.
const FORWARDED_SIGNALS = ["SIGINT", "SIGTERM", "SIGHUP"];

let child;
const forwarders = new Map();

function detachSignals() {
  for (const [signal, forward] of forwarders) process.off(signal, forward);
  forwarders.clear();
}

for (const signal of FORWARDED_SIGNALS) {
  const forward = () => {
    try {
      child?.kill(signal);
    } catch {
      // The child is already gone or the platform cannot send this signal;
      // the exit handler still decides the launcher's status.
    }
  };
  try {
    process.on(signal, forward);
    forwarders.set(signal, forward);
  } catch {
    // Windows has no SIGHUP; a missing signal is not a reason to give up the
    // ones the platform does support.
  }
}

function exitLike(childSignal, childCode) {
  if (!childSignal) {
    process.exitCode = childCode ?? 1;
    return;
  }
  // Mirror the child's signal so a supervising shell sees the same cause.
  // Re-raising is the last statement: on success the process dies before any
  // later assignment could run, so never rely on code after it.
  process.exitCode = 128 + (osConstants.signals[childSignal] ?? 0);
  try {
    process.kill(process.pid, childSignal);
  } catch {
    // Not re-raisable on this platform; the numeric status stands.
  }
}

child = spawn(binary, process.argv.slice(2), {
  stdio: "inherit",
  shell: false,
});

child.on("error", (error) => {
  detachSignals();
  fail(`failed to start ${binary}: ${error.message}`);
});

child.on("exit", (code, signal) => {
  // The child is gone (the native binary shuts down cleanly on SIGTERM and
  // exits 0); hand its status through instead of guessing.
  detachSignals();
  exitLike(signal, code);
});
