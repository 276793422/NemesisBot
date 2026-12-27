# 对接指南（AI Agent / 三方程序）

桌宠对外暴露通道，底层走同一套 JSON 动作引擎协议（§4）。本文面向要接入的外部开发者 / AI Agent。

| 通道 | 面向 | 形态 | 状态 |
|---|---|---|---|
| A. gateway 工具面 | NemesisBot 里的 Agent | 托管形态正身（desktoppet.* 五工具） | **现役唯一** |
| B. MCP Server（HTTP） | 远端 Agent（可跨机器） | JSON-RPC 2.0 over HTTP | **2026-12-27 停用**（无鉴权裸 HTTP 面不保留） |
| C. DLL（C ABI） | 三方程序内嵌 | ctypes / LoadLibrary 直驱 | **2026-12-27 撤除**（独立 cdylib 产物 `desktop_pet.dll` 停止生成，外部直驱面全收；`pet_*` 导出经 rlib 仍从 `plugin_desktoppet.dll` 出面，但三方直驱不再受支持） |

本机 TCP 行协议通道已随 **B3 退役**（连同 `desktop-pet.exe` 独立入口、端口文件握手、hello 监督者握手）；托管形态的对话流量与监督语义由**统一通道反连**（pet 经 WS 反连 gateway `/ws`）承接，见 §1。

## 0. 进程与形态

桌宠进程有两种宿主形态：

- **托管形态（NemesisBot 部署形态）**：`nemesisbot.exe` pet 进程（`NEMESISBOT_ROLE=desktoppet` + `NEMESISBOT_PET_MANAGED=1`）——**纯桌宠宿主**（零 gateway 装配，无 dashboard/web/agent/通道；模型/会话/安全审计全在 gateway 进程侧）+ 进程内 LoadLibrary 直载 `plugin_desktoppet.dll`（pet_* 导出）跑桌宠 UI；由同一 dll 的 np_* 插件面（gateway 装载）监督拉起。pet 形态**不读 config、不建 workspace、不监听业务端口**（B3 起不再注入 `NEMESISBOT_HOME`）。
- **三方宿主形态（2026-12-27 已撤除）**：原形态 = 三方程序加载独立 cdylib `desktop_pet.dll`（通道 C）。随 MCP 停用批拍板外部直驱面全收，该产物停止生成；`pet_*` 导出仍经 rlib 从 `plugin_desktoppet.dll` 出面（ABI 兼容），但三方直驱不再受支持。下文涉及通道 B/C 的章节保留为历史存档。

独立 `desktop-pet.exe` **已随 B3 退役**（`[[bin]]` target 摘除，独立运行形态随行协议 TCP 服务一并）。

**生命周期（托管形态）= 监督者租约**：WS 反连 auth 成功计入租约；最后一个监督者断开后，桌宠先等 3 秒（容忍 gateway 重启窗口）确认没有新监督者接管，再观察 15 秒仍无人接管则**自行退出**。三方宿主形态无租约，进程寿命归宿主管。

**对话框 = 桌宠进程内的第二个窗口**（`chatwin.rs`；2026-12-22 起收编为进程内窗口，
没有对话框子进程）。窗口**首次呼出才创建、建即显示**，关闭钮（X）与「隐藏」钮只
收起不销毁。呼出方式：双击桌宠 / 右键菜单「对话」。对话历史只在进程内存里
（上限 200 条，不落盘），桌宠进程退出即失。**对话平面只在托管形态有下游**：
用户输入经 WS 反连上行给 gateway（进总线 → 模型回复 → reqId 行回灌对话历史）；
三方宿主形态对话框可呼出、可看历史，但没有对话通道在听。

## 1. 通道 A：gateway 工具面（托管形态正身）

gateway 装载插件（np_* 面）后向 Agent 注册**五个工具**（全 big tier）：

| 工具 | 说明 |
|---|---|
| `desktoppet.query` | 查询状态快照（§4.3 state 同源投影 + 壳侧监督相位） |
| `desktoppet.act` | 执行引擎动作——动作名与参数 = §4 协议动作（**顶层展开**，如 `{"action":"say","text":"你好"}`，非嵌套 args） |
| `desktoppet.launch` | 唤出桌宠（待机初态不自动拉起；监督生命周期在壳侧） |
| `desktoppet.quit` | 请桌宠退出（监督者语义，无重拉） |
| `desktoppet.auto_start` | 开关「唤出后自动拉起」 |

