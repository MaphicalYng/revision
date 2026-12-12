#!/usr/bin/env node
/**
 * Build the native CLI for one target and stage it in the matching npm
 * platform package.
 *
 * Only targets that are actually built become "compiled"; nothing here claims
 * a platform works until its binary is present and its header matches the
 * package's declared os/cpu.
 */

import { execFileSync } from "node:child_process";
import {
  chmodSync,
  copyFileSync,
  existsSync,
  mkdirSync,
  openSync,
  closeSync,
  readFileSync,
  readSync,
  statSync,
} from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../", import.meta.url));
const args = process.argv.slice(2);

const TARGETS = {
  "aarch64-apple-darwin": { dir: "darwin-arm64", os: "darwin", cpu: "arm64" },
  "x86_64-apple-darwin": { dir: "darwin-x64", os: "darwin", cpu: "x64" },
  "x86_64-pc-windows-msvc": { dir: "win32-x64", os: "win32", cpu: "x64" },
  "x86_64-unknown-linux-gnu": { dir: "linux-x64", os: "linux", cpu: "x64" },
};

function hostTarget() {
  const { platform, arch } = process;
  if (platform === "darwin" && arch === "arm64") return "aarch64-apple-darwin";
  if (platform === "darwin" && arch === "x64") return "x86_64-apple-darwin";
  if (platform === "win32" && arch === "x64") return "x86_64-pc-windows-msvc";
  if (platform === "linux" && arch === "x64") return "x86_64-unknown-linux-gnu";
  throw new Error(`unsupported host ${platform}/${arch}`);
}

function option(name, fallback) {
  const index = args.indexOf(name);
  return index === -1 ? fallback : args[index + 1];
}

const skipBuild = args.includes("--skip-build");
const checkOnly = args.includes("--check");
const checkAll = args.includes("--all");
const target = option("--target", checkAll ? null : hostTarget());
if (!checkAll) {
  const targetInfo = TARGETS[target];
  if (!targetInfo) {
    throw new Error(`unknown target ${target}; known: ${Object.keys(TARGETS).join(", ")}`);
  }
}

const executable = process.platform === "win32" ? ".exe" : "";

function sourceFor(name) {
  return path.join(root, "target", name, "release", `revision${executable}`);
}

function destinationFor(name) {
  return path.join(root, "npm", TARGETS[name].dir, "bin", `revision${executable}`);
}

/** Read the architecture encoded in a Mach-O, ELF or PE header. */
function binaryImage(file) {
  const fd = openSync(file, "r");
  try {
    const header = Buffer.alloc(64);
    readSync(fd, header, 0, header.length, 0);
    if (header.readUInt32LE(0) === 0xfeedfacf) {
      const cpu = header.readUInt32LE(4);
      const cpuName = cpu === 0x0100000c ? "arm64" : cpu === 0x01000007 ? "x64" : `cputype-${cpu}`;
      return { os: "darwin", cpu: cpuName, format: "Mach-O" };
    }
    if (header[0] === 0x7f && header[1] === 0x45 && header[2] === 0x4c && header[3] === 0x46) {
      const machine = header.readUInt16LE(18);
      const cpuName = machine === 62 ? "x64" : machine === 183 ? "arm64" : `e_machine-${machine}`;
      return { os: "linux", cpu: cpuName, format: "ELF" };
    }
    if (header[0] === 0x4d && header[1] === 0x5a) {
      const peOffset = header.readUInt32LE(0x3c);
      const pe = Buffer.alloc(6);
      readSync(fd, pe, 0, pe.length, peOffset);
      if (pe[0] !== 0x50 || pe[1] !== 0x45 || pe[2] !== 0x00 || pe[3] !== 0x00) {
        return { os: "win32", cpu: "unknown", format: "PE?" };
      }
      const machine = pe.readUInt16LE(4);
      const cpuName = machine === 0x8664 ? "x64" : machine === 0xaa64 ? "arm64" : `machine-${machine}`;
      return { os: "win32", cpu: cpuName, format: "PE" };
    }
    return { os: "unknown", cpu: "unknown", format: "unknown" };
  } finally {
    closeSync(fd);
  }
}

function verify(file, info) {
  const image = binaryImage(file);
  if (image.os !== info.os || image.cpu !== info.cpu) {
    throw new Error(
      `${file} is ${image.format} ${image.os}/${image.cpu}, expected ${info.os}/${info.cpu}`,
    );
  }
  return image;
}

const version = JSON.parse(readFileSync(path.join(root, "package.json"), "utf8")).version;

/** A staged platform package is only publishable with its own binary. */
function checkTarget(name) {
  const info = TARGETS[name];
  const manifestPath = path.join(root, "npm", info.dir, "package.json");
  const manifest = JSON.parse(readFileSync(manifestPath, "utf8"));
  if (manifest.version !== version) {
    throw new Error(
      `${manifestPath} is version ${manifest.version}, expected ${version}`,
    );
  }
  const destination = destinationFor(name);
  if (!existsSync(destination)) {
    throw new Error(`missing staged binary ${destination} for ${name}`);
  }
  const image = verify(destination, info);
  return `${destination} is ${image.format} ${image.os}/${image.cpu} (${name})`;
}

if (checkOnly) {
  // `--all` is the release gate: every platform package that could be
  // published must already carry a binary whose header matches its manifest.
  // Checking only the host target let an empty platform tarball ship.
  const names = checkAll ? Object.keys(TARGETS) : [target];
  const failures = [];
  for (const name of names) {
    try {
      console.log(`package-native: ${checkTarget(name)}`);
    } catch (error) {
      failures.push(error.message);
    }
  }
  if (failures.length) {
    console.error(failures.map((failure) => `package-native: ${failure}`).join("\n"));
    process.exit(1);
  }
  process.exit(0);
}

const targetInfo = TARGETS[target];
const source = sourceFor(target);
const destination = destinationFor(target);

if (!skipBuild) {
  execFileSync(
    "cargo",
    ["build", "--release", "-p", "revision-cli", "--bin", "revision", "--target", target],
    { cwd: root, stdio: "inherit" },
  );
}

if (!existsSync(source)) throw new Error(`missing built binary ${source}`);
const image = verify(source, targetInfo);
mkdirSync(path.dirname(destination), { recursive: true });
copyFileSync(source, destination);
chmodSync(destination, 0o755);

// Only the host target can be executed; cross-built binaries are verified by
// header and clearly reported as not run.
if (target === hostTarget()) {
  const printed = execFileSync(destination, ["--version"], { encoding: "utf8" }).trim();
  if (printed !== version) {
    throw new Error(`${destination} --version printed ${printed}, expected ${version}`);
  }
  console.log(`package-native: ${destination} --version -> ${printed}`);
} else {
  console.log(`package-native: ${destination} built for ${target} (not executed on this host)`);
}
console.log(`package-native: staged ${statSync(destination).size} bytes (${image.format} ${image.os}/${image.cpu})`);
