#!/usr/bin/env node
/**
 * verify-mock-llm.mjs — UI 验证用的最小 OpenAI 兼容 mock LLM。
 *
 * 行为（确定性、零外部依赖）：
 *   - POST /v1/chat/completions
 *     · 按「最后一条 user 消息的路由标记」分派（e2e specs 与旧脚本共用）：
 *         - 最后一条消息 role=tool        → 最终文本回复（工具轮次收尾）
 *         - 最后一条 user 含 E2E_WF_GEN   → workflow 工具调用（action=create）
 *           （definition 为一份合法的 cron+http+llm 小工作流，过 DAG 校验）
 *         - 最后一条 user 含 E2E_TOOL_EXEC → exec 工具调用（审批卡 e2e 用；
 *           命令含 E2E_APPROVAL_MARKER，由 e2e workspace 的安全 ask 规则拦审批）
 *         - 最后一条 user 含 E2E_TOOL_SPAWN(2) → spawn 工具调用（background=true，
 *           子代理胶囊视觉自测用；SPAWN2 先于 SPAWN 判——子串包含关系）
 *         - 最后一条 user 含 E2E_TOOL_MESSAGE → message 工具调用（中途回复
 *           接线 e2e 用；EMPTY 后缀变体 = 工具结果回来后回空正文终答，验证
 *           空终局收作终局；普通变体回非空终答）
 *         - 最后一条 user 含 E2E_TOOL_MULTI → 多工具轮（2026-11-26 scroll-follow
 *           E2E 用）：连续 MULTI_TOOL_ROUNDS 次 sleep 调用再终答——live 时间线
 *           多轮展开，轮末折叠是大幅净收缩（复现 HOOK 场景收缩幅度；
 *           单工具轮收缩≈0 测不到目标场景）
 *         - 最后一条 user 含 E2E_SLOW     → 慢速臂：延迟 20s 再文本回复
 *           （bg 子代理任务文本含此标记 → 子代理运行 ~20s，给 UI 截图留窗口）
 *         - 请求含 E2E_STEER_CONTRACT     → 插话专轮回应（2026-11-21 插话
 *           专轮批）：延迟 ~5s 纯文本收口（中间回应即时出站，非终答）
 *         - 请求含 E2E_STEER_RESUME       → 续跑轮终答（延迟 STEER_RESUME_MS
 *           默认 4s——收口回应帧与终局帧之间的 live 成对窗口）
 *         - 最后一条 user 含 E2E_MD_ECHO → 回显臂（markdown-link-boundary e2e
 *           用）：原样回显 marker 之后的内容（trim 首尾空白，不做改写）——
 *           assistant 气泡渲染管线的 URL/路径识别边界验收需要模型输出一份
 *           确定的 markdown 样例；显式回显请求优先于下方各 marker 臂
 *         - 其余                          → 纯文本直答（E2E_MOCK_TEXT_REPLY 前缀）
 *     · 请求体 stream===true → 同样内容改走 SSE chunk 流（delta 拼接 + 终态帧
 *       + [DONE]），验证 gateway 侧流式聚合链路（stream_util::collect_stream_response）
 *   - GET  /v1/models → 模型列表
 *
 * 证据面：每收到一次请求，把「messages 里是否含 Workflow Editor Session
 * 注入区」与「是否含 Open Files (client-reported) 注入节（I5 上下文文件）」
 * 追加写进 --evidence 文件（V4/I5 验证 = 后端注入链真实生效）。
 *
 * 用法：node scripts/verify-mock-llm.mjs [--port 18901] [--evidence <file>]
 *       node scripts/verify-mock-llm.mjs --self-test   （帧判定回归钉，不监听端口）
 */

import http from 'node:http'
import fs from 'node:fs'

const args = process.argv.slice(2)
function argOf(flag, dflt) {
  const i = args.indexOf(flag)
  return i >= 0 && args[i + 1] ? args[i + 1] : dflt
}
const PORT = Number(argOf('--port', '18901'))
const EVIDENCE = argOf('--evidence', null)

// 合法定义（与 capabilities.rs 声明的 config 键一致；cron = schedule 键）
const DEFINITION = {
  name: 'mock-news-summary',
  description: '每日新闻摘要（UI 验证 mock 生成）',
  version: '1.0.0',
  triggers: [{ trigger_type: 'cron', config: { schedule: '0 9 * * *' } }],
  nodes: [
    { id: 'fetch_news', node_type: 'http', config: { url: 'https://example.invalid/news', method: 'GET' } },
    { id: 'summarize', node_type: 'llm', config: { prompt: '总结以下内容：{{fetch_news}}' } },
  ],
  edges: [{ from_node: 'fetch_news', to_node: 'summarize' }],
  variables: {},
  metadata: {},
}

// 审批 e2e 的工具调用载荷：echo 命令真实可执行（批准后跑得通），命令串含
// E2E_APPROVAL_MARKER——e2e workspace 安全配置对该子串配 ask 规则。
// ⚠️ 不带 `cmd /c` 前缀：命令守卫（Layer 2）的危险模式 cmd_c 无条件拦
// `cmd /c ...`，拦截发生在 ABAC ask 规则评估之前（审批弹窗永不出现实录）。
// exec 工具执行时自会包 cmd /C，安全管线只看命令参数原文。
const APPROVAL_COMMAND = 'echo E2E_APPROVAL_MARKER_OK'

const TEXT_REPLY = 'E2E_MOCK_TEXT_REPLY：这是 mock 模型的确定性直答回复。'

// 慢速臂延迟（E2E_SLOW 标记）：bg 子代理任务文本含标记 → 延迟应答，
// 子代理保持 running（缺省 20s，给子代理胶囊视觉自测留截图窗口）。
// R6160 起 e2e global-setup 缺省钉 15s：background spawn 走 continuation
// park（turn 存活 = 子代理时长），窗口过长会把后续 spawn 全部串行推迟。
const SLOW_MS = Number(process.env.E2E_SLOW_MS ?? 20_000)

