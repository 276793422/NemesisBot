// 提示词三层拆分 e2e 驱动（2026-12-14 提示词多轮真链路验证批）。
// 用法: node scripts/ctx_probe_ws_drive.mjs
// 前提: target/release/nemesisbot.exe + test-tools/TestAIServer/testaiserver.exe
//       （含 testai-ctx-1.0 上下文形态探针模型）已构建；41320 端口空闲。
// 机制: 主对话模型 = testai-ctx-1.0（任意输入恒返回一行 CTX| 形态 marker，
//       字段语义见 TestAIServer/models/super_llm_ctx.go）。驱动逐轮收 final
//       回复 parse marker，断言：
//       A. 位置正确 —— [0] 人格头 sys1 / [1] 稳定块 stable / 动态快照 digest
//          在最后一条 user 之前（du=1）/ 消息总数随轮递增；
//       B. 组装正确 —— 稳定块含指令链埋词（instruct=1）与 TIANGONG 声明
//          （tiangong=1）；sh/sl 跨轮恒等（字节稳定核心不变量）；
//       C. 流程正确 —— plan 模式注入（plan=1）且切回清除；/compact 后稳定块
//          仍在 [1] 且字节不变；fork 后 Branch Context 落 [2]（bpos=2）且
//          稳定块字节与主会话恒等；fork 遗弃 ≥3 轮生成 branch 摘要（small_model）。
// 退码 0=全过；任何断言失败立即退 1 并打印断言名与现场 marker。
import WebSocket from 'file:///C:/AI/NemesisBot_Rust_2/web/node_modules/ws/index.js';
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';

const ROOT = 'C:/AI/NemesisBot_Rust_2';
const BOT = path.join(ROOT, 'target/release/nemesisbot.exe');
const AI_EXE = path.join(ROOT, 'test-tools/TestAIServer/testaiserver.exe');
const AI_PORT = 18080;
const WS_PORT = 41320;
const TOKEN = '276793422';
// ⚠ NEMESISBOT_HOME 指父目录，bot 自己追加 `.nemesisbot`（nemesis-path paths.rs）。
const HOME = path.join(ROOT, 'target/ctx-probe-drive');
const NHOME = path.join(HOME, '.nemesisbot');

const procs = [];
let ws = null;
let reqSeq = 0;
const pending = new Map();
// receive 帧收集：session_id → [{role, content}]
const inbox = new Map();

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

// chat.send 走三级协议 message 帧（无 reqId——回合结果靠 receive 帧）。
function chatSend(sessionId, content) {
  ws.send(JSON.stringify({ type: 'message', module: 'chat', cmd: 'send', data: { content, session_id: sessionId } }));
}

function wsOnMessage(raw) {
  let f;
  try { f = JSON.parse(raw.toString()); } catch { return; }
  if (f.type === 'response' && f.reqId && pending.has(f.reqId)) {
    const p = pending.get(f.reqId);
    pending.delete(f.reqId);
    clearTimeout(p.timer);
    if (f.error) p.reject(new Error(typeof f.error === 'string' ? f.error : JSON.stringify(f.error)));
    else p.resolve(f.data ?? f.result ?? {});
    return;
  }
  // final 回复帧：message/chat/receive，role=assistant。
  if (f.type === 'message' && f.module === 'chat' && f.cmd === 'receive') {
    const d = f.data || {};
    const sid = d.session_id || '';
    if (!inbox.has(sid)) inbox.set(sid, []);
    inbox.get(sid).push({ role: d.role || '', content: String(d.content ?? '') });
  }
}

// 发一轮并等 final assistant 回复（ctx 模型不调工具——每轮恰一个 assistant receive）。
async function probeTurn(sessionId, content) {
  const before = (inbox.get(sessionId) || []).length;
  chatSend(sessionId, content);
  for (let i = 0; i < 60; i++) {
    await sleep(500);
    const msgs = inbox.get(sessionId) || [];
    if (msgs.length > before) {
      const last = msgs[msgs.length - 1];
      if (last.role === 'assistant') return last.content;
    }
  }
  fail('probe-turn', `30s 未收到 final 回复（session=${sessionId}）`);
}

// 解析 CTX| marker 为对象。
function parseCtx(reply, label) {
  const line = String(reply).split('\n').find((l) => l.startsWith('CTX|'));
  if (!line) fail(label, `回复无 CTX marker: ${String(reply).slice(0, 120)}`);
  const obj = {};
  for (const seg of line.split('|').slice(1)) {
    const kv = seg.split('=');
    if (kv.length === 2) obj[kv[0]] = kv[1];
  }
  obj._line = line;
  return obj;
}