**反连链路**（B3 统一通道反连）：工具调用 → 壳侧宿主桥（vtable `request_consumer` 槽）→ gateway 侧 `pet_hub` 消费方注册表 → WS 下行 `{"reqId":N,"line":"<协议原文>"}` → pet 引擎（与通道 B/C 同一入口）→ 以 `{"reqId":N,"reply":"<原文>"}` 回填。hub 无连接 / 桥缺席 = `Unreachable`（壳侧裁决为宠物不在场，launch 走拉起链）。

**事件上行**：pet 侧事件广播流经 WS 反连外发；gateway **只消费对话窗用户输入事件**（`{"event":"chat","text":…,"seq":N}`，交桌宠通道进总线），其余事件（呈现回声 / `chat_reply` / `action` 相位等）丢弃。无 `reqId` 的入站帧不转交引擎，只刷新判活钟。

**对话平面**（托管形态）：

| 方向 | 行 | 说明 |
|---|---|---|
| 桌宠 → gateway | `{"event":"chat","text":"…","seq":N}` | 用户在对话窗输入了一条消息。gateway 桌宠通道转发给模型/总线 |
| gateway → 桌宠 | `{"action":"chat_show","text":"…"}` | 下行一条 bot 回复：进对话历史 + 头顶冒短气泡；并向对话窗广播 `{"event":"chat_reply","text":"…","seq":N}` |

`seq` 桌宠进程内单调递增（对话上行与回复下行共用，供下游排序与排障）。

wire 形态与鉴权语义的真相源：pet 侧 `pet/src/ws_link.rs` 模块注释、gateway 侧 `nemesisbot/src/pet_hub.rs`（反连配置文件 `desktop-pet.ws.json` 由壳 executor 注入路径，三方对接无需关心）。

## 2. 通道 B：MCP Server（HTTP，远端 Agent）

> **【2026-12-27 已停用】** 用户拍板：MCP 外部直驱面关闭（无鉴权裸 HTTP——同机
> 任意进程可免密遥控桌宠，暴露面不保留）。pet 侧 `run_host` 不再拉起
> `mcp::spawn`（代码注释保留，取消注释重编 dll 即恢复）；`desktop-pet.mcp.port`
> 不再写盘。本节正文按恢复后形态原样保留，当前不可接入。

桌宠宿主进程内置 **MCP Server**（Model Context Protocol，Streamable HTTP 无状态模式），
pet 进程起来就在（托管形态与三方宿主形态一致），**远端** Agent 可跨机器调用。

- 端点：`POST http://<桌宠机IP>:8808/mcp`（JSON-RPC 2.0）；`GET /` 健康检查
- 协议版本：2025-06-18；支持 `initialize` / `tools/list` / `tools/call` / `ping`
- 端口发现：默认 8808，实际端口写入 `%TEMP%\desktop-pet.mcp.port`；
  覆盖方式（优先级从高到低）：
  1. 环境变量：`DESKTOP_PET_MCP=0.0.0.0:9000`（`off` = 关闭 MCP 面）
  2. DLL：`pet_start('{"mcp":"0.0.0.0:9000"}')`
- **鉴权**：设置环境变量 `DESKTOP_PET_TOKEN` 后，所有请求需带
  `Authorization: Bearer <token>`，否则 401。公网暴露时务必设置。

### MCP 工具（tools/list 返回 23 个；quit 有意不导出）

