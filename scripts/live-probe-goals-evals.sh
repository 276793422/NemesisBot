#!/usr/bin/env bash
# 活体探针：goals 评估台账读失败分型（BUG-20261223-039）
#   真 gateway（隔离 home）+ WSAPI goals.evals / goals.get 三态：
#   A 正常：G1 台账 3 条 → goals.evals 回 3 条、无 WARN
#   C 缺席：G2 无台账文件（NotFound）→ 空表、无 WARN
#   B 注入：G1 台账位点换成目录（非 NotFound 读失败）→ 空表不炸 + gateway
#     日志 WARN「读评估台账失败」（修复前静默空表 = 展示面「零评估史」
#     假象无从定位）
# 判据与二进制形态自洽：exe 含 WARN 文案字节 = 修复后，期望 2 条 WARN
#   （goals.evals + goals.get 详情各一）；不含 = 修复前，期望 0 条。
# 用法：bash scripts/live-probe-goals-evals.sh
#   需先 cargo build --release -p nemesisbot；node + web/node_modules 的 ws
set -u
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
# Windows 形态根路径（PowerShell ExecutablePath 匹配用；BUG-20261203-043）
ROOT_WIN="$(cygpath -w "$ROOT" 2>/dev/null || echo "$ROOT")"
HOME_DIR="$ROOT/target/liveprobe-goals-home"
BIN="$ROOT/target/release/nemesisbot.exe"
DRIVER="$ROOT/target/liveprobe-goals-driver.mjs"
WEB_PORT=42335
HEALTH_PORT=42336
export NEMESISBOT_HOME="$HOME_DIR"
# nemesis-path 语义：NEMESISBOT_HOME 指向父目录，真实 home = <env>/.nemesisbot
REAL_HOME="$HOME_DIR/.nemesisbot"
WS="$REAL_HOME/workspace"
GW_LOG="$ROOT/target/liveprobe-goals-gw.log"
DRV_LOG="$ROOT/target/liveprobe-goals-drive.log"
MARK="读评估台账失败"

# 本 checkout release 目录下的 nemesisbot 进程数（锚定路径 + `\` 组件边界，
# 相邻 checkout 的 release 网关不匹配）。
count_probe_procs() {
  powershell -NoProfile -Command "@(Get-CimInstance Win32_Process -Filter \"Name='nemesisbot.exe'\" | Where-Object { \$_.ExecutablePath -like \"$ROOT_WIN\\target\\release\\*\" }).Count" | tr -d '\r\n '
}

kill_probe_procs() {
  # git-bash 的 $! 是 MSYS 伪 PID，taskkill 杀不到——按 exe 路径精准杀真实进程。
  powershell -NoProfile -Command "Get-CimInstance Win32_Process -Filter \"Name='nemesisbot.exe'\" | Where-Object { \$_.ExecutablePath -like \"$ROOT_WIN\\target\\release\\*\" } | ForEach-Object { Stop-Process -Id \$_.ProcessId -Force }" > /dev/null 2>&1
}

echo "== 0. 预检 ="
PRE="$(count_probe_procs)"
echo "pre-existing nemesisbot under target/release = $PRE"
if [ "$PRE" != "0" ]; then
  echo "ABORT: 已有本 checkout release 进程在跑，不盲杀（只杀本探针自己起的）"
  exit 9
fi
if grep -a -q "$MARK" "$BIN"; then BIN_FIXED=1; else BIN_FIXED=0; fi
echo "binary: $(ls -la --time-style=long-iso "$BIN" | awk '{print $5, $6, $7}')  contains-warn-mark=$BIN_FIXED"

echo "== 1. 全新隔离 home + onboard（提取模板）="
rm -rf "$HOME_DIR"
"$BIN" onboard default > "$ROOT/target/liveprobe-goals-onboard.log" 2>&1 || echo "onboard exit=$?（继续）"
test -f "$REAL_HOME/config.json" || { echo "ABORT: 隔离 home 未生成 config.json"; exit 9; }
test ! -e "$ROOT/.nemesisbot" || { echo "ABORT: 仓库根出现 .nemesisbot（落点越界）"; exit 9; }

echo "== 2. 写 bench 形态 config.json ="
python - "$REAL_HOME" "$WEB_PORT" "$HEALTH_PORT" <<'PYEOF'
import json, sys
home, web_port, health_port = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
config = {
    "version": "1.0", "default_model": "test/testai-1.1",
    "model_list": [{"model": "test/testai-1.1", "model_name": "testai-1.1",
                    "api_base": "http://127.0.0.1:1/v1", "api_key": "test-key",
                    "provider": "test", "enabled": True}],
    "channels": {"web": {"enabled": True, "host": "127.0.0.1", "port": web_port,
                          "auth_token": "probe-token"},
                  "websocket": {"enabled": False}},
    "gateway": {"host": "127.0.0.1", "port": health_port},
    "agents": {"defaults": {"workspace": "", "restrict_to_workspace": True,
                             "llm": "test/testai-1.1", "max_tokens": 8192,
                             "temperature": 0.7, "max_tool_iterations": 20,
                             "concurrent_request_mode": "reject", "queue_size": 8}},
    "security": {"enabled": True},
    "forge": {"enabled": False},
    "logging": {"llm": {"enabled": False}},
    "cluster": {"enabled": False},
}
open(home + "/config.json", "w", encoding="utf-8").write(json.dumps(config, indent=2))
print("config written")
PYEOF

