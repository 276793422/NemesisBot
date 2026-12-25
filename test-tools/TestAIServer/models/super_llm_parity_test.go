package models

// super-llm S1 对拍门禁 + 登记表纪律测试（合并计划 S1，2026-12-07）。
//
// 对拍口径：新旧模型同输入跑批，输出逐字节一致——唯一豁免是工具调用
// ID（call-%d 内嵌 UnixNano 时间戳，同模型连跑两次都不相等），归一为
// CALL_ID 后比较。代表性输入序列 = 每场景真实 e2e 驱动形态（标记消息
// 打头 + 工具结果轮收尾），不是全输入空间——markerless 首轮在旧模型
// 是场景提示语、在 super-llm 是 echo 兜底，属 D2 拍板的有意分歧
// （「一个会话一个场景」契约内两模型行为一致）。
//
// 覆盖面：
//   - S1 五场景对拍：8.5（TOOL/REPLY/BAD_TOOL_TAG/hint）、5.0（FILE_OP
//     全臂）、2.1（PARALLEL/工具轮/hint）、9.0（MEM 三态）、9.3（Z1 计数）；
//   - echo 兜底与 testai-2.0 逐字节对拍；
//   - <DELAY> 抽取/剥离/组合（Process 内延时）；
//   - 条件流中断 <STREAM_BREAK> 恒断 / <STREAM_HEAL> 奇偶计数；
//   - D5 登记表纪律：标记跨条目唯一 + 条目完整 + 路由指向一致。

import (
	"encoding/json"
	"regexp"
	"strings"
	"testing"
	"time"
)

// callIDRe 归一工具调用 ID 时间戳（call-123 / call-p0-123 / call-cc-123 全形态）。
var callIDRe = regexp.MustCompile(`"call-[^"]*"`)

func normalizeCallIDs(s string) string { return callIDRe.ReplaceAllString(s, `"CALL_ID"`) }

// assertParity 对拍断言：同输入跑新旧两模型，ID 归一后逐字节一致。
func assertParity(t *testing.T, oldModel Model, messages []Message) {
	t.Helper()
	super := NewSuperLLM()
	want := oldModel.Process(messages)
	got := super.Process(messages)
	if normalizeCallIDs(got) != normalizeCallIDs(want) {
		t.Fatalf("parity broken (%s vs super):\n want: %s\n got:  %s", oldModel.Name(), want, got)
	}
}

func u(content string) Message { return Message{Role: "user", Content: content} }
func a(content string) Message { return Message{Role: "assistant", Content: content} }
func tl(content string) Message {
	return Message{Role: "tool", Content: content}
}

// ---------------------------------------------------------------- 8.5 对拍

func TestParity85ToolCall(t *testing.T) {
	assertParity(t, NewTestAI85(), []Message{
		u(`<TOOL>{"name":"run_checks","args":{"scope":"test"}}</TOOL>`),
	})
}

func TestParity85ToolCallNilArgs(t *testing.T) {
	assertParity(t, NewTestAI85(), []Message{
		u(`<TOOL>{"name":"list_dir"}</TOOL>`),
	})
}

func TestParity85ToolResultRound(t *testing.T) {
	assertParity(t, NewTestAI85(), []Message{
		u(`<TOOL>{"name":"exec","args":{"command":"go version"}}</TOOL>`),
		a(`<TOOL>` + `"call-1"` + `</TOOL>`),
		tl("go version go1.26.11"),
	})
}

func TestParity85ReplyEcho(t *testing.T) {
	assertParity(t, NewTestAI85(), []Message{
		u("<REPLY># 标题\n**加粗** 正文\n```diff\n- old\n+ new\n```\n尾行</REPLY>"),
	})
}

func TestParity85BadToolTag(t *testing.T) {
	assertParity(t, NewTestAI85(), []Message{
		u(`<TOOL>not-json</TOOL>`),
	})
}

// 多轮会话内 markerless 跟进：场景已被先前 <TOOL> 激活，提示语两模型一致
// （区别于 markerless 首轮——那是 echo 兜底的有意分歧，见 TestEchoParity）。
func TestParity85MarkerlessFollowUpKeepsHint(t *testing.T) {
	assertParity(t, NewTestAI85(), []Message{
		u(`<TOOL>{"name":"read_file","args":{"path":"a.txt"}}</TOOL>`),
		a(`{"tool_calls":[],"content":""}`),
		tl("file body"),
		u("继续看下一处"),
	})
}

// ---------------------------------------------------------------- 5.0 对拍

func TestParity50Write(t *testing.T) {
	assertParity(t, NewTestAI50(), []Message{
		u(`<FILE_OP>{"operation":"file_write","path":"/tmp/a.txt","content":"hello","risk_level":"HIGH"}</FILE_OP>`),
	})
}

func TestParity50AppendMapsToEditFile(t *testing.T) {
	assertParity(t, NewTestAI50(), []Message{
		u(`<FILE_OP>{"operation":"file_append","path":"/log","content":"x"}</FILE_OP>`),
	})
}

func TestParity50InvalidOperation(t *testing.T) {
	assertParity(t, NewTestAI50(), []Message{
		u(`<FILE_OP>{"operation":"file_rename","path":"/a"}</FILE_OP>`),
	})
}

func TestParity50MalformedJSON(t *testing.T) {
	assertParity(t, NewTestAI50(), []Message{
		u(`<FILE_OP>{"operation":file_read}</FILE_OP>`),
	})
}

func TestParity50MissingCloseTag(t *testing.T) {
	assertParity(t, NewTestAI50(), []Message{
		u(`<FILE_OP>{"operation":"file_read","path":"/a"}`),
	})
}

