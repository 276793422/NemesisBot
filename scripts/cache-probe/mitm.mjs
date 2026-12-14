// 轻量 MITM 转发代理：127.0.0.1:15722 → 192.168.1.104:15721
// 每请求落盘 req_XX.json（原始请求体）+ resp_XX.txt（SSE 原文/JSON 原文）+ meta_XX.json（时间戳/延迟/usage 提取）
// 用途：GLM 缓存命中率实测——真 gateway wire 请求抓包 + 每轮 usage 曲线
import http from 'node:http';
import { writeFileSync, mkdirSync, existsSync, readdirSync } from 'node:fs';

const LISTEN_PORT = 15722;
const UPSTREAM_HOST = '192.168.1.104';
const UPSTREAM_PORT = 15721;
const OUT_DIR = new URL('./wire/', import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, '$1');

mkdirSync(OUT_DIR, { recursive: true });

// 序号接续（重启代理不覆盖旧抓包）
function nextSeq() {
  let max = 0;
  if (existsSync(OUT_DIR)) {
    for (const f of readdirSync(OUT_DIR)) {
      const m = f.match(/^req_(\d+)\.json$/);
      if (m) max = Math.max(max, Number(m[1]));
    }
  }
  return max + 1;
}
let seq = nextSeq();

const server = http.createServer((req, res) => {
  const n = seq++;
  const chunks = [];
  req.on('data', c => chunks.push(c));
  req.on('end', () => {
    const body = Buffer.concat(chunks);
    const t0 = Date.now();

    // 落请求
    let reqJson = null;
    try { reqJson = JSON.parse(body.toString('utf8')); } catch { /* 非 JSON */ }
    if (reqJson) writeFileSync(`${OUT_DIR}req_${n}.json`, JSON.stringify(reqJson, null, 2));

    const upReq = http.request(
      { host: UPSTREAM_HOST, port: UPSTREAM_PORT, path: req.url, method: req.method, headers: { ...req.headers, host: `${UPSTREAM_HOST}:${UPSTREAM_PORT}` } },
      upRes => {
        res.writeHead(upRes.statusCode || 500, upRes.headers);
        const respChunks = [];
        upRes.on('data', c => { respChunks.push(c); res.write(c); });
        upRes.on('end', () => {
          const ms = Date.now() - t0;
          const raw = Buffer.concat(respChunks).toString('utf8');
          writeFileSync(`${OUT_DIR}resp_${n}.txt`, raw);

          // usage 提取（SSE message_start/message_delta 或 JSON 响应）
          let usage = null; let model = null;
          if (raw.startsWith('data:') || raw.includes('\ndata:')) {
            for (const line of raw.split('\n')) {
              const m = line.match(/^data: (.+)$/);
              if (!m) continue;
              try {
                const j = JSON.parse(m[1]);
                if (j.message?.usage) { usage = j.message.usage; model = j.message?.model; }
                if (j.usage) { usage = { ...(usage || {}), ...j.usage }; }
                if (j.type === 'message_start' && j.message?.model) model = j.message.model;
              } catch { /* 忽略非 JSON 行 */ }
            }
          } else {
            try {
              const j = JSON.parse(raw);
              usage = j.usage; model = j.model;
            } catch { /* 非 JSON */ }
          }
          const meta = { n, ms, path: req.url, status: upRes.statusCode, model, usage, has_cache_control: reqJson ? JSON.stringify(reqJson).includes('cache_control') : false, req_chars: reqJson ? JSON.stringify(reqJson).length : 0, msgs: reqJson?.messages?.length ?? null };
          writeFileSync(`${OUT_DIR}meta_${n}.json`, JSON.stringify(meta, null, 2));
          console.log(`[#${n}] ${req.url} ${upRes.statusCode} ${ms}ms usage=${JSON.stringify(usage)}`);
          res.end();
        });
        upRes.on('error', e => { console.error(`[#${n}] upstream error:`, e.message); res.end(); });
      }
    );
    upReq.on('error', e => {
      console.error(`[#${n}] connect error:`, e.message);
      res.writeHead(502, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ error: { type: 'proxy_error', message: e.message } }));
    });
    upReq.end(body);
  });
});

server.listen(LISTEN_PORT, '127.0.0.1', () => {
  console.log(`MITM listening on 127.0.0.1:${LISTEN_PORT} -> ${UPSTREAM_HOST}:${UPSTREAM_PORT}, out=${OUT_DIR}, next_seq=${seq}`);
});
