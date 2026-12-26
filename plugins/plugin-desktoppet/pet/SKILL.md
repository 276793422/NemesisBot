---
name: desktop-pet
description: 操控 Windows 桌面方块桌宠：说话/跳跃/跳舞/睡觉/办公/巡逻/关节摆姿势等动作（经 gateway desktoppet.* 工具面；MCP 直驱通道 2026-12-27 已停用），桌面上有实时动画反馈。当用户想让桌宠做动作、表演、陪伴、演示，或需要桌面动画联动时使用。
---

# 方块桌宠（desktop-pet）

> **【2026-12-27 MCP 通道已停用】** 用户拍板：无鉴权裸 HTTP 面不保留——MCP
> Server 不随 pet 进程起（8808 不监听、`desktop-pet.mcp.port` 不写盘）。
> NemesisBot 部署形态请走 gateway 的 desktoppet.* 工具面；本文件的 MCP 接入
> 段落仅恢复 `mcp::spawn` 后有效。

像素方块人桌宠，常驻 Windows 桌面。通过 MCP 工具下发动作指令，桌宠按时间线
顺序执行动画。桌宠进程由以下任一形态承载（独立 desktop-pet.exe 已随 B3 退役）：
NemesisBot 部署形态 = nemesisbot pet 宿主进程 LoadLibrary 直载插件壳
`plugin_desktoppet.dll`（对话/指令走 gateway 的 desktoppet.* 工具面）；三方宿主
形态 = ctypes/LoadLibrary 直载 `desktop_pet.dll`（`pet_start` 起 UI，MCP 随进程
常驻）。完整协议文档 `INTEGRATION.md`。

## 桌宠进程怎么来

- **NemesisBot 部署**：Dashboard 桌宠面板「唤出桌宠」或 Agent `desktoppet.launch`
  工具（壳监督拉起 nemesisbot pet 进程）。MCP 随 pet 进程常驻。
- **三方宿主**：宿主程序加载 `desktop_pet.dll` 后调 `pet_start(NULL)`（config JSON
  可带 `{"mcp":"host:port"|"off"}`）。进程起来 MCP 就在（默认 0.0.0.0:8808）。
- 端口覆盖：环境变量 `DESKTOP_PET_MCP=0.0.0.0:9000`（`off` = 关闭 MCP 面）。
- 单实例：重复拉起会自动接管旧进程。
- 健康检查：`GET http://127.0.0.1:8808/` → `{"mcp":true,...}`。

## 接入 MCP（Streamable HTTP，无状态模式）

- 端点：`POST http://<桌宠机IP>:8808/mcp`（JSON-RPC 2.0，协议版本 2025-06-18）
- Claude Code：

```bash
claude mcp add --transport http desktop-pet http://127.0.0.1:8808/mcp
```

- 通用 MCP client 配置：

```json
{ "mcpServers": { "desktop-pet": { "type": "http", "url": "http://127.0.0.1:8808/mcp" } } }
```

- 设了 `DESKTOP_PET_TOKEN` 时所有请求带 `Authorization: Bearer <token>`，否则 401。

## 工具速查（tools/list 共 23 个）

| 类别 | 工具 |
|---|---|
| 动作 | `say` `jump` `pose`(wave/nod/shake/spin/dance/wiggle/sword/work) `look` `walk_to`(可跨显示器) `emote` `set_joint` `move_by` `set_color` `reset` |
| 睡眠 | `sleep` `wake` `idle` `wait` `stop` |
| 状态 | `state` `list_actions` `config` |
| 编排 | `run` `define` `undefine` |
| 自主 | `auto_start` `auto_stop` |

`set_joint` 关节级覆盖：把 13 个关节之一（head_yaw/head_pitch/arm_pitch_l/knee_r
等）掰到指定角度并保持，dur_ms 含末尾 0.3s 自动回弹——适合定制姿势/定格造型。

皮肤（scheme）内置 12 套：史蒂夫/小美/阿蓝/墨墨/像素猫/机器人/Nemesis/霓霓/薇拉/
擎天（变形机器人）/夜刀（哥特萝莉塔）/僵小宝（中国古典僵尸）。用
`config(name="scheme", value=N)` 切换；`%APPDATA%/desktop-pet/skins/*.json`
用户肤色包追加其后（人类标准骨架+自定义六色/长发/裙装/猫耳/发光瞳）。

## 行为约定（必读）

1. **时间线顺序执行**：时长类指令（say/jump/pose/sleep/…）会阻塞后续指令，
   下发的指令排队依次执行。要「打断」用 `stop`（立即清空并优雅退场）。
2. **sleep 完成 = 睡满 + 自动唤醒 + 退场收场完毕**：排在其后的指令自动等收场
   （僵尸还在棺材里时，后面的走路指令不会先跑）。中途 `wake` 可提前唤醒，
   同样等收场完毕才放行后续。
3. **顶层 `say` 立即生效、不排队**（睡着也会弹气泡并唤醒）；组合动作内的
   say 仍按时间线排队。
4. **动手前先 `state`**：`queue`（排队数）/`pet_state`/`dance`/`sleep_fx`/`joint_ovr`
   等遥测齐全；`state.queue==0` 且动作遥测出现才算该指令真正开始。
5. **`define` 可教桌宠新动作**（步骤序列，`run` 调用），**跨重启持久化**（落盘
   `%APPDATA%/desktop-pet/actions.json`）。MCP/DLL 通道没有事件订阅面——
   用轮询 `state`（queue/current/dance/sleep_fx）观测动作相位。
6. `auto_start` 放养（空闲时自己散步做动作，队列非空自动让路）；
   `auto_stop` 召回立即停。
7. **多显示器**：`state.monitors` = 各屏全局逻辑矩形、`mon` = 当前归属屏；
   未设 `roam_area` 时 `walk_to` 直接传目标屏内的全局坐标即可跨屏（自动漫游
   也会等权跨屏散步）；插拔显示器自动自愈。

## 常用指令序列

```
打招呼      say(text="你好呀")
表演一段    pose(name="dance", dur_ms=4800, style="disco"|"robot"|"jiangshi")
睡觉剧情    sleep(dur_ms=6000, style="coffin") → 到点自动醒 → 再下发 walk_to
办公模式    pose(name="work", dur_ms=30000)   # 坐下敲码，僵小宝=巡逻跳
自由活动    auto_start() → 观察一段 → auto_stop()
教新动作    define(name="打招呼三连", steps=[say, jump, wave]) → run(name="打招呼三连")
```

## 故障排查

- **连不上 8808**：桌宠进程未运行（NemesisBot 部署先 `desktoppet.launch` / 面板唤出），
  或端口被占。实际端口看 `%TEMP%\desktop-pet.mcp.port`；
  绑定失败日志看 `%TEMP%\desktop-pet-mcp-err.log`。
- **401**：目标机设了 `DESKTOP_PET_TOKEN`，请求须带同名 Bearer。
- **动作没反应**：先 `state` 看 `queue`——指令在排队等前面的收场，不是丢了。
- 协议细节 / 全部参数 / 行为约定：见随包 `INTEGRATION.md`（三条通道同一套协议）。

## 通道 C：DLL 内嵌（三方程序）

`desktop_pet.dll` 可被宿主程序（如 Python ctypes）直接加载驱动桌宠：
`pet_start` / `pet_command` / `pet_is_running` / `pet_stop` / `pet_free_string`，
示例见 `INTEGRATION.md` §3。