// 慢速工具臂（E2E_SLOW_TOOL 标记，2026-11-20 插话打断感修复 GUI 自测）：
// 延迟应答 + sleep 工具调用 → 多轮 turn。⚠️ 机制注记（2026-11-21 插话
// 专轮批改版）：check_steer_skip_batch 让路机制已全移除——已下发的工具
// 批次恒执行，sleep 在无插话与有插话两流里都真执行（3s）；插话在轮边界
// （sleep 完成后、返回前）被 claim 进插话专轮，contract marker 路由见下。
const SLOW_TOOL_MS = Number(process.env.SLOW_TOOL_MS ?? 8_000)
// sleep 工具时长（slow_tool 臂）：默认 3s；wip-resume.spec 传大值（如 12s）
// 拉宽「tool_start 已落盘 → sleep 进行中」的硬杀窗口，保证 taskkill 落在
// 工具执行期而非工具结束后。
const SLOW_TOOL_SLEEP_SECS = Number(process.env.SLOW_TOOL_SLEEP_SECS ?? 3)

// 多工具轮臂（E2E_TOOL_MULTI 标记，2026-11-26 scroll-follow E2E）：连续
// MULTI_TOOL_ROUNDS 次 sleep 调用再终答。目的：live 时间线多轮展开（每轮
// think 卡 + 工具行），轮末折叠换装是大幅净收缩——scroll-follow.spec 用它
// 保证「轮末收缩杀 follow」场景在 app 级真实发生（单工具轮 live 与折叠
// 形态高度相当，净收缩≈0，旧守卫吃不到 killing sample = 测试空洞）。
// 每轮延迟 MULTI_ROUND_MS 让 live 行真实逐拍长出；sleep 1s LOW 风险免审批。
// MULTI_TOOL_ROUNDS 缺省 12：live 时间线每轮只长 ~24px（实测），轮末折叠
// 的净收缩量 = live 展开高度 −（折叠单行 + 终答气泡），轮数不够收缩量
// 进不了 ≥100px 闸；scroll-follow.spec 配合种子消息把对话垫到溢出后，sh
// 才反映收缩（内容不满一屏时 scrollHeight 恒 = clientHeight，收缩对 sh
// 不可见——2026-11-26 实测两轮全在视口内的教训）。
const MULTI_TOOL_ROUNDS = Number(process.env.MULTI_TOOL_ROUNDS ?? 12)
const MULTI_ROUND_MS = Number(process.env.MULTI_ROUND_MS ?? 1_200)
const MULTI_SLEEP_SECS = Number(process.env.MULTI_SLEEP_SECS ?? 1)

// 插话专轮回应延迟（2026-11-21 插话专轮批）：contract marker 路由——专轮
// 请求含 [E2E_STEER_CONTRACT]（尾部 system 注入，每阶段轮重建）。延迟应答
// 给 live 时间线注记行 + 回应行的成对渲染留确定性截图窗口；纯文本回应 =
// 阶段收口（steer_response 瞬态帧即时出站，非终答）。
const STEER_REPLY_MS = Number(process.env.STEER_REPLY_MS ?? 5_000)
// 续跑轮延迟（2026-11-21 e2e 截图窗口）：收口回应帧（steer_response）与
// 终局回复帧之间的 live 时间线成对窗口 = 本延迟——0 则两帧同秒到达，
// Playwright 轮询窗（~100ms）永远赶不上 live 成对态。
const STEER_RESUME_MS = Number(process.env.STEER_RESUME_MS ?? 4_000)

// 渐进 SSE（2026-11-25 插话中间过程显示效果演示；env 门控默认 0 = 原行为
// 逐字节不变——整段延迟后一次性发完）。>0 时 steer_reply 的 SSE 按本间隔
// 逐帧写出，给前端「插话正文预览卡」留可见的增长窗口。
const STEER_STREAM_CHUNK_MS = Number(process.env.STEER_STREAM_CHUNK_MS ?? 0)
// 正文拆片数（默认 3 等分 = 原行为；演示设更大值让预览逐段长出）。
const STEER_STREAM_CHUNKS = Number(process.env.STEER_STREAM_CHUNKS ?? 0)
// 追加回应文本（默认空串 = STEER_REPLY_TEXT 逐字节不变；e2e 断言全是
// toContainText 子串形态，追加安全——演示用更长文本让预览卡有内容可长）。
const STEER_REPLY_EXTRA = process.env.STEER_REPLY_EXTRA ?? ''

// message 工具中途回复臂（2026-12-07 接线批 e2e）：首轮回 message 工具调用
//（工具行 + 绿色时间线段 + 💬 徽标的活体验证载荷），工具结果回来后按变体
// 收尾——普通变体回非空终答（中途回复与终局各归各载体）；EMPTY 变体回空
// 正文终答（空终局收作终局拍板：中途回复文本直接成为正式终局，不 nudge）。
const MESSAGE_MID_TEXT = 'E2E_MID_REPLY_TEXT：阶段性快报——构建已通过（12/14 用例绿），继续跑部署验证。'
// 收尾轮延迟（2026-12-07 接线批 e2e 截图窗口）：中途回复实时帧与终局帧
// 之间的 live 绿色段可见窗口 = 本延迟——0 则两帧同秒到达，Playwright 轮询
// 窗赶不上 live 态（RESUME 零延迟 ~20ms 的同族教训）。
const MESSAGE_FINAL_MS = Number(process.env.MESSAGE_FINAL_MS ?? 4_000)

// 回显臂（markdown-link-boundary e2e）：最后一条 user 文本形如
// `E2E_MD_ECHO\n<载荷>` → 载荷原样成为回复正文（trim 首尾空白）。bubble 渲染
// 管线的链接识别是纯前端逻辑，验收只需要一份确定的模型输出——回显让 spec
// 单点持有样例文本，不在 mock 里存第二份。
// marker 缺席（路由面不会发生，防御臂）→ 退罐头直答。
const MD_ECHO_MARKER = 'E2E_MD_ECHO'
function mdEchoReply(body) {
  const text = lastUserText(body)
  const i = text.indexOf(MD_ECHO_MARKER)
  if (i < 0) return TEXT_REPLY
  return text.slice(i + MD_ECHO_MARKER.length).trim()
}

