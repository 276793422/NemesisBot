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
