# Tex Word Studio（rstex2word-gui）

[English](README.md) | 简体中文

**Tex Word Studio** 是一款把 LaTeX 项目转换为可编辑 Word（`.docx`）文档的桌面工作台。它源自上游基于 Python / FastAPI 的 `tex2word-gui`，在保留原有工作流的基础上做了彻底重写：

- **后端全部改用 Rust**：基于 Tauri v2 打包，运行时不再依赖 Python，也不需要单独启动后端服务。
- **前端保持轻量**：沿用原生 JavaScript 编写的单页应用（SPA），无需打包构建即可直接运行。
- **转换引擎**：底层由 Rust 编写的 [`tex2word`](https://crates.io/crates/tex2word) 系列 crate 驱动，当前版本为 **2.5.0**。

![Tex Word Studio 功能演示](./assets/tex2wordGUI.gif)

## 功能一览

- **LaTeX 转 Word 与双向回写**：通过 `tex2word::convert_source` 转换多文件 LaTeX 项目；生成的 `.docx` 内嵌转换清单（manifest），支持借助 `tex2word::roundtrip` 从 Word 还原 LaTeX，并在导出后使用 `tex2word-validate` 检查文档完整性。
- **实时预览与页面渲染**：内存工作区配合防抖机制提供增量/快速预览，支持源码位置映射；公式通过 `tex2word-math` 直接渲染为 OMML（Word 原生公式），也可调用本机 TeX 工具链渲染页面效果。
- **Word 模板与样式**：内置常用预设模板，同时支持查看和调整自定义 Word 样式（`wordtemplates.rs`、`wordstyle.js`、`template-ui.js`），样式底稿来自 `tex2word-backend`。
- **顺手的写作体验**：文档大纲、LaTeX 命令自动补全、可视化符号面板（`symbols.js`）、全文查找替换、小地图导航，以及所见即所得的表格编辑（`tablegen.js` / `tablegen-ui.js`）。
- **可视化 TikZ 编辑器**：内嵌开源项目 [DominikPeters/tikz-editor](https://github.com/DominikPeters/tikz-editor)（MIT 协议），通过 iframe 和 `postMessage` 与主界面通信。该编辑器体积较大，需本地构建后使用（见 [TikZ 编辑器资源包](#tikz-编辑器资源包)）。
- **参考文献管理**：使用 `tex2word-bib` 解析 BibTeX 并格式化参考文献，支持引文插入界面和联网检索条目（可在 `[bibliography]` 中开关）。
- **版本历史、快照与 Git**：内置版本记录、快照对比、差异合并（diff / merge）以及仓库分支管理，改稿回溯更方便。
- **AI 助手与知识图谱**：支持流式输出的智能体（Agent）工作流，修改文件前需经用户确认；提供对话/智能体模式、技能（Skills）扩展和项目知识图谱（`agent.rs`、`kg.rs`）。兼容 OpenAI、Anthropic（Claude）、DeepSeek、OpenRouter、Moonshot（Kimi），也支持 Ollama、vLLM 等本地 OpenAI 兼容接口。
- **本地账户与密钥加密**：默认开启本地账户登录（单人使用时可关闭）；LLM 的 API Key 使用 AES-GCM 加密后入库保存，主密钥来自环境变量 `TEX2WORD_SECRET_KEY` 或本地密钥文件。
- **大压缩包导入与多语言界面**：支持 ZIP 项目包导入（默认限制单个包 100 MB、最多 500 个文件），界面支持多语言切换（`ui/i18n.js`）。

## 转换引擎：tex2word 2.5.0

`Cargo.toml` 中将全部 `tex2word*` 依赖统一锁定在 **2.5.0**，并通过 `Cargo.lock` 保证构建结果可复现。各 crate 在项目中承担的角色如下：

| Crate | 在本项目中的用途 |
|---|---|
| `tex2word` | 核心转换入口 `convert_source`、转换参数与报告（`ConvertOptions` / `ConversionReport`），以及基于清单的 Word → LaTeX 回写 |
| `tex2word-frontend` | LaTeX 预处理（如去注释）和语法树解析，供大纲提取、实时预览及 AI 上下文读取使用 |
| `tex2word-ir` | 各组件共用的中间表示（IR）数据结构 |
| `tex2word-bib` | 参考文献条目的渲染与格式化 |
| `tex2word-backend` | DOCX 文档写入器、预设样式模板（`templates::load_styles_xml`）、TikZ 编译与图形栅格化 |
| `tex2word-math` | 将 LaTeX 公式渲染为 Word 原生 OMML（`omml::render_block_lines`），用于实时公式预览 |
| `tex2word-validate` | 转换完成后对 `.docx` 文件做有效性检查（`validate_docx`） |

此外，`Cargo.lock` 中还会包含 `tex2word` 2.5.0 自动带入的间接依赖：`tex2word-latex`、`tex2word-latexwalker` 和 `tex2word-ooxml`。

## 架构与目录说明

无论桌面端还是浏览器测试环境，底层调用的都是同一套后端入口：`twcore::dispatch(method, path, body)`。

- **桌面端**：前端通过唯一的异步 IPC 命令 `api` 调用后端。耗时任务放在阻塞线程池中执行，连续敲字触发预览时也不会卡住界面。
- **浏览器调试端**：`twserver` 用 Axum 提供 `/api/*` 接口，转发给同一个 `dispatch` 函数。

| 目录 / 文件 | 说明 |
|---|---|
| `ui/` | 原生 JS 单页应用（入口 `index.html`，免构建）：编辑器、预览、表格、符号、文献、模板、版本与 AI 助手界面 |
| `crates/twcore/` | 后端核心：路由分发、工作区与自动保存、文档转换（`service.rs`）、实时预览、账户与 SQLite 存储、密钥保险箱、LLM 接口与 Agent 循环、文献、Git 操作、Word 模板 |
| `crates/twserver/` | 基于 Axum 的 HTTP 测试服务，复用 `twcore` 逻辑；仅监听本机回环地址 `127.0.0.1` 并校验同源请求 |
| `src-tauri/` | Tauri v2 桌面壳层：提供 `api`、`save_data_b64`、`save_data_url` 命令，`twasset://` 本地资源协议、原生保存对话框、应用数据目录管理及退出前数据落盘 |
| `tests/js/` | 前端各功能模块的 Node 单元测试（文献、补全、查找、多语言、Markdown、大纲、同步、表格、TikZ、Word 样式等） |
| `scripts/build_tikz_editor.sh` | 拉取指定版本的 TikZ 编辑器上游源码，打上本地补丁后构建到 `ui/vendor/tikz-editor` |
| `scripts/perf_probe.sh` | 针对预览、保存和连续输入场景做 HTTP 性能压测（在种子数据库的临时副本上运行） |
| `standalone/` | macOS 独立安装包打包脚本，产出 `.app` 和 `.dmg` |
| `tools/tikz-editor-embed/` | 注入上游 TikZ 编辑器的嵌入壳层（`index.html`、`src/`、`patches/`） |

## 环境准备

- **Rust 1.82 及以上**，以及对应操作系统的 Tauri v2 系统依赖（macOS 需安装 Xcode Command Line Tools）。如需执行 `cargo tauri dev` 或打包发布版，还需安装 Tauri CLI（`cargo tauri`）。
- **Node.js 20 及以上（含 npm）**：仅用于运行前端单元测试和构建 TikZ 编辑器资源包，软件运行本身不需要 Node。
- **可选：本机 TeX 工具链**（如 `xelatex` / `pdflatex`，以及 `pdftoppm`、Ghostscript 等 PDF 转图片工具）：用于编译 TikZ 图形和渲染外部图片。应用启动时会自动补全 `PATH`，确保从访达（Finder）或 Dock 启动时也能找到 TeX 工具；未安装时图片会退化为占位提示，不影响其他功能。

## 本地开发与测试

```bash
# 运行单元测试（已验证：186 个 Rust 测试、111 个 JS 测试全部通过）
cargo test -p twcore
node --test tests/js/*.test.js

# 启动浏览器调试服务（访问 http://127.0.0.1:8399，同时提供 ui/ 和 /api/*）
cargo run -p twserver -- --db /tmp/t.db --port 8399

# 启动桌面应用开发模式
cargo tauri dev

# 打包 macOS 独立应用（.app + .dmg），输出到 standalone/dist/
./standalone/build.sh
```

`twserver` 还支持 `--static DIR` 指定前端静态目录（默认 `./ui`），并从当前目录读取 `./config.toml`。不指定 `--db` 或环境变量 `TEX2WORD_DB` 时，数据库默认建在 `./twserver.db`。

> **提示**：如果你配置了 HTTP 代理环境变量（例如为访问 crates.io 设置了 `http_proxy`），请同时加上 `NO_PROXY=127.0.0.1,localhost`。否则测试中的本地模拟 HTTP 服务会被代理拦截，导致部分测试误报失败。

## TikZ 编辑器资源包

内嵌的 TikZ 编辑器打包后约 50 MB（主要是字体轮廓文件），因此没有提交进 Git 仓库，需要自行构建：

```bash
scripts/build_tikz_editor.sh
```

脚本默认将上游 `https://github.com/DominikPeters/tikz-editor` 克隆到 `.cache/tikz-editor`，检出固定提交（当前对应 `0.6.0`），应用 `tools/tikz-editor-embed/patches/*.patch` 补丁，最后把成品输出到 `ui/vendor/tikz-editor/`。可通过以下环境变量调整路径或版本：

- `TIKZ_EDITOR_REF`：要构建的上游提交哈希或标签
- `TIKZ_EDITOR_SRC`：上游源码的本地存放目录
- `TIKZ_EDITOR_OUT`：构建产物输出目录

执行 `standalone/build.sh` 打包时会自动调用该脚本；若资源包缺失，打包会直接中止。日常开发时即使没有这个资源包，应用也能正常启动，只是打开 TikZ 工具时会提示你如何构建安装。

## 配置文件与数据目录

桌面端的数据库、配置文件和密钥文件统一保存在 Tauri 的应用数据目录下。在 macOS 上路径为：

```
~/Library/Application Support/com.yfyang.rstex2word-gui/
```

### 环境变量

| 变量名 | 作用 |
|---|---|
| `TEX2WORD_DB` | 自定义 SQLite 数据库路径（默认 `<应用数据目录>/tex2word.db`） |
| `TEX2WORD_SECRET_KEY` | Base64 编码的主密钥，用于加密保存在数据库里的 LLM API Key；未设置时使用本地权限为 `0600` 的密钥文件 |
| `TEX2WORD_RENDER` | 设为 `0` 时关闭基于本机 TeX 的页面渲染 |

### config.toml

桌面端读取 `<应用数据目录>/config.toml`，`twserver` 读取当前目录下的 `./config.toml`。所有配置项均可省略，常用配置及默认值如下：

```toml
[auth]
enabled = true            # 改为 false 可关闭登录，回到单用户模式

[default]
provider = "openai"       # 默认使用的服务商名称
model = "gpt-4o"          # 默认模型名

[import]
max_archive_mb = 100      # ZIP 导入包大小上限（MB）
max_archive_files = 500   # ZIP 内文件数量上限

[bibliography]
online = true             # 是否允许联网检索参考文献

[assistant]
instructions = ""         # 追加给 AI 助手的自定义系统提示词
max_steps = 24            # 智能体单次任务的最大工具调用轮数
```

LLM 服务商既可以在应用的「设置」界面里添加（API Key 加密存入数据库，`GET /api/config` 接口只返回脱敏后的配置，绝不回传明文），也可以通过环境变量提供密钥。内置服务商预设如下：

| 服务商 | 默认接口地址（API Base） | 对应密钥环境变量 |
|---|---|---|
| OpenAI | `https://api.openai.com/v1` | `OPENAI_API_KEY` |
| Anthropic (Claude) | `https://api.anthropic.com` | `ANTHROPIC_API_KEY` |
| DeepSeek | `https://api.deepseek.com` | `DEEPSEEK_API_KEY` |
| OpenRouter | `https://openrouter.ai/api/v1` | `OPENROUTER_API_KEY` |
| Moonshot (Kimi) | `https://api.moonshot.cn/v1` | `MOONSHOT_API_KEY` |
| Ollama（本地） | `http://localhost:11434/v1` | 无需密钥 |
| vLLM / OpenAI 兼容接口 | `http://localhost:8000/v1` | 无需密钥 |

## 独立安装包构建（macOS）

`./standalone/build.sh` 会编译出自包含的发布版应用，前端页面和 `tex2word` 引擎都已直接打包进程序，运行时无需 Python、Node 或额外的后台进程。更多说明见 [standalone/README.md](standalone/README.md)（英文）。

```bash
./standalone/build.sh                     # 构建当前 CPU 架构的 .app 和 .dmg
./standalone/build.sh --target universal  # 构建 Intel + Apple Silicon 通用包
./standalone/build.sh --skip-dmg          # 只生成 .app，不制作 DMG

# 默认使用 ad-hoc 本地签名；如需正式发布，可指定 Developer ID 签名：
CODESIGN_IDENTITY="Developer ID Application: …" ./standalone/build.sh
```

产物统一放在 `standalone/dist/` 目录（已加入 `.gitignore`）。发布版开启了 LTO 优化，首次构建可能需要几分钟。

## 开源协议

本项目采用 Apache-2.0 协议开源（见 [LICENSE](LICENSE)）。内嵌的 TikZ 编辑器是 Dominik Peters 开发的独立开源项目，遵循 MIT 协议，构建资源包时会自动附带其原始 LICENSE 文件。
