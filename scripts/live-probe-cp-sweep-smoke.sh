#!/usr/bin/env bash
# 活体冒烟：workflow checkpoint 清扫健康路径（BUG-20261223-043）
#   条目流核重构（sweep → sweep_stale_checkpoint_dirs_in(条目流)）后的真
#   二进制回归冒烟：隔离 home 预埋 workflow/checkpoints/{exec_a 终态超龄,
#   exec_b 挂起超龄, exec_c 纯损坏}，gateway 启动即扫首拍 → exec_a 应清、
#   exec_b 永不删、exec_c 落目录 mtime 闸（新 mtime 保留）。
#   逐项枚举错误臂是 OS 枚举中途失败形态，无法确定性活体复现——由
#   file_store 单测的条目流故障注入钉住；本探针只钉「健康路径不被重构
#   改坏」，修复前后二进制都应全绿。
# 用法：bash scripts/live-probe-cp-sweep-smoke.sh
#   需先 cargo build --release -p nemesisbot
set -u
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
ROOT_WIN="$(cygpath -w "$ROOT" 2>/dev/null || echo "$ROOT")"
HOME_DIR="$ROOT/target/liveprobe-cpsweep-home"
BIN="$ROOT/target/release/nemesisbot.exe"
WEB_PORT=42343
HEALTH_PORT=42344
export NEMESISBOT_HOME="$HOME_DIR"
REAL_HOME="$HOME_DIR/.nemesisbot"
WS="$REAL_HOME/workspace"
GW_LOG="$ROOT/target/liveprobe-cpsweep-gw.log"

count_probe_procs() {
  powershell -NoProfile -Command "@(Get-CimInstance Win32_Process -Filter \"Name='nemesisbot.exe'\" | Where-Object { \$_.ExecutablePath -like \"$ROOT_WIN\\target\\release\\*\" }).Count" | tr -d '\r\n '
}

kill_probe_procs() {
  powershell -NoProfile -Command "Get-CimInstance Win32_Process -Filter \"Name='nemesisbot.exe'\" | Where-Object { \$_.ExecutablePath -like \"$ROOT_WIN\\target\\release\\*\" } | ForEach-Object { Stop-Process -Id \$_.ProcessId -Force }" > /dev/null 2>&1
}

echo "== 0. 预检 ="
PRE="$(count_probe_procs)"
echo "pre-existing nemesisbot under target/release = $PRE"
if [ "$PRE" != "0" ]; then
  echo "ABORT: 已有本 checkout release 进程在跑，不盲杀（只杀本探针自己起的）"
  exit 9
fi

echo "== 1. 全新隔离 home + onboard ="
rm -rf "$HOME_DIR"
"$BIN" onboard default > "$ROOT/target/liveprobe-cpsweep-onboard.log" 2>&1 || echo "onboard exit=$?（继续）"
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

echo "== 3. 播种 workflow/checkpoints 三目录 ="
python - "$WS" <<'PYEOF'
import json, os, sys
from datetime import datetime, timedelta, timezone
ws = sys.argv[1]
cp_root = os.path.join(ws, "workflow", "checkpoints")
os.makedirs(cp_root, exist_ok=True)
def write_cp(dir_name, cp):
    d = os.path.join(cp_root, dir_name)
    os.makedirs(d, exist_ok=True)
    with open(os.path.join(d, cp["id"] + ".json"), "w", encoding="utf-8") as f:
        json.dump(cp, f)
def mk(cp_id, exec_id, terminal, age_days):
    return {
        "id": cp_id, "execution_id": exec_id,
        "saved_at": (datetime.now(timezone.utc) - timedelta(days=age_days)).isoformat(),
        "completed_nodes": [], "terminal": terminal,
        "context_snapshot": {"variables": {}, "node_results": {}, "input": {}},
        "workflow_hash": "h",
    }
write_cp("exec_a", mk("cp_term", "exec_a", True, 60))    # 终态超龄 → 应清
write_cp("exec_b", mk("cp_wait", "exec_b", False, 60))   # 挂起超龄 → 永不删
d = os.path.join(cp_root, "exec_c"); os.makedirs(d, exist_ok=True)
open(os.path.join(d, "bad.json"), "w", encoding="utf-8").write("not json")  # 纯损坏 → mtime 闸（新 mtime 保留）
print("seeded workflow/checkpoints/{exec_a,exec_b,exec_c}")
PYEOF

echo "== 4. 起 gateway（:$WEB_PORT / health :$HEALTH_PORT），首拍启动即扫 ="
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
sleep 5   # 等 sweep 首拍跑完（spawn_blocking 异步）

echo "== 5. 判定 ="
kill_probe_procs
python - "$GW_LOG" "$WS" <<'PYEOF'
import os, re, sys
sys.stdout.reconfigure(encoding="utf-8", errors="replace")
gwlog, ws = sys.argv[1], sys.argv[2]
cp_root = os.path.join(ws, "workflow", "checkpoints")
ok = True
def need(cond, label, detail):
    global ok
    print(("PASS " if cond else "FAIL ") + label + "：" + str(detail))
    ok = ok and bool(cond)
need(not os.path.exists(os.path.join(cp_root, "exec_a")), "终态超龄目录被清扫", "exec_a 不在场")
need(os.path.isdir(os.path.join(cp_root, "exec_b")), "挂起（terminal=false）永不删", "exec_b 在场")
need(os.path.isfile(os.path.join(cp_root, "exec_b", "cp_wait.json")), "挂起 checkpoint 文件原样", "cp_wait.json 在场")
need(os.path.isdir(os.path.join(cp_root, "exec_c")), "纯损坏目录落 mtime 闸（新 mtime 本轮保留）", "exec_c 在场")
log = open(gwlog, encoding="utf-8", errors="replace").read()
m = re.search(r"Workflow sweep removed (\d+) stale execution files and (\d+) stale checkpoint dirs", log)
need(m is not None and m.group(2) == "1", "清扫日志行 checkpoint dirs=1", m.group(0) if m else "无匹配行")
need("[checkpoint-sweep] checkpoints 根枚举中断" not in log, "健康路径零枚举告警", "无中断告警" if "[checkpoint-sweep] checkpoints 根枚举中断" not in log else "有告警")
print("SMOKE", "PASS" if ok else "FAIL")
sys.exit(0 if ok else 1)
PYEOF
SMOKE_EXIT=$?
echo "SMOKE_EXIT=$SMOKE_EXIT"
exit "$SMOKE_EXIT"