echo "== 3. 播种 goals 注册表（G1/G2）+ G1 评估台账 3 条 ="
python - "$WS" <<'PYEOF'
import json, os, sys, time
ws = sys.argv[1]
now = int(time.time() * 1000)
os.makedirs(ws + "/config", exist_ok=True)
os.makedirs(ws + "/goals", exist_ok=True)
def entry(gid):
    return {"id": gid, "session_key": "agent:main:session:probe039-" + gid.lower(),
            "status": "active", "created_by": "human", "max_rounds": 16, "rounds_used": 0,
            "eval_model": None, "blocked_code": None, "blocked_message": None,
            "created_at_ms": now, "updated_at_ms": now}
json.dump([entry("G1"), entry("G2")],
          open(ws + "/config/goals.json", "w", encoding="utf-8"), ensure_ascii=True, indent=2)
with open(ws + "/goals/G1.evals.jsonl", "w", encoding="utf-8") as f:
    for i in range(3):
        f.write(json.dumps({"at_ms": now + i, "round": i + 1, "verdict": "continue",
                            "gap": "gap-%d" % i, "model": "test/testai-1.1",
                            "duration_ms": 10, "raw_excerpt": ""}, ensure_ascii=True) + "\n")
for gid in ("G1", "G2"):
    open(ws + "/goals/%s.goal.md" % gid, "w", encoding="utf-8").write("# probe goal %s\n" % gid)
print("seeded goals.json(G1,G2) + G1.evals.jsonl(3) + goal.md x2")
PYEOF

echo "== 4. 起 gateway（:$WEB_PORT / health :$HEALTH_PORT）="
"$BIN" gateway > "$GW_LOG" 2>&1 &
READY=0
for i in $(seq 1 40); do
  if curl -s "http://127.0.0.1:$HEALTH_PORT/health" > /dev/null 2>&1; then
    echo "gateway ready after ${i}s"; READY=1; break
  fi
  sleep 1
done
if [ "$READY" != "1" ]; then
  echo "ABORT: gateway 40s 未就绪（见 $GW_LOG）"
  kill_probe_procs
  exit 9
fi
sleep 2
grep -a -q "\[WebServer\] Listening on 127.0.0.1:$WEB_PORT" "$GW_LOG" \
  || echo "WARN: 日志未见 WebServer Listening on :$WEB_PORT（口被占 bump？见 $GW_LOG）"

echo "== 5. WS 驱动（auth → list → A/C → 注入 → B）="
cat > "$DRIVER" <<'JSEOF'
// BUG-20261223-039 活体探针驱动：单 WS 连接三态驱动 goals.evals / goals.get。
import { createRequire } from 'module';
import fs from 'fs';
const require = createRequire(process.env.PROBE_REQ_BASE);
const WebSocket = require('ws');
const ws = new WebSocket(process.env.PROBE_WS);
const evalsPath = process.env.PROBE_EVALS;
let seq = 0;
const pending = new Map();
function call(module, cmd, data) {
  return new Promise((resolve, reject) => {
    const reqId = `probe039-${++seq}`;
    const timer = setTimeout(() => { pending.delete(reqId); reject(new Error(`TIMEOUT ${module}.${cmd}`)); }, 20000);
    pending.set(reqId, (v) => { clearTimeout(timer); resolve(v); });
    ws.send(JSON.stringify({ type: 'request', module, cmd, reqId, data }));
  });
}
ws.on('error', (e) => { console.log('WS_ERROR', e.message); process.exit(2); });
ws.on('open', () => ws.send(JSON.stringify({ type: 'auth', token: process.env.PROBE_TOKEN || '' })));
ws.on('message', (raw) => {
  let v;
  try { v = JSON.parse(raw.toString()); } catch { return; }
  if (v.type === 'auth_ok') { run().catch((e) => { console.log('DRIVE_ERROR', e.message); process.exit(3); }); return; }
  if (v.type === 'auth_err') { console.log('AUTH_ERR', JSON.stringify(v).slice(0, 200)); process.exit(2); return; }
  if (v.type === 'response' && pending.has(v.reqId)) {
    const cb = pending.get(v.reqId);
    pending.delete(v.reqId);
    cb(v);
  }
});
async function run() {
  const out = {};
  out.list = await call('goals', 'list', {});
  out.A_g1 = await call('goals', 'evals', { id: 'G1' });   // A：正常台账
  out.C_g2 = await call('goals', 'evals', { id: 'G2' });   // C：台账缺席（NotFound）
  fs.unlinkSync(evalsPath);                                // B：位点换目录（非 NotFound 读失败）
  fs.mkdirSync(evalsPath);
  out.B_g1_evals = await call('goals', 'evals', { id: 'G1' });
  out.B_g1_detail = await call('goals', 'get', { id: 'G1' });  // 第二消费面（详情视图）
  console.log('RESULT ' + JSON.stringify(out));
  ws.close();
  process.exit(0);
}
JSEOF
# 逐行独立赋值（多行续行 + 多处嵌套 "$("$…")" 的组合触发 bash 解析怪癖）。
PROBE_REQ_BASE="$(cygpath -m "$ROOT/web/node_modules")/"
PROBE_WS="ws://127.0.0.1:$WEB_PORT/ws"
PROBE_EVALS="$(cygpath -m "$WS/goals/G1.evals.jsonl")"
export PROBE_REQ_BASE PROBE_WS PROBE_EVALS
export PROBE_TOKEN="probe-token"
node "$DRIVER" > "$DRV_LOG" 2>&1
DRV_EXIT=$?
echo "driver exit=$DRV_EXIT"