// 子代理胶囊视觉自测的 spawn 任务文本（含 E2E_SLOW 标记 → 子代理 LLM
// 调用走慢速臂，注册表 running 行维持 ~20s；两条任务文本可区分）。
const SPAWN_TASKS = {
  spawn_tool: 'E2E_SLOW 子代理胶囊视觉验证任务一：长任务深度分析与结论汇总',
  spawn_tool_2: 'E2E_SLOW 子代理胶囊视觉验证任务二：全量回归测试编排与结果评审',
}

function lastRole(body) {
  const msgs = body?.messages
  if (!Array.isArray(msgs) || msgs.length === 0) return null
  return msgs[msgs.length - 1]?.role ?? null
}

// 幻影通告复现（2026-11-21）：找最后一条带 tool_calls 的 assistant 消息的
// 工具名——同一 turn 内区分「bg_start 已返回（该挂 sleep 保 busy）」和
// 「sleep 已返回（该收尾）」两个工具阶段。
function lastToolCallName(body) {
  const msgs = body?.messages ?? []
  for (let i = msgs.length - 1; i >= 0; i--) {
    const m = msgs[i]
    if (m?.role === 'assistant' && Array.isArray(m?.tool_calls) && m.tool_calls.length > 0) {
      return m.tool_calls[m.tool_calls.length - 1]?.function?.name ?? null
    }
  }
  return null
}

// BUG-20261225-005（BUG-20261220-018 同款误判类）：快照帧判定用全帧形态
// （前缀+后缀字节锚）——纯前缀/包含性会把以标签开头的真实用户指令误剥/
// 误跳；gateway 三个构造点全为纯全包独立消息，全帧匹配零漏剥。
function isReminderFrame(content) {
  const s = String(content ?? '')
  return (
    s.trimStart().startsWith('<system-reminder>') && s.trimEnd().endsWith('</system-reminder>')
  )
}

function lastUserText(body) {
  // R6160 实录修复：提示词稳定前缀拆分（f67169301）后，时间/环境/模式
  // 快照以 user 角色 `<system-reminder>` 帧追加在任务文本**之后**——裸取
  // 最后一条 user 会让所有 marker 路由（exec/spawn/slow_tool/bg/…）全部
  // 落 text 直答（16 spec 连锁假红实录）。从尾向头跳过纯 reminder 帧，
  // 取最近一条真实用户指令（帧判定见 isReminderFrame）。
  const msgs = (body?.messages ?? []).filter(
    (m) => m?.role === 'user' && !isReminderFrame(m.content),
  )
  const last = msgs[msgs.length - 1]
  if (!last) return ''
  return typeof last.content === 'string' ? last.content : JSON.stringify(last.content ?? '')
}

// 插话专轮 marker 扫描（2026-11-21 插话专轮批）：contract/RESUME 都是
// 尾部 system 注入（不落盘、每阶段轮重建），lastUserText 看不到——扫全
// 消息体序列化文本。
function bodyHasMarker(body, marker) {
  return JSON.stringify(body?.messages ?? []).includes(marker)
}

const STEER_REPLY_TEXT =
  'E2E_STEER_ACK：插话已收到，边界说明已纳入后续处理（中间回应，主线继续）。' + STEER_REPLY_EXTRA
const STEER_RESUME_TEXT = 'E2E_STEER_MAIN_DONE：主线任务已完成（插话已消化后继续收尾）。'