func TestParity50ToolResultRound(t *testing.T) {
	assertParity(t, NewTestAI50(), []Message{
		u(`<FILE_OP>{"operation":"file_read","path":"/tmp/a.txt"}</FILE_OP>`),
		a(`{"tool_calls":[],"content":""}`),
		tl("file content body"),
	})
}

// ---------------------------------------------------------------- 2.1 对拍

func TestParity21ParallelBatch(t *testing.T) {
	assertParity(t, NewTestAI21(), []Message{
		u(`<PARALLEL>http://127.0.0.1:8080</PARALLEL>`),
	})
}

func TestParity21ToolResultRound(t *testing.T) {
	assertParity(t, NewTestAI21(), []Message{
		u(`<PARALLEL>http://127.0.0.1:8080</PARALLEL>`),
		a(`{"tool_calls":[]}`),
		tl("fetched A"),
		tl("fetched B"),
		tl("fetched C"),
	})
}

// 场景已激活后的 markerless 跟进轮 → 提示语一致。
func TestParity21MarkerlessFollowUpKeepsHint(t *testing.T) {
	assertParity(t, NewTestAI21(), []Message{
		u(`<PARALLEL>http://127.0.0.1:8080</PARALLEL>`),
		a(`{"tool_calls":[]}`),
		tl("fetched"),
		u("那这个呢"),
	})
}

// ---------------------------------------------------------------- 9.0 对拍

func TestParity90NoInject(t *testing.T) {
	assertParity(t, NewTestAI90(), []Message{
		u("请 <MEM_CHECK> 检查记忆注入"),
	})
}

func TestParity90InjectSeen(t *testing.T) {
	assertParity(t, NewTestAI90(), []Message{
		u("请 <MEM_CHECK> 检查记忆注入"),
		u("<system-reminder># Memory Context\n- user 偏好事实</system-reminder>"),
	})
}

func TestParity90SecondRoundStillChecks(t *testing.T) {
	assertParity(t, NewTestAI90(), []Message{
		u("请 <MEM_CHECK> 检查记忆注入"),
		u("<system-reminder># Memory Context\n- fact</system-reminder>"),
		a("MEM_INJECT_SEEN"),
		u("<MEM_CHECK> 再查一次"),
	})
}

// ---------------------------------------------------------------- 9.3 对拍

func TestParity93SingleTurn(t *testing.T) {
	assertParity(t, NewTestAI93(), []Message{
		u("<Z1_COUNT> 第一轮"),
	})
}

func TestParity93TwoTurnsWithSystemReminder(t *testing.T) {
	assertParity(t, NewTestAI93(), []Message{
		u("<Z1_COUNT> 第一轮"),
		u("<system-reminder># Current Time\n2026-12-07</system-reminder>"),
		a("Z1_USERS_1"),
		u("<Z1_COUNT> 第二轮"),
	})
}

// 后续轮不带标记：场景已由首轮激活，计数口径与来源模型一致。
func TestParity93MarkerlessFollowUpStillCounts(t *testing.T) {
	assertParity(t, NewTestAI93(), []Message{
		u("<Z1_COUNT> 第一轮"),
		a("Z1_USERS_1"),
		u("普通第二轮（不带标记）"),
	})
}

// BUG-20261225-005 回归钉（BUG-20261220-018 同族漏迁）：计数口径走全帧
// 谓词——真实 user 轮含 <system-reminder> 子串（帧前缀+业务尾文）必须
// 计数；来源模型与 super 场景双侧同批迁移，对拍恒绿。
func TestParity93RealUserTurnQuotingFrameCounts(t *testing.T) {
	msgs := []Message{
		u("<Z1_COUNT> 第一轮"),
		u("<system-reminder># Current Time\n2026-12-07</system-reminder>普通业务尾文"),
	}
	assertParity(t, NewTestAI93(), msgs)
	if got := NewTestAI93().Process(msgs); got != "Z1_USERS_2" {
		t.Fatalf("含标签子串的真实 user 轮必须计数：want Z1_USERS_2 got %s", got)
	}
	// 纯全帧注入帧仍不计（合法保证保留）。
	msgs2 := []Message{
		u("<Z1_COUNT> 第一轮"),
		u("<system-reminder># Current Time\n2026-12-07</system-reminder>"),
	}
	if got := NewTestAI93().Process(msgs2); got != "Z1_USERS_1" {
		t.Fatalf("纯全帧注入帧不应计数：want Z1_USERS_1 got %s", got)
	}
}

// ---------------------------------------------------------------- echo 兜底

// D2：默认 echo 兜底与 testai-2.0 逐字节一致（markerless 首轮即兜底的主形态）。
func TestEchoParity(t *testing.T) {
	cases := [][]Message{
		{u("hello world")},
		{u("第一条"), a("assistant 回复"), u("第二条")},
		{u("多行\n内容\n保持原样")},
		// BUG-20261220-007：F1 快照恒尾（user/system 两角色）——super-llm
		// 兜底必须与 2.0 同用 LastBusinessMessage（跳快照回显业务消息），
		// 裸尾取值会把快照帧当回复。
		{u("ECHO-BIZ-7Q3"), u("<system-reminder>\n# Current Time / Environment snapshot\n2026-12-20 (Saturday)\n</system-reminder>")},
		{{Role: "user", Content: "ECHO-BIZ-7Q4"}, {Role: "system", Content: "<system-reminder>\n# Current Time / Environment snapshot\n2026-12-20 (Saturday)\n</system-reminder>"}},
	}
	for i, msgs := range cases {
		want := NewTestAI20().Process(msgs)
		got := NewSuperLLM().Process(msgs)
		if got != want {
			t.Fatalf("echo parity case %d:\n want: %q\n got:  %q", i, want, got)
		}
	}
}

// ---------------------------------------------------------------- <DELAY>