async function main() {
  if (!fs.existsSync(BOT)) fail('preflight', `nemesisbot.exe 不存在: ${BOT}（先 cargo build --release -p nemesisbot）`);
  if (!fs.existsSync(AI_EXE)) fail('preflight', `testaiserver.exe 不存在: ${AI_EXE}`);
  fs.rmSync(HOME, { recursive: true, force: true });
  fs.mkdirSync(NHOME, { recursive: true });

  // 1. TestAIServer
  const ai = spawn(AI_EXE, ['--port', String(AI_PORT)], { stdio: 'ignore' });
  procs.push(ai);
  await waitHttp(`http://127.0.0.1:${AI_PORT}/v1/models`, 'TestAIServer');

  // 2. 隔离 home：onboard 提取 workspace 模板。
  const env = { ...process.env, NEMESISBOT_HOME: HOME };
  await new Promise((res, rej) => {
    const p = spawn(BOT, ['onboard', 'default'], { env, stdio: 'ignore' });
    procs.push(p);
    p.on('exit', (c) => (c === 0 ? res() : rej(new Error(`onboard exit ${c}`))));
  }).catch((e) => fail('onboard', e.message));
  if (!fs.existsSync(path.join(NHOME, 'workspace'))) fail('onboard', 'workspace 模板未提取');

  // 3. workspace 埋词：指令链特征词 + TIANGONG.md（知识库声明触发）。
  fs.writeFileSync(
    path.join(NHOME, 'workspace', 'CLAUDE.md'),
    '# CTXINSTRUCT-MARKER\n本文件是 e2e 指令链探针埋词——稳定块 instruct=1 的判定依据。\n',
  );
  fs.writeFileSync(
    path.join(NHOME, 'workspace', 'TIANGONG.md'),
    '# TIANGONG\n知识库根层声明（e2e：tiangong=1 判定依据——只声明不填内容）。\n',
  );
  // TIANGONG 声明段以 knowledge 功能开启为前提（knowledge_decl_section
  // 首行 !cfg.enabled → None），且层集合 = pair 的 code_root（根层 + 直接
  // 子目录）——pair 指向 workspace 自身使根层 TIANGONG.md 命中 pointer 声明。
  fs.writeFileSync(
    path.join(NHOME, 'workspace', 'config', 'config.knowledge.json'),
    JSON.stringify(
      {
        enabled: true,
        pairs: [
          {
            code_root: path.join(NHOME, 'workspace').replaceAll('\\', '/'),
            info_root: path.join(NHOME, 'workspace', 'tiangong-info').replaceAll('\\', '/'),
          },
        ],
      },
      null,
      2,
    ),
  );

  // 4. config：主对话模型 = ctx 探针；small_model = super（fork 摘要走真摘要场景）。
  const config = {
    version: '1.0',
    default_model: 'test/testai-ctx-1.0',
    model_list: [
      {
        model: 'test/testai-ctx-1.0',
        model_name: 'testai-ctx-1.0',
        api_base: `http://127.0.0.1:${AI_PORT}/v1`,
        api_key: 'test-key',
        provider: 'test',
        enabled: true,
      },
      {
        model: 'test/testai-super-1.0',
        model_name: 'testai-super-1.0',
        api_base: `http://127.0.0.1:${AI_PORT}/v1`,
        api_key: 'test-key',
        provider: 'test',
        enabled: true,
      },
    ],
    channels: {
      web: { enabled: true, host: '127.0.0.1', port: WS_PORT, auth_token: TOKEN },
      websocket: { enabled: false },
    },
    gateway: { host: '127.0.0.1', port: 18795 },
    agents: {
      small_model: 'test/testai-super-1.0',
      defaults: {
        workspace: '',
        restrict_to_workspace: true,
        llm: 'test/testai-ctx-1.0',
        max_tokens: 8192,
        temperature: 0.7,
        max_tool_iterations: 20,
        concurrent_request_mode: 'reject',
        queue_size: 8,
      },
    },
    security: { enabled: true },
    forge: { enabled: false },
    memory: { enabled: false },
    logging: { llm: { enabled: false } },
    cluster: { enabled: false },
  };
  fs.writeFileSync(path.join(NHOME, 'config.json'), JSON.stringify(config, null, 2));

  // 5. Gateway
  const gw = spawn(BOT, ['gateway'], { env, stdio: 'ignore' });
  procs.push(gw);
  await waitHttp(`http://127.0.0.1:${WS_PORT}/`, 'Gateway web');

  // 6. WS 连接（S26 首帧认证）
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

  const s1 = (await wsRequest('sessions', 'create', { title: 'ctx-probe-主' })).session_id;
  if (!s1) fail('sessions-create', 'session_id 空');
  ok('会话创建', `s1=${s1}`);

  // ═══ A. 位置 + B. 组装：四轮普通对话 ═══
  const hashes = new Set();
  for (let round = 1; round <= 4; round++) {
    const reply = await probeTurn(s1, `第 ${round} 轮探针`);
    const c = parseCtx(reply, `round${round}`);
    if (c.sys1 !== '1') fail(`round${round}-sys1`, `messages[0] 应为人格头: ${c._line}`);
    if (c.stable !== '1') fail(`round${round}-stable`, `messages[1] 应为稳定块: ${c._line}`);
    if (c.digest !== '1') fail(`round${round}-digest`, `动态快照缺失: ${c._line}`);
    if (c.du !== '1') fail(`round${round}-du`, `动态快照应在最后一条 user 之前: ${c._line}`);
    if (c.instruct !== '1') fail(`round${round}-instruct`, `指令链埋词不在稳定块: ${c._line}`);
    if (c.tiangong !== '1') fail(`round${round}-tiangong`, `TIANGONG 声明不在稳定块: ${c._line}`);
    if (c.last !== 'user') fail(`round${round}-last`, `最后一条消息应为 user: ${c._line}`);
    if (Number(c.n) < round * 2) fail(`round${round}-n`, `消息总数未随轮递增: n=${c.n}`);
    hashes.add(`${c.sh}:${c.sl}`);
    if (round === 1) ok(`轮 ${round} 位置+组装全对`, `n=${c.n} dpos=${c.dpos} sh=${c.sh}`);
  }
  if (hashes.size !== 1) fail('stable-hash', `四轮稳定块 hash 漂移（字节不稳定！）: ${[...hashes].join(' vs ')}`);
  ok('四轮稳定块逐字节恒等（sh/sl 跨轮不变）——缓存命中核心不变量成立', `sh=${[...hashes][0]}`);

  // ═══ C1. plan 模式流程 ═══
  await wsRequest('chat', 'set_mode', { session_id: s1, mode: 'plan' });
  const planReply = await probeTurn(s1, 'plan 模式探针');
  const pc = parseCtx(planReply, 'plan-round');
  if (pc.plan !== '1') fail('plan-inject', `plan 模式提示词未注入动态快照: ${pc._line}`);
  if (pc.stable !== '1' || !hashes.has(`${pc.sh}:${pc.sl}`)) fail('plan-stable', `plan 模式破坏稳定块字节: ${pc._line}`);
  ok('plan 模式：plan 提示词进动态快照，稳定块字节不动');

  await wsRequest('chat', 'set_mode', { session_id: s1, mode: 'build' });
  const backReply = await probeTurn(s1, '切回 build 探针');
  const bc = parseCtx(backReply, 'build-back-round');
  if (bc.plan !== '0') fail('plan-clear', `切回 build 后 plan 提示词仍注入: ${bc._line}`);
  ok('切回 build：plan 提示词清除');

  // ═══ C2. /compact 流程：压缩不破坏稳定块 ═══
  await wsRequest('chat', 'compact', { session_id: s1 });
  await sleep(4000); // 摘要生成（small_model=super 的 Sum 场景）+ 落盘
  const compReply = await probeTurn(s1, 'compact 后探针');
  const cc = parseCtx(compReply, 'compact-round');
  if (cc.stable !== '1') fail('compact-stable', `压缩后稳定块消失: ${cc._line}`);
  if (!hashes.has(`${cc.sh}:${cc.sl}`)) fail('compact-hash', `压缩改变稳定块字节: ${cc._line}（应恒等 ${[...hashes][0]}）`);
  ok('/compact 后：稳定块仍在 [1] 且逐字节不变（摘要折叠进 [0] 不打断缓存前缀）', `n=${cc.n}`);

  // ═══ C3. fork 流程：Branch Context 落 [2] + 稳定块跨会话恒等 ═══
  const forkRes = await fetch(`http://127.0.0.1:${WS_PORT}/api/chat/sessions/${encodeURIComponent(s1)}/fork`, {
    method: 'POST',
    headers: { 'X-Auth-Token': TOKEN, 'Content-Type': 'application/json' },
    body: JSON.stringify({ at_turn: 1 }),
  });
  if (!forkRes.ok) fail('fork-http', `HTTP ${forkRes.status}: ${await forkRes.text().catch(() => '')}`);
  const forkJson = await forkRes.json();
  const s2 = forkJson.session_id;
  if (!s2) fail('fork-id', JSON.stringify(forkJson).slice(0, 200));
  ok('fork 创建', `s2=${s2}`);
  await sleep(3000); // branch 摘要生成（≥3 轮遗弃 → small_model）+ sidecar 落盘

  const forkReply = await probeTurn(s2, 'fork 后探针');
  const fc = parseCtx(forkReply, 'fork-round');
  if (fc.branch !== '1') fail('fork-branch', `Branch Context 未注入: ${fc._line}`);
  if (fc.bpos !== '2') fail('fork-bpos', `Branch Context 应在 messages[2]: ${fc._line}`);
  if (fc.stable !== '1' || !hashes.has(`${fc.sh}:${fc.sl}`)) fail('fork-stable', `fork 后稳定块字节漂移: ${fc._line}`);
  ok('fork 后：Branch Context 落 [2]，稳定块与主会话逐字节恒等', `bpos=${fc.bpos} sh=${fc.sh}`);

  const forkReply2 = await probeTurn(s2, 'fork 第二轮探针');
  const fc2 = parseCtx(forkReply2, 'fork-round2');
  if (fc2.branch !== '1' || !hashes.has(`${fc2.sh}:${fc2.sl}`)) fail('fork-round2', `第二轮 fork 会话形态漂移: ${fc2._line}`);
  ok('fork 会话第二轮形态保持');

  console.log('ALL PASS — 提示词三层拆分 e2e（位置/组装/流程）真链路验证');
  cleanup();
  process.exit(0);
}

main().catch((e) => fail('unhandled', e.stack || e.message));
