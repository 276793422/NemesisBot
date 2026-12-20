# plugin-desktoppet —— 桌宠插件仓

方块桌宠以 **插件壳 + 子进程执行体** 的形态进驻主仓：

```
gateway 进程                                    独立子进程
┌─────────────────────────────────┐            ┌───────────────────────┐
│ plugin_desktoppet.dll（壳）      │   本机 TCP  │ desktop-pet.exe       │
│  np_* C-ABI v3                  │───────────▶│  winit + wgpu GUI     │
│  生命周期监督 + 工具面转发         │   行协议    │  JSON 动作引擎          │
└─────────────────────────────────┘            └───────────────────────┘
```

- **壳不链接桌宠**：`pet` 的 rlib 不进 `shell` 的依赖，桌宠的 GUI/GPU 崩溃域不进 gateway。
- 两条产物链只在**运行期**经本机 TCP 行协议耦合（`127.0.0.1:<动态端口>`，UTF-8、每行一个 JSON）。协议真相源：`pet/INTEGRATION.md`。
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
│   │   ├── protocol.rs            行协议客户端（握手/命令/保活/探测）
│   │   ├── executor.rs            执行体定位 + precheck 缓存 + 拉起
│   │   ├── tools.rs               四工具实现（query/act/launch/quit）
│   │   ├── ui.rs                  声明式面板（MANIFEST_JSON + 内嵌资源三件）
│   │   ├── platform.rs            平台路径/登录会话探针
│   │   ├── logging.rs             宿主日志槽转发
│   │   └── testutil.rs            假桌宠/临时目录/原始 server（测试）
│   ├── tests/
│   │   ├── export_surface.rs      经 libloading 真装 DLL 的导出面套件
│   │   └── live_executor.rs       NEMESIS_DESKTOPPET_LIVE=1 才跑的活体链
├── proto/                         wire 类型薄 crate（shell/pet 共享，单一真相源）
└── pet/                           桌宠本体（rlib + cdylib + bin 三 target，保留独立项目形态）
    ├── Cargo.toml / build.rs
    ├── src/                       main / lib / server / app / engine / anim / model / skins / actions / …
    ├── examples/  tools/          开发辅助脚本（预览、探针、一致性测试）
    ├── INTEGRATION.md  README.md  SKILL.md
    └── package_pet.bat  package_mcp.bat
