/**
 * #40 任务粒度授权 — 审批卡「🧷 本任务内允许」视觉自测（2026-12-05，UI 视觉自测纪律）。
 *
 * 截图人工看图（test-results/approval-task-scope-visual/shots/）：
 *   1. 单卡四钮形态（真链路：sendChat → mock exec → ask 规则 →
 *      approval-requested）：拒绝 / 🧷 本任务内允许 / 总是允许 / 批准 并存
 *      + 作用域说明行；按钮全在卡片可视范围内（不溢出右缘）；
 *   2. 批卡四钮形态（合成 SSE 帧——mock LLM 无并行 exec 臂；逻辑面由
 *      ApprovalCard.spec 覆盖，此处只验样式面）；
 *   3. 窄视口：四钮换行不溢出（.approval-actions flex-wrap）；
 *   4. 点「🧷 本任务内允许」后规则表作用域列：「🧷 任务内」行与「全局」行
 *      并列（任务内行 = 真链路写入，scope = 该卡会话键；对照全局行经
 *      approvals.add 造——人工表单同源命令）。
 *
 * 真链路断言：🧷 落的是任务内规则（approvals.list 行带非空 scope，且无
 * 同 pattern 的全局行被顺带写出）。测后 approvals.clear 清场（不留规则
 * 给后续 spec）。
 */
import { test, expect } from './fixtures'
import path from 'node:path'
import { AUTH_KEY, gotoRoute, newAuthedPage, sendChat, waitAssistantReply, wsapi } from './helpers'
import { BASE_URL, E2E } from './env'

const SHOT_DIR = path.join('test-results', 'approval-task-scope-visual', 'shots')

/** 页面内合成 SSE 帧：拦截 /api/events/stream 的 fetch，换成可推送的流
 * （只影响本 context；其余请求原样透传真网关）。 */
const SSE_INTERCEPT = () => {
  const realFetch = window.fetch.bind(window)
  const g = window as unknown as { __e2eSsePush?: (event: string, data: unknown) => void }
  g.__e2eSsePush = undefined
  window.fetch = async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url
    if (url.includes('/api/events/stream')) {
      const enc = new TextEncoder()
      const stream = new ReadableStream<Uint8Array>({
        start(controller) {
          g.__e2eSsePush = (event: string, data: unknown) => {
            controller.enqueue(enc.encode(`event: ${event}\ndata: ${JSON.stringify(data)}\n\n`))
          }
        },
      })
      return new Response(stream, {
        status: 200,
        headers: { 'content-type': 'text/event-stream' },
      })
    }
    return realFetch(input, init)
  }
}

async function newSyntheticSsePage(
  browser: import('@playwright/test').Browser,
  viewport?: { width: number; height: number },
): Promise<import('@playwright/test').Page> {
  const context = await browser.newContext(viewport ? { viewport } : {})
  await context.addInitScript(
    ([key, token]) => {
      try {
        localStorage.setItem(key as string, token as string)
      } catch {
        /* opaque origin：跳过预置 */
      }
    },
    [AUTH_KEY, E2E.token] as const,
  )
  await context.addInitScript(SSE_INTERCEPT)
  const page = await context.newPage()
  await page.goto(BASE_URL)
  return page
}

