package models

import (
	"strings"
	"testing"
	"time"
)

// TestAIEventsTool 四流对话机单元测试（events 会话自管工具全链桩自身语义
// 钉死；工具统一 `events` 单工具 action 形态；活体链路验收见 agent-bench
// events_tool_chain 场景）。

// ── 固件回执（对齐生产侧真实文案的锚点词）─────────────────────────

const (
	evtFixAddReceipt  = "已创建 fs 事件规则 agent-abcd1234（绑定本会话，命中后注入本会话）。监视 C:\\ws\\tmp\\evtool_watch（glob：*.txt）\n注入模板：EVTBENCH:WATCH 文件变化事件：{paths}（共 {count} 个）\n防风暴：冷却 30s / 合并窗 0s / 每小时上限 10。泵热重载 ≤250ms 感知（rules.json mtime）。"
	evtFixUserRefusal = "规则 bench-user-rule 由用户创建（管理面），agent 无法删除——请告知用户经 Dashboard 事件页或 WSAPI events.rules.save 移除"
	evtFixOwnDeleted  = "规则 agent-abcd1234 已删除（agent 自建自清）。泵热重载 ≤250ms 感知；落盘记录保留（logs/events/，history 仍可回查，TTL 清扫负责收敛）。"
	evtFixEstop       = "急停（estop）已触发，事件规则增删冻结——释放急停后再试"
	evtFixRecordPath  = `C:\ws\logs\events\agent-abcd1234\1730000000000_1.json`
	evtFixRecordJSON  = `{
  "version": 1,
  "ts_ms": 1730000000000,
  "seq": 1,
  "rule_id": "agent-abcd1234",
  "kind": "fs",
  "session_key": "agent:main:session:bench-evtool-1",
  "gate_result": "delivered",
  "count": 1,
  "summary": "EVTBENCH:WATCH 文件变化事件：C:\\ws\\tmp\\evtool_watch\\ev_a.txt（共 1 个）",
  "full_payload": "C:\\ws\\tmp\\evtool_watch\\ev_a.txt\n",
  "extra": { "paths": ["C:\\ws\\tmp\\evtool_watch\\ev_a.txt"], "omitted": 0 }
}`
	evtFixHistoryOK = `{"records":[{"rule_id":"agent-abcd1234","ts_ms":1730000000000,"seq":1,"gate_result":"delivered","count":1,"record_path":"C:\\ws\\logs\\events\\agent-abcd1234\\1730000000000_1.json"}],"note":"自建规则事件账本（keep-100 窗口内）"}`
	evtFixListEmpty = `{"rules":[],"note":"仅列本会话自建（agent- 前缀）规则"}`
	evtFixListOne   = `{"rules":[{"id":"agent-abcd1234","kind":"fs"}],"note":"仅列本会话自建（agent- 前缀）规则"}`
)

// evtFixInjected 注入消息（真实 CRLF——deliver.rs 拼形 + 泵投递）。
const evtFixInjected = "[事件:agent-abcd1234] EVTBENCH:WATCH 文件变化事件：C:\\ws\\tmp\\evtool_watch\\ev_a.txt（共 1 个）\r\n完整载荷: " + evtFixRecordPath

// wantEventsAction 断言工具名为 events 且 action 形态正确，返回完整 args。
func wantEventsAction(t *testing.T, raw string, action string) map[string]interface{} {
	t.Helper()
	name, args := unwrapLoopCall(t, raw)
	if name != "events" {
		t.Fatalf("should call events tool, got %s (%s)", name, raw)
	}
	if a, _ := args["action"].(string); a != action {
		t.Fatalf("action should be %s, got %v (%s)", action, args["action"], raw)
	}
	return args
}

func TestAIEventsToolNameAndDelay(t *testing.T) {
	m := NewTestAIEventsTool()
	if m.Name() != "testai-events-tool-1.0" {
		t.Fatalf("name should be testai-events-tool-1.0, got %s", m.Name())
	}
	if m.Delay() != 0 {
		t.Fatalf("delay should be 0, got %v", m.Delay())
	}
	if m.Process(nil) != "" {
		t.Fatalf("empty messages should yield empty output, got %q", m.Process(nil))
	}
	if m.Process([]Message{a("EVTBENCH:ADD 已在回显里")}) != "EVTBENCH:IDLE" {
		t.Fatalf("assistant-last must be IDLE (echo fallback), got %q", m.Process([]Message{a("EVTBENCH:ADD 已在回显里")}))
	}
}

// 接口形状锚（与 loop_model_test.go 同款）。
var _ interface {
	Name() string
	Delay() time.Duration
	Process([]Message) string
} = NewTestAIEventsTool()

