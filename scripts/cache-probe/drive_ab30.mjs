// 受控 A/B 缓存实验（30 轮长对话版）：与 run_ab.sh 配套。
// env: WS_URL, ROUNDS_OUT, EXPECTED_ROUNDS(默认 30)
// 全部轮完成 exit 0；任一轮失败 exit 1（外层场景级重试）。
import { WebSocket } from 'ws';
import { readFileSync, readdirSync, writeFileSync } from 'node:fs';

const WS_URL = process.env.WS_URL || 'ws://127.0.0.1:41400/ws?token=glmcache-tok';
const ROUNDS_OUT = process.env.ROUNDS_OUT || 'rounds.json';
const EXPECTED = Number(process.env.EXPECTED_ROUNDS || 30);
const WIRE_DIR = 'C:/AI/NemesisBot_Rust_2/target/glm-cache-probe/wire/';

function wireMaxSeq() {
  let max = 0;
  for (const f of readdirSync(WIRE_DIR)) {
    const m = f.match(/^meta_(\d+)\.json$/);
    if (m) max = Math.max(max, Number(m[1]));
  }
  return max;
}
const baseSeq = wireMaxSeq();

const ws = new WebSocket(WS_URL);
let reqId = 0;
const pending = new Map();

await new Promise((res, rej) => { ws.once('open', res); ws.once('error', rej); });
ws.send(JSON.stringify({ type: 'auth', token: 'glmcache-tok' }));
await new Promise((res, rej) => {
  const h = d => { const m = JSON.parse(d.toString()); if (m.type === 'auth_ok' || m.type === 'auth_result') { ws.off('message', h); res(m); } else if (m.type === 'auth_fail') rej(new Error('auth failed')); };
  ws.on('message', h);
});
console.log('auth ok');

function request(module, cmd, data) {
  const id = `r${++reqId}`;
  return new Promise((res, rej) => {
    pending.set(id, { res, rej });
    ws.send(JSON.stringify({ type: 'request', module, cmd, reqId: id, data }));
    setTimeout(() => { if (pending.has(id)) { pending.delete(id); rej(new Error(`timeout ${module}.${cmd}`)); } }, 60000);
  });
}
ws.on('message', d => {
  const m = JSON.parse(d.toString());
  if (m.type === 'response' && pending.has(m.reqId)) { pending.get(m.reqId).res(m); pending.delete(m.reqId); }
});

let sessionId = null;
async function ensureSession() {
  if (sessionId) return sessionId;
  const r = await request('sessions', 'create', { title: 'glm-cache-ab30' });
  const data = r.data || (r.payload && r.payload.data) || {};
  sessionId = data.session_id || data.id;
  if (!sessionId) throw new Error(`sessions.create no session_id: ${JSON.stringify(r).slice(0, 300)}`);
  console.log('session created:', sessionId);
  return sessionId;
}
function chatSend(content) {
  return new Promise((res, rej) => {
    const sid = sessionId;
    ws.send(JSON.stringify({ type: 'message', module: 'chat', cmd: 'send', data: sid ? { content, session_id: sid } : { content } }));
    const timer = setTimeout(() => { ws.off('message', h); rej(new Error(`chat reply timeout: ${content.slice(0, 30)}`)); }, 240000);
    const h = d => {
      const m = JSON.parse(d.toString());
      if (m.type === 'message' && m.module === 'chat' && m.cmd === 'receive') {
        const data = m.data || {};
        if (!sessionId && data.session_id) sessionId = data.session_id;
        if (data.role === 'assistant' && (!sid || data.session_id === sid)) {
          clearTimeout(timer); ws.off('message', h);
          res(data);
        }
      }
    };
    ws.on('message', h);
  });
}
const sleep = ms => new Promise(r => setTimeout(r, ms));

