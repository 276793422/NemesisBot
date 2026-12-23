#!/usr/bin/env bash
# 活体冒烟：goals / loops 的 id 分配健康路径（BUG-20261223-040）
#   条目流核重构（alloc → *_in(条目流)）后的真二进制回归冒烟：隔离 home
#   预埋高位残留文件 + 干扰项 → WSAPI 建 goal / loop → 新 id 必须跳过残留号。
#   逐项枚举错误臂是 OS 枚举中途失败形态，无法确定性活体复现——由 store
#   单测的条目流故障注入钉住；本探针只钉「健康路径不被重构改坏」，
#   修复前后二进制都应全绿。
# 用法：bash scripts/live-probe-id-alloc-smoke.sh
#   需先 cargo build --release -p nemesisbot；node + web/node_modules 的 ws
set -u
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
# Windows 形态根路径（PowerShell ExecutablePath 匹配用；BUG-20261203-043）
ROOT_WIN="$(cygpath -w "$ROOT" 2>/dev/null || echo "$ROOT")"
HOME_DIR="$ROOT/target/liveprobe-alloc-home"
BIN="$ROOT/target/release/nemesisbot.exe"
DRIVER="$ROOT/target/liveprobe-alloc-driver.mjs"
WEB_PORT=42339
HEALTH_PORT=42340
export NEMESISBOT_HOME="$HOME_DIR"
# nemesis-path 语义：NEMESISBOT_HOME 指向父目录，真实 home = <env>/.nemesisbot
REAL_HOME="$HOME_DIR/.nemesisbot"
WS="$REAL_HOME/workspace"
GW_LOG="$ROOT/target/liveprobe-alloc-gw.log"
DRV_LOG="$ROOT/target/liveprobe-alloc-drive.log"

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
echo "binary: $(ls -la --time-style=long-iso "$BIN" | awk '{print $5, $6, $7}')  contains-fix-mark=$(grep -a -c '清单可能不全，按已枚举部分返回' "$BIN")"

echo "== 1. 全新隔离 home + onboard（提取模板）="
rm -rf "$HOME_DIR"
"$BIN" onboard default > "$ROOT/target/liveprobe-alloc-onboard.log" 2>&1 || echo "onboard exit=$?（继续）"
test -f "$REAL_HOME/config.json" || { echo "ABORT: 隔离 home 未生成 config.json"; exit 9; }
test ! -e "$ROOT/.nemesisbot" || { echo "ABORT: 仓库根出现 .nemesisbot（落点越界）"; exit 9; }

echo "== 2. 写探针形态 config.json ="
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

echo "== 3. 播种高位残留 + 干扰项（注册表空 = 文件-注册表错位态）=="
mkdir -p "$WS/goals" "$WS/loops"
printf '# leftover goal 7\n' > "$WS/goals/G7.goal.md"
printf 'notes\n' > "$WS/goals/notes.txt"
printf 'not a goal\n' > "$WS/goals/G8notes.md"
cat > "$WS/loops/L4.json" <<'JSONEOF'
{"id":"L4","goal":"leftover loop","session_key":"agent:main:session:none","status":"done","budget":{"max_turns_total":0,"wall_clock_budget_secs":0,"max_tokens":0},"spent":{"turns":0,"tokens":0},"started_at_ms":1,"updated_at_ms":1}
JSONEOF
printf '{"id":"L3","noise":true}\n' > "$WS/loops/L3.json.bak"
printf 'readme\n' > "$WS/loops/README.txt"
echo "seeded goals/{G7.goal.md,notes.txt,G8notes.md} + loops/{L4.json,L3.json.bak,README.txt}（期望新号 G8 / L5）"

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

echo "== 5. WS 驱动（建会话 → 建 goal / loop → 读回）=="
cat > "$DRIVER" <<'JSEOF'
// BUG-20261223-040 活体冒烟驱动：建会话 → goals.create / loops.create → 读回。
import { createRequire } from 'module';
const require = createRequire(process.env.PROBE_REQ_BASE);
const WebSocket = require('ws');
const ws = new WebSocket(process.env.PROBE_WS);
let seq = 0;
const pending = new Map();
function call(module, cmd, data) {
  return new Promise((resolve, reject) => {
    const reqId = `probe040-${++seq}`;
    const timer = setTimeout(() => { pending.delete(reqId); reject(new Error(`TIMEOUT ${module}.${cmd}`)); }, 20000);
    pending.set(reqId, (v) => { clearTimeout(timer); resolve(v); });
    ws.send(JSON.stringify({ type: 'request', module, cmd, reqId, data }));
  });
}
const idOf = (r) => ((r && r.data) || {}).id || '';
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
  out.session = await call('sessions', 'create', { title: 'probe-040' });
  const sid = ((out.session.data) || {}).session_id || '';
  out.goal_create = await call('goals', 'create', { content: 'smoke goal', session_id: sid });
  out.loop_create = await call('loops', 'create', { goal: 'smoke loop', session_id: sid });
  const gid = idOf(out.goal_create);
  const lid = idOf(out.loop_create);
  out.goal_get = await call('goals', 'get', { id: gid });
  out.goal_evals = await call('goals', 'evals', { id: gid });
  out.loop_get = await call('loops', 'get', { id: lid });
  out.goal_list = await call('goals', 'list', {});
  out.loop_list = await call('loops', 'list', {});
  console.log('RESULT ' + JSON.stringify(out));
  ws.close();
  process.exit(0);
}
JSEOF
# 逐行独立赋值（多行续行 + 嵌套 "$("$…")" 的组合触发 bash 解析怪癖）。
PROBE_REQ_BASE="$(cygpath -m "$ROOT/web/node_modules")/"
PROBE_WS="ws://127.0.0.1:$WEB_PORT/ws"
export PROBE_REQ_BASE PROBE_WS
export PROBE_TOKEN="probe-token"
node "$DRIVER" > "$DRV_LOG" 2>&1
DRV_EXIT=$?
echo "driver exit=$DRV_EXIT"

