# revision

English | [简体中文](README.zh-CN.md)

A fast local git browser: branches, commit history, and **side-by-side commit diffs with aligned line numbers** — old on the left, new on the right, every row numbered on both sides, with word-level highlights on changed tokens.

The backend is a native Rust service (`revision-core` + `revision-api` + `revision-cli`); the UI is still one self-contained HTML page rendered from the TypeScript template in `src/page.ts`. The build embeds that page into the binaries, so there is no third-party runtime npm dependency and no Node HTTP server.

![revision desktop app showing a commit diff, file tree, and commit history](docs/revision-desktop.png)

Visual reference: [Linear](https://linear.app)-style dark UI, [GitHub Dark](https://github.com)-style diff colors.

```text
┌──────────────────────────────────────────────────────────────┐
│ ⎇ revision   [alpha ▾]  [main ▾]                      ⟳     │
├──────────────┬───────────────────────────────────────────────┤
│ Commits      │  refactor server, add util + assets           │
│  filter…     │  Demo Dev · Oct 1, 2026 · a1b2c3d · 5 files  │
│ ──────────── │ ┌ src/server.ts │A src/util.ts │R docs/… ┐    │
│ ● a1b2c3 v2… │ ├───────────────────────────────────────────┤ │
│ ○ 9f8e7d …   │ │  @@ -1,5 +1,6 @@                            │ │
│ ○ 3c4d5e …   │ │   1  import http…   │ 1  import http…       │ │
│ ○ 7a6b5c …   │ │   2                 │ 2  import { readFi…   │ │
│ ○ 1f2e3d …   │ │   3  const server…  │ 3  const server…      │ │
│ [Load more]  │ │   4    res.writ…    │ 4 -  res.end('hello…  │ │
│              │ │   5                 │ 5 +  res.end('hello…  │ │
│              │ │   6  });            │ 6  });                │ │
│              │ └───────────────────────────────────────────┘ │
└──────────────┴───────────────────────────────────────────────┘
```

## Install

### npm (CLI / Web)

`revision` selects a prebuilt native binary for your platform. Node.js >= 18 is required **only for the small launcher** (`bin/revision.js`); the server is the native binary itself — there is no Node HTTP backend and no JavaScript fallback.

```bash
npm install -g @maphicalyng/revision
```

Or run it straight away:

```bash
npx @maphicalyng/revision ~/code
```

The package name, the `revision` command, its arguments, defaults and the web UI are unchanged.

The binary is delivered as an `optionalDependencies` entry, which npm installs by default:

| Host | Platform package |
| --- | --- |
| macOS arm64 | `@maphicalyng/revision-darwin-arm64` |
| macOS x64 | `@maphicalyng/revision-darwin-x64` |
| Windows x64 | `@maphicalyng/revision-win32-x64` |
| Linux x64 (glibc) | `@maphicalyng/revision-linux-x64` |

What that means in practice:

- **Keep optional dependencies installed.** `npm install --omit=optional` (or `omit=optional` in your npm config) leaves the launcher without a binary; it exits 1 and prints the reinstall command `npm install -g @maphicalyng/revision --include=optional`.
- **Nothing is downloaded at install time.** There is no `postinstall` step, no network fetch, and no fallback to a JavaScript implementation. If the platform package or its binary is missing, the launcher refuses to start.
- **Supported hosts:** macOS arm64/x64, Windows x64, and Linux x64 with glibc. **musl/Alpine is not supported in this release**; the launcher detects it and says so instead of failing later with an ELF loader error.
- **Signals belong to the native process.** The launcher forwards `SIGINT`/`SIGTERM`/`SIGHUP` to it and mirrors its exit status, so stopping the launcher stops the server and frees the port.

> **Introduced in 0.6.0.** The native launcher and four platform packages replace the Node-based backend used by earlier npm releases. Use 0.6.0 or later for the native implementation described here.

### Homebrew (desktop app)

The desktop app is distributed as a Cask for macOS (Apple Silicon and Intel) and Linux (x86_64). It does not require Node.js, and the Cask declares Git as a dependency.

```bash
brew tap MaphicalYng/tap
brew install --cask MaphicalYng/tap/revision
```

> The tap is not updated automatically with the Tauri build. Depending on the tap's current state, the Cask can still install the previous (Electron) release. Check the version you actually got before relying on the desktop details below; the actual release is the source of truth.

Currently published macOS builds are not signed with an Apple Developer certificate. If macOS refuses to open the app, and you trust this release, remove the quarantine attribute from this app only:

```bash
xattr -dr com.apple.quarantine /Applications/revision.app
```

## Usage

```bash
revision [dir]            # serve repos under `dir` (default: cwd)
  -p, --port <n>          # default 4777; walks up to +20 if the port is busy
  --host <ip>             # default 127.0.0.1; use 0.0.0.0 for LAN access
  --token <secret>        # access token (default: random token, printed at startup)
  --no-auth               # disable token authentication (loopback only!)
  --no-open               # do not open the browser
  -v, --version           # print the version
  -h, --help              # print usage
```

**Token authentication is on by default.** Every start generates a random token and prints a ready-to-use URL:

```text
$ revision ~/code
revision 0.6.0
  serving : code
  listen  : http://127.0.0.1:4777/?token=GgY9rM3xQ8wK2vZpL7sN4tRf
  auth    : token required (--token to set your own, --no-auth to disable)
```

The split between the page and the API is deliberate:

- **The page is a public static shell.** `GET /` and the embedded assets are served without a token because the browser must load the document before it can send one. The shell contains no secret, and the server never injects the token into it.
- **Every `/api/` route requires the token.** A missing or wrong token answers `401` with `WWW-Authenticate: Bearer`. Comparison is constant-time. The page carries `?token=` in its URL and forwards it as an `Authorization: Bearer` header on every API call; API clients may use either form.
- **Requests must be same-origin with the listener.** A browser request whose `Origin` is not the bound address and port is answered `403` — that includes `Origin: null`, a different port, and any foreign hostname, which is what blocks DNS rebinding. Consequence: if you serve the app through a reverse proxy under another hostname or port, API calls will be refused unless the listener matches that authority.
- `--token <secret>` fixes your own token (handy for bookmarks or multiple clients). `--no-auth` turns authentication off and should be used only on loopback or on a network you already trust. If both flags appear, the **last one wins**; `--token=` with an empty value exits 2.
- Binding to a non-loopback address warns on stderr; `--no-auth` on a non-loopback address warns that the repositories are exposed. With `--host 0.0.0.0` the banner and the auto-opened browser use `http://127.0.0.1:<port>/…`, which is reachable locally; LAN clients need this machine's address plus the token.
- Access-log lines contain only the route pattern, the status and the duration — never the token, repository ids or file paths.

`dir` itself shows up when it is a git repository (so `revision ~/code/app` works), and so does every immediate subdirectory of `dir` that contains a `.git` entry. Click a commit on the left, select files in the tree beside the diff, and read the diff.

In **Working tree**, right-click an untracked file or a fully untracked directory and choose **Add to Git** to stage it. Right-click a newly added file or a directory containing only newly added files and choose **Undo Add** to unstage it while keeping the files on disk. **Commit tracked…** commits all tracked modifications and staged changes with your message; untracked files that have not been added stay out of the commit.

The desktop app is an additional way to run the same UI. The CLI/Web workflow remains available: port 4777 is still the default, and `revision` still opens your browser unless `--no-open` is passed.

### Keyboard

| Key | Action |
| --- | --- |
| `j` / `k` | next / previous commit in the list |

## Desktop

The desktop app is a Tauri v2 shell around the same Rust service and the same page. It uses the platform's WebView — WKWebView on macOS, WebView2 on Windows, WebKitGTK on Linux — so neither Chromium nor a Node runtime is bundled, and there is no Node sidecar process.

| Platform | Bundle | State on this machine |
| --- | --- | --- |
| macOS 10.15+ | DMG containing a `.app`, arm64 and x64 | arm64 built and verified; x64 not built |
| Windows x64 | NSIS installer (`currentUser`) | bundle target configured, not built or verified |
| Linux x64 | AppImage | bundle target configured, not built or verified |

**Git is not bundled.** Install it separately. The app searches `PATH` plus the standard install locations (`/usr/bin`, `/opt/homebrew/bin`, `/usr/local/bin`, and `/snap/bin` on Linux). If Git is missing or cannot run, the app shows a native error with **Retry**.

Native desktop behaviour:

- **Native menu** — File: **Open Folder…** (`⌘O`), **Open Recent** (up to 10 folders) and **Clear Recent**; View: **Refresh** (re-reads data instead of reloading the page), **Toggle Commit List**, **Filter Commits**, **Filter Changed Files**, each with its accelerator; a standard Edit menu plus the usual app menu.
- **Folder sessions** — one session per opened folder, with its own token. Switching folders starts a new session, cancels the previous session's in-flight git work, and rejects responses that belong to the old session instead of showing them against the new folder. A second launch focuses (or recreates) the running window instead of starting another instance.
- **Settings** — window size, position and maximized state live in the desktop settings file, written atomically with an unpredictable temporary name; a settings file from a newer version is left untouched and reported instead of being overwritten. Theme, commit-list collapsed state and both pane widths live in the WebView's local storage. All of them survive restarts.
- **macOS Local Network** — the app declares `NSLocalNetworkUsageDescription`, and when macOS blocks access to a private remote it offers **Open Settings**, which opens Privacy & Security → Local Network. The probe only runs for private targets on the desktop, never as an authentication check.
- **No updater** — the build produces no updater artifacts. Update by installing a newer build.

### Manual macOS DMG installation

The released DMGs are not signed with an Apple Developer ID certificate and are not notarized, so macOS may prevent the downloaded app from opening. After opening the DMG and copying `revision.app` to `/Applications`, remove its quarantine attribute:

```bash
xattr -dr com.apple.quarantine /Applications/revision.app
```

Then launch revision normally. Only run this command for an app you trust.

On first launch the app shows a welcome screen instead of opening a repository automatically. Choose a Git repository or a folder whose direct subfolders are repositories; later launches restore the last successfully opened folder. **Open Folder…** uses the native directory picker, and **Open Recent** keeps up to 10 folders and includes **Clear Recent**. Folder discovery is the same as the CLI: the selected folder itself is included when it is a git repository, as are its direct subdirectories containing a `.git` entry. Switching folders does not ask for confirmation.

### Desktop keyboard shortcuts

| Action | macOS | Windows / Linux |
| --- | --- | --- |
| Open Folder… | `⌘O` | `Ctrl+O` |
| Refresh data (not a full-page reload) | `⌘R` | `Ctrl+R` |
| Toggle Commit List | `⌘B` | `Ctrl+B` |
| Filter Commits | `⌘F` | `Ctrl+F` |
| Filter Changed Files | `⇧⌘F` | `Ctrl+Shift+F` |
| Next / previous commit | `j` / `k` | `j` / `k` |
| Close / Quit | `⌘W` / `⌘Q` | System standard |
| Undo, redo, cut, copy, paste, select all | System standard | System standard |

### Window and layout

Window size, position, and maximized state, the light/dark theme, the commit-list collapsed state, and both pane widths persist across launches. The commit-message separator starts fitted to the selected commit's message, so switching commits re-fits it. Drag the separator or focus it and use the up/down arrow keys to override the height for the current commit; double-click it to fit the message again.

| Pane | Adjustable size | Default |
| --- | --- | --- |
| Commit list | 240–420 px wide | 320 px |
| Changed-file tree | 200–380 px wide | 264 px |
| Commit message | 88 px to available height | Fits content; long message bodies scroll at 26vh |

### Building desktop bundles

```bash
npm run tauri:dev     # build the UI and run the app
npm run tauri:build   # build the published bundle set for this host
npm run tauri:check   # verify the generated desktop documents are current
node scripts/package-tauri.mjs --check   # validate config and target; no build
```

`npm run tauri:bundle` is an alias of `tauri:build`. `scripts/package-tauri.mjs` pins the published bundle set (macOS `app` + `dmg`, Windows `nsis`, Linux `appimage`), validates the host and `--target` against the matrix declared in `package.json` `optionalDependencies`, reads the bundle directory from `cargo metadata`, and **always builds with an explicit `--target`** so the desktop binary never overwrites the CLI binary at `target/release/revision`. On macOS it also picks the signing identity and verifies the sealed `.app` and the DMG contents before reporting success.

Artifacts land in the cargo workspace target directory — **not** in `release/`:

```text
target/<triple>/release/bundle/
  macos/revision.app
  dmg/revision_<version>_<arch>.dmg      # macOS
  nsis/…                                 # Windows target
  appimage/…                             # Linux target
```

Measured size: the macOS arm64 DMG of this build is **4,686,058 bytes**. That number is one host build; artifact sizes differ per target, and no Windows or Linux bundle has been built or verified on this machine.

**Signing.** Without a configured identity (`APPLE_SIGNING_IDENTITY`, or `bundle.macOS.signingIdentity`) the macOS bundle carries only the linker's ad-hoc signature (`-`). Ad-hoc seals the bundle for local verification, but it is **not** a Developer ID signature and **not** notarization. Public distribution still requires an Apple Developer ID certificate, notarization, and a CI release job; Windows distribution requires code signing. No signing credentials live in this repository.

**Legacy Electron build.** The previous Electron shell is still in the repository (`src/desktop/**`, `electron-builder.yml`) and its scripts still exist:

```bash
npm run dev:desktop   # legacy: build and launch the Electron app
npm run dist:desktop  # legacy: electron-builder packages under release/
```

These legacy sources and scripts are retained for reference, not as a verified fallback. They write to `release/` when used and are **not** the shipping desktop build; the `tauri:*` scripts above are. The root package entry now belongs to the native npm launcher, so legacy Electron entry points may require separate adjustment before use.

## Features

- **Repo discovery** — the target directory itself when it is a repo, plus one level deep, worktrees and submodules included (a `.git` file or dir), name collisions suffixed, 100-repo cap; rescan on every browser refresh
- **Branches** — local branches with the current one preselected; remote branches under an optgroup; checkout the selected local or remote branch from the header (remote branches create a same-named local branch, with tracking when the remote is configured), blocked whenever staged, unstaged, or untracked changes exist; pull any selected local branch, with start and completion toasts. The checked-out branch uses `git pull`; other branches fast-forward from their configured upstream without switching branches
- **Remote reachability** — when a pull cannot reach the remote, the failure explains itself: git's diagnostic lines (`fatal:`/`ssh:`/`remote:`) are surfaced instead of its generic "check your access rights" tail, and network git commands get a longer timeout than local ones. When the remote resolves to a private address and macOS is blocking local network access, the toast names the blocked host and offers **Open Settings**, which opens Privacy & Security → Local Network. The probe asks the route's default gateway (`route -n get default`, plus `netstat -rn` for VPN setups) instead of a hardcoded IP, and a refused connection or a timeout is never reported as a permission problem. Desktop only
- **Searchable dropdowns** — repository and branch pickers are custom dropdowns (no native `<select>`) with type-to-filter, keyboard navigation (↑↓ Enter Esc), grouped branch list (Local/Remote), and current-selection marking; branch search matches both local and remote branch names
- **File tree search** — a filter box atop the file tree narrows to matching paths (flattened full-path view) as you type
- **Commit list** — collapsible sidebar (preference remembered), paged 100 at a time with "Load more", server-side search across every local and remote branch (matches subject, author name or email, and SHA — short or full 40-char, any prefix length); results from another branch show its name in both the list and commit details, merge-commit markers, relative timestamps
- **File tree** — changed files rendered as an expandable directory tree beside the diff (not a tab strip), with per-file and per-directory `+x −y` counts and `A`/`M`/`D`/`R`/`U` status badges; the chain to the selected file auto-expands, everything else starts collapsed
- **Working tree** — a “Working tree” entry atop the commit list shows uncommitted changes (staged + unstaged combined, diffed against HEAD); rename-aware file statuses, per-file `+x −y` from numstat, untracked files rendered as all-new-line diffs with `U` badges on files and fully untracked directories, unborn-branch support; untracked files can be permanently deleted from the diff header after an in-app confirmation; Add to Git stages untracked files or directories, Undo Add unstages newly added paths without deleting them, and Commit tracked… commits tracked and staged changes while leaving other untracked files untouched
- **Commit detail** — full message body, author, exact date, copyable SHA and file paths, aggregate `files changed / +ins / −del` stats
- **Side-by-side diff** — the old file on the left, the new file on the right, each with its own line numbers; deletion/addition runs pair row-by-row so both columns stay aligned; unpaired leftovers render with an empty opposite cell
- **Syntax highlighting** — diff rows are highlighted per file extension (32 extension-mapped languages from the vendored 37-language [highlight.js](https://highlightjs.org) common bundle — no CDN, no extra dependency, still one self-contained HTML page); GitHub-light/dark token palettes that follow the theme toggle; word-level change marks overlay the highlighted line so strings and comments spanning a change keep their colors; files above 5000 diff rows skip highlighting to stay fast
- **Word-level highlights** — paired changed lines are split into common-prefix / changed-middle / common-suffix token spans so only what actually changed lights up
- **Hunk headers** — `@@ -a,b +c,d @@` separators between change blocks
- **Collapsible context** — the space above, between, and below hunks renders as slim bars (`↑ 46 lines above [+20] [all]`); `+20` reveals twenty more lines toward the diff, middle gaps grow 10 lines per edge, `all` opens the whole region; a corners button in the diff header expands the **entire file** (and collapses back). Expansion is surgical DOM insertion — no re-render, scroll position never jumps; revealed rows reuse the same syntax highlighting with the 5000-row budget shared across hunk and revealed rows
- **Binary & oversized files** — detected and shown as notices instead of hanging the page (diffs above ~1.5 MB are refused with a copy-pasteable `git diff` command); files over 1,000,000 bytes still show hunks, but collapsed-context and whole-file expansion are unavailable
- **Merge commits** — diff computed against the first parent, with a note in the header
- **Root commits** — handled via `git diff-tree --root` / `git show`
- **Hash routing** — `#r=<repo>&b=<branch>&c=<sha>` is synced as you navigate, so repository, branch, and commit navigation is shareable/bookmarkable
- **Security** — token authentication on by default (random token per start, printed as a ready URL; `--token` to fix your own, `--no-auth` to opt out), with the public static shell carrying no secret and every API route answering `401` without a valid token; constant-time comparison; browser requests must come from an `Origin` that matches the bound listener, so `null`, cross-port and foreign-host origins get `403` (DNS rebinding); repo ids come from a discovery scan, never raw paths; revisions validated as hex; file paths validated as repo-relative; 64 KiB request-body cap; all git calls use argument arrays (no shell); `GIT_OPTIONAL_LOCKS=0` keeps reads from touching the index lock; loopback binding by default; access logs hold only the route pattern, status and duration; shutdown cancels in-flight git work and answers `503` rather than hanging
- **Server status & build version** — the header shows connected/disconnected state using an authenticated 10-second health check plus browser network events; the footer shows the tool's build date, its version (`v0.6.0`), and the source Commit ID, embedded at build time so installs do not need the tool's `.git` directory

## Architecture

Four Rust crates, one page template, and a thin npm launcher. There are no third-party runtime npm dependencies; Node is only needed for the launcher and the build scripts.

```text
crates/
  revision-core/     git process execution (timeouts, output caps, cancellation), repo discovery,
                     the tolerant diff parser and row pairing, every service operation, DTOs,
                     and the macOS local-network probe
  revision-api/      one dispatch table for both transports: authentication ordering, the origin
                     guard, request validation, error mapping, the embedded static shell,
                     plus the axum HTTP adapter
  revision-cli/      `revision` (public CLI: args, banner, browser launch, shutdown) and
                     `revision-internal` (host handshake entry point used by the golden harness)
  revision-golden/   observation harness: reads a batch of calls on stdin and answers from the real
                     core/api code, so the Node golden fixtures can drive the Rust implementation
apps/desktop/
  src-tauri/         Tauri v2 shell: custom protocol, folder sessions, settings, native menu,
                     commands, host actions, window state
  ui/                generated index.html + welcome.html (from src/page.ts and src/desktop/welcome.ts)
  scripts/           packaging rules and their tests, plus the macOS smoke script
src/
  page.ts            the single-page UI (inline CSS/JS), rendered into the binaries at build time
  hljs.ts            vendored highlight.js v11.11.1 (common bundle), inlined into the page
  git.ts, diff.ts    the Node reference implementation of the same contract (kept for the golden set)
  server.ts, cli.ts  the Node reference HTTP server and CLI
  localnet.ts        local-network probe used by the reference
  desktop/           the legacy Electron shell (main, preload, menu, settings, env, welcome)
npm/
  darwin-arm64/      one package per published target; carries the staged native binary
  darwin-x64/
  win32-x64/
  linux-x64/
bin/
  revision.js        launcher: picks the platform package, validates version/binary, forwards signals
scripts/
  build-page.mjs       renders src/page.ts into crates/revision-api/assets/page.html.inc
  build-tauri-ui.mjs   renders index.html/welcome.html into apps/desktop/ui (checks byte parity)
  build-version.mjs    embeds version, build date and tool Commit ID into src/build-info.ts
  package-native.mjs   builds and stages the CLI binary per target; `--check --all` is the release gate
  package-tauri.mjs    builds/validates the desktop bundles for one target
  sync-version.mjs     keeps every manifest (npm, Cargo workspace, tauri.conf.json) in lockstep
  demo.mjs             generates sample repos under /tmp/revision-demo
  after-pack.mjs, pack-dmg-lzma.mjs   legacy Electron packaging helpers
tests/
  *.test.mjs         API, CLI, npm launcher, desktop contracts, server ports, page behaviour
  golden/            golden fixture set, scenarios, comparison and the Rust backend adapter
```

Data flow:

```text
page --GET / ------------------------> static shell (public, token-free, no secret)
page --GET /api/repos----------------> dispatch -- core.list_repos -----> fs scan ------> repo list
page --GET /api/repo/:id/branches----> dispatch -- core ----------------> git branch ---> local + remote branches
page --POST /api/repo/:id/checkout?branch-> dispatch -- core -----------> git checkout -> switch / create tracking branch (clean tree only)
page --POST /api/repo/:id/pull?branch-> dispatch -- core ---------------> git pull/fetch-> update branch (non-checked-out: fast-forward only)
page --GET /api/localnet?repo=-------> dispatch -- core probe ---------> connect probe -> local-network verdict (private targets only)
page --POST .../localnet/open-settings-> dispatch -- host action ------> opens Privacy & Security → Local Network
page --GET /api/health---------------> dispatch (authenticated liveness check)
page --GET /api/repo/:id/log?branch--> dispatch -- core ---------------> git log -------> commit rows
page --GET /api/repo/:id/commit/:sha-> dispatch -- core ---------------> git diff-tree/show -> file list + stats
page --GET /api/repo/:id/work--------> dispatch -- core ---------------> git status/diff -> working-tree files + stats
page --POST .../work/untracked?file--> dispatch -- core ---------------> git add -------> stage untracked file/directory
page --DELETE .../work/added?file----> dispatch -- core ---------------> git rm --cached-> unstage newly added file/directory
page --POST .../work/commit---------> dispatch -- core ----------------> git commit -a -> commit tracked + staged changes
page --DELETE .../work/untracked?file-> dispatch -- core --------------> git clean -----> confirmed untracked-file deletion
page --GET .../diff?file=------------> dispatch -- core ---------------> git diff + parse -> { hunks: [{ rows }] }
page --GET .../work/diff?file=-------> dispatch -- core ---------------> git diff + parse -> working-tree hunks
page --GET .../file?file=------------> dispatch -- core ---------------> cat-file/fs read -> { old, new } full texts
page --GET .../work/file?file=-------> dispatch -- core ---------------> git show/fs read -> working-tree full texts
```

Every request goes through the same order: static shell (GET, fixed asset list only) → `/api/` prefix check → origin guard (`403`) → token (`401`) → route dispatch → `revision-core` → git. The desktop transport builds the same request and calls the same dispatch, so the two cannot drift apart.

The page is not copied by hand: `scripts/build-page.mjs` renders `src/page.ts` into `crates/revision-api/assets/page.html.inc`, which the native binary embeds with `include_str!`; `scripts/build-tauri-ui.mjs` writes the same bytes to `apps/desktop/ui/index.html` and asserts the two are identical. The release gate (`prepublishOnly`) fails if either generated document is stale.

Line-number alignment is a pairing problem, not a rendering problem: within each hunk, context rows carry both numbers, buffered deletions pair row-by-row with the following additions, and leftovers stay unpaired with an empty opposite cell. The result is two columns that always line up row for row.

### Compatibility baseline

The Rust port is checked against the Node reference with a recorded golden set: **16 scenarios and 283 observations**, captured from the reference at commit `5669496`, covering discovery and root failures, the repo cap, log paging, branches and remotes, checkout and pull (including a dirty worktree), diff kinds and the parser, unicode paths, root and merge commits, an unborn HEAD, the working-tree matrix and the write operations.

The Rust implementation matches **283/283 observations with zero field differences**:

```bash
npm run test:golden:rust                                   # build the harness, compare Rust with the golden set
node tests/golden/cli.mjs --check                          # compare the Node reference with the golden set
node tests/golden/cli.mjs --backend rust --check           # same comparison, Rust backend
```

The checked-in fixtures under `tests/golden/golden/` are a read-only reference: the Rust port is expected to match them, never to edit them. Both backends drive the same fixtures through the same normaliser and observation ids, so a semantic difference stays visible instead of being smoothed over.

## Development

```bash
npm install
npm run build          # embed version/date/Commit ID, tsc -> dist/, regenerate the embedded page
npm test               # node --test suites (API, CLI, npm, desktop, golden adapter)
cargo test --workspace # Rust unit and integration tests
npm run test:golden:rust
npm run demo           # create sample repos in /tmp/revision-demo
node bin/revision.js /tmp/revision-demo
```

Native and packaging helpers:

```bash
npm run build:native   # regenerate the page, then build the release CLI (needs dist/ first)
npm run package:native # stage the host binary into npm/<platform>/bin
npm run version:check  # every manifest agrees with package.json
```

`node scripts/package-native.mjs --check --all` (part of `prepublishOnly`) requires all four platform binaries to be staged; on a normal developer machine only the host target exists, so that gate fails by design.

## License

MIT
