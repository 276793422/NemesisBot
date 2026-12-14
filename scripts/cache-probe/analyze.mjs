// 缓存命中率分析：wire 抓包 → 每轮 usage 命中率 + 相邻请求前缀 diff（断裂点定位）
// 用法：node analyze.mjs <baseSeq>   （只分析 baseSeq 之后的抓包）
import { readFileSync, readdirSync } from 'node:fs';

const WIRE_DIR = new URL('./wire/', import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, '$1');
const baseSeq = Number(process.argv[2] || 0);

function listFiles(prefix) {
  const out = [];
  for (const f of readdirSync(WIRE_DIR)) {
    const m = f.match(new RegExp(`^${prefix}(\\d+)\\.(json|txt)$`));
    if (m && Number(m[1]) > baseSeq) out.push({ n: Number(m[1]), f });
  }
  return out.sort((a, b) => a.n - b.n);
}

const metas = listFiles('meta_').map(({ n, f }) => ({ n, ...JSON.parse(readFileSync(WIRE_DIR + f, 'utf8')) }));
const reqs = new Map(listFiles('req_').map(({ n, f }) => [n, JSON.parse(readFileSync(WIRE_DIR + f, 'utf8'))]));

// 消息指纹：内容 hash + 长度（快速对比）
function h32(s) {
  let h = 0x811c9dc5;
  for (let i = 0; i < s.length; i++) { h ^= s.charCodeAt(i); h = Math.imul(h, 0x01000193); }
  return (h >>> 0).toString(16).padStart(8, '0');
}
function msgFingerprint(m) {
  const c = typeof m.content === 'string' ? m.content : JSON.stringify(m.content);
  return `${m.role}:${c.length}:${h32(c)}`;
}
function sysFingerprint(req) {
  const s = req.system;
  if (!s) return 'null';
  return Array.isArray(s)
    ? s.map(b => `${b.type ?? '?'}:${(b.text ?? '').length}:${h32(b.text ?? '')}:${b.cache_control ? 'CC' : '-'}`).join('|')
    : `str:${s.length}:${h32(s)}`;
}

console.log(`=== 抓包 ${metas.length} 个请求（seq > ${baseSeq}）===`);
console.log('n    | msgs | in     | cache_read | create | hit%   | cc | sys_fp');
for (const m of metas) {
  const inp = m.usage?.input_tokens ?? '?';
  const cr = m.usage?.cache_read_input_tokens ?? 0;
  const cc = m.usage?.cache_creation_input_tokens ?? 0;
  const denom = (typeof inp === 'number' ? inp : 0) + cr;
  const hit = denom > 0 ? ((cr / denom) * 100).toFixed(1) : '0.0';
  const req = reqs.get(m.n);
  const sysfp = req ? sysFingerprint(req) : '?';
  console.log(`#${String(m.n).padEnd(4)}| ${(m.msgs ?? '?') + ''} | ${String(inp).padEnd(6)} | ${String(cr).padEnd(10)} | ${String(cc).padEnd(6)} | ${hit.padEnd(6)} | ${m.has_cache_control ? 'Y' : 'N'}  | ${sysfp}`);
}

// 相邻请求前缀 diff（同 path 且都有 req body）
console.log('\n=== 相邻请求前缀 diff ===');
let prev = null;
for (const m of metas) {
  const req = reqs.get(m.n);
  if (!req) { prev = null; continue; }
  if (prev) {
    const a = prev.messages || [], b = req.messages || [];
    let diverge = -1;
    for (let i = 0; i < Math.max(a.length, b.length); i++) {
      if (i >= a.length || i >= b.length || JSON.stringify(a[i]) !== JSON.stringify(b[i])) { diverge = i; break; }
    }
    const sameSys = sysFingerprint(prev) === sysFingerprint(req);
    const toolsSame = JSON.stringify(prev.tools ?? null) === JSON.stringify(req.tools ?? null);
    console.log(`#${prev.n}→#${m.n}: sys ${sameSys ? 'SAME' : 'DIFF(' + sysFingerprint(prev) + '→' + sysFingerprint(req) + ')'} | tools ${toolsSame ? 'same' : 'DIFF'} | msgs ${a.length}→${b.length} diverge@${diverge === -1 ? 'NONE(全同)' : diverge}`);
  }
  prev = req;
}