echo "== 6. 判定 ="
python - "$DRV_LOG" "$GW_LOG" "$WS" <<'PYEOF'
import json, os, sys
# Windows 控制台 cp1252 编码崩（中文 PASS 打印）——脚本内 reconfigure 自管。
sys.stdout.reconfigure(encoding="utf-8", errors="replace")
drv, gwlog, ws = sys.argv[1], sys.argv[2], sys.argv[3]
res = None
for line in open(drv, encoding="utf-8", errors="replace"):
    if line.startswith("RESULT "):
        res = json.loads(line[7:])
ok = True
def need(cond, label, detail):
    global ok
    print(("PASS " if cond else "FAIL ") + label + "：" + str(detail))
    ok = ok and bool(cond)
def err(k):
    return (res.get(k) or {}).get("error")
def data(k):
    return (res.get(k) or {}).get("data") or {}
need(res is not None, "驱动连通（auth + 8 请求全部有应答）",
     "RESULT 行在" if res else "无 RESULT 行（见 drive 日志）")
if res:
    sid = data("session").get("session_id") or ""
    need(bool(sid) and not err("session"), "会话建立（目标/loop 的绑定前提）", sid)
    gid = data("goal_create").get("id") or ""
    need(not err("goal_create") and gid == "G8",
         "goals.create 跳过残留号 G7 与干扰项 G8notes.md", "id=%s err=%s" % (gid, err("goal_create")))
    lid = data("loop_create").get("id") or ""
    need(not err("loop_create") and lid == "L5",
         "loops.create 跳过残留号 L4 与干扰项 L3.json.bak", "id=%s err=%s" % (lid, err("loop_create")))
    need(not err("goal_get") and data("goal_get").get("id") == "G8",
         "goals.get 读回 G8", data("goal_get").get("id"))
    ev = data("goal_evals").get("evals")
    need(not err("goal_evals") and ev == [], "goals.evals（新目标无台账 = NotFound 静默空表）", ev)
    need(not err("loop_get") and data("loop_get").get("id") == "L5",
         "loops.get 读回 L5", data("loop_get").get("id"))
    gids = sorted(g.get("id") for g in (data("goal_list").get("goals") or []))
    need(not err("goal_list") and gids == ["G8"], "goals.list = [G8]（残留文件不进注册表）", gids)
    lids = [l.get("id") for l in (data("loop_list").get("loops") or [])]
    need(not err("loop_list") and lids == ["L4", "L5"],
         "loops.list = [L4, L5]（.bak 干扰项被扩展名闸滤掉）", lids)
    gp = os.path.join(ws, "goals", "G8.goal.md")
    lp = os.path.join(ws, "loops", "L5.json")
    need(os.path.isfile(gp), "goal.md 落盘 goals/G8.goal.md", os.path.isfile(gp))
    need(os.path.isfile(lp), "loop 状态落盘 loops/L5.json", os.path.isfile(lp))
    need(os.path.isfile(os.path.join(ws, "goals", "G7.goal.md")),
         "残留 G7.goal.md 原样在场（未被当成同号覆盖）",
         open(os.path.join(ws, "goals", "G7.goal.md"), encoding="utf-8").read().strip())
    need(os.path.isfile(os.path.join(ws, "loops", "L4.json")),
         "残留 L4.json 原样在场（未被当成同号覆盖）",
         json.load(open(os.path.join(ws, "loops", "L4.json"), encoding="utf-8")).get("id"))
scan_warn = [l.strip() for l in open(gwlog, encoding="utf-8", errors="replace")
             if ("扫描 goals 目录" in l or "扫描 loops 目录" in l
                 or "清单可能不全" in l or "读评估台账失败" in l) and " WARN " in l]
need(not scan_warn, "网关日志零目录扫描/台账读失败告警（健康路径）", "count=%d" % len(scan_warn))
for w in scan_warn[:4]:
    print("  WARN 行：" + w[:260])
sys.exit(0 if ok else 1)
PYEOF
ASSERT_EXIT=$?

echo "== 7. 清理（只杀本探针起的进程；夹具 home 删除）=="
kill_probe_procs
sleep 2
echo "post-kill nemesisbot under target/release = $(count_probe_procs)（期望 0）"
rm -rf "$HOME_DIR" 2>/dev/null
test ! -e "$HOME_DIR" || echo "NOTE: 夹具 home 残留（AV 瞬时句柄）：$HOME_DIR"
echo "ASSERT_EXIT=$ASSERT_EXIT（0=id 分配健康路径全过）"
# 断言退码传播（末行 echo 会吞掉非零退码——脚本消费方恒假绿）。
exit "$ASSERT_EXIT"