| 工具 | 参数 | 说明 |
|---|---|---|
| say | text, dur_ms? | 说话（气泡+嘴动） |
| jump | height?, dur_ms? | 跳跃 |
| pose | name: wave/nod/shake/spin/dance/wiggle/sword(擎天)/work(坐下办公；僵小宝=巡逻跳), dur_ms?, style?（仅 dance: disco/robot/jiangshi，缺省按皮肤） | 姿势预设 |
| sleep | dur_ms?, style? | 睡觉（擎天变卡车；僵小宝=特效三选一：站睡歪头/棺材入殓/立棺封棺，style=stand/coffin/stand_coffin 可指定，缺省按 20/40/40 掷骰）。**完成语义**：到点自动唤醒→退场倒放（棺材滑出/散板）收场完毕，本指令才算完成——后续指令自动等收场，不会出现僵尸还在棺材里就走掉 |
| wake | — | 唤醒 |
| idle | — | 回待机（唤醒+结束定格） |
| look | x, y, dur_ms? | 视线方向 |
| walk_to | x, y | 走到屏幕绝对位置（全局逻辑坐标，可跨屏；夜刀会变身红色跑车前往，到达后下车） |
| emote | kind: happy/surprised/sleepy, dur_ms? | 表情 |
| set_joint | joint, deg, dur_ms? | **关节级覆盖**：把某个关节掰到指定角度并保持，dur_ms 含最后 0.3s 回弹窗（自动滑回默认姿态）。joint ∈ head_yaw/head_pitch/head_roll/arm_roll_l/arm_roll_r/arm_pitch_l/arm_pitch_r/leg_pitch_l/leg_pitch_r/leg_roll_l/leg_roll_r/knee_l/knee_r；deg 与模型内部方向一致（head_pitch 正=低头、arm_pitch 负=前抬、knee 正=小腿后折）。叠加在当前动画之上（Agent 意图优先）；stop/reset 提前解除。state 的 `joint_ovr` 字段可观测生效中的覆盖 |
| move_by | dx, dy, dur_ms? | 移动 |
| wait | dur_ms? | 队列内等待（编排节奏） |
| set_color | part, hex | 改部件颜色 |
| reset | — | 清空气泡/姿势/视线覆盖（视觉复位） |
| config | key, value? | 读/写配置（auto_roam/scale/scheme/...） |
| state | — | 完整状态快照 |
| list_actions | — | 列出全部动作 |
| run | name | 运行动作 |
| define | name, steps[], desc?, looped? | **教动作**：运行时定义组合动作 |
| undefine | name | 删除 define 的动作 |
| auto_start | — | **放养**：开启自主模式（自己散步/做动作/打盹/办公） |
| auto_stop | — | **召回**：关闭自主模式并立即停下（打断当前动作） |
| stop | — | 清空时间线（同时关闭自主模式） |

`quit` **有意不导出**为 MCP 工具（不能让远端 Agent 杀死桌宠进程）；退出请走 gateway
工具面 `desktoppet.quit` 或 DLL 通道（本机信任面）。

tools/call 返回 `content[0].text` 为引擎 JSON 响应（`{"ok":...}`），`isError` 标记失败；
参数不合法（未知工具/缺必填/类型错）回 JSON-RPC `-32602`（HTTP 200，body 带错误信息）。

```python
# 直接 POST JSON-RPC 即可，任意 HTTP 客户端/MCP SDK 均可接入
import json, urllib.request
def mcp(method, params=None, id=1):
    body = json.dumps({"jsonrpc": "2.0", "id": id, "method": method, "params": params or {}}).encode()
    req = urllib.request.Request("http://IP:8808/mcp", data=body,
                                 headers={"Content-Type": "application/json"})
    return json.loads(urllib.request.urlopen(req, timeout=5).read())
print(mcp("tools/call", {"name": "say",
      "arguments": {"text": "远端 Agent 打的招呼！"}})["result"]["content"][0]["text"])
```

## 3. 通道 C：DLL（三方程序内嵌）——2026-12-27 已撤除

> **【历史存档】** 独立 cdylib 产物 `desktop_pet.dll` 已停止生成（外部直驱面全收，
> 与 MCP 停用同批拍板）。`pet_*` 六导出经 rlib 仍从 `plugin_desktoppet.dll` 出面
> （ABI 面未变），但三方直驱不再受支持。下文示例保留为 ABI 形状存档。

