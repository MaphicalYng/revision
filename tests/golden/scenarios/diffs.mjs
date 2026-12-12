/**
 * Diff fixtures: exotic path encoding, rename/binary/mode-only/no-newline
 * shapes, size caps and the pure diff parser.
 *
 * The parser cases are literal strings, so they pin `parseGitDiff`,
 * `toSideBySide`, `countChanges` and `wordSpans` without touching git at all.
 */

import { chmod } from "node:fs/promises";

import { commit, git, initRepo, stage, writeFileAt } from "../lib/git.mjs";
import { apiObservation, moduleObservation } from "../lib/observe.mjs";

const EXOTIC_PATHS = [
  "plain.txt",
  "with space.txt",
  "中文-文件名.txt",
  'quote"inside.txt',
  "back\\slash.txt",
  "tab\tinside.txt",
  "line\nbreak.txt",
  "mixed dir/日本語 file.txt",
];

// ------------------------------------------------------ paths-unicode ---

async function preparePaths(ctx) {
  const root = await initRepo(ctx, "paths/fixture-root");
  for (const [index, name] of EXOTIC_PATHS.entries()) {
    await writeFileAt(ctx, root, name, `content ${index}\n`);
  }
  await stage(root, ...EXOTIC_PATHS);
  const first = await commit(root, "Add paths with awkward names", { date: ctx.nextDate() });

  await git(root, ["mv", "with space.txt", "renamed with space.txt"]);
  await writeFileAt(ctx, root, "中文-文件名.txt", "content 2 changed\n");
  await stage(root, "中文-文件名.txt");
  const second = await commit(root, "Rename and modify", { date: ctx.nextDate() });

  await writeFileAt(ctx, root, "plain.txt", "working tree change\n");
  await writeFileAt(ctx, root, "新規/未跟踪.txt", "untracked 内容\n");

  return {
    root,
    fixtures: {
      firstCommit: first,
      secondCommit: second,
      paths: EXOTIC_PATHS,
      rename: { from: "with space.txt", to: "renamed with space.txt" },
      workChanges: ["plain.txt (modified)", "新規/未跟踪.txt (untracked)"],
    },
  };
}

async function observePaths(ctx, fixture, server) {
  const base = "/api/repo/fixture-root";
  const q = (path) => `?file=${encodeURIComponent(path)}`;
  const observations = [];

  observations.push(await apiObservation(server.url, "paths:commit-1", { path: `${base}/commit/${fixture.firstCommit}` }));
  for (const path of EXOTIC_PATHS) {
    observations.push(
      await apiObservation(server.url, `paths:commit-diff:${JSON.stringify(path)}`, {
        path: `${base}/commit/${fixture.firstCommit}/diff${q(path)}`,
      }),
    );
  }

  observations.push(
    await apiObservation(server.url, "paths:commit-2", { path: `${base}/commit/${fixture.secondCommit}` }),
  );
  observations.push(
    await apiObservation(server.url, "paths:commit-diff-rename", {
      path: `${base}/commit/${fixture.secondCommit}/diff${q(fixture.rename.to)}`,
    }),
  );

  observations.push(await apiObservation(server.url, "paths:work", { path: `${base}/work` }));
  observations.push(
    await apiObservation(server.url, "paths:work-diff-modified", { path: `${base}/work/diff${q("plain.txt")}` }),
  );
  observations.push(
    await apiObservation(server.url, "paths:work-diff-untracked", {
      path: `${base}/work/diff${q("新規/未跟踪.txt")}`,
    }),
  );
  observations.push(
    await apiObservation(server.url, "paths:work-file-untracked", {
      path: `${base}/work/file${q("新規/未跟踪.txt")}`,
    }),
  );
  observations.push(
    await apiObservation(server.url, "paths:work-file-missing", { path: `${base}/work/file?file=absent.txt` }),
  );
  observations.push(
    await apiObservation(server.url, "paths:invalid-absolute", { path: `${base}/work/file?file=%2Fetc%2Fpasswd` }),
  );
  observations.push(
    await apiObservation(server.url, "paths:invalid-traversal", { path: `${base}/work/file?file=..%2Fescape.txt` }),
  );
  return observations;
}

// ---------------------------------------------------------- diff-kinds ---

