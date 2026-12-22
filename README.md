# FinalShell-RS

> 用 Rust 重写的 FinalShell 风格 SSH 客户端 —— 多标签终端 / SFTP 双栏 / 服务器监控三合一，纯本地、无账号、无云同步。

**MIT License** · **Rust** · **约 9100 行** · **纯 Rust SSH 栈（不依赖 OpenSSH）**

---

## 为什么造这个轮子

FinalShell 是很好用的国产 SSH 客户端，但需要注册账号、连不上云就弹登录框，专业版还要收费。这个项目的目标很朴素：

- 保留「终端 + SFTP + 监控」三合一的核心体验
- 砍掉账号体系和云同步，所有数据只存在本机
- 单文件二进制，双击就跑，不装运行时

## 功能

### 终端

- 基于 `alacritty_terminal` 的终端仿真核心（真 VTE 解析，不是自绘命令框）
- 多标签页，`Ctrl+T` / `Ctrl+W` / `Ctrl+Tab`
- 7 套配色：FinalShell 深色、Solarized Dark、Dracula、Monokai、One Dark、Gruvbox Dark、浅色
- 字符集 `utf-8` / `gbk` 可切换（老 CentOS 场景有用）
- 滚动缓冲区大小、光标样式、闪烁、选中即复制、右键粘贴均可配置
- 中英文等宽字体，emoji / 符号 fallback

### SSH

| 能力 | 说明 |
|---|---|
| 协议栈 | `russh` 纯 Rust 实现，无外部 `ssh.exe` 依赖 |
| 认证 | 自动 / 密码 / 公钥（含 passphrase）/ ssh-agent |
| 跳板机 | 引用另一个已保存连接作为 ProxyJump |
| 代理 | SOCKS5 / HTTP CONNECT |
| 端口转发 | `-L` 本地 / `-R` 远程 / `-D` 动态 |
| 主机密钥 | TOFU 首次确认 + 本地 `known_hosts` 校验 |
| 保活 | 可配 keepalive 间隔 |
| 断线 | 自动重连 |
| 启动命令 | 连接成功后按行自动执行 |

### SFTP 文件管理

- 本地 / 远程双栏对照浏览
- 上传、下载、新建目录、重命名、删除、改权限（chmod）
- 隐藏文件开关、路径跳转、目录大小与 mtime 展示
- 传输队列带进度和实时速度，可取消

### 服务器监控

复刻 FinalShell 的监控面板：

- CPU / 内存 / 网络 ↓↑ / 磁盘 IO 曲线（`egui_plot`）
- 负载均值、CPU 核心数、进程数、TCP 连接数、运行时长
- 进程 Top 列表（PID / 用户 / CPU% / MEM% / 命令）
- 磁盘分区使用率
- 采集间隔、历史长度可配

采集走 SSH exec 通道，不需要在服务器上装任何 agent。

### AI 助手

连接服务器后，点击工具栏「重连 / 断开」右侧的 **AI** 按钮即可打开对话窗口：

- OpenAI 兼容的 `/chat/completions` 接口，SSE 流式逐字输出
- Markdown 渲染（标题、列表、代码块、行内代码、链接、粗体/斜体）
- 工具调用：`ssh_exec` 在当前 SSH 会话执行命令，`read_remote_file` / `write_remote_file` / `list_remote_dir` 通过 SFTP 读写文件
- 默认执行命令/写文件前弹窗确认（可在 AI 设置中关闭）
- 按连接保存历史会话，支持新建、切换、删除，持久化到 `ai_sessions.json`
- 「工具 → AI 设置…」配置 OpenAI 兼容接口（API 地址、API Key（本机 Vault 加密）、自定义模型、输出 tokens、工具轮数、超时、高级采样参数、系统提示词）

### 其他

- **本地终端**：`portable-pty` 拉起本机 shell（PowerShell / cmd / Git Bash / WSL）
- **代码片段**：常用命令存起来，可批量对多台机器执行
- **会话日志**：按连接开启，原始字节落盘
- **连接管理**：树形分组、名称/主机搜索、双击直连、排序
- **FinalShell 连接导入**：直接读 `conn` 目录，自动解密原密码

