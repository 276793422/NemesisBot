#!/usr/bin/env bash
# 活体探针：VM 磁盘 GC 引用集不可信保守化（BUG-20261223-041）
#   真 gateway（隔离 home）watchdog 15s tick → sweep_disk_garbage 两态：
#   P1 不可信：run 根位点被普通文件占住（非 NotFound 的目录打开失败），
#      overlays/ 下一个未引用 overlay + images/ 下陈旧换装残留 base.new
#      修复前：引用集读不出 = 空集 → 两者当垃圾删盘（活 overlay 同遭殃）
#      修复后：WARN「引用集不可信」+ 本轮零删除（下轮重试）
#   P2 恢复可信：解除占位（run 根 = 空目录）→ 下一 tick 照常回收两者
#      （钉住保守化不改变健康路径）
# 判据 = 修复后语义：修复前二进制 P1 红、退码 1。
# 用法：bash scripts/live-probe-vm-gc-untrusted.sh
#   需先 cargo build --release -p nemesisbot
set -u
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
# Windows 形态根路径（PowerShell ExecutablePath 匹配用；BUG-20261203-043）
ROOT_WIN="$(cygpath -w "$ROOT" 2>/dev/null || echo "$ROOT")"
HOME_DIR="$ROOT/target/liveprobe-vmgc-home"
BIN="$ROOT/target/release/nemesisbot.exe"
WEB_PORT=42337
HEALTH_PORT=42338
export NEMESISBOT_HOME="$HOME_DIR"
# nemesis-path 语义：NEMESISBOT_HOME 指向父目录，真实 home = <env>/.nemesisbot
REAL_HOME="$HOME_DIR/.nemesisbot"
WS="$REAL_HOME/workspace"
VM="$WS/tools/vm"
OVERLAY="$VM/overlays/agent-a.qcow2"
NEW_BASE="$VM/images/base.new.qcow2"
GW_LOG="$ROOT/target/liveprobe-vmgc-gw.log"
MARK_UNTRUSTED="引用集不可信"
MARK_OVERLAY_RECLAIMED="孤儿 overlay 已回收"
MARK_RESIDUE_RECLAIMED="陈旧换装残留已回收"

# 本 checkout release 目录下的 nemesisbot 进程数（锚定路径 + `\` 组件边界，
# 相邻 checkout 的 release 网关不匹配）。
count_probe_procs() {
  powershell -NoProfile -Command "@(Get-CimInstance Win32_Process -Filter \"Name='nemesisbot.exe'\" | Where-Object { \$_.ExecutablePath -like \"$ROOT_WIN\\target\\release\\*\" }).Count" | tr -d '\r\n '
}

kill_probe_procs() {
  # git-bash 的 $! 是 MSYS 伪 PID，taskkill 杀不到——按 exe 路径精准杀真实进程。
  powershell -NoProfile -Command "Get-CimInstance Win32_Process -Filter \"Name='nemesisbot.exe'\" | Where-Object { \$_.ExecutablePath -like \"$ROOT_WIN\\target\\release\\*\" } | ForEach-Object { Stop-Process -Id \$_.ProcessId -Force }" > /dev/null 2>&1
}

mark_count() {
  grep -a -c -- "$1" "$GW_LOG" 2>/dev/null || true
}

echo "== 0. 预检 ="
PRE="$(count_probe_procs)"
echo "pre-existing nemesisbot under target/release = $PRE"
if [ "$PRE" != "0" ]; then
  echo "ABORT: 已有本 checkout release 进程在跑，不盲杀（只杀本探针自己起的）"
  exit 9
fi
if grep -a -q "$MARK_UNTRUSTED" "$BIN"; then BIN_FIXED=1; else BIN_FIXED=0; fi
echo "binary: $(ls -la --time-style=long-iso "$BIN" | awk '{print $5, $6, $7}')  contains-fix-mark=$BIN_FIXED"