const NO_NEWLINE_SEED = "first line\nlast line without newline";
const NO_NEWLINE_NEXT = "first line\nchanged last line without newline";

async function prepareKinds(ctx) {
  const root = await initRepo(ctx, "kinds/fixture-root");
  const lines = Array.from({ length: 10 }, (_, index) => `line ${index + 1}`).join("\n") + "\n";
  await writeFileAt(ctx, root, "rename-me.txt", lines);
  await writeFileAt(ctx, root, "mode.txt", "mode target\n");
  await writeFileAt(ctx, root, "binary.bin", Buffer.from([0x00, 0x01, 0x02, 0x03, 0xff, 0x00]));
  await writeFileAt(ctx, root, "nonl.txt", NO_NEWLINE_SEED);
  await writeFileAt(ctx, root, "delete-me.txt", "removed soon\n");
  await writeFileAt(ctx, root, "empty.txt", "");
  await stage(root, "rename-me.txt", "mode.txt", "binary.bin", "nonl.txt", "delete-me.txt", "empty.txt");
  const first = await commit(root, "Seed shapes", { date: ctx.nextDate() });

  await git(root, ["mv", "rename-me.txt", "renamed.txt"]);
  await chmod(`${root}/mode.txt`, 0o755);
  await writeFileAt(ctx, root, "binary.bin", Buffer.from([0x00, 0xff, 0x10, 0x00]));
  await writeFileAt(ctx, root, "nonl.txt", NO_NEWLINE_NEXT);
  await git(root, ["rm", "--quiet", "delete-me.txt"]);
  await stage(root, "mode.txt", "binary.bin", "nonl.txt");
  const second = await commit(root, "Rename, chmod, binary, no-newline", { date: ctx.nextDate() });

  // Working-tree shapes on top of the second commit.
  await writeFileAt(ctx, root, "renamed.txt", `${lines}extra line\n`);
  await chmod(`${root}/mode.txt`, 0o644);
  await writeFileAt(ctx, root, "new.bin", Buffer.from([0x00, 0x00, 0x01, 0xff]));
  await writeFileAt(ctx, root, "binary.bin", Buffer.from([0x00, 0xff, 0x10, 0x00, 0x7f]));
  await git(root, ["rm", "--quiet", "--cached", "empty.txt"]);
  await writeFileAt(ctx, root, "nonl.txt", `${NO_NEWLINE_NEXT}!`);

  return {
    root,
    fixtures: {
      firstCommit: first,
      secondCommit: second,
      layout:
        "commit 1 seeds rename/mode/binary/no-newline/delete/empty; commit 2 renames 100%, chmod +x, binary edit, no-newline edit, delete; working tree adds a modified rename target, chmod back, untracked binary and a staged no-newline edit",
    },
  };
}

async function observeKinds(ctx, fixture, server) {
  const base = "/api/repo/fixture-root";
  const q = (path) => `?file=${encodeURIComponent(path)}`;
  const observations = [];

  observations.push(await apiObservation(server.url, "kinds:commit-2", { path: `${base}/commit/${fixture.secondCommit}` }));
  // Zero-byte file: added in commit 1, removed from the index in the working tree.
  observations.push(
    await apiObservation(server.url, "kinds:commit-1-diff:empty.txt", {
      path: `${base}/commit/${fixture.firstCommit}/diff${q("empty.txt")}`,
    }),
  );
  observations.push(
    await apiObservation(server.url, "kinds:commit-1-file:empty.txt", {
      path: `${base}/commit/${fixture.firstCommit}/file${q("empty.txt")}`,
    }),
  );
  for (const path of ["renamed.txt", "mode.txt", "binary.bin", "nonl.txt", "delete-me.txt", "empty.txt"]) {
    observations.push(
      await apiObservation(server.url, `kinds:commit-diff:${path}`, {
        path: `${base}/commit/${fixture.secondCommit}/diff${q(path)}`,
      }),
    );
    observations.push(
      await apiObservation(server.url, `kinds:commit-file:${path}`, {
        path: `${base}/commit/${fixture.secondCommit}/file${q(path)}`,
      }),
    );
  }

  observations.push(await apiObservation(server.url, "kinds:work", { path: `${base}/work` }));
  for (const path of ["renamed.txt", "mode.txt", "binary.bin", "new.bin", "nonl.txt", "empty.txt"]) {
    observations.push(
      await apiObservation(server.url, `kinds:work-diff:${path}`, { path: `${base}/work/diff${q(path)}` }),
    );
  }
  observations.push(
    await apiObservation(server.url, "kinds:work-file-binary", { path: `${base}/work/file${q("binary.bin")}` }),
  );
  return observations;
}

