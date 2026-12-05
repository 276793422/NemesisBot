/**
 * #59 静态加密：chain_verify 诚实注记三视图视觉自测（2026-12-05，UI 视觉自测纪律）。
 *
 * 数据面：链文件种 2 条正确互链的明文行（v0 hash 公式 TS 复刻：7 字段裸拼接
 * sha256，无长度前缀）+ 1 条 8B nonce 损坏信封行（无论 DEK provider 态必然
 * 解密失败按原串放行 → 解析跳行；raw 前缀扫描照常命中）。fixture gateway
 * 未配置 storage_encryption 段 → 装配点早退 → provider 未注册 →
 * dek_unavailable=true → 注记「加密段未参与本次校验」三视图必现。
 *
 * 截图（test-results/chain-enc-note/shots/，人工看图）：
 *   1. LogsView 审计链 tab：✅ 全部有效 + 琥珀注记
 *   2. SecurityLayerView audit 层：校验结果行 + 注记
 *   3. SecurityOverviewView 链卡：通过 + 注记
 */
import { test, expect } from './fixtures'
import path from 'node:path'
import fs from 'node:fs'
import crypto from 'node:crypto'
import { newAuthedPage, gotoRoute } from './helpers'
import { WORKSPACE_DIR } from './env'

const SHOT_DIR = path.join('test-results', 'chain-enc-note', 'shots')

const ZEROS = '0'.repeat(64)

/** v0 hash 公式复刻（nemesis-security compute_event_hash v0 = 七字段裸拼接）。 */
function v0Hash(
  prev: string,
  ts: string,
  op: string,
  tool: string,
  user: string,
  target: string,
  decision: string,
): string {
  return crypto
    .createHash('sha256')
    .update(prev + ts + op + tool + user + target + decision, 'utf8')
    .digest('hex')
}

/** 一条 v0 明文链行（hash 自洽；serde 默认 hash_version=0 = 无该字段）。 */
function chainRow(prev: string, op: string, ts: string): { line: string; hash: string } {
  const tool = 'write_file'
  const user = 'agent'
  const target = 'C:/seed.txt'
  const decision = 'allowed'
  const hash = v0Hash(prev, ts, op, tool, user, target, decision)
  const line = JSON.stringify({
    id: `e2e-enc-${prev.slice(0, 6)}`,
    timestamp: ts,
    operation: op,
    tool_name: tool,
    user,
    source: 'e2e',
    target,
    decision,
    reason: 'policy',
    hash,
    prev_hash: prev,
  })
  return { line, hash }
}

test('链校验诚实注记三视图截图', async ({ browser }) => {
  fs.mkdirSync(SHOT_DIR, { recursive: true })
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

  // ── 种子链文件：2 明文互链行 + 1 损坏信封行（末尾追加，不产生中段拼接缺口）──
  const chainDir = path.join(WORKSPACE_DIR, 'security_chain')
  fs.mkdirSync(chainDir, { recursive: true })
  const ts = new Date().toISOString()
  const r1 = chainRow(ZEROS, 'file_write', ts)
  const r2 = chainRow(r1.hash, 'registry_write', ts)
  const ENVELOPE_BROKEN = '{"enc":"a256gcm","kid":"audit_chain","nonce":"QUJDRA==","ct":"YQ=="}'
  fs.writeFileSync(
    path.join(chainDir, 'audit_chain.jsonl'),
    [r1.line, r2.line, ENVELOPE_BROKEN].join('\n') + '\n',
  )

  // ── 1. LogsView 审计链 tab ──
  await gotoRoute(page, '/#/logs')
  await page.locator('button.tab', { hasText: '审计链' }).click()
  const verifyBtn = page.locator('button', { hasText: '验证全部完整性' })
  await verifyBtn.waitFor({ state: 'visible' })
  await verifyBtn.click()
  const note = page.locator('.status-note')
  await expect(note).toBeVisible({ timeout: 10_000 })
  await expect(note).toContainText('DEK 当前不可用')
  await expect(note).toContainText('加密段未参与本次校验')
  // 绿态主体不动摇：解析成功的 2 段互链有效（注记只补「加密段缺席」事实）。
  await expect(page.locator('.status-value')).toContainText('全部有效')
  await page.screenshot({ path: path.join(SHOT_DIR, '1-logs-chain-note.png'), fullPage: true })
  await page.locator('.chain-header').screenshot({ path: path.join(SHOT_DIR, '1b-logs-chain-header.png') })

  // ── 2. SecurityLayerView audit 层 ──
  await gotoRoute(page, '/#/security/layer/audit')
  const layerBtn = page.locator('[data-test="chain-verify"]')
  await expect(layerBtn).toBeEnabled({ timeout: 15_000 })
  await layerBtn.click()
  const layerResult = page.locator('[data-test="chain-verify-result"]')
  await expect(layerResult).toBeVisible()
  const layerNote = layerResult.locator('.chain-note')
  await expect(layerNote).toBeVisible()
  await expect(layerNote).toContainText('加密段未参与本次校验')
  await expect(layerResult).toContainText('✅ 通过')
  await page.screenshot({ path: path.join(SHOT_DIR, '2-layer-audit-note.png'), fullPage: true })
  await page
    .locator('[data-test="chain-status-block"]')
    .screenshot({ path: path.join(SHOT_DIR, '2b-layer-chain-block.png') })

  // ── 3. SecurityOverviewView 链卡 ──
  await gotoRoute(page, '/#/security-overview')
  const ovBtn = page.locator('[data-test="overview-chain-verify"]')
  await expect(ovBtn).toBeEnabled({ timeout: 15_000 })
  await ovBtn.click()
  const ovNote = page.locator('.chain-note')
  await expect(ovNote).toBeVisible()
  await expect(ovNote).toContainText('加密段未参与本次校验')
  await page.screenshot({ path: path.join(SHOT_DIR, '3-overview-chain-note.png'), fullPage: true })
  await ovBtn
    .locator('xpath=ancestor::div[contains(@class,"card")][1]')
    .screenshot({ path: path.join(SHOT_DIR, '3b-overview-chain-card.png') })

  if (consoleErrs.length > 0) {
    throw new Error(`console errors: ${consoleErrs.slice(0, 5).join(' | ')}`)
  }
})