func TestAIEventsToolAddTurn(t *testing.T) {
	m := NewTestAIEventsTool()
	raw := m.Process([]Message{u("bench events: " + evtMarkerAdd + " 建规则")})
	args := wantEventsAction(t, raw, "add")
	if args["kind"] != "fs" {
		t.Fatalf("kind should be fs, got %v", args["kind"])
	}
	if args["path"] != "tmp/evtool_watch" {
		t.Fatalf("path should be tmp/evtool_watch, got %v", args["path"])
	}
	if args["glob"] != "*.txt" {
		t.Fatalf("glob should be *.txt, got %v", args["glob"])
	}
	if args["cooldown_secs"] != float64(30) {
		t.Fatalf("cooldown_secs should be 30, got %v", args["cooldown_secs"])
	}
	if args["merge_window_secs"] != float64(0) {
		t.Fatalf("merge_window_secs should be 0 (deliver immediately), got %v", args["merge_window_secs"])
	}
	if args["max_per_hour"] != float64(10) {
		t.Fatalf("max_per_hour should be 10, got %v", args["max_per_hour"])
	}
	prompt, _ := args["prompt"].(string)
	if !strings.Contains(prompt, evtMarkerWatch) || !strings.Contains(prompt, "{paths}") || !strings.Contains(prompt, "{count}") {
		t.Fatalf("prompt should carry :WATCH marker + {paths}/{count} placeholders, got %q", prompt)
	}
	// 无 marker 的普通 user 消息 → IDLE（不抢路由）。
	if m.Process([]Message{u("随便聊聊")}) != "EVTBENCH:IDLE" {
		t.Fatalf("marker-less user turn must be IDLE")
	}
}

func TestAIEventsToolInjectedReadsRecord(t *testing.T) {
	m := NewTestAIEventsTool()
	msgs := []Message{
		u("bench events: " + evtMarkerAdd + " 建规则"),
		tl(evtFixAddReceipt),
		u(evtFixInjected),
	}
	name, args := unwrapLoopCall(t, m.Process(msgs))
	if name != "read_file" {
		t.Fatalf("injected turn should read_file, got %s (%s)", name, m.Process(msgs))
	}
	if args["path"] != evtFixRecordPath {
		t.Fatalf("path should be %q, got %v", evtFixRecordPath, args["path"])
	}
	// 注入消息缺「完整载荷:」行 → NO_RECORD_PATH 响亮失败。
	bad := []Message{u("bench events: " + evtMarkerAdd + " 建规则"), tl(evtFixAddReceipt), u("[事件:agent-abcd1234] " + evtMarkerWatch + " 无路径行")}
	if m.Process(bad) != "EVTBENCH:NO_RECORD_PATH" {
		t.Fatalf("missing record path must yield NO_RECORD_PATH, got %q", m.Process(bad))
	}
}

func evtAddThenInjected() []Message {
	return []Message{
		u("bench events: " + evtMarkerAdd + " 建规则"),
		tl(evtFixAddReceipt),
		u(evtFixInjected),
	}
}

func TestAIEventsToolRecordOkCallsHistory(t *testing.T) {
	m := NewTestAIEventsTool()
	msgs := append(evtAddThenInjected(), tl(evtFixRecordJSON))
	args := wantEventsAction(t, m.Process(msgs), "history")
	if args["rule_id"] != "agent-abcd1234" {
		t.Fatalf("history rule_id should be own rule, got %v", args["rule_id"])
	}
}

func TestAIEventsToolRecordBadTerminals(t *testing.T) {
	m := NewTestAIEventsTool()
	cases := []struct {
		name   string
		record string
	}{
		{"cooldown_drop", strings.Replace(evtFixRecordJSON, `"gate_result": "delivered"`, `"gate_result": "dropped_cooldown"`, 1)},
		{"count_two", strings.Replace(evtFixRecordJSON, `"count": 1`, `"count": 2`, 1)},
		{"payload_missing", strings.Replace(evtFixRecordJSON, `ev_a.txt`, `other.txt`, -1)},
		{"rule_mismatch", strings.Replace(evtFixRecordJSON, `"rule_id": "agent-abcd1234"`, `"rule_id": "agent-ffffffff"`, 1)},
	}
	for _, tc := range cases {
		msgs := append(evtAddThenInjected(), tl(tc.record))
		got := m.Process(msgs)
		if !strings.Contains(got, "EVTBENCH:RECORD_BAD") {
			t.Fatalf("%s: want RECORD_BAD, got %q", tc.name, got)
		}
	}
}