test.describe('#40 任务粒度授权视觉', () => {
  test('单卡四钮（真链路）→ 🧷 → 规则表作用域列', async ({ browser }) => {
    const page = await newAuthedPage(browser)
    await gotoRoute(page, '/')
    await expect(page.locator('.chat-input-area textarea')).toBeVisible({ timeout: 20_000 })

    await sendChat(page, 'E2E_TOOL_EXEC 请执行带标记的命令')
    const modal = page.locator('.approval-modal')
    await expect(modal).toBeVisible({ timeout: 45_000 })
    await expect(modal).toContainText('E2E_APPROVAL_MARKER', { timeout: 10_000 })

    // 四钮并存 + 作用域说明行。
    const taskBtn = modal.locator('[data-test="approval-allow-in-task"]')
    await expect(taskBtn).toBeVisible()
    await expect(taskBtn).toContainText('本任务内允许')
    await expect(modal.locator('.approval-scope-hint')).toBeVisible()
    await expect(modal.locator('.approval-scope-hint')).toContainText('全局规则')
    await expect(modal.getByRole('button', { name: '拒绝', exact: true })).toBeVisible()
    await expect(modal.getByRole('button', { name: '总是允许', exact: true })).toBeVisible()
    await expect(modal.getByRole('button', { name: '批准', exact: true })).toBeVisible()

    // 真链路作用域来源：pending 条目带非空会话键，且就是发起对话的会话
    // （gateway auditor 槽是组合管理器——ctx 必须穿到默认管理器才有的值）。
    const pending = await wsapi(page, 'approval', 'pending')
    const entries = (Array.isArray(pending.data) ? pending.data : (pending.data as any)?.pending ?? []) as Array<
      Record<string, unknown>
    >
    const mine = entries.find((e) => e.request_id !== undefined) as Record<string, unknown> | undefined
    expect(mine, 'pending 条目在场').toBeTruthy()
    expect(String(mine!.session_key ?? '')).toMatch(/^agent:main:session:[0-9a-f-]{36}$/)
    expect(String(mine!.chat_id ?? '')).not.toBe('')
    expect(String(mine!.preview ?? '')).toContain('E2E_APPROVAL_MARKER')

    // 画面级几何自检：四钮全在卡片水平范围内（不溢出卡片右缘）。
    const geometry = await modal.evaluate((root) => {
      const card = root.querySelector('.approval-card') as HTMLElement
      const cr = card.getBoundingClientRect()
      const btns = Array.from(root.querySelectorAll('.approval-actions button')) as HTMLElement[]
      return {
        cardLeft: cr.left,
        cardRight: cr.right,
        buttons: btns.map((b) => ({
          text: (b.textContent || '').trim(),
          left: b.getBoundingClientRect().left,
          right: b.getBoundingClientRect().right,
        })),
      }
    })
    expect(geometry.buttons.length).toBe(4)
    for (const b of geometry.buttons) {
      expect(b.left, `按钮「${b.text}」左缘越出卡片`).toBeGreaterThanOrEqual(geometry.cardLeft)
      expect(b.right, `按钮「${b.text}」右缘越出卡片`).toBeLessThanOrEqual(geometry.cardRight)
    }
    // 入场动画收尾后再截（卡片透明度过渡中截图发灰，不利看图）。
    await page.waitForTimeout(600)
    await page.screenshot({ path: path.join(SHOT_DIR, '1-single-card-four-buttons.png'), fullPage: true })

    // 🧷 → 卡收走；工具执行、agent 续行到 mock 收尾回复（会话干净收口）。
    await taskBtn.click()
    await expect(modal).toBeHidden({ timeout: 15_000 })
    await waitAssistantReply(page, 'E2E_MOCK_TEXT_REPLY', 60_000)

    // 真链路断言：落的是任务内规则（带 scope），且没有顺带写出全局行。
    const list = await wsapi(page, 'security', 'approvals.list')
    expect(list.ok).toBe(true)
    const rules = ((list.data as any)?.rules ?? []) as Array<Record<string, unknown>>
    const scoped = rules.filter((r) => typeof r.scope === 'string' && (r.scope as string).length > 0)
    const globalRules = rules.filter((r) => !(typeof r.scope === 'string' && (r.scope as string).length > 0))
    expect(scoped.length).toBe(1)
    expect(scoped[0].op).toBe('process_exec')
    expect(globalRules.length).toBe(0)

    // 对照全局行（人工表单同源命令）→ 规则表作用域列两类并列。
    const add = await wsapi(page, 'security', 'approvals.add', {
      op: 'process_exec',
      pattern: 'cargo test *',
      action: 'allow',
    })
    expect(add.ok).toBe(true)

    await gotoRoute(page, '/#/security/approval')
    const table = page.locator('[data-test="approval-rules-table"]')
    await expect(table).toBeVisible()
    const scopedBadge = table.locator('[data-test="approval-rule-scope-task"]')
    await expect(scopedBadge).toHaveCount(1)
    await expect(scopedBadge).toContainText('任务内')
    await expect(table.locator('[data-test="approval-rule-scope-global"]')).toHaveCount(1)
    await expect(page.locator('tr.ar-scoped-row')).toHaveCount(1)
    await page.screenshot({ path: path.join(SHOT_DIR, '4-rules-table-scope-column.png'), fullPage: true })

    // 清场：规则表全清，后续 spec 不继承。
    const clear = await wsapi(page, 'security', 'approvals.clear', {})
    expect(clear.ok).toBe(true)
    const after = await wsapi(page, 'security', 'approvals.list')
    expect(((after.data as any)?.rules ?? []) as unknown[]).toHaveLength(0)
    await page.context().close()
  })

  test('批卡四钮（合成 SSE 帧）+ 窄视口换行', async ({ browser }) => {
    const SESSION = 'agent:main:session:e2e-batch-scope'
    const page = await newSyntheticSsePage(browser)
    await expect(page.locator('.chat-input-area textarea')).toBeVisible({ timeout: 20_000 })
    await page.waitForFunction(() => typeof (window as any).__e2eSsePush === 'function')
    await page.evaluate((sessionKey) => {
      const push = (window as any).__e2eSsePush
      const base = {
        operation: 'process_exec',
        risk_level: 'HIGH',
        reason: 'rule: exec-parallel',
        timeout_secs: 600,
        age_secs: 0,
        session_key: sessionKey,
      }
      push('approval-requested', {
        ...base,
        request_id: 'e2e-scope-b1',
        target: 'cargo test -p nemesis-security',
        pattern: 'cargo test *',
        batch_id: 'batch-e2e-scope',
      })
      push('approval-requested', {
        ...base,
        request_id: 'e2e-scope-b2',
        target: 'cargo build --release -p nemesisbot',
        pattern: 'cargo build *',
        batch_id: 'batch-e2e-scope',
      })
    }, SESSION)

    const batch = page.locator('.approval-card.batch')
    await expect(batch).toBeVisible()
    await expect(batch).toContainText('并行批 · 2 项')
    const batchBtn = batch.locator('[data-test="approval-batch-allow-in-task"]')
    await expect(batchBtn).toBeVisible()
    await expect(batchBtn).toContainText('全部本任务内允许')
    await expect(batch.locator('.approval-scope-hint')).toBeVisible()
    await expect(batch.getByRole('button', { name: '全部拒绝', exact: true })).toBeVisible()
    await expect(batch.getByRole('button', { name: '全部总是允许', exact: true })).toBeVisible()
    await expect(batch.getByRole('button', { name: '全部批准', exact: true })).toBeVisible()
    await page.waitForTimeout(600)
    await page.screenshot({ path: path.join(SHOT_DIR, '2-batch-card-four-buttons.png'), fullPage: true })

    // 窄视口：单卡四钮换行不溢出（视口级横向溢出 = 布局破）。
    const narrow = await newSyntheticSsePage(browser, { width: 430, height: 860 })
    await narrow.waitForFunction(() => typeof (window as any).__e2eSsePush === 'function')
    await narrow.evaluate((sessionKey) => {
      ;(window as any).__e2eSsePush('approval-requested', {
        request_id: 'e2e-scope-narrow',
        operation: 'process_exec',
        target: 'cargo test -p nemesis-security --lib',
        risk_level: 'HIGH',
        reason: 'rule: exec-test',
        timeout_secs: 600,
        age_secs: 0,
        session_key: sessionKey,
        pattern: 'cargo test *',
      })
    }, SESSION)
    const card = narrow.locator('.approval-card')
    await expect(card).toBeVisible()
    await expect(card.locator('[data-test="approval-allow-in-task"]')).toBeVisible()
    const overflow = await narrow.evaluate(() => ({
      doc: document.documentElement.scrollWidth - window.innerWidth,
      card: (() => {
        const c = document.querySelector('.approval-card') as HTMLElement
        return c.scrollWidth - c.clientWidth
      })(),
      actions: Array.from(document.querySelectorAll('.approval-card .approval-actions button')).map(
        (b) => (b as HTMLElement).getBoundingClientRect().right,
      ),
      cardRight: (document.querySelector('.approval-card') as HTMLElement).getBoundingClientRect().right,
    }))
    expect(overflow.doc, '窄视口文档横向溢出').toBeLessThanOrEqual(0)
    expect(overflow.card, '窄视口卡片内容横向溢出').toBeLessThanOrEqual(0)
    for (const right of overflow.actions) {
      expect(right, '窄视口按钮右缘越出卡片').toBeLessThanOrEqual(overflow.cardRight)
    }
    await narrow.waitForTimeout(600)
    await narrow.screenshot({ path: path.join(SHOT_DIR, '3-narrow-viewport-wrap.png'), fullPage: true })
  })
})