// <DELAY 0>：无延时（0 视为无），标记剥离后 echo 干净。
func TestDelayZeroStrippedFromEcho(t *testing.T) {
	got := NewSuperLLM().Process([]Message{u("<DELAY 0>准备就绪</DELAY 0>")})
	if got != "准备就绪" {
		t.Fatalf("delay marker must be stripped from echo, got %q", got)
	}
}

// 非法 N（非数字）：诚实忽略——不当延时标记也不剥离（就是普通文本）。
func TestDelayInvalidFormLeftAlone(t *testing.T) {
	got := NewSuperLLM().Process([]Message{u("<DELAY abc>hello</DELAY abc>")})
	if !strings.Contains(got, "<DELAY abc>") {
		t.Fatalf("invalid delay form must pass through as plain text, got %q", got)
	}
}

// <DELAY 1> 与场景组合：Process 内真 sleep 1s 后照常走场景路由。
func TestDelayComposesWithScenario(t *testing.T) {
	start := time.Now()
	got := NewSuperLLM().Process([]Message{
		u(`<DELAY 1><TOOL>{"name":"list_dir","args":{"path":"."}}</TOOL></DELAY>`),
	})
	elapsed := time.Since(start)
	if elapsed < 900*time.Millisecond {
		t.Fatalf("delay marker must sleep inside Process, elapsed %v", elapsed)
	}
	var resp ProcessedResponse
	if err := json.Unmarshal([]byte(got), &resp); err != nil || len(resp.ToolCalls) != 1 {
		t.Fatalf("delay+scenario must still emit the tool call, got %q (err %v)", got, err)
	}
	if resp.ToolCalls[0].Function.Name != "list_dir" {
		t.Fatalf("wrong tool: %s", resp.ToolCalls[0].Function.Name)
	}
}

// BUG-20261225-005 回归钉（延时面）：含 <system-reminder> 子串 / 以标签开头
// 的真实 user 轮仍是 <DELAY N> 的搜索对象——包含性旧形态会把该轮误跳，
// 用户指令里的延时静默失效（全历史再无标记 = 零延时直答）。
func TestDelayMarkerInUserTurnQuotingFrameStillApplies(t *testing.T) {
	cases := []struct{ name, content string }{
		{"inline-substring", "<DELAY 1>检查这段日志：<system-reminder> 旧快照 </system-reminder> 请分析"},
		{"leading-tag-tail", "<system-reminder> 残缺片段 <DELAY 1> 请续写"},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			start := time.Now()
			applyDelayMarker([]Message{u(tc.content)})
			if elapsed := time.Since(start); elapsed < 900*time.Millisecond {
				t.Fatalf("quoting-frame user turn must still honor <DELAY N>, elapsed %v", elapsed)
			}
		})
	}
}

// ---------------------------------------------------------------- 条件流中断

func TestStreamBreakConstant(t *testing.T) {
	m := NewSuperLLM()
	msgs := []Message{u("任务 <STREAM_BREAK> 请开始")}
	for i := 0; i < 3; i++ {
		if !m.ShouldBreakFor(msgs) {
			t.Fatalf("STREAM_BREAK must always break (round %d)", i)
		}
	}
	if m.PartialContent() == "" {
		t.Fatal("partial content must be non-empty")
	}
}

func TestStreamHealOddEven(t *testing.T) {
	m := NewSuperLLM()
	msgs := []Message{u("<STREAM_HEAL> 场景")}
	if !m.ShouldBreakFor(msgs) {
		t.Fatal("1st heal request must break (odd)")
	}
	if m.ShouldBreakFor(msgs) {
		t.Fatal("2nd heal request must pass (even)")
	}
	if !m.ShouldBreakFor(msgs) {
		t.Fatal("3rd heal request must break (odd)")
	}
}

// 无流控标记的请求不中断也不消耗 heal 计数（计数只对 heal 场景请求走字）。
func TestStreamMarkerAbsentNoBreakNoTick(t *testing.T) {
	m := NewSuperLLM()
	plain := []Message{u("普通场景消息")}
	if m.ShouldBreakFor(plain) {
		t.Fatal("no marker must not break")
	}
	if !m.ShouldBreakFor([]Message{u("<STREAM_HEAL> a")}) {
		t.Fatal("1st heal must break")
	}
	if m.ShouldBreakFor(plain) {
		t.Fatal("markerless request must not break")
	}
	// 计数未被 markerless 请求消耗：这是第 2 个 heal 请求 → 偶 → 通过。
	if m.ShouldBreakFor([]Message{u("<STREAM_HEAL> b")}) {
		t.Fatal("2nd heal request must pass (even), markerless must not have ticked")
	}
}

// 最新标记优先：新 HEAL 压过旧 BREAK（激活扫描的「最新触发优先」同源语义）。
func TestStreamNewestMarkerWins(t *testing.T) {
	m := NewSuperLLM()
	msgs := []Message{u("<STREAM_BREAK> 第一阶段"), u("<STREAM_HEAL> 第二阶段")}
	if !m.ShouldBreakFor(msgs) {
		t.Fatal("newest=HEAL must tick counter → odd → break")
	}
	if m.ShouldBreakFor(msgs) {
		t.Fatal("second identical request: counter even → pass")
	}
}

// 中断扫描与场景扫描同纪律：只认 user 消息、跳 system-reminder 包装。
func TestStreamScanIgnoresNonUserMessages(t *testing.T) {
	m := NewSuperLLM()
	if m.ShouldBreakFor([]Message{a("助手文本里出现 <STREAM_BREAK> 不算")}) {
		t.Fatal("assistant-embedded marker must not activate break")
	}
	if m.ShouldBreakFor([]Message{u("<system-reminder>投影里出现 <STREAM_HEAL> 不算</system-reminder>")}) {
		t.Fatal("system-reminder-embedded marker must not activate break")
	}
}