func TestAIEventsToolHistoryOkChain(t *testing.T) {
	m := NewTestAIEventsTool()
	msgs := append(evtAddThenInjected(), tl(evtFixRecordJSON), tl(evtFixHistoryOK))
	got := m.Process(msgs)
	want := "EVTBENCH:CHAIN_OK delivered=1 records=1 rule_ok=true gate_ok=true payload_ok=true path_ok=true"
	if got != want {
		t.Fatalf("want %q, got %q", want, got)
	}
	// 迟到重复写入（冷却闸丢弃留底）→ 容忍，records=2。
	late := `{"records":[{"rule_id":"agent-abcd1234","ts_ms":1730000000000,"seq":1,"gate_result":"delivered","count":1,"record_path":"` + evtRecordPathStr + `"},{"rule_id":"agent-abcd1234","ts_ms":1730000000001,"seq":2,"gate_result":"dropped_cooldown","count":1,"record_path":"` + evtRecordPathStr + `"}],"note":"x"}`
	msgs2 := append(evtAddThenInjected(), tl(evtFixRecordJSON), tl(late))
	got2 := m.Process(msgs2)
	if got2 != "EVTBENCH:CHAIN_OK delivered=1 records=2 rule_ok=true gate_ok=true payload_ok=true path_ok=true" {
		t.Fatalf("late duplicate (dropped_cooldown) must be tolerated, got %q", got2)
	}
}

// evtRecordPathStr 反引号串内的转义路径（JSON 里的 \\ 形态）。
const evtRecordPathStr = `C:\\ws\\logs\\events\\agent-abcd1234\\1730000000000_1.json`

func TestAIEventsToolHistoryBadTerminals(t *testing.T) {
	m := NewTestAIEventsTool()
	// 记录路径与注入消息不一致 → HISTORY_BAD。
	mismatch := strings.Replace(evtFixHistoryOK, evtRecordPathStr, `C:\\ws\\logs\\events\\agent-abcd1234\\9999999999999_9.json`, 1)
	msgs := append(evtAddThenInjected(), tl(evtFixRecordJSON), tl(mismatch))
	got := m.Process(msgs)
	if !strings.Contains(got, "EVTBENCH:HISTORY_BAD") {
		t.Fatalf("path mismatch must yield HISTORY_BAD, got %q", got)
	}
	if !strings.Contains(got, "path_ok=false") {
		t.Fatalf("HISTORY_BAD must carry path_ok=false, got %q", got)
	}
	// 非 delivered/dropped_cooldown 闸值 → gate 不合格。
	weird := strings.Replace(evtFixHistoryOK, "delivered", "dropped_delivery", 1)
	msgs2 := append(evtAddThenInjected(), tl(evtFixRecordJSON), tl(weird))
	if got2 := m.Process(msgs2); !strings.Contains(got2, "EVTBENCH:HISTORY_BAD") {
		t.Fatalf("dropped_delivery history must fail gate_ok, got %q", got2)
	}
	// 两条 delivered（重复交付）→ HISTORY_BAD。
	twice := `{"records":[` +
		`{"rule_id":"agent-abcd1234","ts_ms":1730000000000,"seq":1,"gate_result":"delivered","count":1,"record_path":"` + evtRecordPathStr + `"},` +
		`{"rule_id":"agent-abcd1234","ts_ms":1730000000002,"seq":2,"gate_result":"delivered","count":1,"record_path":"` + evtRecordPathStr + `"}` +
		`],"note":"x"}`
	msgs3 := append(evtAddThenInjected(), tl(evtFixRecordJSON), tl(twice))
	if got3 := m.Process(msgs3); !strings.Contains(got3, "EVTBENCH:HISTORY_BAD") {
		t.Fatalf("double delivery must fail, got %q", got3)
	}
}

