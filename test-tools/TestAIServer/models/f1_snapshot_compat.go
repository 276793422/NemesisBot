package models

import "strings"

// SnapshotMarker 是 nemesisbot gateway「F1 恒尾时间/环境快照」的内容标记
// （2026-12-14 缓存命中修复 F1：每次 LLM 调用把时间/环境快照作为独立尾
// 消息追加在业务消息之后，role 可配置默认 user，内容包 <system-reminder>）。
//
// BUG-20261214-037 同族随迁债（Go oracle 侧）：Rust 侧测试桩同日已修
// （rfind 谓词排除快照），本文件把同一纪律带给桩模型族——凡按「最后一条
// 消息 / 最后一条 user 消息」做触发词或终局（tool 结果轮）判定的桩，
// 必须经 LastBusinessMessage 取尾，否则看到的恒是快照：触发场景回落
// 默认指导文本、tool 终局判定永假。2026-12-15 agent-bench ON 臂实抓
// （tool_parallel_batch / codemode_orchestration / disconnect_resume
// 三场景全超时，模型回复触发指导文本本身）。
const SnapshotMarker = "# Current Time / Environment snapshot"

// IsSnapshotMessage 判断消息内容是否为 F1 时间/环境快照（<system-reminder>
// 全帧包裹、含 SnapshotMarker 标记）。
// BUG-20261220-018：组合全帧判定——纯 Contains(marker) 会把含标记短语
// 的非帧尾消息（如读入本文件源码）误判为快照跳过。
func IsSnapshotMessage(content string) bool {
	return isSystemReminderWrapper(content) && strings.Contains(content, SnapshotMarker)
}

// LastBusinessMessage 返回从尾部向前第一条非快照消息（F1 快照恒尾，
// 真实业务尾消息在它之前）。全为快照的退化输入回落真尾。
//
// 语义对照 gateway 侧既有消费纪律：run_loop 按 time_index 排除快照
// （messages.rs 注释「voice_append 等按 role 定位最后 user 的消费点须
// 排除本消息」），桩模型没有 time_index，用内容标记等价排除。
func LastBusinessMessage(messages []Message) Message {
	for i := len(messages) - 1; i >= 0; i-- {
		if !IsSnapshotMessage(messages[i].Content) {
			return messages[i]
		}
	}
	if len(messages) > 0 {
		return messages[len(messages)-1]
	}
	return Message{}
}