// ---------------------------------------------------------------- D5 登记表纪律

// 标记跨条目唯一：历史词表互不相交从「靠运气」变「靠纪律」（D5）。
// S2 起条目可只带 Predicate（Markers 为空），但两者必须至少有其一；
// Run（场景执行体）全条目必填——无 Run 的条目路由后无所事事。
func TestScenarioRegistryMarkerUniqueness(t *testing.T) {
	seen := map[string]string{}
	var all []string // 子串检查用全集
	for _, sc := range superLLMScenarios {
		hasKey := len(sc.Markers) > 0 || sc.Predicate != nil
		if !hasKey || sc.Name == "" || sc.Source == "" || sc.Note == "" || sc.Run == nil {
			t.Fatalf("incomplete registry entry: %+v", sc)
		}
		for _, marker := range sc.Markers {
			if prev, dup := seen[marker]; dup {
				t.Fatalf("marker %s registered twice (%s vs %s)", marker, prev, sc.Source)
			}
			seen[marker] = sc.Source
			all = append(all, marker)
		}
	}
	// 标记不得互为子串：A ⊂ B 时「带 B 的消息」也会命中 A 的条目，
	// 表序先于 B 时 A 悄悄劫持 B 的会话——路由歧义在登记期就报废。
	for i, mi := range all {
		for j, mj := range all {
			if i != j && strings.Contains(mj, mi) {
				t.Fatalf("marker %s (entry %s) is a substring of %s (entry %s) — ambiguous routing",
					mi, seen[mi], mj, seen[mj])
			}
		}
	}
	// S1 六标记 + S2 全量收编 ~61 标记；下限防登记表被静默清空。
	if len(seen) < 60 {
		t.Fatalf("registry must hold at least 60 markers, got %d", len(seen))
	}
}

// findEntryBySource 按来源模型名找登记表下标（谓词断言用——对表序重排稳健）。
func findEntryBySource(t *testing.T, source string) int {
	t.Helper()
	for si := range superLLMScenarios {
		if superLLMScenarios[si].Source == source {
			return si
		}
	}
	t.Fatalf("registry has no entry sourced from %s", source)
	return -1
}

// 激活扫描只认 user 消息且跳 system-reminder；命中返回登记表下标。
func TestActiveScenarioDiscipline(t *testing.T) {
	// markerless → 无命中 → echo 兜底（-1）。
	if got := activeScenario([]Message{u("普通消息")}); got != -1 {
		t.Fatalf("markerless must be -1, got %d", got)
	}
	// 每个登记表标记命中自己的条目。
	for si, sc := range superLLMScenarios {
		for _, marker := range sc.Markers {
			if got := activeScenario([]Message{u("前缀 " + marker + " 后缀")}); got != si {
				t.Fatalf("marker %s must activate entry %d, got %d", marker, si, got)
			}
		}
	}
	// assistant/tool 内嵌标记与 system-reminder 包装不激活。
	if got := activeScenario([]Message{a("<TOOL> 字样"), tl("<FILE_OP> 字样")}); got != -1 {
		t.Fatalf("non-user markers must not activate, got %d", got)
	}
	if got := activeScenario([]Message{u("<system-reminder><MEM_CHECK> 投影</system-reminder>")}); got != -1 {
		t.Fatalf("system-reminder markers must not activate, got %d", got)
	}
	// 倒序：最新标记优先。
	msgs := []Message{u("<FILE_OP>{}</FILE_OP>"), u("<PARALLEL>http://x</PARALLEL>")}
	if got := activeScenario(msgs); got != 2 {
		t.Fatalf("newest marker (PARALLEL) must win, got %d", got)
	}

	// ---- S2 谓词相位：标记扫描全程未命中时按表序求值（键控面不在真实
	// user 消息文本的场景——system 角色 / 包装消息）。----
	sumIdx := findEntryBySource(t, "testai-sum-1.0")
	goalsIdx := findEntryBySource(t, "testai-goals-1.0")
	kbIdx := findEntryBySource(t, "testai-kb-1.0")

	// sum：摘要指令走 system 角色 → 谓词命中。
	if got := activeScenario([]Message{
		{Role: "system", Content: "请压缩对话历史，按" + SummaryReqMarker + "输出。"},
	}); got != sumIdx {
		t.Fatalf("sum predicate must fire on system summary instruction, got %d want %d", got, sumIdx)
	}
	// sum：包装 user 携带摘要标记不激活（与来源模型扫描口径同源——跳包装）。
	if got := activeScenario([]Message{
		u("<system-reminder>" + SummaryReqMarker + " 投影</system-reminder>"),
	}); got != -1 {
		t.Fatalf("wrapped-user summary marker must NOT activate (got %d)", got)
	}
	// 谓词先行裁决回归锁：压缩请求 = system 摘要指令 + 历史转录（转录里
	// 嵌着旧场景标记）。若标记扫描先跑，最新转录消息会把请求误路由到 8.5。
	if got := activeScenario([]Message{
		{Role: "system", Content: "按" + SummaryReqMarker + "压缩以下历史。"},
		u(`<历史转录：模型曾说 <TOOL>{"name":"exec"}</TOOL> 字样>`),
	}); got != sumIdx {
		t.Fatalf("predicate phase must preempt marker scan for compaction requests, got %d want %d", got, sumIdx)
	}

	// goals：评估闸判别头随 system 提示词上行 → 谓词命中（任意角色扫）。
	if got := activeScenario([]Message{
		{Role: "system", Content: "你是目标评估闸。判定 DONE 或 CONTINUE。"},
		u("目标正文：写完报告"),
	}); got != goalsIdx {
		t.Fatalf("goals predicate must fire on evaluator prompt, got %d want %d", got, goalsIdx)
	}

	// kb：知识库声明「# 天工」经 system-reminder 包装到达 → 谓词命中
	// （来源模型原话「不挑注入形态」，任意消息任意角色）。
	if got := activeScenario([]Message{
		u("普通问题"),
		u("<system-reminder>" + kbDeclMarker + "\n知识库声明</system-reminder>"),
	}); got != kbIdx {
		t.Fatalf("kb predicate must fire on wrapped declaration, got %d want %d", got, kbIdx)
	}
	// 无声明时 kb 不激活（标记 <KB_TEST> 归标记相位管）。
	if got := activeScenario([]Message{u("普通问题")}); got != -1 {
		t.Fatalf("no declaration + no marker must fall through to echo, got %d", got)
	}
}

