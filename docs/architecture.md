# Revision 架构

## 1. 总体结构

Revision 的生产运行链路由静态 Web UI、统一 Rust API 和 Rust Git 核心组成。浏览器与 Tauri 桌面使用不同的传输入口，但调用同一个 `revision-api::dispatch()` 和同一个 `revision-core::Core`。

```text
浏览器 UI                              Tauri WebView UI
   │                                        │
   │ HTTP /api/*                            │ revision://app/api/*
   ▼                                        ▼
revision-api HTTP adapter           Tauri 自定义协议 adapter
   │                                        │
   └──────────────┬─────────────────────────┘
                  ▼
        revision-api::dispatch()
                  │
                  ▼
        revision-core::Core
                  │
        ┌─────────┼──────────┐
        ▼         ▼          ▼
     系统 Git   文件系统    本地网络探测
```

Tauri 桌面是单个 Rust 进程，不启动 Node sidecar，也不建立 loopback HTTP 服务。npm CLI 则由原生 `revision` 二进制启动 HTTP 服务。

## 2. 代码与模块边界

| 模块 | 职责 |
| --- | --- |
| `crates/revision-core` | 仓库发现、分支与提交读取、工作区状态、Diff 解析、写操作、Git 进程管理、本地网络探测及领域模型。 |
| `crates/revision-api` | 传输无关的请求模型、鉴权与 Origin 策略、统一路由、响应映射、静态页面和 HTTP 服务。 |
| `crates/revision-cli` | 公共 `revision` 命令与内部 `revision-internal` 命令的参数处理、服务启动和浏览器打开。 |
| `apps/desktop/src-tauri` | Tauri 窗口、原生菜单、目录选择、自定义协议、桌面命令、会话生命周期、设置持久化和单实例行为。 |
| `crates/revision-golden` | 面向行为契约数据的原生适配入口，不属于桌面或 CLI 的生产调用链。 |
| `src/page.ts` / `src/hljs.ts` | 共享 HTML、CSS、JavaScript 页面模板及内置 highlight.js 资源。 |
| `apps/desktop/ui` | 由构建脚本生成的 Tauri 主页面与欢迎页面。 |

`revision-core` 不依赖 HTTP 或 UI；`revision-api` 不实现 Git 业务逻辑；Tauri 不另建一套 API 路由。

## 3. Web UI 与静态资源

页面继续使用 HTML、CSS 和原生 JavaScript。UI 通过 `fetch` 调用 `/api/*`，不直接调用 Git，也不持有文件系统或 shell 权限。

静态资源由两条构建路径生成：

```text
src/page.ts + src/hljs.ts
  ├─ scripts/build-page.mjs
  │    └─ crates/revision-api/assets/page.html.inc
  │         └─ 编译进 revision-api，供原生 HTTP 服务返回
  │
  └─ scripts/build-tauri-ui.mjs
       └─ apps/desktop/ui/index.html
       └─ apps/desktop/ui/welcome.html
            └─ 作为 Tauri frontendDist 与编译期页面资源
```

页面资源随应用或原生二进制分发，运行时不依赖 CDN、TypeScript 编译器或前端开发服务器。

## 4. Rust Core

### 4.1 内部模块

| 文件 | 职责 |
| --- | --- |
| `crates/revision-core/src/service.rs` | 对外领域操作门面 `Core`，组合仓库、Git、Diff 与校验逻辑。 |
| `crates/revision-core/src/repo.rs` | 根目录扫描、仓库注册、`RepoHandle` 和仓库成员关系约束。 |
| `crates/revision-core/src/git.rs` | 系统 Git 进程执行、流式输出、超时、输出上限与取消。 |
| `crates/revision-core/src/diff.rs` | Git patch 解析、行模型、并排视图、词级差异和变更统计。 |
| `crates/revision-core/src/model.rs` | 与 API 共用的 camelCase DTO。 |
| `crates/revision-core/src/localnet.rs` | 远程地址判断和本地网络 TCP 探测。 |
| `crates/revision-core/src/error.rs` | 领域错误、HTTP 状态映射和带操作/路径/errno 的 IO 错误。 |