function routeRequest(body0) {
  // R6160 实录修复三：提示词稳定前缀拆分（f67169301）后，时间/环境/模式
  // 快照以 user 角色 `<system-reminder>` 帧追加在消息序列**尾部**——裸
  // lastRole / lastUserText / 「最后一条 user 之后的 tool 计数」全部被
  // reminder 帧劫持（16 spec 连锁假红根：exec 续轮循环、审批卡永不来、
  // multi 计数清零同源）。入路由先剥尾部 reminder 帧，恢复拆分前的消息
  // 视图；下游既有路由逻辑零改动。
  const msgs0 = body0?.messages ?? []
  let end = msgs0.length
  while (end > 0 && msgs0[end - 1]?.role === 'user' && isReminderFrame(msgs0[end - 1]?.content)) {
    end -= 1
  }
  const body = end === msgs0.length ? body0 : { ...body0, messages: msgs0.slice(0, end) }
  if (lastRole(body) === 'tool') {
    // 多工具轮（2026-11-26 scroll-follow E2E）：本 turn（最后一条 user 之后）
    // 的工具结果攒满 MULTI_TOOL_ROUNDS 个才收尾直答，否则继续回 sleep 调用。
    // ⚠️ 必须只数最后一条 user 之后的 tool 消息——跨 turn 历史里上一轮的
    // tool 结果混进来会把下一轮的计数直接灌满（实录：turn 2 秒收尾、收缩
    // 场景失真）。
    if (bodyHasMarker(body, 'E2E_TOOL_MULTI')) {
      const msgs = body?.messages ?? []
      let lastUser = -1
      for (let i = msgs.length - 1; i >= 0; i--) {
        if (msgs[i]?.role === 'user') {
          lastUser = i
          break
        }
      }
      const toolResults = msgs.slice(lastUser + 1).filter((m) => m?.role === 'tool').length
      return toolResults >= MULTI_TOOL_ROUNDS ? 'final' : 'multi_tool'
    }
    // 幻影通告复现（2026-11-21）：同 turn 两工具阶段按最后 tool_call 名分派。
    if (bodyHasMarker(body, 'E2E_PHANTOM_BG')) {
      const name = lastToolCallName(body)
      if (name === 'background_start') return 'phantom_sleep'
      if (name === 'sleep') return 'phantom_final'
    }
    // message 中途回复收尾（2026-12-07 接线批）：工具结果回来后按变体——
    // EMPTY 判先（'E2E_TOOL_MESSAGE_EMPTY' 含 'E2E_TOOL_MESSAGE' 子串）。
    if (bodyHasMarker(body, 'E2E_TOOL_MESSAGE')) {
      return bodyHasMarker(body, 'E2E_TOOL_MESSAGE_EMPTY') ? 'message_final_empty' : 'message_final'
    }
    return 'final'
  }
  // 幻影通告修复验收（2026-11-21）：忙时通告走 stash → 轮边界合并注入，
  // 注入内容带单一真相源框注前缀 [系统通告]（inbox::frame_merged_notices）。
  // 模型在此 LLM 调用里看到框注 → mock 自证回复 MERGED_SEEN（修复正路）。
  const mergedText = lastUserText(body)
  if (mergedText.includes('[系统通告]') && mergedText.includes('Background job #'))
    return 'phantom_notice_merged'
  // 幻影通告回归签名（2026-11-21）：通告文本【不带框注】直接成为最后一
  // 条 user 消息 = 通告被物化成 user 身份开幻影轮（修复前旧行为）。mock
  // 回 GHOST_TURN_SEEN 自证，驱动侧断言输出里不出现该字样。
  // 必须先于 E2E_PHANTOM_BG marker 臂（幻影轮历史里同样含 marker 文本）。
  const ghostText = lastUserText(body)
  if (ghostText.includes('Background job #')) return 'phantom_ghost'
  // 插话专轮路由（2026-11-21）：marker 扫描先于 lastUserText 各臂——
  // RESUME 只在阶段关后出现（与 contract 互斥），先判谁都不冲突。
  if (bodyHasMarker(body, '[E2E_STEER_RESUME]')) return 'steer_resume'
  if (bodyHasMarker(body, '[E2E_STEER_CONTRACT]')) return 'steer_reply'
  const text = lastUserText(body)
  // 回显臂先于下方全部 user 文本 marker 判——回显载荷里出现别的 marker
  // 字样（样例文本本身）不得把它抢去工具臂/慢速臂。
  if (text.includes(MD_ECHO_MARKER)) return 'md_echo'
  if (text.includes('E2E_WF_GEN')) return 'wf_create'
  // 幻影通告复现阶段 1（新 turn，marker 在场）：background_start 起短命任务。
  if (text.includes('E2E_PHANTOM_BG')) return 'phantom_bg'
  // write_file 工具臂（2026-12-30 rewind toast e2e）：真实文件写轮。
  if (text.includes('E2E_TOOL_WRITE')) return 'write_tool'
  if (text.includes('E2E_TOOL_EXEC')) return 'exec_tool'
  // message 中途回复首臂（2026-12-07 接线批）：EMPTY 判先（子串包含）。
  if (text.includes('E2E_TOOL_MESSAGE_EMPTY')) return 'message_tool'
  if (text.includes('E2E_TOOL_MESSAGE')) return 'message_tool'
  // SPAWN2 必须先于 SPAWN 判——'E2E_TOOL_SPAWN2' 包含 'E2E_TOOL_SPAWN' 子串。
  if (text.includes('E2E_TOOL_SPAWN2')) return 'spawn_tool_2'
  if (text.includes('E2E_TOOL_SPAWN')) return 'spawn_tool'
  // spawn 后主代理续轮（R6160 实录修复）：spawn 工具结果以 user 角色回灌
  // （lastUserText =「Spawned subagent (id: …) for task: <任务文本>」）——
  // 含 E2E_SLOW 子串但不是子代理请求本身；不在此分流会让主代理续轮也吃
  // slow_text 延迟：turn 收尾拖到 SLOW_MS（=子代理完成时刻），罐头回复
  // 迟到 → busy 中发第二条消息被前端转 steer（CI 快照实证「[steer]
  // E2E_TOOL_SPAWN2」）/ 等 idle 则多任务并列永不重叠。罐头直答 =
  // detached 流设计时序（spec 注解：spawn 后主代理落罐头回复）。
  if (text.includes('Spawned subagent')) return 'text'
  // 后台进程实时输出视觉自测（2026-11-06）：background_start 起慢输出进程
  // （BGSTREAM 流式输出器每秒两行、持续 ~10min），tail/列表/详情三态有
  // 实时数据可看。
  // BIG 必须先于 BG 判——'E2E_TOOL_BG_BIG' 包含 'E2E_TOOL_BG' 子串（同
  // SPAWN2/SPAWN 先例）。BIG = 大输出命令（~680KB > 256KB 环形缓冲），
  // 边角 spec 验证丢弃徽标与 tail 起点语义；秒级跑完自终，steerable=false。
  if (text.includes('E2E_TOOL_BG_BIG')) return 'bg_tool_big'
  if (text.includes('E2E_TOOL_BG')) return 'bg_tool'
  // MULTI4 必须先于 SLOW_TOOL/SLOW 判——独立标记无子串冲突，但保持工具臂
  // 聚簇。首轮（最后一条 user 即任务文本）在此进入 multi_tool。
  if (text.includes('E2E_TOOL_MULTI')) return 'multi_tool'
  // SLOW_TOOL 必须先于 SLOW 判——'E2E_SLOW_TOOL' 包含 'E2E_SLOW' 子串。
  if (text.includes('E2E_SLOW_TOOL')) return 'slow_tool'
  if (text.includes('E2E_SLOW')) return 'slow_text'
  return 'text'
}

function recordEvidence(body) {
  if (!EVIDENCE) return
  const text = JSON.stringify(body?.messages ?? [])
  const hasSection = text.includes('Workflow Editor Session')
  const hasCapabilities = text.includes('action=capabilities') || text.includes('node_type')
  const hasTargetYaml = text.includes('trigger_type')
  const hasOpenFiles = text.includes('Open Files (client-reported)')
  // wip 侧车注入节（2026-11-22 批二 A 验收）：LLM 请求是否携带
  // 「Interrupted Turn Scene（中断现场恢复）」瞬态节——wip-resume.spec
  // 据此断言中断现场真进了 LLM 请求（后端注入链真实生效）。
  const hasWipScene = text.includes('Interrupted Turn Scene')
  // 项目附加目录（2026-12-08）：检查 # Environment 快照里的 extra_dirs 注入节，
  // 供 extra-dirs-visibility-visual.spec 端到端核对真实网关请求体与缓存边界。
  const hasExtraDirs = text.includes('extra_dirs (')
  const line = `${new Date().toISOString()} last_role=${lastRole(body)} route=${routeRequest(body)} wf_edit_section=${hasSection} yaml_like=${hasTargetYaml} caps_like=${hasCapabilities} open_files=${hasOpenFiles} wip_scene=${hasWipScene} extra_dirs=${hasExtraDirs} msgs=${(body?.messages ?? []).length}\n`
  try {
    fs.appendFileSync(EVIDENCE, line)
  } catch {
    /* 证据文件写不进不影响服务 */
  }
  // 把完整请求 dump 下来（V4/V8/I5/extra_dirs 人工核对注入内容）
  if (hasSection || hasOpenFiles || hasWipScene || hasExtraDirs) {
    try {
      fs.writeFileSync(EVIDENCE.replace(/\.log$/, '.last-request.json'), JSON.stringify(body, null, 2))
    } catch {
      /* ignore */
    }
  }
}

