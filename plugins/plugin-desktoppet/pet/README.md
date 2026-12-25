# 方块桌宠 (DesktopPet)

一个零贴图的桌面宠物：方块脑袋、方块身体、方块胳膊腿。
所有"美术资源"只是几组颜色值 + 每面一个明暗系数（顶 ×1.3 / 前 ×1.0 / 侧 ×0.8），
所有动画都是三角函数（呼吸、眨眼、走路、跳跃……没有关键帧文件）。

> 2026-12-21 进程形态重构：NemesisBot 部署形态 = nemesisbot pet 进程 LoadLibrary
> 直载宿主 dll 承载桌宠（2026-12-25 单 dll 融合后装载的是插件壳
> `plugin_desktoppet.dll`——本 crate 的 `pet_*` 六导出静态并入其中，
> `desktop_pet.dll` 不再随包部署）；本 README 描述的独立 exe 形态照常
> 可用。对话框在两种形态下都是**桌宠进程内的第二个窗口**（双击桌宠 / 右键菜单
> 「对话」呼出；此前的 `--chat` 子进程模式已退役）。独立形态没有 gateway 时，
> 外部 Agent 以 `{"hello":"channel"}` 握手连入行协议即可充当对话通道。插件集成
> 视角见上级目录 `../README.md`。

## 运行

```bash
cargo run --release          # 独立 exe（自动带控制台）
cargo build --release        # 产物：desktop-pet.exe + desktop_pet.dll
```

## MCP Server（远端 AI 接入）

