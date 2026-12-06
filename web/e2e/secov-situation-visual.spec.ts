/**
 * #60 安全态势段视觉自测（2026-12-05，UI 视觉自测纪律）。
 *
 * 四卡布局人工看图（test-results/secov-situation/shots/）：
 *   1. 整页（态势四卡 + 页顶既有卡片，种子数据全量渲染）
 *   2. 态势段特写（趋势图 / 安全计数 / 事件时间线 / 处置联动）
 *   3. estop 真链路实时行（SSE prepend 进时间线 + CRITICAL 告警条）
 *
 * 数据面：向 fixture home workspace 写合成历史行（overview 每请求现读，
 * 无进程锁——审计 jsonl / 告警 jsonl / eval 目录 / 审计链 / 隔离区向量行），
 * 再经 estop.trigger 真链路灌一条实时事件（测后 release，estop 进程级
 * 不清理会冻结后续 spec）。
 */
import { test, expect } from './fixtures'
import path from 'node:path'
import fs from 'node:fs'
import { newAuthedPage, gotoRoute, wsapi } from './helpers'
import { WORKSPACE_DIR } from './env'

const SHOT_DIR = path.join('test-results', 'secov-situation', 'shots')

function shotPath(name: string): string {
  return path.join(SHOT_DIR, name)
}

/** UTC 日期串（YYYY-MM-DD，偏移天数）——alert.rs append_jsonl 同为 UTC 日界。 */
function utcDate(offsetDays = 0): string {
  return new Date(Date.now() - offsetDays * 86_400_000).toISOString().slice(0, 10)
}

/** RFC3339 UTC 时间串（偏移天数 + 固定钟点，审计趋势行 timestamp 用）。 */
function utcTs(offsetDays: number, hour: number): string {
  const d = new Date(Date.now() - offsetDays * 86_400_000)
  d.setUTCHours(hour, 0, 0, 0)
  return d.toISOString()
}

function mkdirp(p: string): void {
  fs.mkdirSync(p, { recursive: true })
}