// 纯文本直答回复载荷（幻影通告复现剧本用）。
function textReply(base, content) {
  return {
    ...base,
    choices: [
      { index: 0, message: { role: 'assistant', content }, finish_reason: 'stop' },
    ],
    usage: { prompt_tokens: 200, completion_tokens: 30, total_tokens: 230 },
  }
}

function messagePayload(route, body) {
  const base = {
    id: `chatcmpl-mock-${route}`,
    object: 'chat.completion',
    created: Math.floor(Date.now() / 1000),
    model: body?.model ?? 'mock/test-1',
  }
  if (route === 'final') {
    return {
      ...base,
      choices: [
        {
          index: 0,
          message: {
            role: 'assistant',
            content: TEXT_REPLY,
          },
          finish_reason: 'stop',
        },
      ],
      usage: { prompt_tokens: 800, completion_tokens: 60, total_tokens: 860 },
    }
  }
  // write_file 工具臂（2026-12-30 rewind toast e2e）：真实文件写轮——
  // checkpoint 声明面 + JSON 快照全链路，供回退逐文件计数断言
  // （「文件回滚：写 X / 删 Y」）。工具结果回来 → 通用 final 直答。
  if (route === 'write_tool') {
    return {
      ...base,
      choices: [
        {
          index: 0,
          message: {
            role: 'assistant',
            content: null,
            tool_calls: [
              {
                id: 'call_mock_write_file',
                type: 'function',
                function: {
                  name: 'write_file',
                  arguments: JSON.stringify({
                    path: 'e2e-rewind-target.txt',
                    content: 'E2E_REWIND_TOAST_TARGET：回退逐文件计数验证目标文件。\n',
                  }),
                },
              },
            ],
          },
          finish_reason: 'tool_calls',
        },
      ],
      usage: { prompt_tokens: 300, completion_tokens: 40, total_tokens: 340 },
    }
  }
  // 回显臂（markdown-link-boundary e2e）：marker 之后的内容原样回显。
  if (route === 'md_echo') return textReply(base, mdEchoReply(body))
  // 插话专轮回应（2026-11-21 插话专轮批）：纯文本 = 阶段收口（中间回应
  // 即时出站 steer_response 瞬态帧，落注记轮 work 键；非终答——随后注入
  // RESUME 续跑）。
  if (route === 'steer_reply') {
    return {
      ...base,
      choices: [
        {
          index: 0,
          message: { role: 'assistant', content: STEER_REPLY_TEXT },
          finish_reason: 'stop',
        },
      ],
      usage: { prompt_tokens: 600, completion_tokens: 50, total_tokens: 650 },
    }
  }
  // 续跑轮（2026-11-21 插话专轮批）：RESUME 提醒在场的即时终答——外层
  // 主线无缝收尾。
  if (route === 'steer_resume') {
    return {
      ...base,
      choices: [
        {
          index: 0,
          message: { role: 'assistant', content: STEER_RESUME_TEXT },
          finish_reason: 'stop',
        },
      ],
      usage: { prompt_tokens: 700, completion_tokens: 55, total_tokens: 755 },
    }
  }
  // ── 幻影通告复现剧本（2026-11-21）──
  // 阶段 1（新 turn，marker 在场）：background_start 起短命后台任务
  //（~3s 自终，ping 睡眠形态——waitfor/choice 坑位同 bg_tool 注记）。
  if (route === 'phantom_bg') {
    return {
      ...base,
      choices: [
        {
          index: 0,
          message: {
            role: 'assistant',
            content: null,
            tool_calls: [
              {
                id: 'call_mock_phantom_bg',
                type: 'function',
                function: {
                  name: 'background_start',
                  arguments: JSON.stringify({
                    command:
                      'for /l %i in (1,1,3) do @(echo PHANTOMJOB-%i& ping -n 1 -w 1000 127.0.0.1>nul 2>&1)& ver>nul',
                  }),
                },
              },
            ],
          },
          finish_reason: 'tool_calls',
        },
      ],
      usage: { prompt_tokens: 300, completion_tokens: 40, total_tokens: 340 },
    }
  }
  // 阶段 2（bg_start 结果回来）：sleep 12 保主轮 busy——覆盖后台任务退出
  // 时刻（~3s），完成通告此刻到达 → busy 闸 → 排队 + 回执。
  if (route === 'phantom_sleep') {
    return {
      ...base,
      choices: [
        {
          index: 0,
          message: {
            role: 'assistant',
            content: null,
            tool_calls: [
              {
                id: 'call_mock_phantom_sleep',
                type: 'function',
                function: {
                  name: 'sleep',
                  arguments: JSON.stringify({ seconds: 12 }),
                },
              },
            ],
          },
          finish_reason: 'tool_calls',
        },
      ],
      usage: { prompt_tokens: 300, completion_tokens: 40, total_tokens: 340 },
    }
  }
  // 阶段 3（sleep 结果回来）：主轮收尾。此后排队通告被 claim → 幻影轮。
  if (route === 'phantom_final') {
    return textReply(base, 'PHANTOM_MAIN_DONE：主线 turn 已收尾。')
  }
  // 幻影轮回归签名（通告物化成 user 消息开的新轮）：自证回复带通告原文前
  // 70 字。修复后此臂不应再触发——触发即幻影通告复发。
  if (route === 'phantom_ghost') {
    const head = lastUserText(body).slice(0, 70).replace(/\s+/g, ' ')
    return textReply(base, `PHANTOM_GHOST_TURN_SEEN: ${head}`)
  }
  // 修复正路（忙时 stash → 轮边界合并注入）：模型在主轮内看到 [系统通告]
  // 框注 → 自证回复带通告原文前 70 字，终答收尾（不开新轮）。
  if (route === 'phantom_notice_merged') {
    const head = lastUserText(body).slice(0, 70).replace(/\s+/g, ' ')
    return textReply(base, `PHANTOM_NOTICE_MERGED_SEEN: ${head}`)
  }
  if (route === 'wf_create') {
    return {
      ...base,
      choices: [
        {
          index: 0,
          message: {
            role: 'assistant',
            content: null,
            tool_calls: [
              {
                id: 'call_mock_1',
                type: 'function',
                function: {
                  name: 'workflow',
                  arguments: JSON.stringify({ action: 'create', definition: DEFINITION }),
                },
              },
            ],
          },
          finish_reason: 'tool_calls',
        },
      ],
      usage: { prompt_tokens: 500, completion_tokens: 120, total_tokens: 620 },
    }
  }
  // 慢速工具臂（插话 GUI 自测）：延迟应答 + sleep 工具调用（LOW 风险免
  // 审批）→ 多轮 turn。sleep 真执行 3s（让路机制已移除）；轮边界 claim
  // 进插话专轮（steer_reply 臂）。轮 2 尾部 role=tool → final 直答
  // （无插话基线流）。
  if (route === 'slow_tool') {
    return {
      ...base,
      choices: [
        {
          index: 0,
          message: {
            role: 'assistant',
            content: null,
            tool_calls: [
              {
                id: 'call_mock_slow_sleep',
                type: 'function',
                function: {
                  name: 'sleep',
                  // gateway 主 loop 的 sleep 工具 schema 单一真相源 =
                  // loop_tools/misc.rs SleepTool::parameters()（required
                  // seconds，数值秒；BUG-20261112-107 已删 duration 死别名，
                  // execute 只读 seconds）。传 duration 会撞 args 校验失败
                  // 回灌（校验在 ToolEventHook 之前 → 无工具事件无工具行，
                  // 轮 2 请求尾部 role=tool 走 instant final 臂）。
                  arguments: JSON.stringify({ seconds: SLOW_TOOL_SLEEP_SECS }),
                },
              },
            ],
          },
          finish_reason: 'tool_calls',
        },
      ],
      usage: { prompt_tokens: 300, completion_tokens: 40, total_tokens: 340 },
    }
  }
  // 多工具轮（2026-11-26 scroll-follow E2E）：与 slow_tool 同形态（sleep
  // LOW 风险免审批），差异只在轮数——由 routeRequest 按工具结果计数决定
  // 继续/收尾。call id 带序号（每轮唯一，gateway 去重安全）。
  if (route === 'multi_tool') {
    const k = (body?.messages ?? []).filter((m) => m?.role === 'tool').length
    return {
      ...base,
      choices: [
        {
          index: 0,
          message: {
            role: 'assistant',
            content: null,
            tool_calls: [
              {
                id: `call_mock_multi_sleep_${k + 1}`,
                type: 'function',
                function: {
                  name: 'sleep',
                  arguments: JSON.stringify({ seconds: MULTI_SLEEP_SECS }),
                },
              },
            ],
          },
          finish_reason: 'tool_calls',
        },
      ],
      usage: { prompt_tokens: 300, completion_tokens: 40, total_tokens: 340 },
    }
  }
  if (route === 'exec_tool') {
    return {
      ...base,
      choices: [
        {
          index: 0,
          message: {
            role: 'assistant',
            content: null,
            tool_calls: [
              {
                id: 'call_mock_exec',
                type: 'function',
                function: {
                  name: 'exec',
                  arguments: JSON.stringify({ command: APPROVAL_COMMAND }),
                },
              },
            ],
          },
          finish_reason: 'tool_calls',
        },
      ],
      usage: { prompt_tokens: 300, completion_tokens: 40, total_tokens: 340 },
    }
  }
  // message 工具调用（中途回复接线 e2e 2026-12-07）：schema 只必填 content
  //（loop_tools/messaging.rs）。两个变体首臂同形——收尾差异在 role=tool 轮。
  if (route === 'message_tool') {
    return {
      ...base,
      choices: [
        {
          index: 0,
          message: {
            role: 'assistant',
            content: null,
            tool_calls: [
              {
                id: 'call_mock_message',
                type: 'function',
                function: {
                  name: 'message',
                  arguments: JSON.stringify({ content: MESSAGE_MID_TEXT }),
                },
              },
            ],
          },
          finish_reason: 'tool_calls',
        },
      ],
      usage: { prompt_tokens: 300, completion_tokens: 40, total_tokens: 340 },
    }
  }
  // 收尾普通变体：非空终答（中途回复段与终局气泡各归各载体）。
  if (route === 'message_final') {
    return textReply(base, 'E2E_MESSAGE_MAIN_DONE：全部任务已完成，以上为最终结论。')
  }
  // 收尾 EMPTY 变体：正文为空的终答 → 空终局收作终局（最后一条中途回复
  // 直接成为正式终局回复气泡，不 nudge 不补轮）。
  if (route === 'message_final_empty') {
    return textReply(base, '')
  }
  // spawn 工具调用（子代理胶囊视觉自测）：schema 只必填 task（spawn.rs），
  // background=true 走后台注册表 → 前端胶囊；tools=readonly 让自动派生
  // 角色走只读档（不碰写面，无审批面）。
  if (route === 'spawn_tool' || route === 'spawn_tool_2') {
    return {
      ...base,
      choices: [
        {
          index: 0,
          message: {
            role: 'assistant',
            content: null,
            tool_calls: [
              {
                id: `call_mock_${route}`,
                type: 'function',
                function: {
                  name: 'spawn',
                  arguments: JSON.stringify({
                    task: SPAWN_TASKS[route],
                    background: true,
                    tools: 'readonly',
                  }),
                },
              },
            ],
          },
          finish_reason: 'tool_calls',
        },
      ],
      usage: { prompt_tokens: 300, completion_tokens: 40, total_tokens: 340 },
    }
  }
  // background_start 工具调用（后台进程实时输出视觉自测）：BGSTREAM 流式
  // 输出器每秒两行纯 ASCII、持续 ~10 分钟。不依赖 ICMP 回应——2026-11-06
  // 边角实测本机回环 ICMP 回应被拦（ping 127.0.0.1 100% 丢包），ping 不是
  // 可用的实时输出载荷；但 ping -n 1 -w 1000 可以当睡眠用：拦 = 每请求等满
  // -w 1000ms 才超时 → 每迭代 ~1s 真睡眠（ICMP 放行环境退化为瞬回全速，
  // 8000 迭代仍有 ~3.4 分钟寿命 > 90s 测试窗口；224KB < 256KB 环形缓冲不触
  // 丢弃）。steerable=true 保住 stdin 管道供 steer 面验证。
  // ⚠️ 睡眠不能用 waitfor /t 1：2026-11-07 实测 waitfor 在 exec 管道环境
  // 瞬回不睡眠（错误被 >nul 2>&1 吞掉），循环全速 ~39 迭代/s，1200 迭代
  // ~31s 就自终——不到测试 kill 窗就退出，kill 断言假红温床。
  // choice 会读 stdin，steerable 管道不能用；timeout 重定向 stdin 直接报错。
  // 命令纯净（无危险 flag/脚本内容）→ 8 层管线直通，无审批卡。
  if (route === 'bg_tool') {
    return {
      ...base,
      choices: [
        {
          index: 0,
          message: {
            role: 'assistant',
            content: null,
            tool_calls: [
              {
                id: 'call_mock_bg',
                type: 'function',
                function: {
                  name: 'background_start',
                  arguments: JSON.stringify({
                    command:
                      'for /l %i in (1,1,8000) do @(echo BGSTREAM-%i& echo BGSTREAM-B%i& ping -n 1 -w 1000 127.0.0.1>nul 2>&1)& ver>nul',
                    steerable: true,
                  }),
                },
              },
            ],
          },
          finish_reason: 'tool_calls',
        },
      ],
      usage: { prompt_tokens: 300, completion_tokens: 40, total_tokens: 340 },
    }
  }
  // 大输出后台进程（边角 spec）：cmd for 循环瞬产 ~680KB，超 256KB 环形
  // 缓冲 → 丢弃计数 > 0。纯净循环 echo，8 层直通无审批卡。
  if (route === 'bg_tool_big') {
    return {
      ...base,
      choices: [
        {
          index: 0,
          message: {
            role: 'assistant',
            content: null,
            tool_calls: [
              {
                id: 'call_mock_bg_big',
                type: 'function',
                function: {
                  name: 'background_start',
                  arguments: JSON.stringify({
                    command: 'for /l %i in (1,1,40000) do @echo 0123456789ABCDEF',
                    steerable: false,
                  }),
                },
              },
            ],
          },
          finish_reason: 'tool_calls',
        },
      ],
      usage: { prompt_tokens: 300, completion_tokens: 40, total_tokens: 340 },
    }
  }
  return {
    ...base,
    choices: [
      { index: 0, message: { role: 'assistant', content: TEXT_REPLY }, finish_reason: 'stop' },
    ],
    usage: { prompt_tokens: 100, completion_tokens: 20, total_tokens: 120 },
  }
}

