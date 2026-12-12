# revision

[English](README.md) | 简体中文

一个快速的本地 Git 浏览器：分支、提交历史，以及**带对齐行号的并排 Commit Diff**——左侧为旧文件、右侧为新文件，每一行两侧都有行号，并对变更 token 提供词级高亮。

后端是原生 Rust 服务（`revision-core` + `revision-api` + `revision-cli`）；UI 仍是由 `src/page.ts` 这个 TypeScript 模板渲染出的单一自包含 HTML 页面。构建会把该页面嵌入二进制，因此没有第三方运行时 npm 依赖，也没有 Node HTTP 服务器。

![revision 桌面应用，展示 Commit Diff、文件树和提交历史](docs/revision-desktop.png)

视觉参考：[Linear](https://linear.app) 风格的深色 UI，[GitHub Dark](https://github.com) 风格的 Diff 配色。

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

## 安装

### npm（CLI / Web）

`revision` 会为当前平台选择一个预编译的原生二进制。Node.js >= 18 **只用于极小的启动器**（`bin/revision.js`）；服务本身是原生二进制——既没有 Node HTTP 后端，也没有 JavaScript 回退实现。

```bash
npm install -g @maphicalyng/revision
```

也可以直接运行：

```bash
npx @maphicalyng/revision ~/code
```

包名、`revision` 命令、参数、默认值和 Web UI 均保持不变。

二进制通过 `optionalDependencies` 交付，npm 默认会安装：

| 宿主 | 平台包 |
| --- | --- |
| macOS arm64 | `@maphicalyng/revision-darwin-arm64` |
| macOS x64 | `@maphicalyng/revision-darwin-x64` |
| Windows x64 | `@maphicalyng/revision-win32-x64` |
| Linux x64（glibc） | `@maphicalyng/revision-linux-x64` |

需要注意的规则：

- **必须保留 optional 依赖。** `npm install --omit=optional`（或在 npm 配置里设置 `omit=optional`）会让启动器拿不到二进制；此时它以退出码 1 结束，并打印重新安装命令 `npm install -g @maphicalyng/revision --include=optional`。
- **安装时不下载任何东西。** 没有 `postinstall` 步骤、没有网络拉取，也没有回退到 JavaScript 实现。若平台包或其二进制缺失，启动器直接拒绝启动。
- **支持的宿主：** macOS arm64/x64、Windows x64、Linux x64（glibc）。**本版本不支持 musl/Alpine**；启动器会识别并明确说明，而不是稍后抛出 ELF loader 错误。
- **信号归原生进程所有。** 启动器把 `SIGINT`/`SIGTERM`/`SIGHUP` 转发给原生进程，并原样传递其退出状态；因此停掉启动器就会停掉服务并释放端口。

> **尚未发布。** 撰写本文时，原生启动器与四个平台包都还没有发布到 npm。在该版本发布前，`npm install` 仍可能解析到上一版基于 Node 的包——请以实际 release/渠道为准。本文不主张这些新二进制现在就能从 npm 安装。

### Homebrew（桌面应用）

桌面应用以 Cask 形式分发，覆盖 macOS（Apple Silicon 与 Intel）与 Linux（x86_64）。它不要求 Node.js，Cask 会声明 Git 依赖。

```bash
brew tap MaphicalYng/tap
brew install --cask MaphicalYng/tap/revision
```

> Tap 不会随 Tauri 构建自动更新。取决于 tap 当前状态，Cask 仍可能安装上一版（Electron）构建。使用下文桌面细节前，请先确认实际装到的版本；以实际 release 为准。

当前发布的 macOS 构建未使用 Apple 开发者证书签名。如果 macOS 阻止应用打开，且你信任此发布版本，可以仅移除该应用的下载隔离属性：

```bash
xattr -dr com.apple.quarantine /Applications/revision.app
```

## 用法

```bash
revision [dir]            # 提供 `dir` 下的仓库（默认为当前工作目录）
  -p, --port <n>          # 默认 4777；端口被占用时最多向后尝试 20 个端口
  --host <ip>             # 默认 127.0.0.1；局域网访问可使用 0.0.0.0
  --token <secret>        # 访问令牌（默认随机生成，并在启动时打印）
  --no-auth               # 禁用令牌认证（仅限回环地址！）
  --no-open               # 不自动打开浏览器
  -v, --version           # 输出版本号
  -h, --help              # 输出用法
```

**令牌认证默认开启。** 每次启动都会生成随机令牌，并打印可直接使用的 URL：

```text
$ revision ~/code
revision 0.6.0
  serving : code
  listen  : http://127.0.0.1:4777/?token=GgY9rM3xQ8wK2vZpL7sN4tRf
  auth    : token required (--token to set your own, --no-auth to disable)
```

页面与 API 的区分是刻意设计的：

- **页面是公开的静态壳。** `GET /` 与内嵌资源无需令牌即可获取，因为浏览器必须先加载文档才能携带令牌。静态壳中不含任何秘密，服务端也从不把令牌注入其中。
- **所有 `/api/` 路由都需要令牌。** 缺失或错误的令牌返回 `401` 并带 `WWW-Authenticate: Bearer`；令牌比较使用常量时间算法。页面 URL 携带 `?token=`，并在每次 API 请求中转发为 `Authorization: Bearer` 请求头；API 客户端可任选一种形式。
- **请求必须与监听地址同源。** 浏览器请求的 `Origin` 若不是实际绑定的地址与端口，会被直接返回 `403`——包括 `Origin: null`、不同端口以及任何外部域名，这正是阻断 DNS rebinding 的机制。由此带来的后果：如果你用反向代理在另一个主机名或端口下提供该应用，API 调用会被拒绝，除非监听地址与之一致。
- `--token <secret>` 用于指定固定令牌（便于收藏 URL 或运行多个客户端）。`--no-auth` 关闭认证，仅应在回环地址或你已经信任的网络上使用。两个参数同时出现时，**后者生效**；`--token=` 传空值会以退出码 2 结束。
- 绑定非回环地址时会在 stderr 给出警告；在非回环地址上使用 `--no-auth` 会警告仓库已暴露。使用 `--host 0.0.0.0` 时，启动横幅与自动打开的浏览器使用 `http://127.0.0.1:<port>/…`（本机可达）；局域网客户端需要用本机地址加令牌访问。
- 访问日志只包含路由模式、状态码和耗时——不会出现令牌、仓库 id 或文件路径。

当 `dir` 本身是 Git 仓库时，它会显示在列表中（因此 `revision ~/code/app` 可用）；`dir` 下每个包含 `.git` 条目的直接子目录也会显示。点击左侧的 Commit，在 Diff 旁的文件树中选择文件，即可查看 Diff。

在 **Working tree** 中，右键未跟踪文件或完全由未跟踪文件组成的目录，选择 **Add to Git** 即可加入暂存区。右键刚 Add 的文件或仅包含此类文件的目录，选择 **Undo Add** 可撤销暂存并恢复未跟踪状态，磁盘文件不受影响。通过 **Commit tracked…** 输入提交信息后，可提交所有已追踪变更和已暂存变更；尚未 Add 的未跟踪文件不会被提交。

桌面应用是运行同一 UI 的另一种方式，CLI/Web 工作流仍然可用：默认端口仍为 4777，除非传入 `--no-open`，否则 `revision` 仍会打开浏览器。

### 键盘

| 按键 | 操作 |
| --- | --- |
| `j` / `k` | 列表中的下一个 / 上一个 Commit |

## 桌面应用

桌面应用是包在同一套 Rust 服务与同一页面之外的 Tauri v2 外壳。它使用平台自带的 WebView——macOS 上是 WKWebView，Windows 上是 WebView2，Linux 上是 WebKitGTK——因此不捆绑 Chromium，也不捆绑 Node 运行时，更没有 Node sidecar 进程。

| 平台 | 安装包 | 本机状态 |
| --- | --- | --- |
| macOS 10.15+ | 含 `.app` 的 DMG，arm64 与 x64 | arm64 已构建并验证；x64 未构建 |
| Windows x64 | NSIS 安装程序（`currentUser`） | 已配置打包目标，未构建、未验证 |
| Linux x64 | AppImage | 已配置打包目标，未构建、未验证 |

**Git 未捆绑在内。** 请单独安装 Git。应用会搜索 `PATH` 及标准安装位置（`/usr/bin`、`/opt/homebrew/bin`、`/usr/local/bin`，以及 Linux 上的 `/snap/bin`）。如果 Git 缺失或无法运行，应用会显示带 **Retry** 的原生错误提示。

原生桌面行为：

- **原生菜单**——File：**Open Folder…**（`⌘O`）、**Open Recent**（最多 10 个文件夹）与 **Clear Recent**；View：**Refresh**（重新读取数据，而非重载页面）、**Toggle Commit List**、**Filter Commits**、**Filter Changed Files**，各自带快捷键；另有标准 Edit 菜单与应用菜单。
- **文件夹会话**——每个打开的文件夹对应一个会话，拥有自己的令牌。切换文件夹会启动新会话、取消上一会话在途的 Git 任务，并拒绝属于旧会话的响应，而不是把它们显示在新文件夹下。重复启动应用会聚焦（或重建）已在运行的窗口，而不是再启动一个实例。
- **设置**——窗口大小、位置与最大化状态保存在桌面设置文件中，写入是原子的且临时文件名不可预测；来自更新版本的设置文件会保持原样并给出提示，而不会被覆盖。明暗主题、Commit 列表折叠状态以及两个面板的宽度保存在 WebView 的 localStorage 中。这些偏好都会在重启后保留。
- **macOS 本地网络**——应用声明了 `NSLocalNetworkUsageDescription`；当 macOS 拦截对私有地址远端的访问时，提供 **Open Settings** 按钮打开“隐私与安全性 → 本地网络”。该探测仅在桌面端、且仅对私有地址目标运行，绝不作为鉴权手段。
- **无更新器**——构建不产出任何更新器产物。升级方式为安装新的构建。

### 手动安装 macOS DMG

发布的 DMG 未签名且未经公证，因此 macOS 可能会阻止下载后的应用直接打开。打开 DMG 并将 `revision.app` 复制到 `/Applications` 后，请移除其隔离属性：

```bash
xattr -dr com.apple.quarantine /Applications/revision.app
```

随后即可正常启动 revision。请仅对信任的应用执行此命令。

首次启动时，应用会显示欢迎页，而不是自动打开仓库。请选择一个 Git 仓库，或选择一个直接子目录为仓库的文件夹；后续启动会恢复上次成功打开的文件夹。**Open Folder…** 使用原生目录选择器，**Open Recent** 最多保留 10 个文件夹，并提供 **Clear Recent**。文件夹发现规则与 CLI 相同：如果所选文件夹本身是 Git 仓库，会将其包含在内；其包含 `.git` 条目的直接子目录也会被包含。切换文件夹时不会要求确认。

### 桌面键盘快捷键

| 操作 | macOS | Windows / Linux |
| --- | --- | --- |
| Open Folder… | `⌘O` | `Ctrl+O` |
| 刷新数据（不是重新加载整个页面） | `⌘R` | `Ctrl+R` |
| 显示 / 隐藏 Commit 列表 | `⌘B` | `Ctrl+B` |
| 筛选 Commit | `⌘F` | `Ctrl+F` |
| 筛选变更文件 | `⇧⌘F` | `Ctrl+Shift+F` |
| 下一个 / 上一个 Commit | `j` / `k` | `j` / `k` |
| 关闭 / 退出 | `⌘W` / `⌘Q` | 系统标准快捷键 |
| 撤销、重做、剪切、复制、粘贴、全选 | 系统标准快捷键 | 系统标准快捷键 |

### 窗口与布局

窗口大小、位置和最大化状态、明暗主题、Commit 列表折叠状态以及两个面板的宽度都会在重启后保留。Commit 消息分隔条的初始高度会适配所选 Commit 的消息，因此切换 Commit 时会重新适配。拖动分隔条，或聚焦后使用上下方向键，可覆盖当前 Commit 的高度；双击可重新适配消息高度。

| 面板 | 可调范围 | 默认值 |
| --- | --- | --- |
| Commit 列表 | 宽 240–420 px | 320 px |
| 变更文件树 | 宽 200–380 px | 264 px |
| Commit 消息 | 88 px 至可用高度 | 适配内容；长消息正文在 26vh 处滚动 |

### 构建桌面安装包

```bash
npm run tauri:dev     # 构建 UI 并运行应用
npm run tauri:build   # 构建当前宿主对应的发布安装包
npm run tauri:check   # 校验生成的桌面文档是否为最新
node scripts/package-tauri.mjs --check   # 校验配置与目标，不构建
```

`npm run tauri:bundle` 是 `tauri:build` 的别名。`scripts/package-tauri.mjs` 固定了发布用的安装包集合（macOS `app` + `dmg`、Windows `nsis`、Linux `appimage`），按 `package.json` 的 `optionalDependencies` 校验宿主与 `--target` 组合，从 `cargo metadata` 读取 bundle 目录，并且**始终带显式 `--target`** 构建，使桌面二进制不会覆盖 `target/release/revision` 上的 CLI 二进制。在 macOS 上它还会选择签名身份，并在报告成功前校验已封存的 `.app` 与 DMG 内容。

产物落在 cargo workspace 的 target 目录下——**不是** `release/`：

```text
target/<triple>/release/bundle/
  macos/revision.app
  dmg/revision_<version>_<arch>.dmg      # macOS
  nsis/…                                 # Windows 目标
  appimage/…                             # Linux 目标
```

实测体积：本次构建的 macOS arm64 DMG 为 **4,686,058 字节**（`.pi/reports/final-build-verification.md`）。这只是单一宿主构建的结果；各目标产物体积不同，Windows 与 Linux 安装包未在本机构建或验证。

**签名。** 未配置签名身份（`APPLE_SIGNING_IDENTITY`，或 `bundle.macOS.signingIdentity`）时，macOS 包只带链接器生成的 ad-hoc 签名（`-`）。ad-hoc 签名能封存 bundle 供本地校验，但它**不是** Developer ID 签名，也**不是**公证。公开分发仍需 Apple Developer ID 证书、公证以及 CI 发布流程；Windows 分发需要代码签名。仓库中不含任何签名凭证。

**旧 Electron 构建。** 上一版 Electron 外壳仍保留在仓库中（`src/desktop/**`、`electron-builder.yml`），其脚本也仍可用：

```bash
npm run dev:desktop   # legacy：构建并启动 Electron 应用
npm run dist:desktop  # legacy：electron-builder 在 release/ 下打包
```

它作为对照用的回退方案保留，产物写入 `release/`；它**不是**当前交付的桌面构建，交付路径是上面的 `tauri:*` 脚本。

## 功能

- **仓库发现**——目标目录本身为仓库时会被包含，同时扫描下一层目录；支持 worktree 和 submodule（`.git` 文件或目录），名称冲突时添加后缀，最多 100 个仓库；每次刷新浏览器时重新扫描
- **分支**——本地分支并预选当前分支；远程分支位于单独的 optgroup 中；可从标头 Checkout 选中的本地或远程分支（远程分支按需创建同名本地分支，并在 remote 已配置时建立 tracking），只要存在已暂存、未暂存或未跟踪变更就会阻止操作；可 Pull 任意选中的本地分支，并显示开始和完成提示。已检出分支使用 `git pull`；其他分支从配置的上游 fast-forward 更新，无需切换分支
- **远端可达性**——拉取无法连接远端时，失败信息会说明原因：暴露 git 的诊断行（`fatal:`/`ssh:`/`remote:`），而不是它那句笼统的“请确认访问权限”；网络类 git 命令的超时也长于本地命令。若远端解析到私有地址、且 macOS 正在拦截本地网络访问，toast 会点名被拦截的主机并提供 **Open Settings** 按钮，直接打开“隐私与安全性 → 本地网络”。探测走路由的默认网关（`route -n get default`，并用 `netstat -rn` 覆盖 VPN 场景），不写死 IP；连接被拒绝或超时不会被误报为权限问题。仅桌面端
- **可搜索下拉框**——仓库和分支选择器使用自定义下拉框（非原生 `<select>`），支持输入筛选、键盘导航（↑↓ Enter Esc）、分组分支列表（Local / Remote），以及标记当前选中项；分支搜索会同时匹配本地和远程分支名称
- **文件树搜索**——文件树顶部的筛选框可实时缩小到匹配路径（显示扁平化完整路径）
- **Commit 列表**——可折叠侧栏（记住偏好），每页 100 条并提供“Load more”；服务端跨全部本地和远程分支搜索（匹配标题、作者名称或邮箱和 SHA——短 SHA 或完整 40 字符 SHA，支持任意长度前缀）；来自其他分支的结果会在列表和 Commit 详情中标记分支名，并提供合并 Commit 标记、相对时间戳
- **文件树**——变更文件以可展开目录树显示在 Diff 旁（不是标签栏），提供每个文件和目录的 `+x −y` 统计及 `A`/`M`/`D`/`R`/`U` 状态标记；自动展开指向所选文件的路径，其余路径默认折叠
- **Working tree**——Commit 列表顶部的“Working tree”条目显示未提交变更（合并暂存和未暂存内容，与 HEAD 比较）；支持重命名感知的文件状态、来自 numstat 的每文件 `+x −y` 统计、将未跟踪文件渲染为全新行 Diff、文件和完全未跟踪目录上的 `U` 标记，以及无提交分支支持；可通过 Diff 标头删除未跟踪文件，删除前显示应用内确认弹窗；Add to Git 可暂存未跟踪文件或目录，Undo Add 可取消暂存新增路径而不删除文件，Commit tracked… 可提交已追踪和已暂存变更，同时保留其他未跟踪文件
- **Commit 详情**——完整消息正文、作者、精确日期、可复制的 SHA 和文件路径，以及 `files changed / +ins / −del` 汇总统计
- **并排 Diff**——旧文件在左、新文件在右，各自带行号；删除和新增行段逐行配对，使两列保持对齐，未配对的多余行在对侧显示空单元格
- **语法高亮**——根据文件扩展名高亮 Diff 行（32 种扩展名映射语言，来自内置的 37 语言 [highlight.js](https://highlightjs.org) common bundle——无 CDN、无额外依赖，仍是一个自包含 HTML 页面）；GitHub 明暗 token 配色跟随主题切换；词级变更标记叠加在高亮行上，使跨变更的字符串和注释保留颜色；超过 5000 个 Diff 行的文件会跳过高亮以保持速度
- **词级高亮**——配对的变更行会拆分为公共前缀 / 变更中段 / 公共后缀 token span，因此只有实际变更部分会高亮
- **Hunk 标头**——变更块之间显示 `@@ -a,b +c,d @@` 分隔符
- **可折叠上下文**——Hunk 上方、之间和下方的空间渲染为细条（`↑ 46 lines above [+20] [all]`）；`+20` 向 Diff 方向多显示 20 行，中间空隙每侧增加 10 行，`all` 展开整个区域；Diff 标头中的 corners 按钮可展开**整个文件**（并再次折叠）。展开通过局部 DOM 插入完成，不重新渲染，滚动位置不会跳动；展开的行复用相同的语法高亮，并与 Hunk 共享 5000 行预算
- **二进制和超大文件**——检测后显示提示，避免页面卡住（约 1.5 MB 以上的 Diff 会被拒绝，并显示可复制的 `git diff` 命令）；超过 1,000,000 字节的文件仍显示 Hunk，但无法使用折叠上下文和整文件展开
- **合并 Commit**——与第一个父提交计算 Diff，并在标头中显示说明
- **根 Commit**——通过 `git diff-tree --root` / `git show` 处理
- **Hash 路由**——导航时同步 `#r=<repo>&b=<branch>&c=<sha>`，因此仓库、分支和 Commit 导航可分享、可收藏
- **安全**——默认启用令牌认证（每次启动生成随机令牌，打印可直接使用的 URL；通过 `--token` 固定令牌，`--no-auth` 可关闭），公开静态壳不含任何秘密，所有 API 路由无有效令牌时返回 `401`；常量时间比较；浏览器请求的 `Origin` 必须与监听地址一致，因此 `null`、跨端口与外部域名一律 `403`（阻断 DNS rebinding）；仓库 ID 来自发现扫描，绝不使用原始路径；revision 必须是十六进制；文件路径必须是仓库相对路径；请求体上限 64 KiB；所有 Git 调用均使用参数数组（不使用 shell）；`GIT_OPTIONAL_LOCKS=0` 防止读取操作触碰索引锁；默认绑定 localhost；访问日志只记录路由模式、状态码与耗时；关闭时会取消在途 Git 任务并返回 `503`，而不是挂起
- **服务状态与构建版本**——标头通过需要认证的 10 秒健康检查和浏览器网络事件显示已连接 / 已断开状态；页脚显示工具构建日期、版本号（`v0.6.0`）和源码 Commit ID，这些信息在构建时嵌入，因此安装后不需要工具的 `.git` 目录

## 架构

四个 Rust crate、一个页面模板，外加一层很薄的 npm 启动器。没有第三方运行时 npm 依赖；Node 只用于启动器和构建脚本。

```text
crates/
  revision-core/     git 进程执行（超时、输出上限、取消）、仓库发现、宽容的 diff 解析与行配对、
                     每个服务操作、DTO，以及 macOS 本地网络探测
  revision-api/      两种传输共用的唯一 dispatch 表：鉴权顺序、Origin 守卫、请求校验、错误映射、
                     内嵌静态壳，以及 axum HTTP 适配器
  revision-cli/      `revision`（公开 CLI：参数、横幅、浏览器启动、关闭）与
                     `revision-internal`（宿主握手入口，供 golden 适配器使用）
  revision-golden/   观测适配器：从 stdin 读取一批调用，用真实的 core/api 代码作答，
                     使 Node golden fixture 能驱动 Rust 实现
apps/desktop/
  src-tauri/         Tauri v2 外壳：自定义协议、文件夹会话、设置、原生菜单、命令、宿主动作、窗口状态
  ui/                生成的 index.html 与 welcome.html（来自 src/page.ts 和 src/desktop/welcome.ts）
  scripts/           打包规则及其测试，以及 macOS smoke 脚本
src/
  page.ts            单页 UI（内联 CSS/JS），构建时渲染进二进制
  hljs.ts            内置 highlight.js v11.11.1（common bundle），内联到页面
  git.ts, diff.ts    同一契约的 Node 参考实现（golden 基线使用）
  server.ts, cli.ts  Node 参考 HTTP 服务器与 CLI
  localnet.ts        参考实现使用的本地网络探测
  desktop/           旧 Electron 外壳（main、preload、menu、settings、env、welcome）
npm/
  darwin-arm64/      每个发布目标一个包，内含已 stage 的原生二进制
  darwin-x64/
  win32-x64/
  linux-x64/
bin/
  revision.js        启动器：选择平台包、校验版本与二进制、转发信号
scripts/
  build-page.mjs       把 src/page.ts 渲染为 crates/revision-api/assets/page.html.inc
  build-tauri-ui.mjs   把 index.html/welcome.html 渲染到 apps/desktop/ui（校验字节一致）
  build-version.mjs    把版本号、构建日期和工具 Commit ID 写入 src/build-info.ts
  package-native.mjs   按目标构建并 stage CLI 二进制；`--check --all` 是发布门禁
  package-tauri.mjs    为单个目标构建/校验桌面安装包
  sync-version.mjs     让所有清单（npm、Cargo workspace、tauri.conf.json）版本保持同步
  demo.mjs             在 /tmp/revision-demo 下生成示例仓库
  after-pack.mjs、pack-dmg-lzma.mjs   旧 Electron 打包辅助脚本
tests/
  *.test.mjs         API、CLI、npm 启动器、桌面契约、服务器端口、页面行为
  golden/            golden fixture 集、场景、比较逻辑与 Rust 后端适配器
```

数据流：

```text
page --GET / ------------------------> 静态壳（公开、无需令牌、不含秘密）
page --GET /api/repos----------------> dispatch -- core.list_repos ----> fs 扫描 ------> 仓库列表
page --GET /api/repo/:id/branches----> dispatch -- core --------------> git branch ---> 本地 + 远程分支
page --POST /api/repo/:id/checkout?branch-> dispatch -- core --------> git checkout -> 切换分支 / 创建 tracking 分支（仅限干净工作区）
page --POST /api/repo/:id/pull?branch-> dispatch -- core -----------> git pull/fetch-> 更新分支（未检出分支仅 fast-forward）
page --GET /api/localnet?repo=-------> dispatch -- core probe -------> connect probe -> 本地网络判定（仅私有地址目标）
page --POST .../localnet/open-settings-> dispatch -- host action ----> 打开“隐私与安全性 → 本地网络”
page --GET /api/health---------------> dispatch（需要认证的存活检查）
page --GET /api/repo/:id/log?branch--> dispatch -- core -------------> git log -------> Commit 行
page --GET /api/repo/:id/commit/:sha-> dispatch -- core -------------> git diff-tree/show -> 文件列表 + 统计
page --GET /api/repo/:id/work--------> dispatch -- core -------------> git status/diff -> working-tree 文件 + 统计
page --POST .../work/untracked?file--> dispatch -- core -------------> git add -------> 暂存未跟踪文件或目录
page --DELETE .../work/added?file----> dispatch -- core -------------> git rm --cached-> 取消暂存新增文件或目录
page --POST .../work/commit---------> dispatch -- core --------------> git commit -a -> 提交已追踪和已暂存变更
page --DELETE .../work/untracked?file-> dispatch -- core ------------> git clean -----> 删除已确认的未跟踪文件
page --GET .../diff?file=------------> dispatch -- core -------------> git diff + parse -> { hunks: [{ rows }] }
page --GET .../work/diff?file=-------> dispatch -- core -------------> git diff + parse -> working-tree hunks
page --GET .../file?file=------------> dispatch -- core -------------> cat-file/fs read -> { old, new } 完整文本
page --GET .../work/file?file=-------> dispatch -- core -------------> git show/fs read -> working-tree 完整文本
```

每个请求都走同一顺序：静态壳（仅 GET、仅固定白名单）→ `/api/` 前缀判断 → Origin 守卫（`403`）→ 令牌（`401`）→ 路由分发 → `revision-core` → git。桌面传输构造同样的请求并调用同一个 dispatch，因此两种传输不会分叉。

页面不是手工复制的：`scripts/build-page.mjs` 把 `src/page.ts` 渲染到 `crates/revision-api/assets/page.html.inc`，原生二进制用 `include_str!` 内嵌；`scripts/build-tauri-ui.mjs` 把同样的字节写入 `apps/desktop/ui/index.html`，并断言两者完全一致。发布门禁（`prepublishOnly`）会在任一生成产物过期时失败。

行号对齐是配对问题，而不是渲染问题：在每个 Hunk 内，上下文行同时携带两个行号，缓冲的删除行与后续新增行逐行配对，剩余未配对行在对侧显示空单元格。结果是两列始终逐行对齐。

### 兼容基线

Rust 移植用一个已记录的 golden 集对照 Node 参考实现：**16 个场景、283 个 observation**，取自参考实现 commit `5669496`，覆盖仓库发现与根目录失败、仓库上限、日志分页、分支与远端、checkout 与 pull（含脏工作区）、diff 类型与解析器、Unicode 路径、根 Commit 与合并 Commit、未出生 HEAD、working-tree 矩阵和写操作。

Rust 实现与之一致：**283/283 observation 全部匹配，0 处字段差异**。

```bash
npm run test:golden:rust                                   # 构建适配器并比较 Rust 与 golden 集
node tests/golden/cli.mjs --check                          # 比较 Node 参考实现与 golden 集
node tests/golden/cli.mjs --backend rust --check           # 同一比较，Rust 后端
```

`tests/golden/golden/` 下的 fixture 是只读参考：Rust 移植应当匹配它们，而绝不修改它们。两个后端使用同一批 fixture、同一个归一化器和同一套 observation id，因此语义差异会暴露出来，而不会被抹平。

## 开发

```bash
npm install
npm run build          # 嵌入版本号/日期/Commit ID，tsc -> dist/，重新生成内嵌页面
npm test               # node --test 套件（API、CLI、npm、桌面、golden 适配器）
cargo test --workspace # Rust 单元与集成测试
npm run test:golden:rust
npm run demo           # 在 /tmp/revision-demo 中创建示例仓库
node bin/revision.js /tmp/revision-demo
```

原生构建与打包辅助：

```bash
npm run build:native   # 重新生成页面，然后构建 release CLI（需先有 dist/）
npm run package:native # 把宿主二进制 stage 到 npm/<platform>/bin
npm run version:check  # 所有清单与 package.json 版本一致
```

`node scripts/package-native.mjs --check --all`（属于 `prepublishOnly`）要求四个平台的二进制都已 stage；普通开发机上通常只有宿主目标，因此该门禁按设计会失败。

## 许可证

MIT
