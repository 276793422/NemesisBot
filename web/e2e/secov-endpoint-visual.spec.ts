/**
 * #13 模型端点健康视觉自测（2026-12-05，W3 批二，UI 视觉自测纪律）。
 *
 * 三张人工看图（test-results/secov-endpoint/shots/）：
 *   1. 端点健康区特写（动态行真形态：chat 真链路成功样本 → 「正常」徽标
 *      + 失败率投影；gateway 进程内静态 map 由 LLM 调用出口埋点积累）
 *   2. 探测结果特写（endpoint.probe 真链路：三形态——loopback mock 可达
 *      pass/info 明文本地、关端口不可达 info、空 base 跳过注记）
 *   3. 整页 fullPage（健康区在态势段内的版面位置）
 *
 * 数据面：追加 model_list 探针条目（finally 恢复原值——workers=1 串行，
 * 后续 spec 不吃脏 config）+ wsChatSend 真链路一条（endpoint_health 记
 * 成功样本）。
 */
import { test, expect } from './fixtures'
import path from 'node:path'
import fs from 'node:fs'
import { newAuthedPage, gotoRoute, wsapi, wsChatSend } from './helpers'
import { WORKSPACE_DIR, CONFIG_PATH, MOCK_BASE } from './env'

const SHOT_DIR = path.join('test-results', 'secov-endpoint', 'shots')

function shotPath(name: string): string {
  return path.join(SHOT_DIR, name)
}

function mkdirp(p: string): void {
  fs.mkdirSync(p, { recursive: true })
}

test('端点健康区：真链路样本行 + 探测结果三形态截图', async ({ browser }) => {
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

  // ── 追加探针条目（保留原 model_list；finally 恢复）──
  const raw = JSON.parse(fs.readFileSync(CONFIG_PATH, 'utf-8'))
  const originalList = JSON.parse(JSON.stringify(raw.model_list ?? []))
  const probeList = [
    ...originalList,
    // 可达 + 明文本地：mock LLM 端口（e2e 环境在跑）。与原条目同 base
    //（含 /v1）→ 分组合并为同一端点，端点总数 = 3。
    { model_name: 'probe-reachable', model: 'probe-a', api_base: `${MOCK_BASE}/v1`, api_key: 'probe' },
    // 不可达：127.0.0.1:1 恒关（Windows 防火墙静默丢 SYN → 1.5s 超时）。
    { model_name: 'probe-dark', model: 'probe-b', api_base: 'http://127.0.0.1:1/v1', api_key: 'probe' },
    // 空 base：跳过探测诚实注记。
    { model_name: 'probe-nobase', model: 'probe-c', api_key: 'probe' },
  ]
  raw.model_list = probeList
  fs.writeFileSync(CONFIG_PATH, JSON.stringify(raw, null, 2))

  try {
    // ── 真链路灌一条成功样本（chat → AgentLoop → chat_call_bounded 埋点）──
    const sessList = await wsapi(page, 'sessions', 'list')
    expect(sessList.ok, `sessions.list: ${sessList.error}`).toBeTruthy()
    const sessions = (sessList.data as { sessions?: Array<{ id: string }> }).sessions ?? []
    let sid = sessions[0]?.id
    if (!sid) {
      // 全新 e2e home：首个 spec 先建会话（chat.send 首消息物化 session_logs）。
      const created = await wsapi(page, 'sessions', 'create', { title: 'endpoint-health-seed' })
      expect(created.ok, `sessions.create: ${created.error}`).toBeTruthy()
      sid = (created.data as { session_id: string }).session_id
    }
    if (!sid) throw new Error('会话建建失败（sessions.create 无 session_id）')
    await wsChatSend(page, sid, 'endpoint-health seed ping')

    // ── 页面：端点健康区真形态 ──
    await gotoRoute(page, '/#/security-overview')
    await page.locator('[data-test="situation-section"]').waitFor({ state: 'visible' })
    const row = page.locator('[data-test="endpoint-row"]').filter({ hasText: 'mock-e2e-a' })
    await expect(row).toHaveCount(1)
    await expect(row).toContainText('正常')
    await expect(row).toContainText('0%')
    await expect(page.locator('[data-test="endpoint-probe"]')).toBeVisible()

    // 1) 端点健康区特写（区块含动态行 + 探测按钮）。
    await page
      .locator('[data-test="situation-section"]')
      .screenshot({ path: shotPath('1-endpoint-health-live.png') })

    // ── 探测端点（真 HTTP 探针，1.5s 超时内三端点串行往返）──
    await page.locator('[data-test="endpoint-probe"]').click()
    await expect(page.locator('[data-test="probe-row"]')).toHaveCount(3, { timeout: 20_000 })
    // 形态断言：可达 pass / 不可达 info / 空 base 跳过。
    const rowReach = page.locator('[data-test="probe-row"]').filter({ hasText: `${MOCK_BASE}/v1` })
    await expect(rowReach).toContainText('可达')
    const rowDark = page
      .locator('[data-test="probe-row"]')
      .filter({ hasText: '127.0.0.1:1/v1' })
    await expect(rowDark).toContainText('不可达')
    // 空 base 行渲染 api_base 占位（别名不上行面）。
    const rowNoBase = page
      .locator('[data-test="probe-row"]')
      .filter({ hasText: '(未配置 api_base)' })
    await expect(rowNoBase).toContainText('跳过探测')

    // 2) 探测结果特写 + 3) 整页。
    await page
      .locator('[data-test="probe-result"]')
      .screenshot({ path: shotPath('2-endpoint-probe-result.png') })
    await page.screenshot({ path: shotPath('3-overview-full.png'), fullPage: true })
  } finally {
    // model_list 恢复原值（workers=1 串行，后续 spec 不吃脏 config）。
    raw.model_list = originalList
    fs.writeFileSync(CONFIG_PATH, JSON.stringify(raw, null, 2))
  }

  if (consoleErrs.length > 0) {
    throw new Error(`console errors: ${consoleErrs.slice(0, 5).join(' | ')}`)
  }
})