// ---------------------------------------------------------------- caps ---

const BIG_DIFF = "x".repeat(1_600_000);
const MULTIBYTE = "你".repeat(400_000);
const CONTENT_BIG = "a".repeat(1_000_001);
const CONTENT_EXACT = "b".repeat(1_000_000);

async function prepareCaps(ctx) {
  const sizes = {
    "big-diff.txt": BIG_DIFF.length,
    "multibyte.txt": { chars: MULTIBYTE.length, bytes: Buffer.byteLength(MULTIBYTE) },
    "content-big.txt": CONTENT_BIG.length,
    "content-exact.txt": CONTENT_EXACT.length,
  };
  const oversized = async (root) => {
    await writeFileAt(ctx, root, "big-diff.txt", BIG_DIFF);
    await writeFileAt(ctx, root, "multibyte.txt", MULTIBYTE);
    await writeFileAt(ctx, root, "content-big.txt", CONTENT_BIG);
    await writeFileAt(ctx, root, "content-exact.txt", CONTENT_EXACT);
    await writeFileAt(ctx, root, "invalid.bin", Buffer.from([0x00, 0xff, 0xfe, 0x00]));
  };
  const seed = async (root) => {
    const seeds = ["big-diff.txt", "multibyte.txt", "content-big.txt", "content-exact.txt"];
    for (const name of seeds) await writeFileAt(ctx, root, name, "seed\n");
    await writeFileAt(ctx, root, "invalid.bin", Buffer.from([0x00, 0x01, 0xff, 0xfe, 0x41]));
    await stage(root, ...seeds, "invalid.bin");
    return commit(root, "Seed cap fixtures", { date: ctx.nextDate() });
  };

  // Two repos so the same payloads are observable on both sides at once: one keeps
  // the oversized content uncommitted (work caps), the other commits it (commit caps).
  const workRoot = await initRepo(ctx, "caps/work-root");
  const workSeed = await seed(workRoot);
  await oversized(workRoot);

  const commitRoot = await initRepo(ctx, "caps/commit-root");
  const commitSeed = await seed(commitRoot);
  await oversized(commitRoot);
  await stage(commitRoot, "big-diff.txt", "multibyte.txt", "content-big.txt", "content-exact.txt", "invalid.bin");
  const commitOversized = await commit(commitRoot, "Oversized versions", { date: ctx.nextDate() });

  return {
    // Server root is the parent so both repos are addressable by directory name.
    root: ctx.path("caps"),
    fixtures: {
      workRepo: "work-root",
      commitRepo: "commit-root",
      workSeed,
      commitSeed,
      commitOversized,
      caps: { diffCharCap: 1_500_000, contentCharCap: 1_000_000 },
      sizes,
      note: "commit-side diffs above DIFF_CHAR_CAP are read with maxBuffer DIFF_CHAR_CAP+1024, so the Node reference silently returns an empty diff instead of tooLarge — this known behaviour is pinned here on purpose (design §3.4).",
    },
  };
}