```

## 构建与测试

一律在本目录跑（**Windows-only**：`pet` 依赖 wgpu + winapi，其他平台编不过）：

```bash
cd plugins/plugin-desktoppet
cargo build --release       # 两个成员一起出产物
cargo test --workspace      # 227 passed（pet 88 + proto 9 + shell 130；live_executor 无环境时跳过）
cargo fmt --all --check
cargo clippy --workspace --tests
```

主仓门禁（`cargo fmt/clippy/test --workspace`）跑在主 workspace，**不覆盖本目录**，本目录自测自跑；唯一覆盖到本目录的是内联测试门禁 `bash scripts/check-inline-tests.sh`（在主仓根跑）。

## 产物与部署

| 产物 | 去向 |
|------|------|
| `target/release/plugin_desktoppet.dll` | `<nemesisbot.exe 同目录>/plugins/plugin_desktoppet.dll` |
| `target/release/desktop-pet.exe` | `<nemesisbot.exe 同目录>/plugins/desktop-pet.exe` |
| `target/release/desktop_pet.dll` | **不部署**（桌宠独立项目的 DLL 形态，壳不走它） |

两个部署文件都放 `plugins/` **顶层平面**，不建子目录：

- 装载器只认 `plugins/` 顶层、词干为 `plugin_<名>` 的 dll/so/dylib——`desktop-pet.exe` 对扫描器不可见，不会误认；
- 发布签名对 `plugins/` 顶层文件全签，不需要单独接线；
- 自更新整包替换只收 `plugins/` 平面文件，嵌套子目录拒收。

装载的两个硬前提：

1. **开关**（`<workspace>/config/config.plugin.native.json`，嵌套形态，扁平形态会被当成空）：

   ```json
   { "plugins": { "plugin_desktoppet": { "enabled": true } } }
   ```

2. **签名**：键缺席时只有「编译期根锚在场且验签 Valid」的发行签名版才装载；本地未签构建要显式写 `enabled: true`，且只在验签休眠态（本机构建、无编译期根锚）下放行。开关无热生效，改完重启 gateway（Dashboard 插件页开关 `plugins.native_set_enabled` 同理）。

主仓的构建脚本与 CI **已接线**本插件：`scripts/build-windows.bat` 自动构建壳 + 执行体并拷贝双产物到 `bin\bin_windows\plugins\`（构建失败 non-fatal WARN，插件缺席=诚实降级）；CI 跑插件套件（`ci.yml` 独立 workspace 段）；发行包收双产物（`daily-release.yml`）。

## 当前状态

**全量交付（2026-12-20）。** 监督生命周期（探测→接管→拉起→保活→租约停机）、四工具（`desktoppet.query/act/launch/quit`）、声明式面板（四分区：状态/外观/行为/动作）与急停冻结全部落地；验收十二项见 docs 归档报告 `2026-12-20_桌宠插件壳与子进程执行体集成计划`（REPORT）。唯一挂账：发行签名端到端依赖 nemesis-verify 接入主程序（当前未接入，验签休眠态本地构建不受影响）。

## 桌宠独立形态保留

`pet/` 下的桌宠本体照常可以脱离 NemesisBot 独立使用，三形态与原项目一致：

| 形态 | 入口 | 说明 |
|------|------|------|
| 独立 exe | `desktop-pet.exe`（双击） | 自动带控制台进程 + MCP Server（8808） |
| DLL | `desktop_pet.dll` | C ABI，见 `pet/src/ffi.rs` 文档 |
| MCP Server | `desktop-pet.exe --mcp [addr]` | HTTP JSON-RPC，见 `pet/INTEGRATION.md` |

文档在 `pet/README.md`、`pet/INTEGRATION.md`、`pet/SKILL.md`，内容按独立项目原样保留。其中的 `cargo run --release` 一类命令现在要么在 `plugin-desktoppet/` 下带 `-p desktop-pet`，要么进 `pet/` 目录跑。

## 相对原独立项目的改动

全部是机械改动，不改行为：

| 改动 | 原因 |
|------|------|
| 源码收进 `pet/`；workspace 根上提到 `plugin-desktoppet/`，`[profile.release]` 与 `Cargo.lock` 随之上提 | 与壳同仓；profile 只认 workspace 根，成员里的 `[profile.*]` 会被忽略 |
| `package_pet.bat` / `package_mcp.bat` 内的 `target\release\…` 改为 `..\target\release\…` | 产物位置随 workspace 根变化 |
| 4 个内联测试模块迁出成独立文件（`src/anim/tests.rs`、`src/engine/tests.rs`、`src/model/tests.rs`、`src/skins/tests.rs`） | 仓库门禁 `scripts/check-inline-tests.sh` 扫 `plugins/`，生产文件内不许放 `#[cfg(test)] mod X { … }` |
| 全部 `*.rs` 换行符 CRLF → LF | 主仓 `.gitattributes` 强制 `*.rs text eol=lf` |

内联测试迁出的三点说明：

- 测试代码**逐字节保留**，只换了文件位置（四个文件与原内联段逐一比对一致；其余 `.rs` 与原项目逐字节相同）。
- 每个迁出文件顶部多了一行文件级 `use super::*;`。内层测试模块原本写的 `use super::*` 指的是「所在文件的模块」，迁出后中间多了一层文件模块，所以文件级先把父模块的名字引进来，内层才拿得到。
- 测试数量与迁移前一致（68）。

## 已知事项（继承自原项目，未处理）

- **`pet` 未格式化**：`cargo fmt --all --check` 报约 360 处 diff；`pet` 的 clippy 约 28 条告警。都是原项目既有状态，本轮为保持与原项目逐字节一致没有重排。`shell` 两项都干净。
- `pet/src/app.rs` 含原始 NUL 字节（`0x00`）：文本搜索工具会把它当二进制，grep 要带 `-a`。
- **`desktop-pet.exe` 是 console 子系统**：从没有控制台的父进程拉起必须带 `CREATE_NO_WINDOW`，否则弹黑窗。壳的监督模块负责这一点。
- `pet/package_pet.bat`、`pet/package_mcp.bat` 是 **GBK 编码**：按 UTF-8 读会报错，要改得用保持编码的命令。
- `pet/tools/verify_persist.py` 里留着原仓的硬编码路径（含 `DesktopPet3` 字样），未改。
- 桌宠的运行期文件硬编码在 `%TEMP%`（`desktop-pet.port` / `.pid` / `.crash` / `.mcp.port` / `console_*.log`），日志与配置在 `%APPDATA%\desktop-pet\`，都没有环境变量覆盖口。
- **一台机器只会有一个桌宠实例**：桌宠启动时会请已有实例退出（不分是谁启动的），端口/pid 文件退出时也不删。活性只能靠行协议握手判定。
- 原独立项目目录（仓外）原样保留未动，其 `renders/`、`target/` 未搬入。