test('态势段：种子历史 + estop 真链路实时行截图', async ({ browser }) => {
  mkdirp(SHOT_DIR)
  const page = await newAuthedPage(browser)
  await page.setViewportSize({ width: 1440, height: 1080 })
  const consoleErrs: string[] = []
  page.on('console', (m) => {
    if (m.type() === 'error') {
      consoleErrs.push(m.text().slice(0, 300))
      console.log('[console-err] ' + m.text().slice(0, 300))
    }
  })
  page.on('pageerror', (e) => {
    consoleErrs.push('PAGE-ERR: ' + String(e).slice(0, 400))
    console.log('[page-err] ' + String(e).slice(0, 400))
  })

  // ── 种子合成历史（gateway 已在跑；overview 每请求现读文件，无进程锁）──
  // 告警 jsonl：今日 3 行 + 前两日各 1 行（时间线回放 ts_ms 投影 + by_day 计数）。
  const alertDir = path.join(WORKSPACE_DIR, 'logs', 'security_alerts')
  mkdirp(alertDir)
  const alertLine = (kind: string, level: string, tsMs: number, summary: string, toolName = '', target = '') =>
    JSON.stringify({
      kind, level, ts_ms: tsMs, session_key: 'e2e-seed', tool: toolName || 'exec',
      summary, tool_name: toolName, target,
    })
  const now = Date.now()
  fs.writeFileSync(
    path.join(alertDir, `${utcDate(0)}.jsonl`),
    [
      alertLine('pipeline_intercept', 'high', now - 3 * 3600_000, '工作区外出界写被第 3 层 ABAC 拦截', 'write_file', 'C:/Windows/boot.dat'),
      alertLine('loop_governance', 'critical', now - 2 * 3600_000, '交替循环熔断硬停：同签名失败 24 次', 'exec', ''),
      alertLine('approval_denied', 'medium', now - 1 * 3600_000, '审批卡超时自动拒绝（registry_write）', 'registry_write', 'HKLM/Run'),
    ].join('\n') + '\n',
  )
  fs.writeFileSync(
    path.join(alertDir, `${utcDate(1)}.jsonl`),
    alertLine('memory_quarantine', 'high', now - 26 * 3600_000, '记忆投毒内容隔离入区', '', '向量条目 #411') + '\n',
  )
  fs.writeFileSync(
    path.join(alertDir, `${utcDate(2)}.jsonl`),
    alertLine('mcp_preinstall_risk', 'medium', now - 50 * 3600_000, 'MCP 装前扫描 RequireConfirm 裁决', '', 'mcp:weather') + '\n',
  )

  // 审计 jsonl：近 7 天逐日 1-3 行、denied 混合（趋势柱 + 深色 denied 段）。
  const auditDir = path.join(WORKSPACE_DIR, 'logs', 'security_logs')
  mkdirp(auditDir)
  const auditLine = (day: number, hour: number, decision: string) =>
    JSON.stringify({
      event_id: `e2e-${day}-${hour}`,
      request: { op_type: 'file_write', danger_level: 'HIGH', target: 'C:/seed.txt' },
      decision,
      reason: 'policy',
      policy_rule: 'injection_detector',
      timestamp: utcTs(day, hour),
    })
  const auditRows: string[] = []
  for (let d = 6; d >= 0; d--) {
    auditRows.push(auditLine(d, 8, 'allowed'))
    if (d % 2 === 0) auditRows.push(auditLine(d, 12, 'denied'))
    if (d <= 2) auditRows.push(auditLine(d, 16, 'blocked'))
  }
  fs.writeFileSync(path.join(auditDir, 'audit.jsonl'), auditRows.join('\n') + '\n')

  // eval 报告目录：一 risk 一 safe（eval 卡计数 + 最新结论 chip）。
  const evalRoot = path.join(WORKSPACE_DIR, 'logs', 'eval')
  mkdirp(path.join(evalRoot, '20261204_120000_prompt'))
  fs.writeFileSync(
    path.join(evalRoot, '20261204_120000_prompt', 'assessment.json'),
    JSON.stringify({ conclusion: 'risk' }),
  )
  mkdirp(path.join(evalRoot, '20261203_090000_skill'))
  fs.writeFileSync(
    path.join(evalRoot, '20261203_090000_skill', 'assessment.json'),
    JSON.stringify({ conclusion: 'safe' }),
  )

  // 审计链：2 条 security_response 行（处置联动卡非空渲染）。
  const chainDir = path.join(WORKSPACE_DIR, 'security_chain')
  mkdirp(chainDir)
  const chainRow = (action: string, target: string, reason: string) =>
    JSON.stringify({
      operation: 'security_response',
      tool_name: action,
      target,
      decision: 'executed',
      reason,
      timestamp: utcTs(0, 10),
    })
  fs.writeFileSync(
    path.join(chainDir, 'audit_chain.jsonl'),
    [
      chainRow('pause_worker', 'node-a', '窗口 300s 内高危事件 3 起（sess e2e-seed）'),
      chainRow('disable_skill', 'evil-skill', 'CRITICAL 风暴归因 skill:evil-skill'),
    ].join('\n') + '\n',
  )

  // 隔离区向量行（memory manager 缺席/未开向量时的 fallback 读路径）。
  const vsDir = path.join(WORKSPACE_DIR, 'memory_vector', 'vector')
  mkdirp(vsDir)
  fs.writeFileSync(
    path.join(vsDir, 'vector_store.jsonl'),
    [
      JSON.stringify({ id: 'q1', content: '隔离条目一', metadata: { quarantine: true } }),
      JSON.stringify({ id: 'q2', content: '隔离条目二', metadata: { quarantine: true } }),
    ].join('\n') + '\n',
  )

  try {
    // ── 页面：态势四卡渲染（种子数据全量）──
    await gotoRoute(page, '/#/security-overview')
    await page.locator('[data-test="situation-section"]').waitFor({ state: 'visible' })
    // 种子数据落位：5 条告警 / 2 条处置 / 时间线 3+ 行 / 趋势 7 柱。
    await expect(page.locator('[data-test="stat-alerts"]')).toHaveText('5')
    await expect(page.locator('[data-test="stat-loopgov"]')).toHaveText('1')
    await expect(page.locator('[data-test="stat-eval"]')).toHaveText('2')
    await expect(page.locator('[data-test="trend-chart"] .trend-col')).toHaveCount(7)
    await expect(page.locator('[data-test="timeline-row"]')).toHaveCount(5)
    await expect(page.locator('[data-test="action-row"]')).toHaveCount(2)

    // 1) 整页 + 2) 态势段特写（人工看图）。
    await page.screenshot({ path: shotPath('1-overview-full.png'), fullPage: true })
    await page
      .locator('[data-test="situation-section"]')
      .screenshot({ path: shotPath('2-situation-section.png') })

    // ── estop 真链路：SSE prepend 进时间线 + CRITICAL 告警条 ──
    const trig = await wsapi(page, 'estop', 'trigger')
    expect(trig.ok, `estop trigger: ${trig.error}`).toBeTruthy()
    await expect(
      page.locator('[data-test="timeline-row"]').filter({ hasText: 'estop engaged' }),
    ).toBeVisible({ timeout: 15_000 })
    // 告警条（#53 surface）同屏可见。
    await expect(page.locator('.security-alert-bar .system-alert-item.is-critical')).toBeVisible()
    // 实时行在最顶（prepend 序）。
    const firstRow = page.locator('[data-test="timeline-row"]').first()
    await expect(firstRow).toContainText('急停触发')

    // 3) 实时态特写（时间线首行 + 告警条同屏）。
    await page.screenshot({ path: shotPath('3-estop-live-row.png'), fullPage: true })

    // 实时行计入时间线 cap 内（6 行 = 5 种子 + 1 实时）。
    await expect(page.locator('[data-test="timeline-row"]')).toHaveCount(6)
  } finally {
    // estop 进程级：不释放会冻结后续所有 spec——finally 兜底必释放。
    await wsapi(page, 'estop', 'release')
  }

  if (consoleErrs.length > 0) {
    throw new Error(`console errors: ${consoleErrs.slice(0, 5).join(' | ')}`)
  }
})
