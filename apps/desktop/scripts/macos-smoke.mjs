#!/usr/bin/env node
/**
 * Repeatable macOS smoke check for the packaged desktop app.
 *
 * Two modes:
 *
 *   --bundle-only   static checks on the .app (no GUI, safe in a terminal/CI)
 *   (default)       launch the app, prove a window exists, sample RSS, screenshot,
 *                   quit through the normal Cmd+Q path
 *
 * Every check records `passed` / `failed` / `skipped` plus the exact command and
 * output; nothing is claimed that did not run. The GUI checks need a logged-in
 * macOS desktop session, and the window probe needs Accessibility permission for
 * the terminal (without it the check is recorded as `unavailable`, not `passed`).
 *
 * Evidence is written to `.pi/desktop-checks/<utc>/` (result.json + notes.md),
 * never into the repository tree.
 *
 * Usage:
 *   node apps/desktop/scripts/macos-smoke.mjs [--app <path>] [--bundle-only]
 *                                             [--target-dir <cargo target dir>]
 */

import { execFileSync, spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import path from "node:path";

import { hostTriple } from "./package-tauri-lib.mjs";

const root = fileURLToPath(new URL("../../../", import.meta.url));
const args = process.argv.slice(2);

function option(name) {
  const index = args.indexOf(name);
  return index >= 0 ? args[index + 1] : undefined;
}

const bundleOnly = args.includes("--bundle-only");
const checks = [];

function record(name, status, detail) {
  checks.push({ name, status, detail });
  const marker = { passed: "ok  ", failed: "FAIL", skipped: "skip", unavailable: "n/a " }[status];
  console.log(`${marker} ${name}${detail ? ` — ${detail}` : ""}`);
}

function run(command, commandArgs, options = {}) {
  const result = spawnSync(command, commandArgs, { encoding: "utf8", ...options });
  return {
    status: result.status,
    stdout: (result.stdout ?? "").trim(),
    stderr: (result.stderr ?? "").trim(),
    error: result.error,
  };
}

function requireMacos() {
  if (process.platform !== "darwin") {
    console.error("macos-smoke: this check is macOS-only");
    process.exit(2);
  }
}

function cargoTargetDirectory() {
  const result = run("cargo", ["metadata", "--no-deps", "--format-version", "1"], { cwd: root });
  if (result.status !== 0) throw new Error(`cargo metadata failed: ${result.stderr}`);
  const target = JSON.parse(result.stdout).target_directory;
  if (typeof target !== "string") throw new Error("cargo metadata has no target_directory");
  return target;
}

function resolveApp() {
  const explicit = option("--app");
  if (explicit) return path.resolve(explicit);
  const targetDirectory = option("--target-dir") ?? cargoTargetDirectory();
  // `package-tauri.mjs` always builds with `--target <triple>`, so the bundle
  // lives under the triple directory; the triple-less layout is kept as a
  // fallback for older builds.
  const triple = hostTriple(process.platform, process.arch);
  const candidates = [];
  if (triple) {
    candidates.push(
      path.join(targetDirectory, triple, "release", "bundle", "macos", "revision.app"),
    );
  }
  candidates.push(path.join(targetDirectory, "release", "bundle", "macos", "revision.app"));
  return candidates.find((candidate) => existsSync(candidate)) ?? candidates[0];
}

function plistValue(plist, key) {
  const result = run("/usr/libexec/PlistBuddy", ["-c", `Print :${key}`, plist]);
  return result.status === 0 ? result.stdout : null;
}

function checkBundle(app) {
  if (!existsSync(app)) {
    record("app bundle exists", "failed", `missing ${app}; run "npm run tauri:build" first`);
    return null;
  }
  record("app bundle exists", "passed", app);

  const infoPlist = path.join(app, "Contents/Info.plist");
  const executable = path.join(app, "Contents/MacOS/revision");
  if (!existsSync(executable)) {
    record("bundle executable exists", "failed", executable);
    return null;
  }
  record("bundle executable exists", "passed", executable);

  const version = JSON.parse(readFileSync(path.join(root, "package.json"), "utf8")).version;
  const identifier = plistValue(infoPlist, "CFBundleIdentifier");
  if (identifier === "com.maphicalyng.revision") {
    record("bundle identifier", "passed", identifier);
  } else {
    record("bundle identifier", "failed", `expected com.maphicalyng.revision, got ${identifier}`);
  }

  const shortVersion = plistValue(infoPlist, "CFBundleShortVersionString");
  if (shortVersion === version) {
    record("bundle version matches package.json", "passed", shortVersion);
  } else {
    record("bundle version matches package.json", "failed", `bundle ${shortVersion}, package ${version}`);
  }

  const minimum = plistValue(infoPlist, "LSMinimumSystemVersion");
  record(
    "minimum system version",
    minimum ? "passed" : "failed",
    minimum ?? "LSMinimumSystemVersion is not set",
  );

  // The launch URL is fixed and must never carry a credential.
  const plistText = readFileSync(infoPlist, "utf8");
  const tokenInPlist = /token=/i.test(plistText);
  record(
    "Info.plist carries no token",
    tokenInPlist ? "failed" : "passed",
    tokenInPlist ? "found a token= string in Info.plist" : "no token= string",
  );

  for (const name of ["THIRD_PARTY_NOTICES.md", "LICENSE"]) {
    const resource = path.join(app, "Contents/Resources", name);
    record(
      `redistribution resource ${name} is bundled`,
      existsSync(resource) ? "passed" : "failed",
      resource,
    );
  }

  const size = run("du", ["-sk", app]);
  record("bundle size", size.status === 0 ? "passed" : "failed", `${size.stdout} KiB (du -sk)`);
  return { app, executable, infoPlist };
}

function windowCount() {
  const script = [
    'tell application "System Events"',
    '  if not (exists process "revision") then return "no-process"',
    '  tell process "revision"',
    "    return (count of windows) as text",
    "  end tell",
    "end tell",
  ].join("\n");
  return run("osascript", ["-e", script]);
}

function checkGui(bundle) {
  const launched = run("open", ["-n", bundle.app]);
  record("launch", launched.status === 0 ? "passed" : "failed", launched.stderr || bundle.app);
  if (launched.status !== 0) return;

  let pid = null;
  for (let attempt = 0; attempt < 40; attempt += 1) {
    const found = run("pgrep", ["-f", bundle.executable]);
    if (found.status === 0 && found.stdout) {
      pid = found.stdout.split("\n")[0];
      break;
    }
    execFileSync("sleep", ["0.25"]);
  }
  record("process is running", pid ? "passed" : "failed", pid ? `pid ${pid}` : "no pid");
  if (!pid) return;

  const windows = windowCount();
  if (windows.status !== 0) {
    const permission = /-1743|not allowed assistive access/i.test(windows.stderr);
    record(
      "a window exists",
      permission ? "unavailable" : "failed",
      permission
        ? "Accessibility permission is not granted to this terminal; check by hand"
        : windows.stderr,
    );
  } else if (windows.stdout === "no-process") {
    record("a window exists", "failed", "System Events cannot see the process");
  } else if (Number.parseInt(windows.stdout, 10) > 0) {
    record("a window exists", "passed", `${windows.stdout} window(s)`);
  } else {
    record("a window exists", "failed", "no windows reported");
  }

  // Steady-state RSS after the first paint.
  execFileSync("sleep", ["3"]);
  const samples = [];
  for (let index = 0; index < 3; index += 1) {
    const rss = run("ps", ["-o", "rss=", "-p", pid]);
    if (rss.status === 0 && rss.stdout) samples.push(Number.parseInt(rss.stdout, 10));
    execFileSync("sleep", ["1"]);
  }
  record(
    "resident memory sampled",
    samples.length ? "passed" : "failed",
    samples.length ? `${samples.join(", ")} KiB rss` : "no rss samples",
  );

  const evidence = path.join(outputDirectory(), "screen.png");
  const shot = run("screencapture", ["-x", evidence]);
  record(
    "screenshot",
    shot.status === 0 ? "passed" : "unavailable",
    shot.status === 0 ? evidence : shot.stderr,
  );

  const quit = run("osascript", ["-e", 'tell application "revision" to quit']);
  record("quit", quit.status === 0 ? "passed" : "failed", quit.stderr || "asked the app to quit");
  execFileSync("sleep", ["1"]);
  const stillRunning = run("pgrep", ["-f", bundle.executable]);
  record(
    "process exited",
    stillRunning.status === 0 && stillRunning.stdout ? "failed" : "passed",
    stillRunning.stdout ? "still running after quit" : "exited",
  );
}

function outputDirectory() {
  const stamp = new Date().toISOString().replace(/[:.]/g, "-");
  const directory = path.join(root, ".pi/desktop-checks", stamp);
  mkdirSync(directory, { recursive: true });
  return directory;
}

requireMacos();

const app = resolveApp();
const bundle = checkBundle(app);
if (bundle && !bundleOnly) {
  checkGui(bundle);
} else if (bundle) {
  record("launch/window/RSS/quit", "skipped", "--bundle-only: needs a real desktop session");
}

const directory = outputDirectory();
const failed = checks.filter((check) => check.status === "failed");
const result = {
  generatedAt: new Date().toISOString(),
  mode: bundleOnly ? "bundle-only" : "gui",
  platform: `${process.platform}/${process.arch}`,
  bundle: app,
  checks,
  verdict: failed.length === 0 ? "passed" : "failed",
};
writeFileSync(path.join(directory, "result.json"), `${JSON.stringify(result, null, 2)}\n`);

const lines = [
  "# macOS desktop smoke",
  "",
  `- generated: ${result.generatedAt}`,
  `- mode: ${result.mode}`,
  `- bundle: \`${app}\``,
  `- verdict: **${result.verdict}**`,
  "",
  "| check | status | detail |",
  "| --- | --- | --- |",
  ...checks.map(
    (check) => `| ${check.name} | ${check.status} | ${String(check.detail ?? "").replace(/\|/g, "\\|")} |`,
  ),
  "",
  "GUI checks need a logged-in desktop session; the window probe needs Accessibility",
  "permission for the terminal. `unavailable` means the check did not run — do not read",
  "it as a pass.",
  "",
];
writeFileSync(path.join(directory, "notes.md"), lines.join("\n"));

console.log(`macos-smoke: evidence in ${directory}`);
if (failed.length > 0) {
  console.error(`macos-smoke: ${failed.length} check(s) failed`);
  process.exit(1);
}