## 快捷键

| 快捷键 | 功能 |
|---|---|
| `Ctrl+T` | 新建连接 |
| `Ctrl+W` | 关闭当前标签 |
| `Ctrl+Tab` | 切换到下一个标签 |
| `Ctrl+Shift+A` | 打开 / 关闭当前连接的 AI 助手 |
| `F2` | 显示 / 隐藏 SFTP 面板 |
| `F3` | 显示 / 隐藏监控面板 |
| 鼠标选中 | 复制（可关） |
| 右键 | 粘贴（可关） |

## 构建

需要较新的 stable Rust 工具链（edition 2021）。无 C 依赖、无系统库要求。

```bash
git clone git@github.com:SongMin90/finalshell-rs.git
cd finalshell-rs
cargo build --release
```

产物：`target/release/finalshell-rs.exe`（Windows，LTO + strip 后约 20 MB）

```bash
cargo run --release
```

## 命令行

除了 GUI，还带了两个诊断 / 迁移用的 CLI 入口：

```bash
# 从 FinalShell 安装目录导入连接（含密码解密），合并进现有配置
finalshell-rs.exe --import-finalshell "E:/finalshell/conn"

# 端到端连通性自检：SSH 认证 → shell → exec → SFTP 往返 → 监控采集
finalshell-rs.exe --test-connection 我的服务器

# 只跑一条命令并打印原始 stdout/stderr/exit_code，排查环境问题用
finalshell-rs.exe --test-connection root@10.0.0.1:22 --exec "uname -a"
```

`--test-connection` 是给运维自检用的：它会真的登录、真的传一个临时文件再删掉、真的采集一次监控，任何一步失败都会带原因退出（非 0）。

## 配置文件

```
Windows:  %APPDATA%\finalshell-rs\
Linux:    ~/.config/finalshell-rs/
macOS:    ~/Library/Application Support/finalshell-rs/
```

| 文件 | 内容 |
|---|---|
| `connections.json` | 连接配置（密码字段为密文）、分组、隧道、代理 |
| `settings.json` | 全局设置（主题、字体、终端、监控间隔等） |
| `known_hosts.json` | 主机密钥指纹缓存 |
| `ai_sessions.json` | AI 助手历史会话（按连接保存，含工具调用记录） |
| `vault.json` / salt | 本地加密主密钥材料 |

这些文件**只存在于本机**，不会被程序上传，也已在 `.gitignore` 中排除。

## FinalShell 连接导入原理

FinalShell 的 `conn/*.json` 里密码字段是 DES 加密的，没有官方文档。这里做了完整逆向：

```
base64 解出 → 前 8 字节为 head → 其余部分 DES/ECB/PKCS5 解密
密钥 = MD5(8 个 big-endian long 拼接)
long 序列由 java.util.Random(48 位 LCG) 派生，种子 ks 由 head[5] 决定：
    ks = 3680984568597093857 / new Random(head[5]).nextInt(127)
```

实现在 `src/config/finalshell_import.rs`，用 `des` + `md5` crate 精确复刻了 `java.util.Random` 的 LCG 行为。导入后密码会立刻用本项目自己的 AES-256-GCM 重新加密，不落地明文。

## 安全说明

- **密码存储**：AES-256-GCM 加密，密钥由 PBKDF2-HMAC-SHA256 从本机 vault 派生，`enc:v1:` 前缀标记
- **主机密钥**：首次连接弹出指纹确认（TOFU），之后逐次校验，改动会明确告警
- **会话日志**：默认关闭，按连接手动开启
- **仓库卫生**：源码和测试中不含任何真实主机、账号或密码；测试用的是一组合成密文 fixture（`tools/GenFixture.java` 生成）
- **截图不入库**：界面截图可能带出真实连接名和 IP，`.gitignore` 已默认拦截所有本地截图
- **没有遥测**：不联网上报任何东西，除了你自己连的服务器

## 技术栈