echo "== 1. 全新隔离 home + onboard（提取模板）="
rm -rf "$HOME_DIR"
"$BIN" onboard default > "$ROOT/target/liveprobe-vmgc-onboard.log" 2>&1 || echo "onboard exit=$?（继续）"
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

echo "== 3. 播种 VM 目录布局（P1：run 根被文件占住）="
mkdir -p "$VM/overlays" "$VM/images"
printf 'overlay-bytes' > "$OVERLAY"
printf 'canonical-base-bytes' > "$VM/images/base.qcow2"
printf 'stale-swap-residue-bytes' > "$NEW_BASE"
printf 'not a directory' > "$VM/run"
echo "seeded overlays/agent-a.qcow2 + images/base.qcow2 + images/base.new.qcow2；run 根位点 = 普通文件"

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

echo "== 5. P1 观察窗（≥2 个 watchdog tick；不可信告警满 2 条即止，上限 50s）=="
t=0
while [ $t -lt 50 ]; do
  n="$(mark_count "$MARK_UNTRUSTED")"
  if [ "${n:-0}" -ge 2 ]; then break; fi
  # 修复前形态：首 tick 即删盘——给满 20s 观察窗后提前收窗。
  if [ ! -e "$OVERLAY" ] && [ "$t" -ge 20 ]; then break; fi
  sleep 1
  t=$((t + 1))
done
P1_SECS=$t
P1_UNTRUSTED="$(mark_count "$MARK_UNTRUSTED")"
P1_OVERLAY_RECLAIMED="$(mark_count "$MARK_OVERLAY_RECLAIMED")"
P1_RESIDUE_RECLAIMED="$(mark_count "$MARK_RESIDUE_RECLAIMED")"
P1_OVERLAY_EXISTS=no; test -e "$OVERLAY" && P1_OVERLAY_EXISTS=yes
P1_NEWBASE_EXISTS=no; test -e "$NEW_BASE" && P1_NEWBASE_EXISTS=yes
P1_BASE_EXISTS=no; test -e "$VM/images/base.qcow2" && P1_BASE_EXISTS=yes
echo "P1 window=${P1_SECS}s untrusted-warn=$P1_UNTRUSTED overlay-exists=$P1_OVERLAY_EXISTS base.new-exists=$P1_NEWBASE_EXISTS"
# 越界核对：run 根占位文件不得被网关改动（GC 只读它；删它 = 另一类越权）。
P1_RUN_STILL_FILE=no; test -f "$VM/run" && P1_RUN_STILL_FILE=yes

echo "== 6. P2 解除占位（run 根 = 空目录）→ 观察恢复可信后的回收 ="
rm -f "$VM/run"
mkdir -p "$VM/run"
t=0
while [ $t -lt 50 ]; do
  if [ ! -e "$OVERLAY" ] && [ ! -e "$NEW_BASE" ]; then break; fi
  sleep 1
  t=$((t + 1))
done
sleep 1
P2_SECS=$t
P2_UNTRUSTED="$(mark_count "$MARK_UNTRUSTED")"
P2_OVERLAY_RECLAIMED="$(mark_count "$MARK_OVERLAY_RECLAIMED")"
P2_RESIDUE_RECLAIMED="$(mark_count "$MARK_RESIDUE_RECLAIMED")"
P2_OVERLAY_EXISTS=no; test -e "$OVERLAY" && P2_OVERLAY_EXISTS=yes
P2_NEWBASE_EXISTS=no; test -e "$NEW_BASE" && P2_NEWBASE_EXISTS=yes
P2_BASE_EXISTS=no; test -e "$VM/images/base.qcow2" && P2_BASE_EXISTS=yes
echo "P2 window=${P2_SECS}s overlay-exists=$P2_OVERLAY_EXISTS base.new-exists=$P2_NEWBASE_EXISTS"