// SSE 流式形态：内容拆 N 段 delta + 终态帧 + [DONE]。工具调用整体进单个
// delta.tool_calls 帧（真实 provider 对短工具调用同形态，聚合器兼容）。
// 帧数组形态（2026-11-25）：渐进流式演示按帧逐个写出，普通路径一次性 join。
function sseFrames(route, body) {
  const base = {
    id: `chatcmpl-mock-${route}-stream`,
    object: 'chat.completion.chunk',
    created: Math.floor(Date.now() / 1000),
    model: body?.model ?? 'mock/test-1',
  }
  const frame = (delta, finish) =>
    `data: ${JSON.stringify({
      ...base,
      choices: [{ index: 0, delta, finish_reason: finish ?? null }],
    })}\n\n`

  const msg = messagePayload(route, body).choices[0].message
  if (msg.tool_calls) {
    return [
      frame({ role: 'assistant', content: null }),
      frame({
        tool_calls: msg.tool_calls.map((tc, i) => ({ index: i, ...tc })),
      }),
      frame({}, 'tool_calls'),
      'data: [DONE]\n\n',
    ]
  }
  const content = msg.content ?? ''
  const n = STEER_STREAM_CHUNKS > 0 ? STEER_STREAM_CHUNKS : 3
  const size = Math.max(1, Math.ceil(content.length / n))
  const pieces = []
  for (let i = 0; i < content.length; i += size) pieces.push(content.slice(i, i + size))
  return [
    frame({ role: 'assistant', content: '' }),
    ...pieces.filter((p) => p.length > 0).map((p) => frame({ content: p })),
    frame({}, 'stop'),
    'data: [DONE]\n\n',
  ]
}