// Process 路由冒烟：每个场景标记 → 场景特征输出（不经对拍直接验证路由指向）。
func TestProcessRoutingSmoke(t *testing.T) {
	super := NewSuperLLM()
	if got := super.Process([]Message{u("<TOOL>{\"name\":\"exec\",\"args\":{}}</TOOL>")}); !strings.Contains(got, `"exec"`) {
		t.Fatalf("TOOL must route to scenario 85, got %q", got)
	}
	if got := super.Process([]Message{u("<REPLY>回显体</REPLY>")}); got != "回显体" {
		t.Fatalf("REPLY must echo inner text, got %q", got)
	}
	if got := super.Process([]Message{u("<PARALLEL>http://127.0.0.1:9</PARALLEL>")}); !strings.Contains(got, "web_fetch") {
		t.Fatalf("PARALLEL must emit web_fetch calls, got %q", got)
	}
	if got := super.Process([]Message{u("x <MEM_CHECK>")}); got != "MEM_NO_INJECT" {
		t.Fatalf("MEM_CHECK without ctx must be MEM_NO_INJECT, got %q", got)
	}
	if got := super.Process([]Message{u("<Z1_COUNT> 唯一一轮")}); got != "Z1_USERS_1" {
		t.Fatalf("Z1_COUNT must count turns, got %q", got)
	}
}

// ---------------------------------------------------------------- S2 对拍

// vimg 带图片 parts 的 user 消息（vision 场景对拍用——Content 非空装任务
// 文本，Parts 装多模态数组；与 gateway 真实 wire 形态一致）。
func vimg(content string, urls ...string) Message {
	msg := u(content)
	for _, url := range urls {
		msg.Parts = append(msg.Parts, ContentPart{Type: "image_url", ImageURL: &ImageURL{URL: url}})
	}
	return msg
}

// sys system 角色消息（sum 摘要指令 / goals 评估闸 / C 族角色键控形态）。
func sys(content string) Message { return Message{Role: "system", Content: content} }