### 4.2 Git 与仓库访问

Git 操作通过参数数组调用系统 `git`，不经过 shell 字符串，也不内置 libgit2。每个 Git 调用可携带取消令牌；会话结束或服务关闭时，相关子进程会被终止。

API 使用仓库 ID 和 `RepoHandle` 访问已注册仓库，不接受页面传入任意绝对路径作为 Git 操作目标。写操作还会重新校验仓库成员关系和仓库相对路径。

主要边界常量：

| 常量 | 当前值 |
| --- | --- |
| 提交历史页大小 `LOG_PAGE` | 100 |
| 原始 Diff 字符上限 `DIFF_CHAR_CAP` | 1,500,000 UTF-16 code units |
| 文件上下文内容上限 `CONTENT_CHAR_CAP` | 1,000,000 bytes |
| 仓库发现上限 `REPO_CAP` | 100 |

## 5. 统一 API

### 5.1 路由与传输分离

`revision-api::dispatch()` 接收传输无关的 `ApiRequest`、`ApiContext` 和 `ApiDeps`，返回 `ApiResponse`。HTTP adapter 与桌面协议 adapter 只负责：

1. 将各自传输转换为统一请求；
2. 设置对应的鉴权和 Origin 上下文；
3. 调用统一路由；
4. 将统一响应写回各自传输。

API 请求体上限为 64 KiB。Core 的领域错误通过同一套状态和消息映射转换为响应。

### 5.2 请求处理顺序

静态页面使用固定资源白名单。API 请求按以下顺序处理：

```text
Origin / Host 策略
  → Bearer token 鉴权
  → 方法与路径路由
  → 参数和仓库成员关系校验
  → revision-core 操作
  → 统一响应与安全响应头
```

Web 传输使用 HTTP Origin/Host 策略；桌面传输在 Rust 协议层注入活动会话 token，不信任 renderer 提供的 `Authorization` 或 `Origin`。

## 6. 原生 CLI 与 HTTP 服务

`revision-cli` 提供两个二进制入口：

- `revision`：解析公共 CLI 参数，创建 Core，启动 `revision-api` HTTP 服务，并按参数打开浏览器。
- `revision-internal`：内部服务入口，绑定后通过 stdout 输出监听握手信息。

公共 CLI 的运行链路：

```text
revision [dir] [options]
  → revision-cli::args
  → revision-cli::serve
  → revision-api::serve
  → axum HTTP listener
  → revision-api::dispatch
  → revision-core::Core
```

HTTP 服务持有仓库 Core、可选访问 token、关闭信号和 Git 取消令牌。关闭服务会停止接收请求并终止仍在运行的 Git 子进程。

## 7. Tauri 桌面

### 7.1 桌面模块

| 模块 | 职责 |
| --- | --- |
| `apps/desktop/src-tauri/src/protocol.rs` | 校验主 WebView 和应用 URL，转换请求，注入会话 token，调用统一 API。 |
| `apps/desktop/src-tauri/src/session.rs` | 活动会话、候选会话、目录切换状态机、Git 预检和取消。 |
| `apps/desktop/src-tauri/src/commands.rs` | 两个受控 Tauri command 及原生目录选择。 |
| `apps/desktop/src-tauri/src/settings.rs` | 设置路径、JSON 规范化、原子写入和串行写队列。 |
| `apps/desktop/src-tauri/src/menu.rs` | 原生菜单、最近目录和菜单命令。 |
| `apps/desktop/src-tauri/src/window.rs` | 窗口创建、位置恢复、焦点与关闭行为。 |
| `apps/desktop/src-tauri/src/bridge.rs` | 注入页面的最小桌面桥接。 |
| `apps/desktop/src-tauri/src/app_url.rs` | 各平台应用 URL 的解析与校验。 |
| `apps/desktop/src-tauri/src/host_actions.rs` | 固定的宿主动作，例如打开系统网络设置。 |

