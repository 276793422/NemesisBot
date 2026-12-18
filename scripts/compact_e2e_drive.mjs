// 压缩摘要活体 E2E 驱动（2026-12-18 全量优先+级联降级改造验证）。
// 用法: node scripts/compact_e2e_drive.mjs
// 前提: target/release/nemesisbot.exe（含本次压缩改造）+
//       test-tools/TestAIServer/testaiserver.exe（含 testai-compact-1.0）已构建。
//
// 触发时点控制：每场景先 2 轮热身吸收首轮一次性装配跳变（boot 上下文/
// 工具面注入），再 filler 轮逼近固定目标 78%（实测触发点漂在显示口径
// 83~92%——provider 实报锚点口径 > 显示估算口径，78% 逼近保证 filler
// 阶段不触发）。marker 轮收尾发到触发为止（cap 16），触发时的 marker
// 数 M 动态读出——全部 wire/上下文断言按实际 M 动态构造。窗口 200000
// 使 filler 轮数（~35）远大于 M，级联对半切分必落在 filler 区。
//
// 四场景（各独立 session + marker 空间，顺序执行）：
//   A 正常压缩      ：自动压缩触发 → 恰 1 个摘要请求（单请求全量，wire 含
//                     全部 M marker + 指令特征）→ 后续轮 SUMMARY_SEEN 全集。
//   D 内层重试恢复  ：marker 轮带 <COMPACT_FAIL_ONCE> → 第 1 次摘要 500 →
//                     重试成功 → 恰 2 个摘要请求 → 压缩成功。
//   B 级联降级      ：marker 轮带 <COMPACT_OVERFLOW_BIG>（TestAI 判别：
//                     字面量+filler 特征+无「压缩验证摘要」preamble 特征
//                     → 恒仅全量命中）→ 全量 400 → 对半级联两次成功 →
//                     恰 4 个摘要请求（400 也过 with_one_retry）→ wire
//                     断言（第一次=纯 filler 前半 markers=0 / 第二次=前半
//                     摘要 preamble+全部 marker 后半原文）→ 压缩成功。
//   C 非超限失败    ：marker 轮带 <COMPACT_FAIL> → attempt+retry 都 500 →
//                     不降级（恰 2 个摘要请求）→ 实时失败徽标带原因链
//                     （「已自动重试仍失败：…本轮放弃。」）→ 后续轮正常。
//
// 退码 0=全过；任何断言失败立即退 1。
import WebSocket from 'file:///C:/AI/NemesisBot_Rust_2/web/node_modules/ws/index.js';
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';

const ROOT = 'C:/AI/NemesisBot_Rust_2';
const BOT = path.join(ROOT, 'target/release/nemesisbot.exe');
const AI_EXE = path.join(ROOT, 'test-tools/TestAIServer/testaiserver.exe');
const AI_PORT = 18081;
const WS_PORT = 41301;
const GW_HTTP_PORT = 18793;
const TOKEN = '276793422';
// ⚠ NEMESISBOT_HOME 指父目录，bot 自己追加 `.nemesisbot`。
const HOME = path.join(ROOT, 'target/compact-e2e-drive');
const NHOME = path.join(HOME, '.nemesisbot');
const AI_CWD = path.join(HOME, 'ai-server'); // TestAIServer cwd → log/ 落隔离处
const MODEL_LOG_DIR = path.join(AI_CWD, 'log', 'testai-compact-1.0');

const MARKER_ROUNDS = 16; // marker 收尾轮上限：触发点漂移 83~92% → 3~9 轮即触发，16 留足余量
const FILLER = '填充内容用于推高上下文体积，'.repeat(60); // ~870 字/轮
const FILLER_HALF = '填充内容用于推高上下文体积，'.repeat(30);
const APPROACH_MAX_ROUNDS = 120;

const procs = [];
let ws = null;
let reqSeq = 0;
const pending = new Map();
const receiveFrames = []; // 全局 receive 帧流（失败徽标实时抓取）

function fail(name, detail) {
  console.error(`FAIL ${name}: ${detail}`);
  cleanup();
  process.exit(1);
}
function ok(name, detail = '') {
  console.log(`PASS ${name}${detail ? ' — ' + detail : ''}`);
}
function cleanup() {
  for (const p of procs) { try { p.kill(); } catch {} }
  try { ws?.close(); } catch {}
}
function sleep(ms) { return new Promise((r) => setTimeout(r, ms)); }