function sseChunks(route, body) {
  return sseFrames(route, body).join('')
}

// BUG-20261225-005 回归钉（帧判定三用点：isReminderFrame / lastUserText /
// routeRequest 尾剥）：纯全帧=快照帧；含标签子串、以标签开头带业务尾文的
// 真实用户指令不得被误跳（纯前缀/包含性旧形态下 marker 路由落空 → 落
// text 直答）。不监听端口，跑完即退（非零退出=回归）。
if (args.includes('--self-test')) {
  const FRAME = '<system-reminder>\n# Current Time\n2026-12-25 10:00\n</system-reminder>'
  const u = (content) => ({ role: 'user', content })
  const trailing = (last) => ({ messages: [u('旧任务'), u(last)] })
  const cases = [
    ['full frame is a reminder frame', isReminderFrame(FRAME), true],
    [
      'leading-tag turn with tail is not a frame',
      isReminderFrame('<system-reminder> 残片段 E2E_TOOL_EXEC'),
      false,
    ],
    [
      'inline substring is not a frame',
      isReminderFrame('检查 <system-reminder> 旧快照 </system-reminder> E2E_TOOL_EXEC'),
      false,
    ],
    ['lastUserText skips trailing full frame', lastUserText(trailing(FRAME)), '旧任务'],
    [
      'lastUserText keeps leading-tag turn',
      lastUserText(trailing('<system-reminder> 残片段 E2E_TOOL_EXEC')),
      '<system-reminder> 残片段 E2E_TOOL_EXEC',
    ],
    [
      'route sees marker in leading-tag turn',
      routeRequest(trailing('<system-reminder> 残片段 E2E_TOOL_EXEC')),
      'exec_tool',
    ],
    [
      'route sees marker in inline-substring turn',
      routeRequest(trailing('检查 <system-reminder> 旧快照 </system-reminder> E2E_TOOL_EXEC')),
      'exec_tool',
    ],
    [
      'route strips trailing frame before tool result',
      routeRequest({
        messages: [
          u('E2E_TOOL_EXEC 请执行'),
          { role: 'assistant', content: null, tool_calls: [{ id: 'c1', type: 'function', function: { name: 'exec', arguments: '{}' } }] },
          { role: 'tool', tool_call_id: 'c1', content: 'ok' },
          u(FRAME),
        ],
      }),
      'final',
    ],
    // ── 回显臂（E2E_MD_ECHO，markdown-link-boundary e2e 的样例输出源）──
    [
      'echo route wins over other arm markers inside the payload',
      routeRequest({ messages: [u('E2E_MD_ECHO\n样例正文含 E2E_SLOW 与 E2E_TOOL_EXEC 字样')] }),
      'md_echo',
    ],
    ['echo marker absent stays on text arm', routeRequest({ messages: [u('你好')] }), 'text'],
    [
      'echo payload is verbatim (multiline + backslash + CJK)',
      messagePayload('md_echo', { messages: [u('E2E_MD_ECHO\n首行 `http://x/a.md`\n路径 C:\\Temp\\报.md\n')] })
        .choices[0].message.content,
      '首行 `http://x/a.md`\n路径 C:\\Temp\\报.md',
    ],
    [
      'echo payload ignores trailing reminder frame',
      messagePayload('md_echo', { messages: [u('E2E_MD_ECHO\n正文'), u(FRAME)] }).choices[0].message.content,
      '正文',
    ],
    [
      'echo route without marker falls back to stock text',
      messagePayload('md_echo', { messages: [u('无标记')] }).choices[0].message.content,
      TEXT_REPLY,
    ],
  ]
  // 流式形态（e2e 配置 stream:'yes' 走这条）：delta 拼接后必须逐字节还原
  // 载荷——等分切片落在任意 UTF-16 码元边界，CJK 多行文本不得被改写。
  const ECHO_LONG = [
    '链接边界样例：',
    '服务地址 `http://example.com/docs/report.md` 请查阅',
    '报告在 C:\\Temp\\报.md 目录下',
    'E2E_LINK_BOUNDARY_END',
  ].join('\n')
  const echoDeltas = sseFrames('md_echo', { messages: [u(`E2E_MD_ECHO\n${ECHO_LONG}`)] })
    .filter((f) => f.startsWith('data: {'))
    .map((f) => JSON.parse(f.slice(6)).choices[0].delta.content ?? '')
    .join('')
  cases.push(['echo SSE deltas reassemble to the verbatim payload', echoDeltas, ECHO_LONG])
  const failed = cases.filter(([, got, want]) => got !== want)
  for (const [name, got, want] of failed)
    console.error(`[self-test] FAIL ${name}: got ${JSON.stringify(got)} want ${JSON.stringify(want)}`)
  if (failed.length > 0) {
    console.error(`[self-test] ${failed.length}/${cases.length} failed`)
    process.exit(1)
  }
  console.log(`[self-test] ${cases.length}/${cases.length} passed`)
  process.exit(0)
}