```python
import ctypes
lib = ctypes.CDLL("plugin_desktoppet.dll")   # 历史上是独立的 desktop_pet.dll
lib.pet_start.argtypes  = [ctypes.c_char_p]; lib.pet_start.restype    = ctypes.c_bool
lib.pet_command.argtypes = [ctypes.c_char_p]; lib.pet_command.restype = ctypes.c_void_p
lib.pet_free_string.argtypes = [ctypes.c_void_p]

lib.pet_start(None)                       # 幂等；再次调用 = 恢复显示
p = lib.pet_command('{"action":"say","text":"你好"}'.encode("utf-8"))
print(ctypes.cast(p, ctypes.c_char_p).value.decode("utf-8"))
lib.pet_free_string(p)                    # 必须释放；restype 必须 c_void_p
lib.pet_stop()                            # 停止 = 暂停并隐藏；pet_start 恢复
```

| 导出 | 签名 | 说明 |
|---|---|---|
| `pet_start` | `(config_json: *c_char) -> bool` | 启动宿主（内部线程），幂等；再次调用 = 恢复显示。config JSON 可带 `{"mcp":"host:port"|"off", "managed":bool}` |
| `pet_command` | `(json: *c_char) -> *c_char` | 同步执行引擎命令，返回响应 JSON |
| `pet_is_running` | `() -> bool` | 宿主是否加载 |
| `pet_stop` | `() -> void` | 暂停并隐藏（引擎保留，`pet_start` 恢复） |
| `pet_free_string` | `(*c_char) -> void` | 释放响应字符串（只能释放一次） |

内部线程使用 winit 的 `with_any_thread`；**winit 一进程只允许一个事件循环**，
因此 `pet_stop` 是暂停语义（不销毁循环），`pet_start`/`pet_stop` 可无限往返。
一个事件循环可以带多个窗口——对话框就是挂在这条循环上的第二个窗口（见 §0），
不受这条约束影响。三方宿主形态的 MCP Server 照常随进程起（缺省 8808）。

## 4. 协议参考

字段 `action` 指定动作名；成功 `{"ok":true, ...}`，失败 `{"ok":false,"err":"..."}`。

### 4.1 原语动作（`{"action":"...", ...参数}`）

| action | 参数 | 说明 |
|---|---|---|
| `say` | text, dur_ms=2000 | 头顶冒气泡（支持 CJK/emoji），嘴巴同步张合；睡着会先醒。**顶层 say 立即生效、不进时间线**；组合动作里的 say 仍按时间线排队 |
| `jump` | height=9, dur_ms=600 | 跳跃（正弦弧线+拉伸压扁），height 单位会被钳到 1..7 |
| `pose` | name, dur_ms=1500, style? | 姿势预设：wave / nod / shake / spin / dance(成套编舞+合成鼓点) / wiggle / sword(擎天专属·圆弧斩) / work(坐下办公；**僵小宝皮肤**=左右巡逻跳+说【巡逻中】，不坐不敲码)。dance 可选 style：`disco`=周末狂热 120BPM（全皮肤）/ `robot`=机械舞 100BPM snap 定格（擎天更配）/ `jiangshi`=僵尸锣鼓点 133BPM（绕篝火蹦跳两圈+现场篝火堆）；**缺省按皮肤**：僵小宝=jiangshi（跳舞必绕篝火），其他皮肤=disco；dur_ms 建议为 4s 的倍数（乐句对齐） |
| `look` | x, y (各 -1..1), dur_ms=1000 | 视线看向指定方向（覆盖鼠标跟随） |
| `set_joint` | joint, deg, dur_ms=1500 | 关节级覆盖（见 MCP 工具表 set_joint 行；组合动作内也可用步骤） |
| `set_color` | part, hex | 改部件颜色：skin/hair/shirt/pants/shoes/eye，`#RRGGBB` |
| `move_by` | dx, dy, dur_ms=600 | 平滑移动（像素，受屏幕范围钳制） |
| `walk_to` | x, y | 走到屏幕绝对位置——**全局逻辑坐标（原点=主屏左上，跨多显示器连续）**：未设 roam_area 时可跨屏（目标在别的屏也会走过去）；夜刀会变身红色跑车前往，到达后下车 |
| `wait` | dur_ms=500 | 阻塞时间线 |
| `sleep` | dur_ms=3000, style? | 睡觉；style=stand/coffin/stand_coffin 指定睡眠特效（仅僵小宝皮肤消费，缺省按 20/40/40 掷骰）。睡满自动唤醒+退场收场完毕才算完成，后续指令等收场 |
| `wake` | — | 醒来 |
| `idle` | — | 回待机 |
| `emote` | kind: happy/surprised/sleepy, dur_ms=1500 | 表情 |
| `speed` | v | 全局动画速度倍率（0.25..3） |
| `reset` | — | 清空气泡/姿势/视线覆盖 |
| `run` | name | 调用另一个动作（可嵌套，深度≤16） |
| `auto_start` | — | 开启自主模式（LLM 放养）：空闲时自己散步/摆姿势/蹦跶/张望/发呆/打盹；不自己说话 |
| `auto_stop` | — | 关闭自主模式（召回）：立即清空时间线并打断行走/睡眠，不等当前动作结束 |
| `config_get` | key | 读配置项，`{"action":"config_get","key":"scale"}` → `{"ok":true,"value":...}` |
| `config_set` | key, value | 写配置项；**未知键回 `{"ok":false,"err":"未知配置键: ..."}`**（并记入 state.last_error） |