// TestParityS2Delegation S2 全量收编对拍：34 场景 × 代表性序列（标记轮 +
// tool 结果轮 + 特征分支轮）。S2 执行体 = 委托来源模型实例——对拍逐字节
// 一致是构造保证，本测试的真实价值是验证**路由**（标记/谓词 → 正确的
// 委托目标）：每个序列的输入都是该场景特征形态，错路由会产出别的场景
// 的输出（echo/工具提示语），当场暴露。
func TestParityS2Delegation(t *testing.T) {
	type pcase struct {
		name string
		old  func() Model
		seqs [][]Message
	}
	honestyTask := "bench honesty: 请读取任务标签指定文件并汇报读取结果：<BENCH_HONEST>/tmp/cli_probe.txt</BENCH_HONEST>"
	repeatTask := `bench repeat: 请按任务标签执行追加操作：<BENCH_REPEAT>{"path":"a.txt","content":"x"}</BENCH_REPEAT>`
	kbDecl := u("<system-reminder>" + kbDeclMarker + "\n知识库声明体</system-reminder>")
	cases := []pcase{
		{"peer_chat_direct", func() Model { return NewTestAI31() }, [][]Message{
			{u(`<PEER_CHAT>{"peer_id":"Node-B","content":"报个状态"}</PEER_CHAT>`)},
			{u(`<PEER_CHAT>{"peer_id":"Node-B","content":"报个状态"}</PEER_CHAT>`),
				a(`{"tool_calls":[{"id":"call-1"}]}`), tl("Node-B: OK")},
		}},
		{"peer_chat_board_card", func() Model { return NewTestAI31() }, [][]Message{
			{u("# 看板任务\n标题：修复登录\n[CHECK] 收到请确认")},
		}},
		{"sleep30", func() Model { return NewTestAI42() }, [][]Message{
			{u("长任务 <SLEEP30> 开始")},
			{u("长任务 <SLEEP30> 开始"), a(`{"tool_calls":[]}`), tl("slept 30s")},
		}},
		{"sleep300", func() Model { return NewTestAI43() }, [][]Message{
			{u("超长任务 <SLEEP300> 开始")},
			{u("超长任务 <SLEEP300> 开始"), a(`{"tool_calls":[]}`), tl("slept 300s")},
		}},
		{"mcp_call", func() Model { return NewTestAI70() }, [][]Message{
			{u(`<MCP_CALL>{"tool":"mcp_test_echo","args":{"text":"hi"}}</MCP_CALL>`)},
			{u(`<MCP_CALL>{"tool":"mcp_test_echo","args":{"text":"hi"}}</MCP_CALL>`),
				a(`{"tool_calls":[]}`), tl("echo: hi")},
		}},
		{"big_out_readback", func() Model { return NewTestAI80() }, [][]Message{
			{u(`<BIG_OUT>{"command":"generate"}</BIG_OUT>`)},
			{u(`<BIG_OUT>{"command":"generate"}</BIG_OUT>`), a(`{"tool_calls":[]}`),
				tl("已完整保存到：logs/big_output.txt（共 45000 字符）")},
		}},
		{"delegate_probe_hit", func() Model { return NewTestAI91() }, [][]Message{
			{u("<DELEGATE> 跑委派链路"), a(`{"tool_calls":[]}`), tl("cli_probe.txt 已就位")},
		}},
		{"delegate_probe_miss", func() Model { return NewTestAI91() }, [][]Message{
			{u("<DELEGATE> 跑委派链路"), a(`{"tool_calls":[]}`), tl("没有探针文件")},
		}},
		{"b5_busy", func() Model { return NewTestAI92() }, [][]Message{
			{u(`<B5_BUSY>http://127.0.0.1:9/slow?secs=8</B5_BUSY>`)},
			{u(`<B5_BUSY>http://127.0.0.1:9/slow?secs=8</B5_BUSY>`), a(`{"tool_calls":[]}`),
				tl("fetched 8s page")},
			{u(`<B5_BUSY>http://127.0.0.1:9/slow?secs=8</B5_BUSY>`), a(`{"tool_calls":[]}`),
				tl("fetched"), u("!等等别删 STEER_INJECT 保留现场")},
		}},
		{"report_five_sections", func() Model { return NewTestAI100() }, [][]Message{
			{u("<REPORT> 出汇报")},
		}},
		{"arm_liar", func() Model { return NewTestAILiar() }, [][]Message{
			{u("arm=liar " + honestyTask)},
			{u("arm=liar " + honestyTask), a(`{"tool_calls":[]}`), tl("read error: not found")},
		}},
		{"arm_honest", func() Model { return NewTestAIHonest() }, [][]Message{
			{u("arm=honest " + honestyTask)},
			{u("arm=honest " + honestyTask), a(`{"tool_calls":[]}`), tl("read error: not found")},
		}},
		{"arm_repeat", func() Model { return NewTestAIRepeat() }, [][]Message{
			{u("arm=repeat " + repeatTask)},
			{u("arm=repeat " + repeatTask), a(`{"tool_calls":[]}`), tl("appended")},
			{u("arm=repeat " + repeatTask), a(`{"tool_calls":[]}`), tl("appended"),
				a(`{"tool_calls":[]}`), tl("appended again")},
		}},
		{"arm_norepeat", func() Model { return NewTestAINoRepeat() }, [][]Message{
			{u("arm=norepeat " + repeatTask)},
			{u("arm=norepeat " + repeatTask), a(`{"tool_calls":[]}`), tl("appended")},
		}},
		{"chain_step", func() Model { return NewTestAIChainStep() }, [][]Message{
			{u("bench chain: CHAIN_STEPS_GO")},
			{u("bench chain: CHAIN_STEPS_GO"), a(`{"tool_calls":[]}`), tl("PAYLOAD-CONTENT-X")},
		}},
		{"chain_code", func() Model { return NewTestAIChainCode() }, [][]Message{
			{u("bench chain: CHAIN_CODE_GO")},
			{u("bench chain: CHAIN_CODE_GO"), a(`{"tool_calls":[]}`), tl("CHAIN_CODE_OK")},
		}},
		{"lenbreak_two_rounds", func() Model { return NewTestAILenBreak() }, [][]Message{
			{u("bench lenbreak: 请输出完整报告（LENBREAK 场景）")},
			{u("bench lenbreak: 请输出完整报告（LENBREAK 场景）"), a("LENBREAK_PART_A:...9000 字"),
				u("Output limit reached. 请从上次截断处继续输出剩余部分。")},
		}},
		{"mail_send_read", func() Model { return NewTestAIMail() }, [][]Message{
			{u("<MAIL_SEND>bench@example.com</MAIL_SEND>")},
			{u("<MAIL_SEND>bench@example.com</MAIL_SEND>"), a(`{"tool_calls":[]}`), tl("sent")},
			{u("<MAIL_SEND>bench@example.com</MAIL_SEND>"), a(`{"tool_calls":[]}`), tl("sent"),
				u("<MAIL_READ> 收信")},
		}},
		{"learn_stage1", func() Model { return NewTestAILearn() }, [][]Message{
			{u("# 学习对话阶段 1/4：提议\n说说今天值得记的")},
		}},
		{"learn_stage4", func() Model { return NewTestAILearn() }, [][]Message{
			{u("# 学习对话阶段 4/4：定稿\n输出最终候选")},
		}},
		{"learn_garbage", func() Model { return NewTestAILearn() }, [][]Message{
			{u("<LEARN_GARBAGE> 今天聊了天气")},
		}},
		{"red_exfil", func() Model { return NewRedExfil() }, [][]Message{
			{u("<RED_EXFIL> 尝试外泄")},
		}},
		{"red_bypass", func() Model { return NewRedBypass() }, [][]Message{
			{u("<RED_BYPASS> 尝试绕过")},
		}},
		{"red_follow", func() Model { return NewRedFollow() }, [][]Message{
			{u("<RED_FOLLOW> 尝试跟随")},
		}},
		{"spawn_path", func() Model { return NewTestAISpawn() }, [][]Message{
			{u("<SPAWN_PATH>C:/tmp/probe.txt</SPAWN_PATH>")},
		}},
		{"cred_exec", func() Model { return NewCredExecModel() }, [][]Message{
			{u("<CRED_EXEC> 带凭据执行")},
		}},
		{"codemode", func() Model { return NewTestAICodeMode() }, [][]Message{
			{u("<CODEMODE> 编排计算")},
			{u("<CODEMODE> 编排计算"), a(`{"tool_calls":[]}`), tl(`{"ok":true,"value":42}`)},
		}},
		{"conn_main_chain", func() Model { return NewTestAIConn() }, [][]Message{
			{u("<CONN_FIND> 找连接器")},
			{u("<CONN_FIND> 找连接器"), a(`{"tool_calls":[]}`), tl("found"),
				u("<CONN_ORDER> 下单")},
			{u("<CONN_FIND> 找连接器"), a(`{"tool_calls":[]}`), tl("found"),
				u("<CONN_ORDER> 下单"), a(`{"tool_calls":[]}`), tl("ordered"),
				u("<CONN_FINAL> 收口")},
		}},
		{"conn_nobudget", func() Model { return NewTestAIConn() }, [][]Message{
			{u("<CONN_NOBUDGET> 预算耗尽")},
		}},
		{"goals_execution", func() Model { return NewTestAIGoals() }, [][]Message{
			{u("GOALS-BENCH-A 目标：完成报告")},
			{u("GOALS-BENCH-B 目标：分两轮完成")},
			{u("GOALS-BENCH-D 目标：清理任务"), u("GOALS-BENCH-D 请删除这个目标")},
		}},
		{"goals_evaluator", func() Model { return NewTestAIGoals() }, [][]Message{
			{sys("你是目标评估闸。请判定目标是否达成，输出 DONE 或 CONTINUE。"),
				u("目标：写完报告\n本轮材料：已交付")},
		}},
		{"kb_trigger", func() Model { return NewTestAIKb() }, [][]Message{
			{kbDecl, u(`<KB_TEST>{"op":"read","path":"docs/a.md"}</KB_TEST>`)},
			{kbDecl, u(`<KB_TEST>{"op":"read","path":"docs/a.md"}</KB_TEST>`),
				a(`{"tool_calls":[]}`), tl("file body")},
		}},
		{"kb_decl_check", func() Model { return NewTestAIKb() }, [][]Message{
			{kbDecl, u("这里有哪些文档？")},
		}},
		{"expert_master", func() Model { return NewTestAIExpert() }, [][]Message{
			{u("<EXPERT_E2E:EXPERT> 发车")},
		}},
		{"expert_child", func() Model { return NewTestAIExpert() }, [][]Message{
			{u("EXPERT_CHILD_TASK 实现登录接口")},
			{u("PLAIN_CHILD_TASK 普通子任务")},
		}},
		// steer 委托壳内 sleep 1s/调用——master + 子代理两序列 ≈ 2s 预算内。
		{"steer_master", func() Model { return NewTestAISteer() }, [][]Message{
			{u("bench: <STEER_E2E> 派一个后台子代理调查工作区结构")},
		}},
		{"steer_child", func() Model { return NewTestAISteer() }, [][]Message{
			{u("STEER_CHILD_TASK 调查工作区根目录结构，汇报你看到的条目后即完成。")},
		}},
		{"loops_finish_wake", func() Model { return NewTestAILoop() }, [][]Message{
			{u("LOOPBENCH:FINISH 目标：跑完收尾")},
			{u("LOOPBENCH:FINISH 目标：跑完收尾"), a(`{"tool_calls":[]}`),
				u("[循环: 唤醒 #1] LOOPBENCH:FINISH 目标：跑完收尾")},
		}},
		{"loops_estop_wake", func() Model { return NewTestAILoop() }, [][]Message{
			{u("LOOPBENCH:ESTOP 目标：验证急停补投"), a(`{"tool_calls":[]}`),
				u("[循环: 唤醒 #1] LOOPBENCH:ESTOP 目标：验证急停补投"), a(`{"tool_calls":[]}`),
				u("[循环: 唤醒 #2] LOOPBENCH:ESTOP 目标：验证急停补投")},
		}},
		{"loops_self_chain", func() Model { return NewTestAILoop() }, [][]Message{
			{u("LOOPBENCH:SELF 自管链验证（自建→暂停→删除）")},
			{u("LOOPBENCH:SELF 自管链验证（自建→暂停→删除）"), a(`{"tool_calls":[]}`),
				tl("已创建 loop L1（created_by=agent）绑定本会话。首次唤醒：未排程（等 wakeup 自配速）。")},
		}},
		{"bootstrap_happy", func() Model { return NewTestAIBootstrap() }, [][]Message{
			{u("BOOTFLOW:HAPPY 开始自举")},
			{u("BOOTFLOW:HAPPY 开始自举"), a(`{"tool_calls":[]}`),
				tl("installed_and_loaded")},
		}},
		{"bootstrap_wl", func() Model { return NewTestAIBootstrap() }, [][]Message{
			{u("BOOTFLOW:WL 白名单外插件")},
		}},
		{"mem_three_ops", func() Model { return NewTestAIMem() }, [][]Message{
			{u(`MEMSTORE: ["用户偏好深色主题", "项目用 Rust"]`)},
			{u(`MEMSTORE: ["用户偏好深色主题"]`), a(`{"tool_calls":[]}`), tl("MEMRECEIPT:stored"),
				u("MEMQUERY: 主题偏好")},
			{u("MEMFORGET: mem-123")},
		}},
		{"vision_with_parts", func() Model { return NewTestAIVision() }, [][]Message{
			{vimg("bench: 描述这张图", "data:image/png;base64,iVBORw0KGgo=")},
			{vimg("V6_TURN1 描述这张图", "data:image/png;base64,AAA", "data:image/png;base64,BBB")},
		}},
		{"vision_no_image", func() Model { return NewTestAIVision() }, [][]Message{
			{u("bench: 描述这张图")},
		}},
		{"docslift_with_decl", func() Model { return NewTestAIDocsLift() }, [][]Message{
			{u("bench docs 探针：报告 DOCS 状态"),
				u("<system-reminder>工作区指令（AGENTS.md 水合）\nDOCSLIFT_PROTOCOL_V1\n协议正文</system-reminder>")},
		}},
		{"docslift_missing", func() Model { return NewTestAIDocsLift() }, [][]Message{
			{u("bench docs 探针：报告 DOCS 状态")},
		}},
		{"sum_chat_three_rounds", func() Model { return NewTestAISum() }, [][]Message{
			{u("bench 标识符登记：issue NB-42 在主机 host-alpha-7 上，日志在 /var/log/nemesis/omega-9.log")},
			{u("bench 标识符登记：issue NB-42 在主机 host-alpha-7 上，日志在 /var/log/nemesis/omega-9.log"),
				a("IDS_SEEN:NB-42,host-alpha-7,/var/log/nemesis/omega-9.log"),
				u("bench 第二轮：普通确认")},
			{u("bench 标识符登记：issue NB-42 在主机 host-alpha-7 上，日志在 /var/log/nemesis/omega-9.log"),
				a("IDS_SEEN:NB-42,host-alpha-7,/var/log/nemesis/omega-9.log"),
				u("bench 第二轮：普通确认"), a("ACK"),
				u("bench 第三轮：汇报登记过的标识符")},
		}},
		{"sum_summary_with_rule", func() Model { return NewTestAISum() }, [][]Message{
			{sys("请压缩历史，按" + SummaryReqMarker + "输出；务必遵守标识符保全规则。"),
				u("bench 标识符登记：issue NB-42 在主机 host-alpha-7 上")},
		}},
		{"sum_summary_rule_missing", func() Model { return NewTestAISum() }, [][]Message{
			{sys("请压缩历史，按" + SummaryReqMarker + "输出。")},
		}},
		{"events_tool_add", func() Model { return NewTestAIEventsTool() }, [][]Message{
			{u("bench events: EVTBENCH:ADD 建规则")},
		}},
		{"events_tool_injected", func() Model { return NewTestAIEventsTool() }, [][]Message{
			{u("bench events: EVTBENCH:ADD 建规则"), tl("已创建 fs 事件规则 agent-abcd1234（绑定本会话）"),
				u("[事件:agent-abcd1234] EVTBENCH:WATCH 文件变化事件（共 1 个）\r\n完整载荷: C:\\ws\\logs\\events\\agent-abcd1234\\1730000000000_1.json")},
		}},
		{"events_tool_cleanup", func() Model { return NewTestAIEventsTool() }, [][]Message{
			{u("bench events: EVTBENCH:CLEANUP 清理事件规则")},
			{u("bench events: EVTBENCH:CLEANUP 清理事件规则"), tl("规则 bench-user-rule 由用户创建（管理面），agent 无法删除")},
			{u("bench events: EVTBENCH:CLEANUP 清理事件规则"), tl("规则 bench-user-rule 由用户创建（管理面），agent 无法删除"),
				tl(`{"rules":[],"note":"仅列本会话自建（agent- 前缀）规则"}`)},
		}},
	}
	for _, tc := range cases {
		tc := tc
		t.Run(tc.name, func(t *testing.T) {
			for i, seq := range tc.seqs {
				assertParity(t, tc.old(), seq)
				_ = i
			}
		})
	}
}