const rounds = [];
async function doRound(label, content) {
  await ensureSession();
  const before = wireMaxSeq();
  const t0 = Date.now();
  const reply = await chatSend(content);
  const wall = Date.now() - t0;
  await sleep(5000);
  const metas = [];
  for (let n = before + 1; n <= wireMaxSeq(); n++) {
    try {
      const meta = JSON.parse(readFileSync(`${WIRE_DIR}meta_${n}.json`, 'utf8'));
      metas.push({ n, ...meta });
    } catch { /* 尚未落盘 */ }
  }
  const row = { label, wall_ms: wall, session: sessionId, metas, reply_preview: (reply.content || '').slice(0, 60) };
  rounds.push(row);
  const usageStr = metas.map(m => `#${m.n}:in=${m.usage?.input_tokens},cr=${m.usage?.cache_read_input_tokens}`).join(' | ');
  console.log(`[${label}] wall=${wall}ms calls=${metas.length} → ${usageStr}`);
  return row;
}

// === 30 轮正常使用形态（问答/工具/思考/闲聊混合，避开记忆存储轮） ===
const script = [
  ['R1', '你好，请介绍一下你自己。'],
  ['R2', '刚才你说到的能力里，哪一个最常用？'],
  ['R3', '用 list_dir 工具看一下工作区里有什么文件。'],
  ['R4', '把 docs/README.md 的内容读出来告诉我。'],
  ['R5', '结合刚才读到的文档，用一句话概括这个工作区是做什么的。'],
  ['R6', '谢谢。你平时是怎么处理长对话的？会不会主动总结之前的内容？'],
  ['R7', '如果要把这个工作区改造成一个日志分析工具，你的整体思路是什么？只需给出计划，不要动手。'],
  ['R8', '回到正题。你这个计划里第一步是什么？'],
  ['R9', '用 list_dir 看看 docs 目录下有哪些文件。'],
  ['R10', '随便挑其中一个文件，告诉我它大概讲什么。'],
  ['R11', '你觉得一个理想的 AI 助手应该具备哪三个特质？'],
  ['R12', '这三个特质里，哪个最难做到？为什么？'],
  ['R13', '换个话题：Rust 语言里 Vec 和 VecDeque 的区别是什么？'],
  ['R14', '那什么场景下应该选 VecDeque？'],
  ['R15', '用 list_dir 看看 workspace 的 skills 目录结构。'],
  ['R16', '你觉得技能系统和插件系统最大的区别是什么？'],
  ['R17', '回到日志分析工具的计划：你觉得最难的部分在哪？'],
  ['R18', '如果只有一周时间，你会怎么砍需求？'],
  ['R19', '这个砍法有什么风险？'],
  ['R20', '聊点轻松的：你最喜欢回答哪类问题？'],
  ['R21', '为什么这类问题让你觉得有意思？'],
  ['R22', '用 list_dir 看看 workspace/config 目录。'],
  ['R23', '配置文件多会不会让用户困惑？怎么改进？'],
  ['R24', '你觉得默认配置应该偏向安全还是易用？'],
  ['R25', '回到日志分析工具：如果现在开始动手，第一步写什么代码？'],
  ['R26', '这一步大概要多久？'],
  ['R27', '如果中途发现方向错了，怎么办？'],
  ['R28', '总结一下我们今天聊过的所有话题，每个一句话。'],
  ['R29', '这些话题里你觉得哪个最有价值？'],
  ['R30', '最后：给我一句建议，关于怎么用好 AI 助手。'],
];

for (const [label, content] of script) {
  await doRound(label, content);
}

writeFileSync(ROUNDS_OUT, JSON.stringify({ baseSeq, sessionId, rounds }, null, 2));
console.log(`\ndone: ${rounds.length} rounds, session=${sessionId}, wire base=${baseSeq}, final seq=${wireMaxSeq()}`);
if (rounds.length !== EXPECTED) { console.error(`EXPECTED ${EXPECTED} rounds, got ${rounds.length}`); process.exit(1); }
ws.close();
process.exit(0);