### 4.2 元命令

| action | 说明 |
|---|---|
| `list` | 返回全部已注册动作（含 define 的），`{"ok":true,"actions":[...]}`
| `state` | 返回完整状态快照（字段见 4.3）
| `stop` | 清空动作时间线（同时关闭自主模式，并打断行走/睡眠） |
| `quit` | 退出桌宠进程（MCP 有意不导出——不让远端 Agent 杀进程；托管形态走 gateway `desktoppet.quit`，DLL 通道可直发） |
| `define` | `{"action":"define","name":"名字","desc":"...","looped":false,"steps":[步骤...]}` 运行时教新动作；步骤即原语序列；`{"action":"动作名"}` 自动改写为 run。动作名不许与顶层命令重名（保留名拒绝） |
| `undefine` | 删除 define 的动作（内置原语不可删） |

### 4.3 state 字段

`state` 返回：`status / version / scheme / scale / anim_speed / auto_roam / autonomy /
gravity / follow / sound / long_hair / dress / colors / pos[x,y] / pet_state / pid /
managed / auto_run / lean / bubble / queue / current / dance / sleep_fx / hit_box /
dpi / monitors / mon / win_pos / click_dbg{inside,transparent} / click_through /
always_on_top / joint_ovr / last_error`。

要点：

- `version`：程序版本（Agent 能力协商；config_get "version" 同源）。
- `pid` / `managed`：进程号与形态（监督者接管判定用）。
- `monitors`：全部显示器的全局逻辑矩形 `[[x,y,w,h],...]`（各屏按自身缩放折算；
  多屏坐标换算依据——把目标点换算进目标屏矩形内再 walk_to）。
- `mon`：桌宠当前所在屏的下标（0 起，pos 落在 `monitors[mon]` 内；穿越屏幕间隙时为 null）。
- `last_error`：最近一次错误反馈（ok:false 的 err 摘要；Agent 轮询可见）。
- `joint_ovr`：生效中的 set_joint 覆盖 `[[关节名, 角度deg, 权重], ...]`，空数组=无覆盖。
- `dance` 字段：跳舞进行中为 `{"t":已跳秒, "dur":总秒(整乐句), "style":"disco"|"robot"|"jiangshi", "beat":浮点拍数}`，未跳为 `null`；`beat = t / 拍长`（disco 拍长 0.5s、robot 0.6s、jiangshi 0.45s），dur 已圆整到整乐句（disco/robot 均为 4s 的倍数、jiangshi 1.8s 的倍数）。
- `sleep_fx` 字段：`{"fx": 0|1|2, "phase": 秒}`——睡眠特效遥测：fx 0=站睡 / 1=棺材入殓故事线 / 2=立棺封棺故事线（仅僵小宝皮肤消费）；phase=故事钟秒数（睡眠中正向累加；唤醒退场为倒放，state≠Sleep 且 phase>0 即回放中，归零清 fx）。
- `pet_state` 取值：`Idle` 待机 / `Walk` 行走 / `Sleep` 睡觉 / `Hop` 跳跃 /
  `Drag` `Fall` 用户手动拖拽或下落中（此时排队命令等待执行，不丢失）。