echo "== 6. 判定 ="
python - "$DRV_LOG" "$GW_LOG" "$BIN_FIXED" "$MARK" <<'PYEOF'
import json, sys
# Windows 控制台 cp1252 编码崩（中文 PASS 打印）——脚本内 reconfigure 自管。
sys.stdout.reconfigure(encoding="utf-8", errors="replace")
drv, gwlog, bin_fixed, mark = sys.argv[1], sys.argv[2], sys.argv[3] == "1", sys.argv[4]
res = None
for line in open(drv, encoding="utf-8", errors="replace"):
    if line.startswith("RESULT "):
        res = json.loads(line[7:])
warns = [l.strip() for l in open(gwlog, encoding="utf-8", errors="replace")
         if mark in l and " WARN " in l]
ok = True
def need(cond, label, detail):
    global ok
    print(("PASS " if cond else "FAIL ") + label + "：" + str(detail))
    ok = ok and bool(cond)
need(res is not None, "驱动连通（auth + 5 请求全部有应答）",
     "RESULT 行在" if res else "无 RESULT 行（见 drive 日志）")
if res:
    def err(k):
        return (res.get(k) or {}).get("error")
    def data(k):
        return (res.get(k) or {}).get("data") or {}
    need(not err("list") and data("list").get("total") == 2,
         "注册表加载（G1/G2 在册）", data("list").get("total"))
    a = data("A_g1").get("evals") or []
    need(not err("A_g1") and [r.get("round") for r in a] == [1, 2, 3],
         "A 正常台账 3 条原序返回", [r.get("round") for r in a])
    c = data("C_g2").get("evals")
    need(not err("C_g2") and c == [], "C 台账缺席（NotFound）→ 空表", c)
    b = data("B_g1_evals").get("evals")
    need(not err("B_g1_evals") and b == [], "B 注入读失败 → goals.evals 空表不炸", b)
    d = data("B_g1_detail").get("evals")
    need(not err("B_g1_detail") and d == [], "B 注入读失败 → goals.get 详情 evals 空表不炸", d)
g1 = [w for w in warns if "G1.evals.jsonl" in w]
g2 = [w for w in warns if "G2.evals.jsonl" in w]
expect = 2 if bin_fixed else 0
need(len(warns) == expect, "WARN「%s」条数与二进制形态一致" % mark,
     "count=%d（二进制%s）" % (len(warns), "含修复=期望 2" if bin_fixed else "修复前=期望 0"))
need(len(g1) == len(warns) and not g2,
     "WARN 只落在注入位点（G1），C 态（G2 缺席）静默", "G1=%d G2=%d" % (len(g1), len(g2)))
for w in warns:
    print("  WARN 行：" + w[:260])
sys.exit(0 if ok else 1)
PYEOF
ASSERT_EXIT=$?

echo "== 7. 清理（只杀本探针起的进程；夹具 home 删除）="
kill_probe_procs
sleep 2
echo "post-kill nemesisbot under target/release = $(count_probe_procs)（期望 0）"
rm -rf "$HOME_DIR" 2>/dev/null
test ! -e "$HOME_DIR" || echo "NOTE: 夹具 home 残留（AV 瞬时句柄）：$HOME_DIR"
echo "ASSERT_EXIT=$ASSERT_EXIT（0=驱动三态 + WARN 条数均与二进制形态自洽）"
# 断言退码传播（末行 echo 会吞掉非零退码——脚本消费方恒假绿）。
exit "$ASSERT_EXIT"
