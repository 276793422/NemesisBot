#!/bin/bash
# 受控 A/B 缓存实验编排：同一脚本同轮数，两个纯净 home，串行跑基线/修复两个二进制。
# 用法: bash run_ab.sh <tag> <binary> <home>
# tag=A/B；binary=gateway 二进制路径；home=NEMESISBOT_HOME 指向的父目录。
# 场景级重试：8 轮不齐 → 重置 home 运行态 + 清 wire + 重跑（最多 3 次）。
set -u
TAG="$1"; BIN="$2"; HOME_PARENT="$3"
DRIVE_SCRIPT="${DRIVE_SCRIPT:-drive_ab.mjs}"
EXPECTED_ROUNDS="${EXPECTED_ROUNDS:-8}"
PROBE='C:/AI/NemesisBot_Rust_2/target/glm-cache-probe'
WIRE="$PROBE/wire"
TPL='C:/AI/NB-rt/cache-ab'   # pristine home 模板父目录

reset_wire() { rm -rf "$WIRE"; mkdir -p "$WIRE"; }
reset_home() {
  local h="$HOME_PARENT/.nemesisbot"
  rm -rf "$h/workspace/agents" "$h/workspace/logs" "$h/workspace/sessions" \
         "$h/workspace/backups" "$h/workspace/cache" "$h/workspace/memory" \
         "$h/workspace/state" "$h/workspace/tasks.db" "$h/workspace/tasks.db-shm" "$h/workspace/tasks.db-wal"
}
gw_pid=""
start_gw() {
  NEMESISBOT_HOME="$HOME_PARENT" "$BIN" gateway > "$PROBE/gateway_$TAG.log" 2>&1 &
  gw_pid=$!
  for i in $(seq 1 30); do
    if netstat -ano 2>/dev/null | grep ':41400' | grep -qi listen; then return 0; fi
    sleep 1
  done
  return 1
}
stop_gw() {
  [ -n "$gw_pid" ] && kill "$gw_pid" 2>/dev/null
  sleep 2
  # 按 PID 精确清理残留（含子进程树）
  [ -n "$gw_pid" ] && taskkill //F //T //PID "$gw_pid" >/dev/null 2>&1
  gw_pid=""
}

for attempt in 1 2 3; do
  echo "=== [$TAG] attempt $attempt: reset + start ==="
  reset_wire; reset_home
  start_gw || { echo "[$TAG] gateway start FAILED"; stop_gw; continue; }
  echo "[$TAG] gateway up (pid $gw_pid)"
  WS_URL="ws://127.0.0.1:41400/ws?token=glmcache-tok" \
  ROUNDS_OUT="$PROBE/rounds_$TAG.json" \
    node "$PROBE/$DRIVE_SCRIPT" > "$PROBE/drive_$TAG.log" 2>&1
  rc=$?
  stop_gw
  if [ $rc -eq 0 ] && node -e "const r=require('$PROBE/rounds_$TAG.json'); process.exit(r.rounds.length===$EXPECTED_ROUNDS?0:1)"; then
    echo "[$TAG] SUCCESS: $EXPECTED_ROUNDS rounds complete"
    # 归档本轮 wire
    rm -rf "$PROBE/wire_$TAG"; mv "$WIRE" "$PROBE/wire_$TAG"; mkdir -p "$WIRE"
    exit 0
  fi
  echo "[$TAG] attempt $attempt incomplete (rc=$rc, rounds=$(node -e "try{console.log(require('$PROBE/rounds_$TAG.json').rounds.length)}catch{console.log(0)}"))"
done
echo "[$TAG] FAILED after 3 attempts"
exit 1
