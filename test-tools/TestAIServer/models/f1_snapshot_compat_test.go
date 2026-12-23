package models

import "testing"

// BUG-20261220-018：IsSnapshotMessage 必须**组合全帧判定**——纯
// Contains(marker) 会把含标记短语的非帧尾消息（read_file 读入本文件
// 源码等，内容含标记字面量）误判为快照跳过，LastBusinessMessage 取到
// 更早的消息（~40 个取尾消费方同染）。

func TestLastBusinessMessageKeepsBusinessTailContainingMarkerPhrase(t *testing.T) {
	fileQuote := "// SnapshotMarker 是 gateway F1 恒尾快照的内容标记\n" +
		"const SnapshotMarker = \"# Current Time / Environment snapshot\""
	msgs := []Message{
		{Role: "user", Content: "read f1_snapshot_compat.go"},
		{Role: "assistant", Content: ""},
		{Role: "tool", Content: fileQuote},
	}
	got := LastBusinessMessage(msgs)
	if got.Role != "tool" {
		t.Fatalf("business/tool tail containing the marker phrase must be returned, got role %q content %q", got.Role, got.Content)
	}
}

func TestIsSnapshotMessageRequiresFullWrappedFrame(t *testing.T) {
	frame := "<system-reminder>\n# Current Time / Environment snapshot\n2026-12-20\n</system-reminder>"
	if !IsSnapshotMessage(frame) {
		t.Fatalf("real F1 frame must be recognized as snapshot")
	}
	if IsSnapshotMessage("quote: # Current Time / Environment snapshot in docs") {
		t.Fatalf("non-frame content containing the marker phrase must not be treated as snapshot")
	}
	if IsSnapshotMessage("<system-reminder>\n# Runtime Mode\nmode: build\n</system-reminder>") {
		t.Fatalf("digest frame without the marker is not an F1 snapshot")
	}
}
