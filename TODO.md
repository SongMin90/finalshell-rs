# FinalShell Rust 版 — 待办清单

> 更新时间：2026-12-11 18:40
> 当前 HEAD：`f87e2e9`（本地 main，**已推 origin/main**）
> 工作区：干净（TODO.md 自身未跟踪）
> 测试基线：单元 **18 passed / 0 failed**；SSH 集成 **5 passed / 0 failed**
> 可执行文件：`target/release/finalshell-rs.exe`（18:40 构建，含全部改动）
> 告警：19 个，均为改动前既有（无新增）

---

## 一、已完成且已验证（不用再动）

| # | 事项 | 验证证据 |
|---|------|---------|
| 1 | 连接列表多级分组折叠 + 展开/折叠全部按钮 | `target/gui_side5.png`、`gui_side6.png` |
| 2 | 「未分组」也作为可折叠分组 | 同上，`sidebar.rs` 已把 root.conns 纳入分组树 |
| 3 | 进程列表彩色图标 | `target/gui_proc2.png`，`ui/proc_icon.rs` 261 行 + 1 单元测试 |
| 4 | 网络监听表 8 列 | `--dump-listeners 139.196.110.8` 真机输出 |
| 5 | 每进程一行（含 httpd 各 worker）+ 无监听进程追加 `-` 行 | `target/g4_zoom.png` |
| 6 | 移除配色下拉，固定深色 | `target/gui_toolbar.png` |
| 7 | 监听表列宽紧凑化 | `target/gui_net3.png` |
| 8 | IP 归属地离线库解析 | `monitor/ipdb.rs` 352 行；3 单元测试通过 |
| 9 | 测试 fixture 脱敏 | `tests/fixtures/net_listen_centos7.txt` |
| 10 | **T1 连接明细面板** | 实测点 httpd:443 → `:::443` + 28 条连接，位置列正确显示「中国 湖南省 长沙市 中国联通」「中国 天津市 滨海新区 中国移动」「美国 佛罗里达州 迈阿密-戴德县 迈阿密」等 |
| 11 | **T2 监听表表头固定** | 表头移出 ScrollArea；实测 `listen_head` y=559..577、数据行自 y=591（clip 顶）起，表头与子标签行不再重叠 |
| 12 | **T3 SFTP 选中行可读性** | 实测点击远程列表行 → `sel=true hov=true`，蓝底上文字清晰 |
| 13 | **T4 折叠状态持久化** | 点「⊟ 折叠」→ settings.json 出现 `collapsed_groups`/`local_group_collapsed`/`sidebar_collapsed` → 杀进程重启 → `open=false collapsed_has=true rows_shown=0`，状态保留 |
| 14 | **T5 名称列太窄** | 根因是加宽逻辑挂在 `net_sub_tab` 的 `changed()` 上，而进「网络」页时该值已是 0 永不触发；改为挂在「网络」子标签 `clicked()` 上。实测切页后 `avail_w` 380→520、`w_name` 46→168 |
| 15 | **T6 listen_split 死字段** | 换成可拖拽分隔条，实测下拖 → `split=0.800`、上拖 → `split=0.252`（clamp 0.25~0.8 生效） |
| 16 | **T8 默认排序观感** | 按端口排序时有监听端口的行恒在前、`-` 行沉底；实测首行为 21/22/25/80/443… |
| 17 | **T9 提交与测试** | 单元 18 + 集成 5 全绿；release 构建 0 error、告警回到基线 19；拆 2 个 commit 已推 origin/main |

---

## 二、本轮修掉的隐藏 bug（记录以免复发）

### B1. egui `selectable_labels` 导致整行点不中（监听表 + SFTP 同一个根因）
- **现象**：监听表点数据行没反应，`sel=None`；指针明明在行矩形内。
- **根因**：egui 的 `Style::interaction.selectable_labels` 默认 **true**，`Label` 因此自带
  `click_and_drag` 感应；行内文字是画在 `new_child` 子 Ui 里的，命中测试里它们排在行矩形
  **之上**，于是 hover/click 判给文字，行矩形拿不到。
- **证据**：`row_dbg` 里 `contains=[…3576…]`（行 id 在 contains 里）但 `hovered=[730F,FF77,…]`
  （全是文字 label id）。
- **修法**：行内子 Ui 加 `child.style_mut().interaction.selectable_labels = false;`
  （`monitor_panel.rs` 表头 + 数据行、`sftp_panel.rs` 的 `selectable_row` 三处）。

