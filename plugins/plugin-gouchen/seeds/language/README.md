# language/——执行通道双壳预设与语言包（批次三 A 起）

本目录承载**执行通道（Entry.exec）的命令形态预设**与**语言包**（批次三 E
后门模板渲染的消费面）。

## 双壳预设（执行通道命令形态）

经 webshell 执行通道发命令时，命令在远端被谁解释取决于壳——同一动作在
两个平台要换命令文本，不是换引擎：

| 壳 | 命令形态约定 | 种子示例 |
|----|--------------|----------|
| Linux `sh` | 命令直发（`sh -c '<cmd>'` 形态由 webshell 本体决定，动作只写命令文本） | `priv-sweep-linux` / `strike-first-blood` |
| Windows `cmd` | 同上（`cmd /c` 由 webshell 本体决定） | `priv-sweep-windows` |

- 管道/重定向/`2>/dev/null` 等 shell 语法按壳写；引擎层只做渲染/编码/
  传输，不猜壳。
- 输出建议自带头尾截断（`| head -N` / `| more`）——执行通道输出按帽
  截断落档，长输出以现场响应为准。

## 语言包（批次三 E 最小三件 → 批次四 F 六包全集）

语言包 = `<lang>/bd.tmpl`（后门模板）+ `<lang>/gd.tmpl`（哨兵记录件模板，
批次四 E 起同目录双件）。全集六包：**php / asp / aspx / jsp / python /
node**（批次三最小集 php/asp/aspx；批次四 F 补 jsp/python/node 三件）。

**Go 缝（schema 预留声明位，本期不实现）**：gouchen 语言包消费脚本解释
形态模板（文本渲染），编译语言落二进制臂属异构问题——包 schema 预留
二进制形态臂声明位不落实现；`lang_list` 输出恒带 `reserved.go` 注记，
go 不进哨兵扩展映射，bd_deploy/asset_push 对 go 诚实报无模板/无扩展映射。

`bd_deploy` 渲染模板（占位符契约
**只认 `{pass}`**，其余占位符 loud 拒）后 base64 经执行通道写入落点，再
探活回读首 16 字节比对确认。

### 哨兵语言包（批次四 E 落地，六包全集同构）

`<lang>/gd.tmpl`（哨兵记录件模板，与 bd.tmpl 同目录约定、不同文件名不同
标记）。`asset_push` 渲染（占位契约 **`__GCRULES_EMBED__` + 
`__GCEVENTS_EMBED__` 两枚单行字面量位**，转义按语言表——php/python/node
单引号字面量、asp VB 双写、aspx/jsp 双引号字面量；模板含 `{pass}` =
误用后门模板 loud 拒）后**本机直写** + 读回字节比对探活（防守翼不走红
执行通道）。运行时协议：命中即追加 JSONL 事件行到哨兵同目录
`<文件名>.events.jsonl`；命中规则且 mode=block 时 403——**记录+阻断两档**；
输出包裹 `GCSDS`…`GCSDE`（同构不同标记）。本目录模板是**最小演示桩**：
现场按目标语言/服务器面改写，引擎只管渲染/写入/探活，不猜运行时能力。

模板协议（三件一致）：
- `k` = 口令（渲染后的 `{pass}`），`c` = 命令文本；
- 输出包裹 `GCBDS`…`GCBDE`——`entry_exec` 以 `out_prefix=GCBDS` /
  `out_suffix=GCBDE` 切取执行输出；
- 口令不符返回 404（探活误撞不泄形态）。

本目录模板是**最小演示桩**：现场按目标语言版本/禁用函数面改写（如
`shell_exec` 被禁换 `exec`/反引号/proc_open 家族），引擎只管渲染/写入/
探活，不猜运行时能力。

### 回连执行件语言包（cs.tmpl——反弹 shell 投放件，CS 臂消费）

`<lang>/cs.tmpl`（与 bd/gd 同目录约定、第三种文件名）。flag 只是打榜的
一种方式：靶站无得分物可取时，交付物 = 一个可操作的反弹 shell——本模板
就是回连执行件（GC1 协议），`cs_render` 渲染产出文本、`cs_launch` 两种
投放形态（http-drop 上传面投送+触发 / exec-drop 执行通道写入+脱管拉起）
送到目标侧，执行件回连本机 `cs_listen` 监听面入册会话。

占位符契约 **恰好三枚 `{callback_host}` `{callback_port}` `{token}`**
（缺一枚/多一枚 loud 拒——渲染器 `cs_render_template` 单一真相源；值域
校验在引擎层：host 无引号/空白/花括号，token `8..=64` 字母数字 `_-`）。
渲染产物字节帽 4KB（exec-drop base64 后须进执行通道命令帽）。

在册八包（投放形态表 `CS_LANG_LAUNCH` 单一真相源，`lang_list.cs_modes`
投影）：php（http-drop+exec-drop）/ jsp / asp / aspx（http-drop——Web
容器解析运行）/ python / node / bash / powershell（exec-drop——进程形态）。
bash 包点名 bash 解释器（`/dev/tcp` 回连是 bash 方言——dash 无此能力）；
asp 包是「触发面 + 本体」复合形态：VBScript 读自身源码摘标记行
（`<!--GC_PS_BEGIN-->`）尾部写临时 .ps1 脱管拉起——尾部与
powershell/cs.tmpl 同源逐字（种子门禁测试钉住字节相等）。

协议纪律（执行件侧，与引擎监听面 `engine::cshell` 对偶）：
- 回连即发问候行 `GC1 <token> <identity>\n`（token 常时比对——监听面
  不被扫描器白嫖；identity 单行）；
- 控制面每命令一行下发；执行件回结果帧 `GC2 <exit> <len>\n` + len 字节
  输出（长度前缀切帧——输出正文不带协议标记，命令输出再像协议也不会
  误切）；输出自帽 65536 字节；
- 监听侧断链（EOF）即退；空转 300 秒自退。

HTTP 触发包（php/jsp/asp/aspx）先回固定长度确认体 `GCOK` 再回连——
触发请求不等回连（`stager_ack` 之外，会话是否建立以 `cs_wait` 为准）。
本目录模板是**最小演示桩**：现场按目标语言/禁用函数/出网策略改写，引擎
只管渲染/投放/会话，不猜目标侧运行时能力。