**事件推送**（托管形态内部面）：组合动作开始/结束等事件经 WS 反连上行，gateway
只消费对话输入事件（`event:"chat"`），其余丢弃——外部对接方（MCP/DLL）没有
事件订阅面，用轮询 `state`（queue/current/dance/sleep_fx）代替。

### 4.4 配置键（config_get / config_set）

| key | 类型 | 范围 | 说明 |
|---|---|---|---|
| `scale` | f32 | 0.6..1.6 | 整体大小 |
| `anim_speed` | f32 | 0.25..3.0 | 动画速度倍率 |
| `auto_roam` | bool | — | 本地闲逛（随机走动/犯困，与 AI 无关）。**默认 false** |
| `autonomy` | bool | — | AI 自主模式开关（等价 auto_start/auto_stop，开启自动关 auto_roam）。**默认 false** |
| `gravity` | bool | — | 拖拽释放后是否掉回屏幕底部 |
| `follow` | bool | — | 头眼跟随鼠标 |
| `sound` | bool | — | 音效开关（跳舞合成鼓点 + 跳跃/拿起/放下提示音，合成音无音频文件）。**默认 false**；关闭时正在播的立即静音 |
| `click_through` | bool | — | 全局穿透：窗口对一切点击透明（含人物本体），点击全落桌面，桌宠自行玩耍不影响操作。**默认 false**。B3 起控制台/热键退役——穿透态的出口 = gateway 工具面（`desktoppet.act` 发 config_set 关回）；进程活着但 gateway 不可达的窗口期开启穿透会失去本地点击面（已知边界，诚实注记不设卡） |
| `always_on_top` | bool | — | 总在最前：窗口置顶，不被其他窗口遮挡。**默认 true**（历史行为） |
| `long_hair` / `dress` | bool | — | 外观 |
| `auto_run` | bool | — | 开机自启（写 HKCU Run 注册表键）。B3 起独立 exe 形态退役：**开启方向恒拒绝**（托管形态=桌宠随网关启停无意义；三方宿主形态=不能把宿主程序写进自启）；关闭方向各形态都放行（清掉独立形态留下的自启项） |
| `scheme` | int | 0..内置 11 + 自定义 | 皮肤预设：0史蒂夫 1小美 2阿蓝 3墨墨 4像素猫 5机器人 6Nemesis 7霓霓 8薇拉 9擎天（变形机器人：机器人/大卡车/战斗机三形态）10夜刀（哥特萝莉塔：眼罩+邪王真眼+双马尾+蛋糕裙）11僵小宝（中国古典僵尸：清代官服+黄符+顶戴花翎；走=双脚并拢直跳/睡=站睡歪头/棺材入殓/立棺封棺三选一（style=stand/coffin/stand_coffin，缺省按 20/40/40 掷骰）/wave=左右摇摆/办公=左右巡逻跳+说【巡逻中】/dance 缺省=绕篝火蹦跳两圈）。**用户肤色包（`%APPDATA%/desktop-pet/skins/*.json`，见 4.6）追加在内置表之后**（12 起，按文件名序） |
| `color.skin` 等 | "#RRGGBB" | — | 五部件+眼睛单色覆盖 |
| `roam_area` | {x,y,w,h} 或 [x,y,w,h] / null | — | 步行范围钳制（全局逻辑像素），null=**全部屏幕**自由活动（多显示器可跨屏漫游）；设了非 null 即限定在该矩形内（=禁跨屏）；get 返回 `[x,y,w,h]` 数组，两种 set 形式等价。**分量必须为有限数、宽高非负**（否则 BadValue 拒绝）；与屏幕不相交时钉在最近屏幕边缘（不放养全屏），部分相交取交集 |
| `colors` / `status` / `version` | 只读 | — | 当前部件色 / 状态摘要 / 程序版本（与 state.version 同源） |

### 4.5 响应格式

成功 `{"ok":true, ...}`；失败 `{"ok":false,"err":"..."}`。MCP 通道的错误另有
JSON-RPC 层：参数不合法 = `-32602`（HTTP 200）；引擎拒绝 = `isError:true` +
引擎 JSON 原文进 `content[0].text`。

