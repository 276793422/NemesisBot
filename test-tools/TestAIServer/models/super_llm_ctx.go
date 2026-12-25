package models

// super_llm_ctx.go —— 上下文形态探针场景（2026-12-14 提示词 e2e 驱动批）。
//
// 动机：2026-12-13「稳定上下文前置与缓存命中优化」把每轮重发的合并快照
// 拆成三层（稳定块 system[1] / Branch Context messages[2] / 尾部动态快照
// <system-reminder>）。单测面（golden + build_messages 单测）已钉住形态，
// 本场景让 **真 gateway 全链路**（openai 兼容 wire）也能逐轮断言：
// 驱动脚本每轮 user 带 <CTX_PROBE> 标记，模型扫描收到的完整消息序列，
// 返回一行紧凑 CTX| marker，脚本断言位置/组装/字节稳定。
//
// 判定特征与 nemesis-agent loop/messages.rs 的三层拆分形态对齐：
//   - sys1     = messages[0].role==system 且含 "## Workspace"（ContextBuilder
//                渲染的人格头）；
//   - stable   = messages[1].role==system 且含 "# Environment" 与
//                "# File References"（前置稳定块）；
//   - sh/sl    = stable 块的 FNV-1a32 hash 与字节长度——跨轮/跨会话字节
//                稳定断言的锚（压缩/分叉/plan 切换都不得改变它）；
//   - digest   = 以 <system-reminder> 开头且含 "# Current Time" 的消息
//                （动态快照，尾部注入）；dpos = 位置；du = digest 在最后
//                一条 user 消息之前（注入点正确）；
//   - branch   = 含 "# Branch Context（分支前情提要）" 的消息（fork 会话
//                独有）；bpos 应 = 2（fork 后紧跟稳定块）；
//   - plan     = digest 含 "PLAN mode"（plan 模式注入）；
//   - mem      = 含 "# Memory Context" 的消息以 <system-reminder> 开头
//                （记忆注入落在动态区而非稳定区）；
//   - instruct = 稳定块含 CTXINSTRUCT-MARKER（工作区指令链——e2e 工作区
//                在 CLAUDE.md 埋词）；
//   - tiangong = 稳定块含 "TIANGONG.md"（知识库声明）；
//   - last     = 最后一条消息的 role（普通直答轮应为 user）。

import (
	"fmt"
	"strings"
	"time"
)

// CtxProbe 上下文形态探针模型（独立注册，不走 super 场景登记表——登记表
// 契约要求 Source 来源模型，本场景是新行为无来源）。作为**主对话模型**
// 直接挂 gateway：任意输入恒返回一行 CTX| marker，驱动脚本从 final 回复
// 直接 parse，无需路由标记。fork 摘要等杂务通道继续用 testai-super-1.0。
type CtxProbe struct{}

func NewCtxProbe() *CtxProbe { return &CtxProbe{} }

func (m *CtxProbe) Name() string { return "testai-ctx-1.0" }

// Delay 恒 0：形态探针无延时需求。
func (m *CtxProbe) Delay() time.Duration { return 0 }

// Process 把收到的完整消息序列编码成一行 CTX| marker（字段见 scenarioCtxProbe）。
func (m *CtxProbe) Process(messages []Message) string {
	return scenarioCtxProbe(messages)
}

// ctxProbeFNV32 FNV-1a 32 位 hash（hex8）——stable 块字节稳定的比较锚。
// 足够区分 e2e 面的「变/没变」；密码学强度无需求。
func ctxProbeFNV32(s string) string {
	h := uint32(2166136261)
	for i := 0; i < len(s); i++ {
		h ^= uint32(s[i])
		h *= 16777619
	}
	return fmt.Sprintf("%08x", h)
}

// ctxProbeScenarioIn 判定一条消息是否为「真实 user 轮」（跳过
// <system-reminder> 包装——与 scenarioZ1Count 同源纪律）。
// BUG-20261225-005（BUG-20261220-018 同族漏迁）：全帧谓词单一真相源，
// 包含性会把含标签子串的真实 user 轮误跳、lastUser/du 随之失真。
func ctxProbeScenarioIn(role, content string) bool {
	return role == "user" && !isSystemReminderWrapper(content)
}

func scenarioCtxProbe(messages []Message) string {
	n := len(messages)
	sys1, stable, stableHash, stableLen := 0, 0, "-", 0
	if n > 0 && messages[0].Role == "system" && strings.Contains(messages[0].Content, "## Workspace") {
		sys1 = 1
	}
	if n > 1 && messages[1].Role == "system" &&
		strings.Contains(messages[1].Content, "# Environment") &&
		strings.Contains(messages[1].Content, "# File References") {
		stable = 1
		stableHash = ctxProbeFNV32(messages[1].Content)
		stableLen = len(messages[1].Content)
	}
	digestPos, lastUser, branchPos := -1, -1, -1
	digestMsg := ""
	mem := 0
	for i := range messages {
		c := messages[i].Content
		// BUG-20261225-005：digest/mem 帧判定同走全帧谓词——网关三个
		// 构造点全为纯全包独立消息（018 审计），半帧前缀形态只会引入
		// 「真实 user 消息以标签开头」的假阳性。
		if isSystemReminderWrapper(c) && strings.Contains(c, "# Current Time") {
			digestPos = i
			digestMsg = c
		}
		if ctxProbeScenarioIn(messages[i].Role, c) {
			lastUser = i
		}
		if strings.Contains(c, "# Branch Context（分支前情提要）") {
			branchPos = i
		}
		if strings.Contains(c, "# Memory Context") && isSystemReminderWrapper(c) {
			mem = 1
		}
	}
	du := 0
	if digestPos >= 0 && lastUser >= 0 && digestPos < lastUser {
		du = 1
	}
	digest := 0
	plan := 0
	if digestPos >= 0 {
		digest = 1
		if strings.Contains(digestMsg, "PLAN mode") {
			plan = 1
		}
	}
	branch := 0
	if branchPos >= 0 {
		branch = 1
	}
	instruct := 0
	if stable == 1 && strings.Contains(messages[1].Content, "CTXINSTRUCT-MARKER") {
		instruct = 1
	}
	tiangong := 0
	if stable == 1 && strings.Contains(messages[1].Content, "TIANGONG.md") {
		tiangong = 1
	}
	last := "-"
	if n > 0 {
		last = messages[n-1].Role
	}
	return fmt.Sprintf(
		"CTX|n=%d|sys1=%d|stable=%d|sh=%s|sl=%d|digest=%d|dpos=%d|du=%d|branch=%d|bpos=%d|plan=%d|mem=%d|instruct=%d|tiangong=%d|last=%s",
		n, sys1, stable, stableHash, stableLen, digest, digestPos, du,
		branch, branchPos, plan, mem, instruct, tiangong, last)
}