async function waitHttp(url, label, tries = 60) {
  for (let i = 0; i < tries; i++) {
    try {
      const res = await fetch(url);
      if (res.ok) return;
    } catch {}
    await sleep(500);
  }
  fail('startup', `${label} 30s 未就绪: ${url}`);
}

function wsRequest(module, cmd, data = {}, timeoutMs = 15000) {
  return new Promise((resolve, reject) => {
    const reqId = `drv-${++reqSeq}`;
    const timer = setTimeout(() => {
      pending.delete(reqId);
      reject(new Error(`timeout ${timeoutMs}ms: ${module}.${cmd}`));
    }, timeoutMs);
    pending.set(reqId, { resolve, reject, timer });
    ws.send(JSON.stringify({ type: 'request', module, cmd, reqId, data }));
  });
}

function wsOnMessage(buf) {
  let j;
  try { j = JSON.parse(buf.toString()); } catch { return; }
  if (j.type === 'message' && j.module === 'chat' && j.cmd === 'receive') {
    receiveFrames.push({ ts: Date.now(), ...(j.data || {}) });
    return;
  }
  if (j.type !== 'response' || !j.reqId || !pending.has(j.reqId)) return;
  const p = pending.get(j.reqId);
  pending.delete(j.reqId);
  clearTimeout(p.timer);
  if (j.error) p.reject(new Error(typeof j.error === 'string' ? j.error : JSON.stringify(j.error)));
  else p.resolve(j.data ?? j.result ?? {});
}

function listModelLogs() {
  try {
    return fs.readdirSync(MODEL_LOG_DIR).filter((f) => f.endsWith('.log')).sort();
  } catch { return []; }
}
function readLogMessages(file) {
  const text = fs.readFileSync(path.join(MODEL_LOG_DIR, file), 'utf8');
  const anchor = text.indexOf('Raw Request Body');
  if (anchor < 0) return [];
  const braceStart = text.indexOf('{', anchor);
  if (braceStart < 0) return [];
  let depth = 0, end = -1, inStr = false, esc = false;
  for (let i = braceStart; i < text.length; i++) {
    const ch = text[i];
    if (esc) { esc = false; continue; }
    if (ch === '\\') { esc = true; continue; }
    if (ch === '"') { inStr = !inStr; continue; }
    if (inStr) continue;
    if (ch === '{') depth++;
    else if (ch === '}') { depth--; if (depth === 0) { end = i + 1; break; } }
  }
  if (end < 0) return [];
  try {
    const body = JSON.parse(text.slice(braceStart, end));
    return Array.isArray(body.messages) ? body.messages : [];
  } catch { return []; }
}
function joinedLogMessages(file) {
  return readLogMessages(file).map((m) => m.content || '').join('\n');
}
function markersIn(text) {
  return [...new Set(text.match(/EARLY-MARKER-\d+/g) || [])].sort();
}

// 摘要请求判别：只有摘要调用 wire 含指令特征字节（「生成结构化简明摘要」
// = 首次全量/级联第一次；「迭代式摘要更新」= UPDATE/级联第二次）。普通
// 聊天轮 wire（system+历史+用户消息）不含——filler/marker/追问文本均不含。
// ⚠ 该日志目录记录此模型全部请求（聊天轮+摘要调用），必须先过滤再计数。
function isSummaryFile(f) {
  const j = joinedLogMessages(f);
  return j.includes('生成结构化简明摘要') || j.includes('迭代式摘要更新');
}
function summaryFiles(files) {
  return files.filter(isSummaryFile);
}

async function syncEvents(sid, afterSeq) {
  const r = await wsRequest('chat', 'sync', { session_id: sid, after_seq: afterSeq });
  return r.events || [];
}

async function contextStatus(sid) {
  const r = await wsRequest('chat', 'context_status', { session_id: sid });
  return r.context || {};
}