### 4.6 用户肤色包（%APPDATA%/desktop-pet/skins/*.json）

把 JSON 文件放进该目录，启动时自动加载为自定义皮肤（追加在内置 12 个之后，
`scheme` 索引按文件名序从 12 开始）。**人类标准骨架**——走路/跳跃/办公/三舞风
全套动画免费继承，可定制项只有配色与外观标志：

```json
{
  "name": "Aurora",                  // 显示名（必填）
  "id": "aurora",                    // 皮肤 id，缺省=文件名去扩展
  "colors": {                        // 六色槽（必填），"#RRGGBB"
    "skin": "#ffd5aa", "hair": "#223344", "shirt": "#3fae9a",
    "pants": "#2b6f60", "shoes": "#111111", "eye": "#123a4c"
  },
  "long_hair": true,                 // 以下全部可选，缺省 false
  "dress": true,
  "cat_ears": false, "tail": false, "antenna": false,
  "eye_kind": "round"                // round / slit / glow（发光瞳）
}
```

- 解析失败的文件记日志跳过，不影响其他包；内置皮肤索引（0..11）永不变化
- 换肤色包文件需重启桌宠生效（启动时加载一次）

## 5. 行为约定（Agent 必读）

1. **时间线是顺序执行的**：时长类步骤（say/jump/pose/look/wait/move_by/sleep）会阻塞
   后续步骤。要"打断"用 `{"action":"stop"}` 清空后重发。
   **睡眠步骤的完成含收场**：睡满→自动唤醒→退场倒放（棺材滑出/立棺散板）归零
   （`sleep_fx.phase` 归零）才推进下一步——队列后续实例与组合动作内的下一步骤
   统一在收场门等待；中途被 wake 提前唤醒的同样等收场完毕再放行。
2. **外部命令会唤醒睡觉的桌宠**（say/jump/pose 执行时自动醒来）——不会出现边睡边说。
3. **待命 vs 放养**：桌宠默认待命不动（AI 遥控模式）。`{"action":"auto_start"}`
   放养：空闲时自己找事做（散步 40%/姿势 13%（含跳舞）/蹦跶 9%/张望 9%/发呆 9%/打盹 10%/
   **坐下办公 10%**，行为间隔 0.6~2.5s），期间 say 仍可随时插话、动作命令仍会排队
   （队列非空自主让路，清空后继续自主）；`{"action":"auto_stop"}` 或 `stop` 召回——
   **立即停下，不等当前动作结束**。
4. **define 跨重启持久化**：define/undefine 由引擎置脏标记，帧轮询见脏即写盘
   （`%APPDATA%/desktop-pet/actions.json`），下次启动自动导入——教过的动作重启后仍在。
5. 并发：MCP 是无状态 HTTP（请求可并发，引擎侧串行入队）；DLL `pet_command`
   同步调用；gateway 工具面经 hub 串行转发。config 并发写为"后写覆盖"。
6. 拖拽（用户手动）优先于一切命令；命令不破坏拖拽。
7. **多显示器**：`state.monitors` 给出全部屏幕的全局逻辑矩形、`mon` 给出当前归属；
   未设 `roam_area` 时 `walk_to` 与自主散步均可**跨屏**（坐标跨屏连续，直接传目标
   屏内的全局坐标即可）；设了 `roam_area` 即锁定范围（禁跨屏）。插拔显示器自动
   自愈（被拔屏上的桌宠 ~1.5s 内回到存活屏）；mixed-DPI（各屏缩放不同）跨屏
   无瞬移。自动漫游等权选屏（每块屏约 1/n 的散步概率，不按面积加权）。

## 6. 限制

- `move_by` 会被屏幕边界钳制（未设 roam_area 时=钳到最近屏，可跨屏）；`say` 长文本自动换行（气泡宽度 ≤ 窗口）
- 托管形态 WS 反连的引擎转发单请求 2 秒超时（超时回 `{"ok":false,"err":"timeout"}`；动作本身已入队，不会丢）
- Windows 下透明/置顶依赖 DirectComposition（见 gfx.rs 注释四件套）
- MCP 端口文件为"最后一次启动"的端口；连接失败请重新读取