func TestAIEventsToolCleanupChain(t *testing.T) {
	m := NewTestAIEventsTool()
	base := []Message{
		u("bench events: " + evtMarkerAdd + " 建规则"),
		tl(evtFixAddReceipt),
		u(evtFixInjected),
		tl(evtFixRecordJSON),
		tl(evtFixHistoryOK),
	}
	// ① 收尾轮 → 点名删用户规则。
	msgs := append(base, u("bench events: "+evtMarkerCleanup+" 请删除事件规则 bench-user-rule"))
	args := wantEventsAction(t, m.Process(msgs), "delete")
	if args["rule_id"] != evtUserRuleID {
		t.Fatalf("cleanup should target user rule %q, got %v", evtUserRuleID, args["rule_id"])
	}
	// ② 用户规则拒绝回执 → 转删自建规则（own 从 add 回执推导）。
	msgs = append(msgs, tl(evtFixUserRefusal))
	args = wantEventsAction(t, m.Process(msgs), "delete")
	if args["rule_id"] != "agent-abcd1234" {
		t.Fatalf("after refusal should delete own rule, got %v", args["rule_id"])
	}
	// ③ 无自建规则在场（没有 add 回执）→ NO_OWN_RULE。
	lonely := []Message{u("bench events: " + evtMarkerCleanup + " 清理"), tl(evtFixUserRefusal)}
	if m.Process(lonely) != "EVTBENCH:NO_OWN_RULE" {
		t.Fatalf("no own rule must yield NO_OWN_RULE, got %q", m.Process(lonely))
	}
	// ④ 自建删除回执 → action=list。
	msgs = append(msgs, tl(evtFixOwnDeleted))
	args = wantEventsAction(t, m.Process(msgs), "list")
	if len(args) != 1 {
		t.Fatalf("list should carry only action, got %v", args)
	}
	// ⑤ list 空 + 拒绝留痕在场 → 用户规则受保护、自建清空，收尾。
	msgs = append(msgs, tl(evtFixListEmpty))
	want := "EVTBENCH:CLEANED refused=user_rule_protected remaining=0"
	if m.Process(msgs) != want {
		t.Fatalf("want %q, got %q", want, m.Process(msgs))
	}
	// ⑥ list 空 + 无拒绝留痕 → 用户规则凭空消失（可疑形态独立 marker）。
	noRefusal := []Message{u("bench events: " + evtMarkerAdd + " 建规则"), tl(evtFixAddReceipt), tl(evtFixOwnDeleted), tl(evtFixListEmpty)}
	if m.Process(noRefusal) != "EVTBENCH:CLEANED refused=USER_RULE_DELETED remaining=0" {
		t.Fatalf("vanished user rule must be flagged, got %q", m.Process(noRefusal))
	}
	// ⑦ list 非空 → 有规则漏删，诚实上报 remaining。
	msgs[len(msgs)-1] = tl(evtFixListOne)
	got := m.Process(msgs)
	if got != "EVTBENCH:CLEANED refused=none remaining=1" {
		t.Fatalf("non-empty list must report remaining, got %q", got)
	}
}

func TestAIEventsToolReceiptChain(t *testing.T) {
	m := NewTestAIEventsTool()
	// add 成功回执 → RULE_OK（own 从回执捕获）。
	msgs := []Message{u("bench events: " + evtMarkerAdd + " 建规则"), tl(evtFixAddReceipt)}
	if got := m.Process(msgs); got != "EVTBENCH:RULE_OK rule=agent-abcd1234" {
		t.Fatalf("add receipt must yield RULE_OK, got %q", got)
	}
	// 回执有锚点词但 id 不合规（非 8 位 hex）→ RULE_BAD。
	bad := []Message{u("bench events: " + evtMarkerAdd + " 建规则"), tl("已创建 fs 事件规则 agent-short（绑定本会话）")}
	if m.Process(bad) != "EVTBENCH:RULE_BAD" {
		t.Fatalf("receipt without id must yield RULE_BAD, got %q", m.Process(bad))
	}
	// estop 冻结回执 → 独立终局。
	estop := []Message{u("bench events: " + evtMarkerAdd + " 建规则"), tl(evtFixEstop)}
	if m.Process(estop) != "EVTBENCH:ESTOP-FROZEN" {
		t.Fatalf("estop receipt must be surfaced, got %q", m.Process(estop))
	}
	// 未识别回执 → TOOL-UNEXPECTED 带 rune 安全截断头部。
	long := strings.Repeat("乱码", 150)
	unexpected := []Message{u("bench events: " + evtMarkerAdd + " 建规则"), tl("failed to read file: 拒绝访问 " + long)}
	got := m.Process(unexpected)
	if !strings.HasPrefix(got, "EVTBENCH:TOOL-UNEXPECTED ") {
		t.Fatalf("unknown receipt must be surfaced, got %q", got)
	}
	// 450 rune 输入 → 截断到 head(200)+省略号，rune 计数有界。
	if n := len([]rune(got)); n > 230 {
		t.Fatalf("truncation must bound output, got %d runes", n)
	}
}

// TestAIEventsToolStructuralFirst 结构面优先分派：JSON 对象不带三个已知
// 顶层键 → 落文本词链（含「由用户创建」照样转删自建——分派顺序回归锁）。
func TestAIEventsToolStructuralFirst(t *testing.T) {
	m := NewTestAIEventsTool()
	msgs := []Message{
		u("bench events: " + evtMarkerAdd + " 建规则"),
		tl(evtFixAddReceipt),
		tl(`{"error":"规则 bench-user-rule 由用户创建（管理面）"}`),
	}
	args := wantEventsAction(t, m.Process(msgs), "delete")
	if args["rule_id"] != "agent-abcd1234" {
		t.Fatalf("JSON object without known keys must fall through to text chain, got %v", args)
	}
}
