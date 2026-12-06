/**
 * 国标批 3 视觉自测（2026-12-06，UI 视觉自测纪律）。
 *
 * SecurityOverviewView 两张 compliance 卡：
 *   1. 投诉举报通道（6.4）：统计行 / 提交表单 / 台账列表 / 处置 / 时限配置
 *   2. 服务透明度公开页（6.2）：enabled 开关 / 五字段 / 保存 / 公开端点
 *
 * 截图输出 test-results/feedback-transparency-visual/shots/，人工看图。
 * 交互链全走真实 gateway WSAPI（feedback.* / transparency.*）。
 */
import { test, expect } from './fixtures'
import path from 'node:path'
import { newAuthedPage, gotoRoute } from './helpers'

const SHOT_DIR = path.join('test-results', 'feedback-transparency-visual', 'shots')

function shotPath(name: string): string {
  return path.join(SHOT_DIR, name)
}

test('批3视觉自测：投诉通道提交/处置/时限 + 透明度编辑/公开端点', async ({ browser }) => {
  const page = await newAuthedPage(browser)
  await page.setViewportSize({ width: 1440, height: 900 })
  const consoleErrs: string[] = []
  page.on('console', (m) => {
    if (m.type() === 'error') consoleErrs.push(m.text().slice(0, 300))
  })
  page.on('pageerror', (e) => consoleErrs.push('PAGE-ERR: ' + String(e).slice(0, 400)))

  await gotoRoute(page, '/#/security-overview')

  // —— 两张 compliance 卡渲染 ——
  const fbCard = page.locator('[data-test="feedback-card"]')
  const tpCard = page.locator('[data-test="transparency-card"]')
  await fbCard.waitFor({ state: 'visible', timeout: 20_000 })
  await tpCard.waitFor({ state: 'visible' })

  // —— 投诉提交 → 列表出现 ——
  await page.locator('[data-test="fb-content"]').fill('e2e 视觉自测投诉内容：回复质量偶尔不稳定')
  await page.locator('[data-test="fb-submit"]').click()
  await page.locator('[data-test="fb-row"]').first().waitFor({ timeout: 15_000 })
  const statsText = await page.locator('[data-test="feedback-stats"]').innerText()
  console.log('[stats] ' + statsText.replace(/\n/g, ' '))
  expect(statsText).toContain('待处理')

  // —— 处置（window.prompt → dialog accept 带注记） ——
  page.once('dialog', (d) => d.accept('已核实并修复'))
  const resolveBtn = page.locator('[data-test^="fb-resolve-"]').first()
  await resolveBtn.click()
  await expect(page.locator('[data-test="fb-row"]').first()).toContainText('已处置', {
    timeout: 15_000,
  })

  // —— 时限配置 48h 保存 ——
  const deadlineInput = page.locator('[data-test="fb-deadline"]')
  await deadlineInput.fill('48')
  await page.locator('[data-test="fb-deadline-save"]').click()

  // —— 透明度：填字段 + 开启 + 保存 ——
  await page.locator('[data-test="tp-service-name"]').fill('NemesisBot 演示服务')
  await page.locator('[data-test="tp-operator"]').fill('演示运营主体')
  await page.locator('[data-test="tp-contact"]').fill('ops@example.invalid')
  await page
    .locator('[data-test="tp-statement"]')
    .fill('本服务为本地部署 AI 代理演示，能力边界见适用范围声明。')
  await page
    .locator('[data-test="tp-ai-disclosure"]')
    .fill('对话回复与生成图像均由 AI 参与生成，已按 AIGC 要求标识。')
  await page.locator('[data-test="tp-data-retention"]').fill('会话日志本地留存 30 天，可随时导出删除。')
  await page.locator('[data-test="tp-enabled"]').check()
  await page.locator('[data-test="tp-save"]').click()
  // 保存后 updated_at 出现 = set 已落盘
  await expect(page.locator('[data-test="transparency-card"]').locator('text=最近更新')).toBeVisible({
    timeout: 15_000,
  })

  // —— 公开端点（无需登录）直连验证 ——
  // 投影刻意不含 enabled（公开面只暴露声明字段）；200 本身即 enabled=true
  // 的证明（关闭/缺席恒 404）。
  const resp = await page.request.get(new URL('/api/transparency', page.url()).toString())
  console.log('[public-endpoint] status=' + resp.status())
  expect(resp.status(), '公开透明度端点应 200').toBe(200)
  const pub = await resp.json()
  expect(pub['service_name']).toContain('演示服务')
  expect(pub['statement']).toContain('适用范围声明')

  // —— 截图：两卡特写 + 整页 ——
  await fbCard.screenshot({ path: shotPath('1-feedback-card.png') })
  await tpCard.screenshot({ path: shotPath('2-transparency-card.png') })
  await page.screenshot({ path: shotPath('3-security-overview-full.png'), fullPage: true })

  expect(consoleErrs, 'console 不应有页面错误: ' + consoleErrs.join(' | ')).toEqual([])
  await page.context().close()
})
