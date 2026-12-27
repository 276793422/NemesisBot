# plugin-desktoppet —— 桌宠插件仓

方块桌宠以 **单 dll 插件** 的形态进驻主仓（2026-12-21 进程形态重构：执行体从独立 `desktop-pet.exe` 子进程换成 nemesisbot pet 形态宿主进程，桌宠 UI 与对话框进 dll，宿主 LoadLibrary 直载；2026-12-22 再拍板：唤出桌宠**只起这一个子进程**，对话框是桌宠进程内的第二个窗口，不再 spawn 对话框子进程；2026-12-25 单 dll 融合：pet_* 宿主导出静态并入插件 cdylib，`desktop_pet.dll` 退役——交付面只剩 `plugin_desktoppet.dll` 一个文件；**2026-12-27 B3 统一通道反连**：本机 TCP 行协议整体退役，壳对桌宠的一切查询/指令与桌宠对话流量都走 gateway 的统一通道反连枢纽——pet 作为 consumer 经 WS 反连 gateway `/ws`，gateway hub 做消费方注册表）：

```
gateway 进程                                              pet 形态宿主进程
┌─────────────────────────────────┐              ┌───────────────────────────────┐
│ plugin_desktoppet.dll（单 dll）  │   WS 反连    │ nemesisbot.exe (pet 形态)      │
│  np_* C-ABI v3（gateway 装载）    │◀────────────│  纯桌宠宿主（零 gateway 面）    │
│  生命周期监督 + 工具面（宿主桥）    │  统一通道    │  └ LoadLibrary 同一 dll 走      │
│  pet_hub（消费方注册表 + hub）    │  gateway /ws │     pet_*（winit+wgpu+引擎）    │
└─────────────────────────────────┘              └───────────────────────────────┘
```

- **gateway 只映射不执行桌宠代码**：pet 执行体经依赖链静态并入插件 cdylib，但 UI 初始化代码在 gateway 进程内不跑——渲染循环与崩溃域仍在 pet 宿主进程（2026-12-25 拍板：接受 gateway 地址空间多映射渲染栈静态代码，换取交付面单 dll）。
- 壳与桌宠只在**运行期**经 gateway 的统一通道反连耦合：pet 作为 consumer 直连 `gateway /ws`（首帧 auth role=desktoppet，Dashboard 同款鉴权），壳侧查询/指令经宿主桥（host_bridge v5 `request_consumer` 槽）→ `pet_hub` 消费方注册表 → WS 下行。wire 形态真相源：`pet/INTEGRATION.md`。
- 本目录是**独立 workspace**，不进主 workspace（同 `plugins/` 其余条目的隔离纪律）。

## 目录结构

```
plugin-desktoppet/
├── Cargo.toml / Cargo.lock        独立 workspace（members: shell, pet, proto）
├── shell/                         插件壳（cdylib → plugin_desktoppet.dll）
│   ├── Cargo.toml
│   ├── src/
│   │   ├── lib.rs                 np_* 导出（生命周期/工具/急停/状态/UI 面）
│   │   ├── native_plugin.rs       契约副本（与 crates/nemesis-plugin/src/ 同名文件逐字节一致）
│   │   ├── host_services.rs       HostServices vtable 副本
│   │   ├── drift_tests.rs         两份副本的漂移锁
│   │   ├── runtime.rs             监督线程（探测→接管→拉起→保活→租约停机）
│   │   ├── policy.rs              阶段状态机 + 时序参数 + 唤出裁决（纯函数）
│   │   ├── protocol.rs            wire 类型与信封形态（壳侧收发全走宿主桥，B3 起无自有连接）
│   │   ├── host_bridge.rs         宿主桥（request_consumer 槽 → gateway pet_hub）
│   │   ├── executor.rs            执行体定位 + precheck 缓存 + 拉起
│   │   ├── tools.rs               五工具实现（query/act/launch/quit/auto_start）
│   │   ├── ui.rs                  声明式面板（MANIFEST_JSON + 内嵌资源三件）
│   │   ├── platform.rs            平台路径/登录会话探针
│   │   ├── logging.rs             宿主日志槽转发
│   │   └── testutil.rs            假桌宠/临时目录/原始 server（测试）
│   ├── tests/
│   │   ├── export_surface.rs      经 libloading 真装 DLL 的导出面套件
│   │   └── live_executor.rs       NEMESIS_DESKTOPPET_LIVE=1 才跑的窄活体链
│   │                              （B3 形态：无反连枢纽时诚实失败全链；完整
│   │                              快乐链由真 gateway 的活体八景驱动脚本承接）
├── proto/                         wire 类型薄 crate（shell/pet 共享，单一真相源）
├── personas/                      桌宠示例人设（desktoppet/ 四件套：IDENTITY/SOUL/USER/AGENT）
└── pet/                           桌宠本体（rlib + cdylib 双 target；B3 起 `[[bin]]` desktop-pet.exe 退役）
    ├── Cargo.toml / build.rs
    ├── src/                       lib / server / app / chat / chatwin（对话窗：桌宠事件循环上的
    │                              第二个窗口，egui-winit + egui-wgpu）/ engine / anim / model / skins /
    │                              ws_link（统一通道反连 WS consumer）/ mcp / managed / …
    ├── examples/  tools/          开发辅助脚本（预览、探针、一致性测试）
    ├── INTEGRATION.md  README.md  SKILL.md
    └── package_pet.bat  package_mcp.bat
```