// 发一轮并等 assistant 回复（chat.sync 轮询，返回 {reply, seq}）。
async function chatRound(sid, content, timeoutMs = 45000) {
  const before = await syncEvents(sid, 0);
  const maxSeq = Math.max(0, ...before.map((e) => e.seq || 0));
  ws.send(JSON.stringify({ type: 'message', module: 'chat', cmd: 'send', data: { content, session_id: sid } }));
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    await sleep(500);
    const events = await syncEvents(sid, maxSeq);
    const reply = events.find((e) => e.role === 'assistant' && (e.content || '').trim());
    if (reply) return { reply: reply.content, seq: Math.max(maxSeq, reply.seq || 0) };
  }
  fail('chat-round', `45s 未收到 assistant 回复 (session=${sid}) content=${content.slice(0, 40)}…`);
}

// 等落盘注记（chat.sync events 全量扫，content 匹配）。
async function waitForSyncNote(sid, matcher, timeoutMs = 45000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    await sleep(600);
    const events = await syncEvents(sid, 0);
    const hit = events.find((e) => (e.content || '').match(matcher));
    if (hit) return hit.content;
  }
  return null;
}

// 等实时徽标帧（receiveFrames 流，content 匹配）。
async function waitForLiveFrame(matcher, sinceTs, timeoutMs = 45000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    await sleep(400);
    const hit = receiveFrames.find((f) => f.ts >= sinceTs && (f.content || '').match(matcher));
    if (hit) return hit.content;
  }
  return null;
}

async function newSession(title) {
  const r = await wsRequest('sessions', 'create', { title });
  if (!r.session_id) fail('sessions-create', JSON.stringify(r));
  return r.session_id;
}

// ── 填充引擎 ──────────────────────────────────────────────────────────
// filler 逼近阶段：先 2 轮热身吸收首轮一次性装配跳变（boot 上下文/工具面
// 注入），第 3 轮实测每轮增量 delta 仅作诊断打印；逼近固定目标 78%（实测
// 触发点漂在显示口径 83~92%——provider 实报锚点口径 ≠ 显示估算口径，78%
// 留足余量保证 filler 阶段绝不触发）。返回 filler 阶段总轮数（含热身）。
// 中途若已触发压缩（overshoot）→ fail 带诊断。
async function approachTarget(sid, zoneTag, startedNoteMatcher) {
  await chatRound(sid, `FILLER-ZONE-${zoneTag} 热身轮1：${FILLER}`);
  await chatRound(sid, `FILLER-ZONE-${zoneTag} 热身轮2：${FILLER}`);
  let pct = (await contextStatus(sid)).pct_trigger || 0;
  await chatRound(sid, `FILLER-ZONE-${zoneTag} 测增量轮：${FILLER}`);
  let pct2 = (await contextStatus(sid)).pct_trigger || 0;
  const delta = Math.max(0.2, pct2 - pct); // 诊断打印用
  const target = 78;
  let rounds = 3;
  while (pct2 < target && rounds < APPROACH_MAX_ROUNDS) {
    const remaining = target - pct2;
    const content = remaining <= delta
      ? `FILLER-ZONE-${zoneTag} 逼近第${rounds + 1}轮（半量）：${FILLER_HALF}`
      : `FILLER-ZONE-${zoneTag} 逼近第${rounds + 1}轮：${FILLER}`;
    await chatRound(sid, content);
    rounds++;
    const note = await waitForSyncNote(sid, startedNoteMatcher, 1200);
    if (note) fail('approach-overshoot', `逼近阶段提前触发压缩（pct=${pct2} target=${target} rounds=${rounds}）注记=${note.slice(0, 80)}`);
    pct2 = (await contextStatus(sid)).pct_trigger || 0;
  }
  if (rounds >= APPROACH_MAX_ROUNDS) fail('approach-stuck', `逼近 ${APPROACH_MAX_ROUNDS} 轮未达 target=${target}（pct=${pct2}）`);
  console.log(`  [${zoneTag}] delta=${delta.toFixed(2)}%/轮 target=${target.toFixed(1)}% 逼近 ${rounds} 轮后 pct=${pct2}%`);
  return rounds;
}