### B2. `listen_scroll` 滚动偏移跨进程持久化
- **现象**：即使表头已固定，数据行仍可能整体滚出可视区。
- **根因**：egui 把 ScrollArea 状态存进 `%APPDATA%/finalshell-rs/data/app.ron`，
  实测里面 `offset:(x:0.0,y:280.0)`、`max_offset:(0,597)` —— 上一轮点歪的滚动被持久化了。
- **影响**：这才是旧版「表头看不见」的另一半原因（表头在滚动区内 + 偏移非 0）。
- **验证手段**：删掉 `app.ron` 后数据行立即回到 y=591。
- **待定**：是否需要给监听表加「记住滚动位置」白名单，或干脆每次打开网络页复位到顶部。

---

## 三、仍需老板定方向

### T7. IP 库未随程序分发（换机器就没归属地）
- `ipdb.rs:56 candidate_paths()` 顺序：`%APPDATA%/finalshell-rs/ipdata.dat` → exe 同目录 → 硬编码 `E:/finalshell/ipdata.dat`、`C:/…`、`D:/…`。
- 本机靠第 3 条命中 Java 版安装目录（28,245,846 字节），**配置目录和 exe 目录都没有这个文件**。
- 方案：① 打包时把 `ipdata.dat` 复制到 exe 同目录（+28MB）；② 生成精简版（只留中国 + 常见国家）；③ 保持现状但在设置里加「IP 库路径」手动指定 + 未加载时明确提示。**倾向 ③ + ①。**

### B2 后续. 监听表滚动位置是否要跨重启保留
- 现在行为：保留（egui 默认持久化），可能让用户下次打开时看到的是滚动后的中间位置。
- 方案：① 保持；② 每次切到「网络」页时 `vertical_scroll_offset(0.0)` 复位。

---

## 四、执行顺序建议（下一轮）

```
T7（IP 库分发，需老板定）→ B2 后续（滚动位置策略，需老板定）→ 其余按需
```

## 五、复现命令速查

```bash
export PATH="$HOME/.cargo/bin:$PATH"
cargo test --bin finalshell-rs          # 18 个单元测试
cargo test --test ssh_integration       # 5 个集成测试
cargo build --release

# 真机数据核对（不启 GUI）
./target/release/finalshell-rs.exe --dump-listeners 139.196.110.8
./target/release/finalshell-rs.exe --test-connection 139.196.110.8 --exec 'ss -ltnpH'

# GUI 探测（Python 用 /d/sofware/python/python.exe，已装 Pillow）
python tools/gui_probe.py launch target/gui_run.log
python tools/gui_probe.py rect
python tools/gui_probe.py key F3        # 开监控栏
python tools/gui_probe.py sclick <x> <y>
python tools/gui_probe.py shot target/x.png
```

> ⚠️ 截图注意：GDI（`GetDC`/`BitBlt`/`PrintWindow`）读不到 GL flip-model 交换链，抓出来是**全白**。
> 要看真实画面得用 `ctx.request_screenshot()`（GL 读像素）或临时加几何日志。

## 六、踩过的坑（别重复）

1. **`tokio::spawn` 不能在 egui UI 线程调用** → 必须传 `rt: &Handle` 用 `rt.spawn()`，否则双击连接直接 panic。
2. **外部命令必须加 `CREATE_NO_WINDOW`**，且不能每帧调用 → 之前 `wsl.exe --status` 每帧跑导致弹窗狂闪 + 鼠标失效。
3. **egui 0.38 后绘 `painter().rect_filled` 会盖住文字** → 选中行必须「先分配矩形画底色，再画文字」。
4. **egui `selectable_labels` 默认 true** → 行内 `Label` 会抢走整行的 hover/click，子 Ui 里要关掉（本轮 B1）。
5. **egui ScrollArea 状态会写进 `app.ron` 跨进程持久化** → 调试「位置不对」时先怀疑它（本轮 B2）。
6. **`splitn(N, char::is_whitespace)` 遇连续空格产生空串占名额** → 解析 `ps` 输出必须用 `split_whitespace`。
7. **Python 写源码时留意 NUL 字节污染**（之前 `tr '\0'` 写进了 .rs 文件）。
8. **exe 被运行中进程占用时 `cargo build --release` 会失败** → 先杀进程或重命名旧 exe。
9. **改 Tab 结构体字段要同时补两处构造点**（`tab.rs` 里 new / local 各一份）。
10. **本仓库源码统一 LF**（`.gitattributes` 已设 `* text=auto eol=lf`），用 Python 改写文件时务必 `newline='\n'`。