async function observeCaps(ctx, fixture, server) {
  const q = (path) => `?file=${encodeURIComponent(path)}`;
  const workBase = `/api/repo/${fixture.workRepo}`;
  const commitBase = `/api/repo/${fixture.commitRepo}`;
  const observations = [];

  const summary = (result) => ({
    status: result.status,
    body: result.body && {
      file: result.body.file,
      binary: result.body.binary,
      tooLarge: result.body.tooLarge,
      bytes: result.body.bytes,
      counts: result.body.counts,
      hunkCount: Array.isArray(result.body.hunks) ? result.body.hunks.length : undefined,
      textLength: typeof result.body.new === "string" ? result.body.new.length : undefined,
      oldLength: typeof result.body.old === "string" ? result.body.old.length : undefined,
      replacementChars:
        typeof result.body.new === "string" ? (result.body.new.match(/\uFFFD/g) ?? []).length : undefined,
    },
  });

  observations.push(await apiObservation(server.url, "caps:work", { path: `${workBase}/work` }));
  for (const path of ["big-diff.txt", "multibyte.txt", "content-big.txt", "content-exact.txt", "invalid.bin"]) {
    observations.push(
      await apiObservation(server.url, `caps:work-diff:${path}`, { path: `${workBase}/work/diff${q(path)}` }, summary),
    );
    observations.push(
      await apiObservation(server.url, `caps:work-file:${path}`, { path: `${workBase}/work/file${q(path)}` }, summary),
    );
  }

  for (const path of ["big-diff.txt", "multibyte.txt", "content-big.txt", "content-exact.txt"]) {
    observations.push(
      await apiObservation(
        server.url,
        `caps:commit-diff:${path}`,
        { path: `${commitBase}/commit/${fixture.commitOversized}/diff${q(path)}` },
        summary,
      ),
    );
    observations.push(
      await apiObservation(
        server.url,
        `caps:commit-file:${path}`,
        { path: `${commitBase}/commit/${fixture.commitOversized}/file${q(path)}` },
        summary,
      ),
    );
  }
  return observations;
}

// --------------------------------------------------------- diff-parser ---

const PARSER_CASES = {
  simple: [
    "diff --git a/a.txt b/a.txt",
    "index 1111111..2222222 100644",
    "--- a/a.txt",
    "+++ b/a.txt",
    "@@ -1,3 +1,3 @@",
    " line one",
    "-old line",
    "+new line",
    " line three",
  ],
  added: [
    "diff --git a/added.txt b/added.txt",
    "new file mode 100644",
    "index 0000000..3333333",
    "--- /dev/null",
    "+++ b/added.txt",
    "@@ -0,0 +1,2 @@",
    "+first",
    "+second",
  ],
  deleted: [
    "diff --git a/gone.txt b/gone.txt",
    "deleted file mode 100644",
    "index 4444444..0000000",
    "--- a/gone.txt",
    "+++ /dev/null",
    "@@ -1 +0,0 @@",
    "-only line",
  ],
  quoted: [
    'diff --git "a/tab\\tinside.txt" "b/tab\\tinside.txt"',
    "new file mode 100644",
    '--- /dev/null\t',
    '+++ "b/tab\\tinside.txt"\t',
    "@@ -0,0 +1 @@",
    "+tabbed",
  ],
  octalQuoted: [
    'diff --git "a/\\344\\270\\255.txt" "b/\\344\\270\\255.txt"',
    "new file mode 100644",
    '--- /dev/null\t',
    '+++ "b/\\344\\270\\255.txt"\t',
    "@@ -0,0 +1 @@",
    "+cjk",
  ],
  rename: [
    "diff --git a/old name.txt b/new name.txt",
    "similarity index 100%",
    "rename from old name.txt",
    "rename to new name.txt",
  ],
  renameWithEdit: [
    "diff --git a/old.txt b/new.txt",
    "similarity index 87%",
    "rename from old.txt",
    "rename to new.txt",
    "index 5555555..6666666 100644",
    "--- a/old.txt",
    "+++ b/new.txt",
    "@@ -1,2 +1,2 @@",
    " keep",
    "-before",
    "+after",
  ],
  binary: [
    "diff --git a/blob.bin b/blob.bin",
    "index 7777777..8888888 100644",
    "Binary files a/blob.bin and b/blob.bin differ",
  ],
  binaryPatch: ["diff --git a/patch.bin b/patch.bin", "GIT binary patch", "literal 4", "LcmZQzU|?Vb00RI3"],
  modeOnly: [
    "diff --git a/script.sh b/script.sh",
    "old mode 100644",
    "new mode 100755",
  ],
  noNewline: [
    "diff --git a/nonl.txt b/nonl.txt",
    "--- a/nonl.txt",
    "+++ b/nonl.txt",
    "@@ -1 +1 @@",
    "-old tail",
    "\\ No newline at end of file",
    "+new tail",
    "\\ No newline at end of file",
  ],
  singleLineHunk: [
    "diff --git a/one.txt b/one.txt",
    "--- a/one.txt",
    "+++ b/one.txt",
    "@@ -1 +1 @@",
    "-a",
    "+b",
  ],
  multiFile: [
    "diff --git a/one.txt b/one.txt",
    "--- a/one.txt",
    "+++ b/one.txt",
    "@@ -1 +1 @@",
    "-a",
    "+b",
    "diff --git a/two.txt b/two.txt",
    "new file mode 100644",
    "--- /dev/null",
    "+++ b/two.txt",
    "@@ -0,0 +1 @@",
    "+c",
  ],
  crlf: [
    "diff --git a/crlf.txt b/crlf.txt",
    "--- a/crlf.txt",
    "+++ b/crlf.txt",
    "@@ -1 +1 @@",
    "-left",
    "+right",
  ],
  combined: ["diff --cc merge.txt", "@@@ -1,1 -1,1 +1,1 @@@", "- old", " +new"],
  empty: [],
  garbage: ["this is not a patch", "", "and has no diff header"],
};

