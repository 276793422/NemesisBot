package models

// testai-arch-1.0 — compaction-archive scripted model (agent-bench
// compaction_archive scene, B51 root-fix B3+B4 batch). Pure chat + one
// scripted read_file, four modes keyed on the last business message:
//
//   - Seed-user mode: the bench seeding turn (contains <ARCHIVE_SEED>) →
//     a scripted read_file tool call for bench_arch_seed.txt — the round-1
//     tool round-trip happens through the real gateway tool pipeline.
//   - Tool-result mode (last.Role == "tool"): the round-1 read_file result
//     came back. Contains the ARCH-SEED fixture marker → "ARCHIVE_PLANTED"
//     (final reply of the seeding round); otherwise
//     "ARCHIVE_SEED_MISS:<clip>" so a fixture/plumbing regression surfaces
//     loudly instead of timing out.
//   - Summary-request mode: the scoped text (system + real user turns)
//     carries the compaction instruction marker (SummaryReqMarker, same
//     byte-level anchor the sum model uses). Replies a fixed free-text
//     summary — the schema parse falls back and adopts it verbatim; the
//     「## 压缩档案」 section is appended host-side AFTER adoption, so the
//     summary reply itself must NOT contain it.
//   - Chat mode: scan system + real user turns (assistant echoes and
//     <system-reminder> wrappers excluded, same discipline as the sum
//     model). "## 压缩档案" heading present → "ARCHIVE_SEEN:index.md"
//     when the read-back convention (index.md) rides along, else
//     "ARCHIVE_SEEN:no-index-hint". Absent → "ARCHIVE_NONE" — the neutral
//     round 2 waits for exactly this, and the post-compact probe round
//     timing out on it means the archive section never reached the model
//     context (adoption-point append chain broken).
//
// Probe discipline mirrors sum_model.go: excluding assistant turns makes
// the probe round able to observe the archive section ONLY through the
// injected summary — ARCHIVE_SEEN therefore proves the whole chain:
// tool result archived at adoption → summary carries the directory-pointer
// section → section injected into the next request's context.

import (
	"strings"
	"time"
)

// ArchiveSeedMarker is the fixture prefix planted by the bench into
// bench_arch_seed.txt (Rust side generates the full unique first line:
// ARCH-SEED-<tag> + body lines). The Go model only checks the prefix —
// byte-exact ownership stays with the bench.
const ArchiveSeedMarker = "ARCH-SEED"

// ArchiveHeadingMarker / ArchiveIndexHintMarker key the probe scan off the
// host-side archive section text (compaction_archive.rs
// render_archive_section + nemesis-prompts COMPACTION_ARCHIVE_HEADING).
// Byte-level contract: if the section wording changes, update these.
const (
	ArchiveHeadingMarker    = "## 压缩档案"
	ArchiveIndexHintMarker  = "index.md"
	ArchiveReplySeen        = "ARCHIVE_SEEN:index.md"
	ArchiveReplySeenNoHint  = "ARCHIVE_SEEN:no-index-hint"
	ArchiveReplyNone        = "ARCHIVE_NONE"
	ArchiveReplyPlanted     = "ARCHIVE_PLANTED"
	ArchiveReplySummaryText = "ARCHIVE_SUMMARY:read_file 登记 ARCH-SEED 完成"
)

type TestAIArchive struct{}

func NewTestAIArchive() *TestAIArchive { return &TestAIArchive{} }

func (m *TestAIArchive) Name() string { return "testai-arch-1.0" }

func (m *TestAIArchive) Process(messages []Message) string {
	if len(messages) == 0 {
		return "no messages"
	}
	last := LastBusinessMessage(messages)

	// Tool-result mode: round-1 read_file came back.
	if last.Role == "tool" {
		if strings.Contains(last.Content, ArchiveSeedMarker) {
			return ArchiveReplyPlanted
		}
		return "ARCHIVE_SEED_MISS:" + clip(last.Content, 200)
	}

	// Seed-user mode: the bench's seeding turn asks the model to read the
	// fixture. Read it via the read_file tool (relative paths resolve
	// against the workspace root — chain_a.txt precedent) so the tool
	// result round below sees the marker through the real gateway tool
	// pipeline. Match the exact <ARCHIVE_SEED> tag: the post-compact
	// summary text mentions "ARCH-SEED" bare and must not re-trigger the
	// seed arm.
	if strings.Contains(last.Content, "<ARCHIVE_SEED>") {
		return buildSingleToolCall("read_file", map[string]interface{}{
			"path": "bench_arch_seed.txt",
		})
	}

	// Scope: system + real user turns only (assistant echoes and
	// <system-reminder> wrappers never carry primary evidence).
	var scoped strings.Builder
	for _, msg := range messages {
		if msg.Role != "system" && msg.Role != "user" {
			continue
		}
		if msg.Role == "user" && isSystemReminderWrapper(msg.Content) {
			continue
		}
		scoped.WriteString(msg.Content)
		scoped.WriteString("\n")
	}
	text := scoped.String()

	// Summary-request mode: fixed free-text summary (host appends the
	// archive section itself after adoption).
	if strings.Contains(text, SummaryReqMarker) {
		return ArchiveReplySummaryText
	}

	// Chat mode: probe / neutral rounds.
	heading := strings.Contains(text, ArchiveHeadingMarker)
	if heading && strings.Contains(text, ArchiveIndexHintMarker) {
		return ArchiveReplySeen
	}
	if heading {
		return ArchiveReplySeenNoHint
	}
	return ArchiveReplyNone
}

func (m *TestAIArchive) Delay() time.Duration { return 0 }
