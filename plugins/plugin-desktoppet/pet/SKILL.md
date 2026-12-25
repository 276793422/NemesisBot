---
name: desktop-pet
description: 操控 Windows 桌面方块桌宠：说话/跳跃/跳舞/睡觉/办公/巡逻/关节摆姿势等 24 个 MCP 工具，桌面上有实时动画反馈。当用户想让桌宠做动作、表演、陪伴、演示，或需要桌面动画联动时使用。
---

# 方块桌宠（desktop-pet）

像素方块人桌宠，常驻 Windows 桌面。通过 MCP 工具下发动作指令，桌宠按时间线
顺序执行动画。本包 = 桌宠程序（`desktop-pet.exe`，独立运行形态）+ 本说明 +
完整协议文档 `INTEGRATION.md`。（NemesisBot 部署形态下桌宠由 nemesisbot 宿主
进程承载，走插件壳的 desktoppet.* 工具面，不用本包。）

## 启动（在目标 Windows 机器上）

```bat
.\desktop-pet.exe --mcp                  :: 桌宠出现 + MCP 监听 0.0.0.0:8808
.\desktop-pet.exe --mcp 127.0.0.1:9000   :: 自定地址；--no-mcp 关闭 MCP
set DESKTOP_PET_TOKEN=你的密钥            :: 公网暴露前务必设置（Bearer 鉴权）
```

- 不带参数双击 exe 也**默认开 MCP（8808）**；显式关闭用 `--no-mcp`（或环境变量 `DESKTOP_PET_MCP=off`）。
- 单实例：重复启动会自动接管旧进程。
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

## 工具速查（tools/list 共 24 个）

| 类别 | 工具 |
|---|---|
| 动作 | `say` `jump` `pose`(wave/nod/shake/spin/dance/wiggle/sword/work) `look` `walk_to`(可跨显示器) `emote` `set_joint` `move_by` `set_color` `reset` |
| 睡眠 | `sleep` `wake` `idle` `wait` `stop` |
| 状态 | `state` `list_actions` `config` |
| 编排 | `run` `define` `undefine` |
| 其他 | `console` `auto_start` `auto_stop` |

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
   `%APPDATA%/desktop-pet/defines.json`）。组合动作开始/结束时桌宠推送
   `{"event":"action","name":...,"phase":"start"|"done"}` 事件行，可订阅代替轮询。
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

- **连不上 8808**：桌宠未启动，或端口被占。实际端口看 `%TEMP%\desktop-pet.mcp.port`；
  绑定失败日志看 `%TEMP%\desktop-pet-mcp-err.log`。
- **401**：目标机设了 `DESKTOP_PET_TOKEN`，请求须带同名 Bearer。
- **动作没反应**：先 `state` 看 `queue`——指令在排队等前面的收场，不是丢了。
- 协议细节 / 全部参数 / 行为约定：见随包 `INTEGRATION.md`（两条通道同一套协议）。

## 通道 B：DLL 内嵌（可选，给三方程序）

`desktop_pet.dll` 可被宿主程序（如 Python ctypes）直接加载驱动桌宠：
`pet_start` / `pet_command` / `pet_is_running` / `pet_stop` / `pet_free_string`，
示例见 `INTEGRATION.md` §2。
