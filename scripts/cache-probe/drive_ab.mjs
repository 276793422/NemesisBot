// 受控 A/B 缓存实验驱动：与 drive.mjs 同一轮次文本，参数化入口。
// env: WS_URL, ROUNDS_OUT（rounds json 输出路径）
// 8 轮全完成 exit 0；任一轮失败 exit 1（外层场景级重试）。
import { WebSocket } from 'ws';
import { readFileSync, readdirSync, writeFileSync } from 'node:fs';

const WS_URL = process.env.WS_URL || 'ws://127.0.0.1:41400/ws?token=glmcache-tok';
const ROUNDS_OUT = process.env.ROUNDS_OUT || 'rounds.json';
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
  const r = await request('sessions', 'create', { title: 'glm-cache-ab' });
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
  const row = { label, wall_ms: wall, session: sessionId, metas, reply_preview: (reply.content || '').slice(0, 80) };
  rounds.push(row);
  const usageStr = metas.map(m => `#${m.n}:in=${m.usage?.input_tokens},cr=${m.usage?.cache_read_input_tokens}`).join(' | ');
  console.log(`[${label}] wall=${wall}ms LLM calls: ${metas.length} → ${usageStr}`);
  return row;
}

await doRound('R1 首轮', '你好，请介绍一下你自己。');
await doRound('R2 追问', '刚才你说到的能力里，哪一个最常用？');
await doRound('R3 列目录', '用 list_dir 工具看一下工作区里有什么文件。');
await doRound('R4 读文件', '把 docs/README.md 的内容读出来告诉我。');
await doRound('R5 继续聊', '结合刚才读到的文档，用一句话概括这个工作区是做什么的。');
await doRound('R6 闲聊', '谢谢。最后再聊聊：你平时是怎么处理长对话的？会不会主动总结之前的内容？');
await doRound('R7 plan 轮', '现在进入计划模式：如果要把这个工作区改造成一个日志分析工具，你的思路是什么？只需给出计划，不要动手。');
await doRound('R8 回 build', '退出计划模式。直接回答：你刚才的计划里第一步是什么？');

writeFileSync(ROUNDS_OUT, JSON.stringify({ baseSeq, sessionId, rounds }, null, 2));
console.log(`\ndone: ${rounds.length} rounds, session=${sessionId}, wire base=${baseSeq}, final seq=${wireMaxSeq()}`);
ws.close();
process.exit(0);