const server = http.createServer((req, res) => {
  if (req.method === 'GET' && req.url?.includes('/models')) {
    res.writeHead(200, { 'content-type': 'application/json' })
    res.end(JSON.stringify({ data: [{ id: 'mock-e2e-a', object: 'model' }, { id: 'mock-e2e-b', object: 'model' }] }))
    return
  }
  if (req.method === 'POST' && req.url?.includes('/chat/completions')) {
    let raw = ''
    req.on('data', (c) => (raw += c))
    req.on('end', () => {
      let body = null
      try {
        body = JSON.parse(raw)
      } catch {
        body = null
      }
      const route = body ? routeRequest(body) : 'text'
      if (body) recordEvidence(body)
      const respond = () => {
        if (body?.stream === true) {
          const headers = {
            'content-type': 'text/event-stream',
            'cache-control': 'no-cache',
            connection: 'keep-alive',
          }
          // 渐进流式（演示）：steer_reply 逐帧按间隔写出（env 门控，默认关）。
          if (STEER_STREAM_CHUNK_MS > 0 && route === 'steer_reply') {
            const frames = sseFrames(route, body)
            res.writeHead(200, headers)
            let i = 0
            const step = () => {
              if (i < frames.length) {
                res.write(frames[i++])
                setTimeout(step, STEER_STREAM_CHUNK_MS)
              } else {
                res.end()
              }
            }
            step()
            return
          }
          res.writeHead(200, headers)
          res.end(sseChunks(route, body))
          return
        }
        res.writeHead(200, { 'content-type': 'application/json' })
        res.end(JSON.stringify(messagePayload(route, body ?? {})))
      }
      // 慢速臂：延迟应答（JSON 与 SSE 两路同延迟）。
      if (route === 'slow_tool') setTimeout(respond, SLOW_TOOL_MS)
      else if (route === 'multi_tool') setTimeout(respond, MULTI_ROUND_MS)
      else if (route === 'slow_text') setTimeout(respond, SLOW_MS)
      else if (route === 'steer_reply') setTimeout(respond, STEER_REPLY_MS)
      else if (route === 'steer_resume') setTimeout(respond, STEER_RESUME_MS)
      else if (route === 'message_final' || route === 'message_final_empty')
        setTimeout(respond, MESSAGE_FINAL_MS)
      else respond()
    })
    return
  }
  res.writeHead(404, { 'content-type': 'application/json' })
  res.end(JSON.stringify({ error: { message: 'not found' } }))
})

server.listen(PORT, '127.0.0.1', () => {
  console.log(`[mock-llm] listening on http://127.0.0.1:${PORT}/v1`)
})