// marker 收尾阶段：逐轮发 marker 轮。检测触发：
//   noteMatcher   — 落盘注记（chat.sync 轮询，成功压缩面用）
//   liveMatcher   — 实时徽标帧（receiveFrames 轮询；失败徽标晚于 assistant
//                   回复到达，必须短轮询防漏检）
// 返回实际触发时的 marker 轮数（动态 1~MARKER_ROUNDS）；全发完无触发返回 null。
async function markerRoundsUntilNote(sid, markerBase, tag, noteMatcher, liveMatcher) {
  for (let i = 0; i < MARKER_ROUNDS; i++) {
    const t0 = Date.now();
    await chatRound(sid, `EARLY-MARKER-${markerBase + i} ${tag} 标记轮${i + 1}：${FILLER}`);
    if (liveMatcher) {
      const live = await waitForLiveFrame(liveMatcher, t0, 8000);
      if (live) return { markers: i + 1, note: live };
    }
    if (noteMatcher) {
      const hit = await waitForSyncNote(sid, noteMatcher, 6000);
      if (hit) return { markers: i + 1, note: hit };
    }
  }
  return null;
}

async function verifySummarySeen(sid, expectedMarkers, label) {
  const { reply } = await chatRound(sid, '请报告你在上下文中看到的全部 EARLY-MARKER（原样列出标记名即可）。');
  if (!reply.includes('SUMMARY_SEEN')) fail(label, `回复缺 SUMMARY_SEEN: ${reply.slice(0, 160)}`);
  const got = markersIn(reply);
  const missing = expectedMarkers.filter((m) => !got.includes(m));
  if (missing.length) fail(label, `上下文缺标记: ${missing.join(',')} / got=${got.join(',')}`);
  ok(label, `markers=${got.length}/${expectedMarkers.length}`);
}

