# Vibe Keeper

[English](README.md)

在一个桌面应用里管理 Codex、Claude Code、Antigravity CLI（`agy`）和 pi 的会话，并用手机浏览器接着处理。

![Vibe Keeper 桌面界面（示例数据）](.github/images/desktop.png)

- **会话**：集中查看本机的 AI 会话、对话和回复状态。
- **内置终端**：在应用内新建和切换会话；关闭桌面窗口不会结束终端里的 AI 工具。
- **手机访问**：在手机浏览器里查看对话、发送消息、回答问题与审批。默认关闭，需配对。
- **守护与定时**：失败后自动续接，或按时间发送消息。
- **工作台**：文件浏览与编辑、搜索和常用 Git 操作。

不同工具支持的操作不完全相同，以界面显示为准。

## 当前状态

开发预览版，**目前没有可下载的安装包**，需要从源码运行。

| 平台 | 状态 |
|---|---|
| macOS 13+ | 主要开发和验证平台 |
| Windows 10 22H2 / 11 x64 | 可构建，真机功能待验证 |
| Linux | 不支持 |

## 从源码运行

需要 Rust（版本见 `rust-toolchain.toml`）、Node.js 20.19+、npm 10+，以及 [Tauri 2 的系统依赖](https://v2.tauri.app/start/prerequisites/)。

```sh
npm --prefix apps/web ci
npm --prefix apps/web run build
npm run dev:client
```

首次编译较慢。开发入口会替换本目录中正在运行的旧开发实例。只看界面可运行 `npm --prefix apps/web run dev`，浏览器中使用的是示例数据。

## 开始使用

1. 安装并登录至少一种 AI 工具。缺少工具时，“新建会话”会给出安装命令。
2. 点击“新建会话”，选择项目目录、AI 工具和配置后启动。
3. 在系统终端或 IDE 里启动的会话也会出现在列表中；Claude、pi 和 `agy` 需先在“全局设置 → AI 工具”开启外部终端接入。

**用手机访问**：在“远程连接”中选择 Tailscale（推荐）、局域网、自有服务器或 Cloudflare 中继，点击“生成配对码”，再用手机浏览器打开显示的地址并输入。使用期间电脑不能休眠。

**结果未知时**：应用不会自动重发。先到终端查看消息是否已送达，再决定是否重发。

## 安全提示

配对后的手机可以向你电脑上的 AI 工具发送消息并回答审批，请只配对自己的设备。局域网和自有服务器的 HTTP 入口不加密，只应在可信网络中使用。详见[安全政策](SECURITY.md)（英文）。

## 参与贡献

见[贡献指南](CONTRIBUTING.md)和[开发指南](DEVELOPMENT.md)（英文）。Issue 和 PR 可以用中文。

## 许可证

[MIT](LICENSE)。第三方依赖保留各自许可证。

Vibe Keeper 是独立项目，与 OpenAI、Anthropic、Google 无隶属关系；相关名称和标志归各自所有者。