echo "== 7. 判定 ="
python - "$BIN_FIXED" "$P1_UNTRUSTED" "$P1_OVERLAY_EXISTS" "$P1_NEWBASE_EXISTS" "$P1_BASE_EXISTS" \
  "$P1_OVERLAY_RECLAIMED" "$P1_RESIDUE_RECLAIMED" "$P1_RUN_STILL_FILE" \
  "$P2_UNTRUSTED" "$P2_OVERLAY_RECLAIMED" "$P2_RESIDUE_RECLAIMED" \
  "$P2_OVERLAY_EXISTS" "$P2_NEWBASE_EXISTS" "$P2_BASE_EXISTS" "$GW_LOG" <<'PYEOF'
import sys
# Windows 控制台 cp1252 编码崩（中文 PASS 打印）——脚本内 reconfigure 自管。
sys.stdout.reconfigure(encoding="utf-8", errors="replace")
(bin_fixed, p1u, p1ov, p1nb, p1b, p1or, p1rr, p1run,
 p2u, p2or, p2rr, p2ov, p2nb, p2b) = sys.argv[1:15]
gwlog = sys.argv[15]
yn = lambda v: v == "yes"
num = lambda v: int(v or 0)
ok = True
def need(cond, label, detail):
    global ok
    print(("PASS " if cond else "FAIL ") + label + "：" + str(detail))
    ok = ok and bool(cond)
print("binary-form = %s" % ("含修复" if bin_fixed == "1" else "修复前（期望 P1 红）"))
need(yn(p1run), "P1 run 根占位文件原样在场（GC 只读不越权）", p1run)
need(num(p1u) >= 2, "P1 引用集不可信告警（每 tick 一条，≥2）",
     "count=%d" % num(p1u))
need(yn(p1ov), "P1 overlay 未被删盘（引用集不可信 = 不删）", "exists=%s" % p1ov)
need(yn(p1nb), "P1 base.new.qcow2 未被删盘（本轮整体跳过）", "exists=%s" % p1nb)
need(yn(p1b), "P1 canonical base.qcow2 原样在场", "exists=%s" % p1b)
need(num(p1or) == 0 and num(p1rr) == 0, "P1 窗口内零回收告警",
     "overlay-reclaimed=%d residue-reclaimed=%d" % (num(p1or), num(p1rr)))
need(not yn(p2ov) and not yn(p2nb), "P2 解除占位后下一 tick 回收 overlay 与 base.new",
     "overlay-exists=%s base.new-exists=%s" % (p2ov, p2nb))
need(yn(p2b), "P2 canonical base.qcow2 全程不动", "exists=%s" % p2b)
need(num(p2or) == 1 and num(p2rr) == 1, "P2 两类回收告警各恰一条",
     "overlay-reclaimed=%d residue-reclaimed=%d" % (num(p2or), num(p2rr)))
need(num(p2u) == num(p1u), "P2 恢复可信后不再新增不可信告警",
     "P1=%d P2=%d" % (num(p1u), num(p2u)))
shown = 0
for l in open(gwlog, encoding="utf-8", errors="replace"):
    if ("[vm-runtime]" in l) and (" WARN " in l) and shown < 4:
        print("  WARN 行：" + l.strip()[:240])
        shown += 1
sys.exit(0 if ok else 1)
PYEOF
ASSERT_EXIT=$?

echo "== 8. 清理（只杀本探针起的进程；夹具 home 删除）="
kill_probe_procs
sleep 2
echo "post-kill nemesisbot under target/release = $(count_probe_procs)（期望 0）"
rm -rf "$HOME_DIR" 2>/dev/null
test ! -e "$HOME_DIR" || echo "NOTE: 夹具 home 残留（AV 瞬时句柄）：$HOME_DIR"
echo "ASSERT_EXIT=$ASSERT_EXIT（0=两态判定全过；修复前二进制 P1 红 = 1）"
# 断言退码传播（末行 echo 会吞掉非零退码——脚本消费方恒假绿）。
exit "$ASSERT_EXIT"