async function main() {
  if (!fs.existsSync(BOT)) fail('preflight', `nemesisbot.exe 不存在: ${BOT}`);
  if (!fs.existsSync(AI_EXE)) fail('preflight', `testaiserver.exe 不存在: ${AI_EXE}`);
  // 端口占用预检：残留实例（前次 cleanup kill 未净）会让本轮 spawn 的
  // 服务 bind 失败静默退出，驱动对旧实例跑出无法解释的状态。
  for (const port of [AI_PORT, WS_PORT, GW_HTTP_PORT]) {
    try {
      const res = await fetch(`http://127.0.0.1:${port}/`, { signal: AbortSignal.timeout(500) });
      fail('preflight', `端口 ${port} 已被占用（残留实例？HTTP ${res.status}）——先 taskkill 残留进程`);
    } catch { /* 连不上 = 空闲 */ }
  }
  fs.rmSync(HOME, { recursive: true, force: true });
  fs.mkdirSync(NHOME, { recursive: true });
  fs.mkdirSync(AI_CWD, { recursive: true });
  // 子进程输出落盘：gateway/AI server 的 panic 与 WARN 现场（此前 stdio
  // ignore——gateway 挂死时无任何现场可查）。
  const gwLog = fs.openSync(path.join(HOME, 'gateway-stderr.log'), 'a');
  const aiLog = fs.openSync(path.join(AI_CWD, 'ai-server-stdout.log'), 'a');

  // 1. TestAIServer
  const ai = spawn(AI_EXE, ['--port', String(AI_PORT)], { stdio: ['ignore', aiLog, aiLog], cwd: AI_CWD });
  procs.push(ai);
  await waitHttp(`http://127.0.0.1:${AI_PORT}/v1/models`, 'TestAIServer');

  // 2. onboard（不带 --local——它会覆盖 NEMESISBOT_HOME）
  const env = { ...process.env, NEMESISBOT_HOME: HOME };
  await new Promise((res, rej) => {
    const p = spawn(BOT, ['onboard', 'default'], { env, stdio: 'ignore' });
    procs.push(p);
    p.on('exit', (c) => (c === 0 ? res() : rej(new Error(`onboard exit ${c}`))));
  }).catch((e) => fail('onboard', e.message));

  // 3. config：单模型 + 大窗口（200000 → 75% ≈ 150000 触发；窗口越大
  //    filler 轮数越多（~35 轮 >> marker 轮数），级联对半切分结构越稳）
  const config = {
    version: '1.0',
    default_model: 'test/testai-compact-1.0',
    model_list: [{
      model: 'test/testai-compact-1.0',
      model_name: 'testai-compact-1.0',
      api_base: `http://127.0.0.1:${AI_PORT}/v1`,
      api_key: 'test-key',
      provider: 'test',
      enabled: true,
      context_window: 200000,
    }],
    channels: {
      web: { enabled: true, host: '127.0.0.1', port: WS_PORT, auth_token: TOKEN },
      websocket: { enabled: false },
    },
    gateway: { host: '127.0.0.1', port: GW_HTTP_PORT },
    agents: {
      defaults: {
        workspace: '',
        restrict_to_workspace: true,
        llm: 'test/testai-compact-1.0',
        max_tokens: 8192,
        temperature: 0.7,
        max_tool_iterations: 20,
        concurrent_request_mode: 'reject',
        queue_size: 8,
        compact_keep_recent_tokens: 150,
      },
    },
    security: { enabled: true },
    forge: { enabled: false },
    memory: { enabled: false },
    logging: { llm: { enabled: false } },
    cluster: { enabled: false },
  };
  fs.writeFileSync(path.join(NHOME, 'config.json'), JSON.stringify(config, null, 2));

  // 4. Gateway
  const gw = spawn(BOT, ['gateway'], { env, stdio: ['ignore', gwLog, gwLog] });
  procs.push(gw);
  await waitHttp(`http://127.0.0.1:${WS_PORT}/`, 'Gateway web');

  // 5. WS 连接 + 首帧认证
  await new Promise((res, rej) => {
    ws = new WebSocket(`ws://127.0.0.1:${WS_PORT}/ws`);
    ws.on('open', () => ws.send(JSON.stringify({ type: 'auth', token: TOKEN })));
    ws.on('message', (raw) => {
      const f = JSON.parse(raw.toString());
      if (f.type === 'auth_ok') res();
      else if (f.type === 'auth_err') rej(new Error('ws auth rejected'));
    });
    ws.on('error', rej);
    setTimeout(() => rej(new Error('ws connect timeout')), 10000);
  });
  ws.removeAllListeners('message');
  ws.on('message', wsOnMessage);

  const SUCCESS_NOTE = /\[自动压缩\] 已折叠较早历史为摘要/;

  // ── 场景 A：正常压缩（单请求全量）
  {
    const sid = await newSession('compact-A');
    const fillerRounds = await approachTarget(sid, 'A', SUCCESS_NOTE);
    const before = listModelLogs();
    const marker = await markerRoundsUntilNote(sid, 0, '', SUCCESS_NOTE, null);
    if (!marker) fail('A1-success-note', `${MARKER_ROUNDS} 个 marker 轮内未出现压缩完成注记`);
    ok('A1 压缩完成注记', `markers=${marker.markers} — ${marker.note.slice(0, 70)}`);
    const M = marker.markers;
    // 该目录记录此模型全部请求（聊天轮+摘要调用）——按指令特征过滤出摘要请求。
    const added = summaryFiles(listModelLogs().filter((f) => !before.includes(f)));
    if (added.length !== 1) fail('A2-single-request', `摘要请求文件数=${added.length}（期望 1）: ${added.join(',')}`);
    const msgs = readLogMessages(added[0]);
    const joined = joinedLogMessages(added[0]);
    // wire 结构：[system?] + 触发轮之前全部完整轮次原文 + 指令。触发轮的
    // 用户消息正在处理中、尚未入历史 → 覆盖 = (fillerRounds + M - 1) 轮×2。
    const sysMsg = msgs[0] && msgs[0].role === 'system' ? 1 : 0;
    const expectLen = (fillerRounds + M - 1) * 2 + sysMsg + 1;
    if (msgs.length !== expectLen) {
      fail('A2-single-request', `单请求消息数=${msgs.length}（期望 ${fillerRounds + M - 1}完整轮×2+${sysMsg}system+1指令=${expectLen}）`);
    }
    const got = markersIn(joined);
    const expected = Array.from({ length: M - 1 }, (_, i) => `EARLY-MARKER-${i}`);
    const missing = expected.filter((m) => !got.includes(m));
    if (missing.length) fail('A2-full-wire', `全量 wire 缺标记: ${missing.join(',')}`);
    if (got.length !== expected.length) fail('A2-full-wire', `全量 wire 多出标记: ${got.join(',')}（期望恰 ${M - 1} = 除触发轮外全部）`);
    if (!joined.includes('生成结构化简明摘要')) fail('A2-full-wire', 'wire 缺摘要指令特征');
    ok('A2 全量单请求 wire', `1 请求 / ${msgs.length} 消息 / markers=${got.length}（M-1，触发轮消息在处理中未入历史）`);
    await verifySummarySeen(sid, Array.from({ length: M }, (_, i) => `EARLY-MARKER-${i}`), 'A3-summary-in-context');
  }

  // ── 场景 D：内层重试恢复（<COMPACT_FAIL_ONCE>）
  {
    const sid = await newSession('compact-D');
    const fillerRounds = await approachTarget(sid, 'D', SUCCESS_NOTE);
    const before = listModelLogs();
    const marker = await markerRoundsUntilNote(sid, 10, '<COMPACT_FAIL_ONCE>', SUCCESS_NOTE, null);
    if (!marker) fail('D1-success-after-retry', `${MARKER_ROUNDS} 个 marker 轮内未出现压缩完成注记`);
    const added = summaryFiles(listModelLogs().filter((f) => !before.includes(f)));
    if (added.length !== 2) fail('D1-retry-count', `摘要请求文件数=${added.length}（期望 2 = attempt+retry）: ${added.join(',')}`);
    ok('D1 内层重试恢复', `markers=${marker.markers}，2 次摘要调用（第 1 次 500 → 重试成功）`);
    const expected = Array.from({ length: marker.markers }, (_, i) => `EARLY-MARKER-${10 + i}`);
    await verifySummarySeen(sid, expected, 'D2-summary-in-context');
  }

  // ── 场景 B：级联降级（<COMPACT_OVERFLOW_BIG>）
  {
    const sid = await newSession('compact-B');
    const fillerRounds = await approachTarget(sid, 'B', SUCCESS_NOTE);
    const before = listModelLogs();
    const marker = await markerRoundsUntilNote(sid, 20, '<COMPACT_OVERFLOW_BIG>', SUCCESS_NOTE, null);
    if (!marker) fail('B1-cascade-success', `${MARKER_ROUNDS} 个 marker 轮内未出现压缩完成注记`);
    const added = summaryFiles(listModelLogs().filter((f) => !before.includes(f)));
    // 400 也过 with_one_retry（所有 Err 无条件重试一次）→ 全量 attempt+retry
    // 各 400 共 2 文件 + 级联 2 文件 = 4。升档重试只对空输出形态，不涉及。
    if (added.length !== 4) fail('B1-cascade-count', `摘要请求文件数=${added.length}（期望 4 = 全量 attempt+retry + 级联×2）: ${added.join(',')}`);

    const M = marker.markers;
    // 按内容签名分类（不按文件名序——落盘序不保证与调用序一致）：
    //   级联第二次 = 含前半摘要 preamble（压缩验证摘要）；
    //   级联第一次 = 首次指令 + 0 marker（纯 filler 前半）；
    //   全量尝试   = 首次指令 + M markers。
    const fulls = [], c1s = [], c2s = [];
    for (const f of added) {
      const j = joinedLogMessages(f);
      if (j.includes('压缩验证摘要')) c2s.push(f);
      else if (markersIn(j).length === 0) c1s.push(f);
      else fulls.push(f);
    }
    if (fulls.length !== 2) fail('B2-full-attempt', `全量尝试文件数=${fulls.length}（期望 2 = attempt+retry）: ${fulls.join(',')}`);
    if (c1s.length !== 1) fail('B3-cascade-first', `级联第一次文件数=${c1s.length}（期望 1）: ${c1s.join(',')}`);
    if (c2s.length !== 1) fail('B4-cascade-second', `级联第二次文件数=${c2s.length}（期望 1）: ${c2s.join(',')}`);

    for (const [idx, f] of fulls.entries()) {
      const j = joinedLogMessages(f);
      const mm = markersIn(j);
      if (mm.length !== M - 1) fail('B2-full-attempt', `全量请求#${idx} markers=${mm.length}（期望 ${M - 1} = 除触发轮外全部，触发轮消息在处理中未入历史）`);
      if (!j.includes('<COMPACT_OVERFLOW_BIG>')) fail('B2-full-attempt', `全量请求#${idx} 缺 overflow 字面量（非全量 wire 混入）`);
    }
    ok('B2 全量尝试 400×2 被拒', `attempt+retry markers=${markersIn(joinedLogMessages(fulls[0])).length}（M-1，命中 overflow 臂）`);

    const j1 = joinedLogMessages(c1s[0]);
    const m1 = markersIn(j1);
    if (m1.length !== 0) fail('B3-cascade-first', `级联第一次 markers=${m1.join(',')}（期望 0 = 纯 filler 前半）`);
    if (!j1.includes('FILLER-ZONE-B')) fail('B3-cascade-first', '级联第一次缺 filler 前半特征');
    if (!j1.includes('生成结构化简明摘要')) fail('B3-cascade-first', '级联第一次缺首次摘要指令特征');
    ok('B3 级联第一次=前半（filler 区）', `${readLogMessages(c1s[0]).length} 消息 / markers=0`);

    const j2 = joinedLogMessages(c2s[0]);
    const m2 = markersIn(j2);
    const exp2 = Array.from({ length: M - 1 }, (_, i) => `EARLY-MARKER-${20 + i}`);
    const miss2 = exp2.filter((m) => !m2.includes(m));
    if (miss2.length) fail('B4-cascade-second', `级联第二次缺后半标记: ${miss2.join(',')}`);
    if (!j2.includes('压缩验证摘要')) fail('B4-cascade-second', '级联第二次 wire 缺前半摘要 preamble（压缩验证摘要）');
    // 指令形态：首次压缩场景 update.existing 为空透传 → 级联第二次指令
    // 仍是首次全量形态（UPDATE 形态只在已有旧摘要的迭代压缩出现——
    // summarize_cascade_owned 注释：UPDATE 语义挂迭代，非级联）。
    if (!j2.includes('生成结构化简明摘要')) fail('B4-cascade-second', '级联第二次 wire 缺摘要指令特征');
    if (!j2.includes('FILLER-ZONE-B')) fail('B4-cascade-second', '级联第二次缺后半 filler 原文（对半切分应保留后半原文）');
    ok('B4 级联第二次=前半摘要+后半原文', `preamble + markers=${m2.length}（M-1）`);

    await verifySummarySeen(sid, Array.from({ length: M }, (_, i) => `EARLY-MARKER-${20 + i}`), 'B5-summary-in-context');
  }

  // ── 场景 C：非超限失败（<COMPACT_FAIL> 恒 500 → 不降级 + 原因链注记）
  {
    const sid = await newSession('compact-C');
    await approachTarget(sid, 'C', /\[自动压缩\]/);
    const before = listModelLogs();
    const marker = await markerRoundsUntilNote(sid, 30, '<COMPACT_FAIL>', null, /已自动重试仍失败/);
    if (!marker) fail('C1-fail-note', `${MARKER_ROUNDS} 个 marker 轮内未收到失败徽标（已自动重试仍失败）`);
    if (!marker.note.includes('本轮放弃')) fail('C1-fail-note', `失败注记缺「本轮放弃」: ${marker.note.slice(0, 200)}`);
    if (!marker.note.includes('upstream exploded')) fail('C1-fail-note', `失败注记缺上游原因链: ${marker.note.slice(0, 200)}`);
    ok('C1 失败注记带原因链', `markers=${marker.markers} — ${marker.note.slice(0, 130)}`);
    // 徽标 = 重试放弃后发出，此时 2 次摘要调用已落日志；命中即停，
    // 后续 marker 轮未发 → 不会被再次触发污染文件数。
    const added = summaryFiles(listModelLogs().filter((f) => !before.includes(f)));
    if (added.length !== 2) fail('C2-no-cascade', `摘要请求文件数=${added.length}（期望 2 = attempt+retry，非超限不降级）: ${added.join(',')}`);
    for (const f of added) {
      const j = joinedLogMessages(f);
      if (!j.includes('<COMPACT_FAIL>')) fail('C2-no-cascade', `摘要请求 ${f} 缺 FAIL 标记（错请求混入）`);
    }
    ok('C2 非超限不降级', '2 次调用全 500 后放弃，无级联');
    const { reply } = await chatRound(sid, '请直接回复收到。');
    if (!reply.trim()) fail('C3-continue', '失败后下一轮无回复');
    ok('C3 失败后对话继续', reply.slice(0, 60));
  }

  console.log('\nALL PASS — 压缩摘要活体 E2E 四场景全绿');
  cleanup();
  process.exit(0);
}

process.on('exit', () => cleanup());
main().catch((e) => fail('unhandled', e.stack || e.message));