## 构建与测试

一律在本目录跑（**Windows-only**：`pet` 依赖 wgpu + winapi，其他平台编不过）：

```bash
cd plugins/plugin-desktoppet
cargo build --release       # rlib + cdylib 产物（[[bin]] 已随 B3 退役）
cargo test --workspace      # 385 passed（pet 185 + proto 11 + shell 180 + 导出面 8 + 活体链 1；活体链需
                            # NEMESIS_DESKTOPPET_LIVE=1 且主仓 nemesisbot.exe 已构建，否则按跳过计 passed）
cargo fmt --all --check
cargo clippy --workspace --tests
```

主仓门禁（`cargo fmt/clippy/test --workspace`）跑在主 workspace，**不覆盖本目录**，本目录自测自跑；唯一覆盖到本目录的是内联测试门禁 `bash scripts/check-inline-tests.sh`（在主仓根跑）。

## 产物与部署

| 产物 | 去向 |
|------|------|
| `target/release/plugin_desktoppet.dll` | `<nemesisbot.exe 同目录>/plugins/plugin_desktoppet.dll`（单 dll：gateway 装载 np_* 面 + pet 形态宿主进程 LoadLibrary 直载 pet_* 面；缺席 = 桌宠插件诚实关闭） |

`desktop-pet.exe` **已退役**（B3：`[[bin]]` target 摘除，独立运行形态随行协议 TCP 服务一并退役）。`desktop_pet.dll` **已撤除**（2026-12-25 单 dll 融合退役；2026-12-27 cdylib target 一并撤除——外部直驱面全收，crate 收敛纯 rlib，见下）。

部署文件放 `plugins/` **顶层平面**，不建子目录：

- 装载器只认 `plugins/` 顶层、词干为 `plugin_<名>` 的 dll/so/dylib——单 dll 词干 `plugin_desktoppet` 正好命中；
- 发布签名对 `plugins/` 顶层文件全签，不需要单独接线；
- 自更新整包替换只收 `plugins/` 平面文件，嵌套子目录拒收。

装载的两个硬前提：

1. **开关**（`<workspace>/config/config.plugin.native.json`，嵌套形态，扁平形态会被当成空）：

   ```json
   { "plugins": { "plugin_desktoppet": { "enabled": true } } }
   ```

2. **签名**：键缺席时只有「编译期根锚在场且验签 Valid」的发行签名版才装载；本地未签构建要显式写 `enabled: true`，且只在验签休眠态（本机构建、无编译期根锚）下放行。开关无热生效，改完重启 gateway（Dashboard 插件页开关 `plugins.native_set_enabled` 同理）。

主仓的构建脚本与 CI **已接线**本插件：`scripts/build-windows.bat` 自动构建插件并拷贝单 dll 产物到 `bin\bin_windows\plugins\`（构建失败 non-fatal WARN，插件缺席=诚实降级）；CI 跑插件套件（`ci.yml` 独立 workspace 段）；发行包收单产物（`daily-release.yml`）。

## 当前状态

**全量交付（2026-12-20）。** 监督生命周期（探测→接管→拉起→保活→租约停机）、四工具（`desktoppet.query/act/launch/quit`）、声明式面板（四分区：状态/外观/行为/动作）与急停冻结全部落地；验收十二项见 docs 归档报告 `2026-12-20_桌宠插件壳与子进程执行体集成计划`（REPORT）。唯一挂账：发行签名端到端依赖 nemesis-verify 接入主程序（当前未接入，验签休眠态本地构建不受影响）。

**B3 退役清理（2026-12-27）。** 壳侧旧形态（本机 TCP 行协议、端口文件握手、SupervisorConn、quit 事件监听、keepalive）整体退役：探测/查询/指令全走宿主桥 → 统一通道反连（pet 经 WS 反连 gateway，`pet_hub` 消费方注册表）。`desktop-pet.exe`（`[[bin]]`）与行协议专属验证脚本退役，pet 形态不再注入 `NEMESISBOT_HOME`（不读 config、不建 workspace、不监听端口），MCP server 改为 pet 宿主进程内常驻。反连枢纽（hub）缺席时 launch 诚实失败：10s 握手超时 → fail「拉起执行体后 10 秒内桌宠没有上线」→ backoff/gave_up。

## 桌宠独立形态（2026-12-27 全部撤除）

`pet/` 下桌宠本体的独立运行形态已全部退役（独立 exe 随 B3、独立 dll 与 MCP 随 2026-12-27 外部直驱面全收批）：

| 形态 | 入口 | 说明 |
|------|------|------|
| DLL | `desktop_pet.dll` | **2026-12-27 已撤除**——独立 cdylib 产物停止生成（MCP 停用同批拍板：外部直驱面全收）；`pet_*` 六导出经 rlib 仍从 `plugin_desktoppet.dll` 出面（ABI 面未变），三方直驱不再受支持 |
| MCP Server | pet 宿主进程内常驻 | **2026-12-27 已停用**（用户拍板：无鉴权裸 HTTP 面不保留）——`run_host` 不再拉起 `mcp::spawn`，代码注释保留可恢复；`desktop-pet.mcp.port` 不再写盘。下文参数说明仅恢复后有效 |

桌宠唯一受支持的运行方式 = NemesisBot 部署形态（gateway 唤出）。文档在 `pet/README.md`、`pet/INTEGRATION.md`、`pet/SKILL.md`，内容按独立项目原样保留并随批次更新（涉及已撤通道的章节为历史存档）。pet crate 的构建在 `plugin-desktoppet/` 下带 `-p desktop-pet`，或进 `pet/` 目录跑。

## 相对原独立项目的改动

入库提交（2026-12-20）相对原独立项目的改动全部是机械改动，不改行为：

| 改动 | 原因 |
|------|------|
| 源码收进 `pet/`；workspace 根上提到 `plugin-desktoppet/`，`[profile.release]` 与 `Cargo.lock` 随之上提 | 与壳同仓；profile 只认 workspace 根，成员里的 `[profile.*]` 会被忽略 |
| `package_pet.bat` / `package_mcp.bat` 内的 `target\release\…` 改为 `..\target\release\…` | 产物位置随 workspace 根变化 |
| 4 个内联测试模块迁出成独立文件（`src/anim/tests.rs`、`src/engine/tests.rs`、`src/model/tests.rs`、`src/skins/tests.rs`） | 仓库门禁 `scripts/check-inline-tests.sh` 扫 `plugins/`，生产文件内不许放 `#[cfg(test)] mod X { … }` |
| 全部 `*.rs` 换行符 CRLF → LF | 主仓 `.gitattributes` 强制 `*.rs text eol=lf` |