| 领域 | 选型 |
|---|---|
| GUI | `eframe` / `egui` 0.38、`egui_plot` 0.39 |
| 终端仿真 | `alacritty_terminal` 0.26、`vte` 0.15 |
| SSH / SFTP | `russh` 0.66、`russh-sftp` 4.0 |
| 本地终端 | `portable-pty` 0.9 |
| 异步 | `tokio`、`crossbeam-channel` |
| 加密 | `aes-gcm`、`pbkdf2`、`sha2`、`des`、`md5` |
| 序列化 | `serde` / `serde_json` |

选型原则：能用纯 Rust 就不用 C 绑定，保证 `cargo build` 一把过。

## 项目结构

```
src/
├── main.rs                 # 入口 + CLI（--import-finalshell / --test-connection）
├── config/
│   ├── model.rs            # ConnectionProfile / Settings / TunnelSpec
│   ├── store.rs            # JSON 读写
│   ├── crypto.rs           # Vault：AES-256-GCM + PBKDF2
│   └── finalshell_import.rs# FinalShell DES 密码逆向
├── ssh/
│   ├── session.rs          # 会话线程 + 事件通道
│   ├── proxy.rs            # SOCKS5 / HTTP CONNECT
│   └── types.rs            # 认证 / 事件 / 状态
├── sftp/
│   ├── mod.rs              # 列目录、读写、路径处理
│   └── transfer.rs         # 传输队列与进度
├── term/                   # 终端渲染：colors / keymap / view
├── ai/
│   ├── client.rs           # OpenAI 兼容 SSE 流式客户端 + 工具定义
│   ├── agent.rs            # 多轮工具调用循环（SSH exec / SFTP）
│   ├── history.rs          # AI 历史会话持久化
│   └── types.rs            # 消息 / 事件 / 配置类型
├── monitor/mod.rs          # 远端指标采集与解析
├── local_pty.rs            # 本地 shell
├── session_log.rs          # 会话日志
└── ui/                     # egui 界面
    ├── app.rs              # 主 App、全局快捷键、标签调度
    ├── sidebar.rs          # 连接树
    ├── conn_editor.rs      # 连接编辑
    ├── tab.rs              # 单个标签（终端 + 分屏）
    ├── sftp_panel.rs       # SFTP 双栏
    ├── monitor_panel.rs    # 监控面板
    ├── ai_chat.rs          # AI 对话窗口
    ├── ai_markdown.rs      # Markdown 渲染
    ├── ai_settings_window.rs # AI 参数设置
    ├── snippets.rs         # 代码片段
    ├── settings_window.rs  # 设置
    ├── theme.rs / fonts.rs # 主题与字体
```

设计上把「网络 IO」「UI」「终端状态」拆成三条线：`ssh::spawn_session` 跑在独立线程，通过 channel 与 UI 交互；UI 线程只做渲染和事件分发，任何阻塞操作都不能出现在 `App::ui()` 的渲染路径里。

## 测试

```bash
# 单元测试（密码算法对照 Java 真实值、密文解密、进程输出解析）
cargo test --bin finalshell-rs

# 集成测试（内置 russh 服务端，覆盖连接全流程 / TOFU / 错误密码 / 导入）
cargo test --test ssh_integration
```

集成测试不依赖任何外部服务器，`cargo test` 即可全绿。

## 发版

推一个 `v*` 形式的 tag，GitHub Actions 会在 Windows runner 上跑完整测试、构建 `finalshell-rs.exe`，并自动附到 Releases：

```bash
git tag v1.0.0
git push origin v1.0.0
```

工作流文件：`.github/workflows/release.yml`。也可以在 Actions 页面手动触发并填写版本号。

## 已知限制

- 主要在 Windows x86_64 上开发和实测；Linux / macOS 理论上可编译，未做完整验证
- 本地终端探测针对 Windows shell 优化
- SFTP 暂不支持拖拽上传、断点续传
- 不支持 X11 转发、串口、Telnet
- 同主机多标签会各自建立独立 SSH 连接，不复用通道

## License

[MIT](LICENSE) © 2026 SongMin90