async function parserCases(backend) {
  const observations = [];
  for (const [name, lines] of Object.entries(PARSER_CASES)) {
    const raw = lines.length ? `${lines.join("\n")}\n` : "";
    observations.push(moduleObservation(`parser:${name}`, `parseGitDiff(<${name}>)`, await backend.parseGitDiff(raw)));
  }

  const simpleRaw = `${PARSER_CASES.simple.join("\n")}\n`;
  const [simpleFile] = await backend.parseGitDiff(simpleRaw);
  if (simpleFile) {
    observations.push(
      moduleObservation("parser:rows-simple", "toSideBySide(parseGitDiff(<simple>).hunks)", await backend.toSideBySide(simpleRaw)),
    );
    observations.push(
      moduleObservation("parser:counts-simple", "countChanges(<simple>.hunks)", await backend.countChanges(simpleRaw)),
    );
  }

  const pairedRaw = [
    "diff --git a/pair.txt b/pair.txt",
    "--- a/pair.txt",
    "+++ b/pair.txt",
    "@@ -1,4 +1,3 @@",
    "-old one",
    "-old two",
    "+new one",
    "+new two",
    " context",
    "+extra",
  ].join("\n");
  const [pairedFile] = await backend.parseGitDiff(`${pairedRaw}\n`);
  if (pairedFile) {
    observations.push(
      moduleObservation("parser:rows-paired", "toSideBySide(<paired>.hunks)", await backend.toSideBySide(`${pairedRaw}\n`)),
    );
    observations.push(
      moduleObservation("parser:counts-paired", "countChanges(<paired>.hunks)", await backend.countChanges(`${pairedRaw}\n`)),
    );
  }

  for (const [name, a, b] of [
    ["identical", "same text", "same text"],
    ["whitespace-only", "a  b", "a b"],
    ["inline-word", "const value = 1;", "const value = 2;"],
    ["prefix-only", "prefix rest", "prefix more"],
    ["suffix-only", "start middle", "extra middle"],
    ["cjk", "中文内容甲", "中文内容乙"],
    ["empty-vs-text", "", "text"],
  ]) {
    observations.push(
      moduleObservation(`words:${name}`, `wordSpans(${JSON.stringify(a)}, ${JSON.stringify(b)})`, await backend.wordSpans(a, b)),
    );
  }
  return observations;
}

export const diffScenarios = [
  {
    name: "paths-unicode",
    description: "spaces, CJK, quote/backslash/tab/newline paths in commit files, diffs and work status",
    server: true,
    prepare: preparePaths,
    observe: observePaths,
  },
  {
    name: "diff-kinds",
    description: "100% rename, chmod-only, binary, no-newline and deletion shapes on both commit and work diffs",
    server: true,
    prepare: prepareKinds,
    observe: observeKinds,
  },
  {
    name: "caps",
    description: "DIFF_CHAR_CAP and CONTENT_CHAR_CAP boundaries, including the known commit-diff maxBuffer gap",
    server: true,
    prepare: prepareCaps,
    observe: observeCaps,
  },
  {
    name: "diff-parser",
    description: "pure parser fixtures: quoting, renames, binary, mode-only, no-newline, side-by-side rows and word spans",
    server: false,
    prepare: null,
    observe: async (ctx, fixture, server, backend) => parserCases(backend),
  },
];