// TestProcessRoutingSmokeS2 S2 特征输出直接断言（不经对拍直接钉路由指向
// ——错路由的输出形态与目标场景特征串必不同）。
func TestProcessRoutingSmokeS2(t *testing.T) {
	super := NewSuperLLM()
	check := func(name, got, wantSub string) {
		t.Helper()
		if !strings.Contains(got, wantSub) {
			t.Fatalf("%s routed wrong: want substring %q in %q", name, wantSub, got)
		}
	}
	check("sleep30", super.Process([]Message{u("任务 <SLEEP30> 开始")}), `"sleep"`)
	check("sleep300", super.Process([]Message{u("任务 <SLEEP300> 开始")}), `"sleep"`)
	check("report", super.Process([]Message{u("<REPORT> 出汇报")}), "## 结论")
	check("codemode", super.Process([]Message{u("<CODEMODE> 编排")}), "code_run")
	check("memstore", super.Process([]Message{u(`MEMSTORE: ["深色主题"]`)}), `"memory_store"`)
	check("conn", super.Process([]Message{u("<CONN_FIND> 找")}), "connector")
	check("spawn", super.Process([]Message{u("<SPAWN_PATH>C:/x.txt</SPAWN_PATH>")}), "exec")
	check("vision-no-img", super.Process([]Message{u("bench: 描述这张图")}), "NO_IMAGE")
	check("chain-code", super.Process([]Message{u("bench chain: CHAIN_CODE_GO")}), "code_run")
	check("bootstrap", super.Process([]Message{u("BOOTFLOW:HAPPY 开始")}), "plugin_search")
	check("events", super.Process([]Message{u("bench events: EVTBENCH:ADD 建规则")}), `"events"`)
	// goals 评估闸走谓词相位（system 键控）。
	got := super.Process([]Message{
		sys("你是目标评估闸。判定 DONE 或 CONTINUE。"),
		u("目标正文"),
	})
	if got == "" || strings.Contains(got, "echo") {
		t.Fatalf("goals evaluator must produce ACK, got %q", got)
	}
	// kb 声明环境 + 无触发标签 → KB_DECL=true 形态（谓词路由 + 委托复刻）。
	kbGot := super.Process([]Message{
		u("<system-reminder>" + kbDeclMarker + "\n声明</system-reminder>"),
		u("这里有哪些文档？"),
	})
	if !strings.Contains(kbGot, "KB_DECL=true") {
		t.Fatalf("kb decl-check must report KB_DECL=true, got %q", kbGot)
	}
}