桌宠内置 **MCP Server（HTTP，默认 0.0.0.0:8808）**，远端 Agent 通过
[Model Context Protocol](https://modelcontextprotocol.io) 直接操控桌宠：

    POST http://<ip>:8808/mcp   ← JSON-RPC 2.0：initialize / tools/list / tools/call

24 个工具（TCP 全能力导出，quit 除外）：say / jump / pose(wave·nod·shake·spin·
dance·wiggle·sword·work) / sleep / wake / idle / look / walk_to / emote / set_joint /
move_by / wait / set_color / reset / config / state / list_actions / run / define /
undefine / console / auto_start / auto_stop / stop。支持 `DESKTOP_PET_TOKEN` Bearer 鉴权
（公网暴露必设）。Agent 接入手册见 `SKILL.md`，完整协议见 `INTEGRATION.md`。

## 打包分发

| 脚本 | 产出（dist\ 下，含同名 .zip） | 用途 |
| --- | --- | --- |
| `package_pet.bat` | `desktop-pet-v<版本>-standalone\`（exe + README） | 单独运行：解压双击 exe 就是桌宠 |
| `package_mcp.bat` | `desktop-pet-v<版本>-mcp\`（exe + dll + SKILL.md + INTEGRATION.md） | 导出给 Agent：解压后 `desktop-pet.exe --mcp`，接入方法见包内 SKILL.md |

## 双编译形态

| 形态 | 用途 |
| --- | --- |
| `desktop-pet.exe` | 独立运行测试，自动拉起控制台进程 |
| `desktop_pet.dll` (cdylib) | 三方加载驱动桌宠，C ABI 见 `src/ffi.rs` 文档 |

DLL（Python ctypes 示例，restype 必须 `c_void_p`）：

```python
import ctypes, time
lib = ctypes.CDLL("desktop_pet.dll")
lib.pet_start.argtypes = [ctypes.c_char_p]; lib.pet_start.restype = ctypes.c_bool
lib.pet_command.argtypes = [ctypes.c_char_p]; lib.pet_command.restype = ctypes.c_void_p
lib.pet_free_string.argtypes = [ctypes.c_void_p]
lib.pet_start(None); time.sleep(2)
p = lib.pet_command('{"action":"say","text":"你好"}'.encode()); lib.pet_free_string(p)
lib.pet_stop()
```

## AI 操作引擎（JSON 协议）

三条通道同一入口：控制台输入框 / DLL `pet_command` / 本地 TCP（端口动态分配，
控制台进程命令行可见 `--console 127.0.0.1:端口`）。

- **原语**：say / jump / pose(wave·nod·shake·spin·dance·wiggle·sword·work) / look /
  set_joint（关节级覆盖，13 关节可定制姿势/定格）/ set_color / move_by / walk_to /
  emote / wait / sleep / wake / idle / console /
  speed / reset / auto_start / auto_stop（自主模式放养/召回）
- **元命令**：list（内省）/ state / stop / define / undefine（运行时教新动作，落盘持久化）/
  config_get / config_set / quit
- **组合动作**：define 注册的步骤序列与内置动作完全同构，可嵌套 run、可 loop；
  开始/结束推送 `{"event":"action",...}` 事件行
- 配置键：scale / anim_speed / auto_roam / autonomy / gravity / follow /
  sound(跳舞鼓点+跳跃/拿起/放下提示音,默认关) /
  click_through(全局穿透,点击全落桌面,默认关) / always_on_top(总在最前,默认开) /
  console_hotkey(控制台热键,默认 Ctrl+Alt+P,冲突自动降级) / auto_run(开机自启) /
  long_hair / dress / scheme(0-11 十二皮肤，%APPDATA%/desktop-pet/skins/*.json
  肤色包追加其后：六色+长发/裙装/猫耳/发光瞳，人类标准骨架全套动画继承) /
  roam_area / color.skin·hair·shirt·pants·shoes·eye
  （colors / status / version / hotkey_ok 只读）

示例：

```json
{"action":"define","name":"转圈跳舞","steps":[
  {"action":"pose","name":"spin","dur_ms":900},
  {"action":"pose","name":"dance","dur_ms":2000},
  {"action":"say","text":"晕了晕了~"}]}
{"action":"转圈跳舞"}
```

## 交互

| 操作 | 效果 |
| --- | --- |
| 自动闲逛 | 全部显示器自由漫游（等权跨屏散步，累了坐下睡觉飘 Zzz 气泡；夜刀移动时变身红色跑车前往，到达后下车；僵小宝移动时双脚并拢直挺跳跃；插拔显示器自动自愈） |
| 左键拖拽 | 抓起来移动，放到哪停哪；悬空会挣扎 |
| 左键双击 | 呼出/收起对话框（桌宠顺带跳一下作反馈；正弦弧线 + 起跳拉伸/落地压扁） |
| 滚轮 | 缩放 0.6x ~ 1.6x |
| 右键 | 对话 / 控制台 / 皮肤 / 退出 |
| 说话 | 头顶冒气泡（CJK 字体光栅渲染），嘴巴同步张合 |
| 悬停穿透 | 光标不在桌宠上时，窗口对点击透明（不挡桌面） |

## 人物

对齐参考项目比例：总高 32 单位、头 8×8×8 与身体同宽、双层眼睛（眼白+瞳孔，
瞳孔随视线偏移）、动态嘴、独立鞋部、发帽+后发片、可选长发/裙装。
十二套预设：史蒂夫 / 小美（长发+裙装）/ 阿蓝 / 墨墨 / 像素猫（猫耳+尾巴+竖瞳）/ 机器人（天线+发光屏眼）/ Nemesis（蓝机器人：侧耳+红球天线+红晕+三色按钮）/ 霓霓（塞博几何姑娘：三角低多边形装配+肉色紧身衣+双马尾+悬浮三角+霓虹饰线）/ 薇拉（写实装甲姑娘：钴蓝全盔+暗色面甲发光杏眼+锥形颌甲+尖刺肩甲+高跟长靴，7.5 头身）/ 擎天（变形机器人：部件级变形三形态——站立机器人、睡觉变大卡车、移动变贴地掠行战斗机，擎天柱式红蓝涂装）/ 夜刀（哥特萝莉塔：眼罩+邪王真眼+双马尾+蕾丝蛋糕裙+绷带臂）/ 僵小宝（中国古典僵尸：清代石青官服+胸前补子+朝珠+顶戴花翎+额前黄符垂脸露眼+獠牙长指甲爪；走路=双脚并拢直挺跳跃无拉伸、睡觉=站立歪头、打招呼=左右摇摆、偶尔歪头卖萌、跳舞=脚下出现篝火堆绕火蹦跳两圈（缺省风格即绕篝火，其他皮肤缺省 disco）、办公=左右巡逻跳并说【巡逻中】、睡觉=站睡歪头/棺材入殓/立棺封棺三选一（缺省按 20/40/40 掷骰，AI 遥控 sleep 的 style=stand/coffin/stand_coffin 可指定；躺棺=跳起→棺材滑入→坐入→躺平→盖板滑回合棺；立棺=跳起→五板围立→闭眼放下→盖板贴符封棺→Zzz，唤醒双手击穿盖板两洞→盖板自飞走→散板倒放；棺内传出 Zzz）。

## 架构

- **桌宠进程**：winit + wgpu(DirectComposition 透明) + muda 菜单 + 自绘文字气泡
- **对话窗**：桌宠事件循环上的第二个窗口，egui-winit + egui-wgpu 手动集成
  （`src/chatwin.rs`）；首次呼出才创建，关闭只隐藏
- **控制台进程**：eframe/egui，经 127.0.0.1 随机端口 TCP 与引擎通信；断线自动重拉
- **为什么不是单进程多桌宠**（参考项目路线）：winit 0.30 每进程仅允许一个事件循环；
  进程隔离天然无冲突（一个循环带多个窗口没问题——对话窗就是这样挂上去的）

## 路线图

- [x] v0.1 透明窗口 + 程序动画 + 拖拽
- [x] v0.2 自由漫游 + 正面朝向 + 独立控制台
- [x] v0.3 人物重修(32u/表情/鞋/发型裙装) + 说话气泡 + 动作引擎(define/list/state) + exe/dll 双形态 + 悬停穿透
- [x] v0.3.x 十二皮肤 + 跳舞三风格 + 自主放养/召回 + 办公 + 托盘/自启/全局热键穿透 +
      设置与动作持久化 + 多显示器跟随 + 降帧息屏省电 + set_joint 关节级控制 +
      合成音效 + 用户肤色包（框架缺口全修）