内联测试迁出的三点说明：

- 测试代码**逐字节保留**，只换了文件位置（四个文件与原内联段逐一比对一致；其余 `.rs` 与原项目逐字节相同）。
- 每个迁出文件顶部多了一行文件级 `use super::*;`。内层测试模块原本写的 `use super::*` 指的是「所在文件的模块」，迁出后中间多了一层文件模块，所以文件级先把父模块的名字引进来，内层才拿得到。
- 测试数量与迁移前一致（68，指入库提交当时；此后随各批次增长，现数见上方「构建与测试」）。

入库之后的改动**不再是机械改动**，`pet` 与原独立项目已有实质差异（逻辑不同，不能拿原项目当参照）：

| 批次 | 差异 | 记录 |
|------|------|------|
| 2026-12-20 对话通道 | 新增 `chat.rs`（对话平面拦截/历史）与 `server.rs` 的通道握手、`chat_show`/`chat_status` 行 | docs `2026-12-20_桌宠对话通道计划` |
| 2026-12-21 气泡与字体 | 头顶气泡落位/字形 bearing/emoji 字体分流、对话框可选中文本 | docs `2026-12-21_桌宠气泡与字体质量修复批` |
| 2026-12-21 ～ 12-22 进程形态 | C ABI v2（`pet_chat_start` 退役）、`managed.rs`（pet 形态宿主主循环）、对话框收编为进程内第二个窗口 `chatwin.rs`（egui-winit + egui-wgpu） | docs `2026-12-21_桌宠进程形态重构交付报告` |

## 已知事项

- **`pet` 曾长期未格式化**（已清零）：入库提交当时 `cargo fmt --all --check` 报约 360 处 diff、clippy 约 28 条告警，为保持与原项目逐字节一致没有重排；后续批次改动时已整体格式化并清掉告警——2026-12-22 核实两项全零。此后 12-22～12-27 各批次改动又落了几处基线告警（engine/model/anim/actions/test_support 约 17 条，非 B3 引入），`cargo clippy --workspace --tests` 退出码仍为 0。
- `pet/src/app.rs` 含原始 NUL 字节（`0x00`）：文本搜索工具会把它当二进制，grep 要带 `-a`。
- **执行体（nemesisbot.exe）是 console 子系统**：从没有控制台的父进程拉起必须带 `CREATE_NO_WINDOW`，否则弹黑窗。壳的监督模块负责这一点。
- `pet/package_pet.bat`、`pet/package_mcp.bat` 是 **GBK 编码**：按 UTF-8 读会报错，要改得用保持编码的命令。
- 桌宠的运行期文件：`%APPDATA%\desktop-pet\`（`pet.log` / `config.json` / `actions.json` / `skins/`）+ `%TEMP%\desktop-pet.mcp.port`，都没有环境变量覆盖口（MCP 地址例外，`DESKTOP_PET_MCP`）。行协议时代的 `desktop-pet.port` / `.pid` / `.crash` / `console_*.log` 已随 B3 退役。
- **一台机器只会有一个桌宠实例**：桌宠启动时会请已有实例退出（不分是谁启动的）。B3 起活性判定走统一通道反连（壳侧经 hub 查 state），不再有行协议握手。
- 原独立项目目录（仓外）原样保留未动，其 `renders/`、`target/` 未搬入。