### 7.2 自定义协议

桌面页面使用 `revision://app`；Windows 上由 WebView 映射为对应的 HTTP 形式。协议层只提供固定页面和统一 API，不把任意文件系统路径映射为 URL。

协议请求先验证 WebView label 和应用 URL。renderer 提供的鉴权相关 header 不会直接透传；协议层从当前 `Session` 取得 token。URL 中的 token 查询参数会被拒绝。

### 7.3 Renderer 桥接

页面只可通过两个 command 使用原生桌面能力：

- `desktop_open_folder`
- `desktop_get_session_state`

两个 command 都验证调用者是否为应用 URL 下的 `main` WebView。目录路径由 Rust 原生目录选择器产生，renderer 不向 command 传入任意路径。

菜单和会话状态通过受控事件与页面交互。renderer 没有通用 filesystem、shell、HTTP 或自由导航接口。

### 7.4 会话状态机

桌面会话包含：

- generation；
- 当前 root；
- 每会话随机 token；
- `Arc<Core>`；
- Git 取消令牌。

目录切换由单 worker 串行处理。候选会话先完成目录检查、`git --version` 预检和 Core 初始化，再替换活动会话。只有最新 generation 可以提交；失败或被取代的候选不会替换当前可用会话。会话被替换或释放时，其取消令牌会终止关联 Git 操作。

### 7.5 设置与窗口状态

设置文件为 `settings.json`，格式版本为 1，字段包括：

- `lastRoot`
- `recentRoots`
- `onboarded`
- `window`

最近目录最多保留 10 项；清空最近目录不会清除 `lastRoot`。设置写入使用同目录临时文件和 rename，并通过串行写队列避免快照交错；Unix 文件权限为 `0600`。

设置目录：

| 平台 | 路径 |
| --- | --- |
| macOS | `~/Library/Application Support/@maphicalyng/revision/settings.json` |
| Windows | `%APPDATA%/@maphicalyng/revision/settings.json` |
| Linux | `$XDG_CONFIG_HOME/@maphicalyng/revision/settings.json`，未设置时使用 `~/.config/@maphicalyng/revision/settings.json` |

窗口位置写入带 250 ms 防抖；恢复时保存 normal bounds 与 maximized 状态。

## 8. npm 分发结构

npm 主包保留 `revision` 命令。`bin/revision.js` 只承担原生启动器职责：

```text
@maphicalyng/revision
  → bin/revision.js
  → 按 process.platform / process.arch 解析 optionalDependencies
  → 校验主包与平台包版本
  → spawn 原生 revision 二进制
```

平台包：

| 平台包 | 目标 |
| --- | --- |
| `@maphicalyng/revision-darwin-arm64` | macOS arm64 |
| `@maphicalyng/revision-darwin-x64` | macOS x64 |
| `@maphicalyng/revision-linux-x64` | Linux x64 glibc |
| `@maphicalyng/revision-win32-x64` | Windows x64 |

启动器不下载安装后二进制，也不回退到 JavaScript 后端。它继承 stdio，转发 SIGINT、SIGTERM、SIGHUP，并传递原生进程的退出状态。

## 9. 桌面分发结构

Tauri 配置的产品名和可执行文件名均为 `revision`，bundle identifier 为 `com.maphicalyng.revision`。

| 平台 | 安装包形式 |
| --- | --- |
| macOS | `.app` / DMG |
| Windows x64 | NSIS，当前用户安装 |
| Linux x64 | AppImage |

应用资源包含 `LICENSE` 和 `THIRD_PARTY_NOTICES.md`。当前配置不包含 updater，也不生成更新通道元数据。

## 10. 参考与遗留代码边界

`src/desktop/*.ts` 和 Electron 构建配置仍保留在源码树中，不属于 Tauri 桌面的运行链路。原 Node 服务源码也仍用于行为参考和构建流程；生产原生 CLI 与 Tauri 桌面均调用 Rust core/API。
