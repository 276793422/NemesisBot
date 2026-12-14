/**
 * 子代理胶囊视觉自测（2026-11-06 胶囊化改造，UI 视觉自测纪律）。
 *
 * 走真实 gateway + mock LLM 全链路（E2E_TOOL_SPAWN(2) → spawn 工具
 * background=true → 注册表 running 行 → 前端胶囊），四个状态截图人审：
 *   1. 运行中单胶囊（spinner + 任务文本 + 用时 + 悬停停止钮）
 *   2. 新任务 + 终态隔离：任务一终态入台账后任务二 running——strip 只含
 *      running 行、终态行不进 live 容器（R6160 重塑：background spawn 走
 *      continuation park（park insurance），turn 1 存活到子代理完成，同会话
 *      busy 中发第二条转 steer 且轮边界 claim 等 park 交付——「两条胶囊并列」
 *      结构性不可得，多胶囊并排布局视觉由 SubagentDrawer 单测覆盖）
 *   3. 完成后消失（终态行不进 live 容器——核心回归的活体验证）
 *   4. 历史工作块 spawn 行钻取（任务文本显示 + /executors?tab=subagents&focus=<id>
 *      深链 → 台账详情模态打开）
 *
 * 依赖 verify-mock-llm.mjs 的 spawn/slow 路由（任务文本含 E2E_SLOW →
 * 子代理 LLM 调用延迟应答（global-setup 缺省钉 15s，R6160），运行窗口给
 * 截图与 park 交付留时间）。
 */
import { test, expect, type Page } from './fixtures'
import fs from 'node:fs'
import path from 'node:path'
import { newAuthedPage, openSessionSidebar, sendChat, wsapi } from './helpers'
const SHOT_DIR = path.join('test-results', 'subagent-capsule-visual', 'shots')

function shot(page: Page, name: string): Promise<string> {
  const file = path.join(SHOT_DIR, name)
  return page.screenshot({ path: file, fullPage: false }).then(() => file)
}

interface RegistryTask {
  id: string
  task: string
  status: string
  parent_session_key?: string
}

async function registryTasks(page: Page): Promise<RegistryTask[]> {
  const r = await wsapi(page, 'subagents', 'list', {})
  if (!r.ok) throw new Error(`subagents.list 失败：${r.error}`)
  return ((r.data as { tasks?: RegistryTask[] })?.tasks ?? [])
}

/** 本会话的注册表行（BUG-20261215-005）：注册表是 gateway 全 run 共享台账
 * （容量 500 保留终态行），字母序先跑的 executors-redirect 也会留同文 done
 * 行——mock 的 SPAWN_TASKS 文本全仓固定一份（redirect 的任务文本与本品
 * 「任务一」逐字相同），文本过滤无法去重，必须按 parent_session_key 收窄
 * 到本会话。 */
async function sessionTasks(page: Page, sid: string): Promise<RegistryTask[]> {
  const all = await registryTasks(page)
  return all.filter((t) => !!t.parent_session_key && t.parent_session_key.endsWith(sid))
}

test('子代理胶囊四态截图：运行中/多任务/完成消失/历史钻取', async ({ browser }) => {
  test.setTimeout(300_000)
  fs.mkdirSync(SHOT_DIR, { recursive: true })
  const page = await newAuthedPage(browser)
  // R6160 修复批：1920 视口保证资源窗并排形态（1440-240=1200 <
  // RESOURCES_LAYOUT_MIN 1284 → overlay 抽屉悬浮遮住输入区，发送点击被遮拦）。
  await page.setViewportSize({ width: 1920, height: 1080 })

  // spawn 工具落地要起子进程 → process_spawn CRITICAL 走审批卡（e2e 安全
  // 种子 pattern=* 全拦）。第一条消息的卡走真实 UI 批准（顺便建立会话，
  // 会话级「全部放行」按钮在有 sid 前是 disabled）；第二条起免卡。
  // 注：process_spawn 是 CRITICAL，卡上「总是允许」被后端忽略（F3 层级
  // 安全门），普通批准即可。

  // 先种干净新会话再发送（2026-11-07 全量实录）：裸 sendChat 落在 auto-select
  // sessions[0]（最近活跃）上，全量跑时可能是前面 spec 留下的项目会话
  // （目录已移除 → 发送命中「项目当前不可用」诚实报错，turn 不跑、审批卡
  // 永不来）。等 active 行 data-session-id 变化 = create()/switchTo/reset
  // 全落地再 fill（disconnect/resync 两 spec 同款纪律）。
  await openSessionSidebar(page)
  const prevActive = await page
    .locator('.session-item.active')
    .getAttribute('data-session-id')
    .catch(() => null)
  await page.locator('.fn-new-chat').click()
  // toPass 双条件环而非 expect.poll：poll 回调内 getAttribute 抛错立即传播
  // 不重试（有效观察窗缩水成单次 actionTimeout）；且裸「active id 变化」在
  // 零 active 行时会假绿（not.toBe(prevActive) 恒真）。此处断言 active 行
  // 可见 AND id 已变——点击后新会话乐观行排到对话组底部被「显示更多」藏
  // 掉的形态（cmpSessions 字典序根修前，2026-11-07 FF 全量实录）必红。
  await expect(async () => {
    const row = page.locator('.session-item.active')
    await expect(row.first()).toBeVisible({ timeout: 2_000 })
    const id = await row.first().getAttribute('data-session-id', { timeout: 1_000 })
    expect(id, `active id 未变：${prevActive}`).not.toBe(prevActive)
  }).toPass({ timeout: 15_000 })
  // BUG-20261215-005：本会话 id——注册表闸的会话域锚（sessionTasks）。
  const sessionId = await page.locator('.session-item.active').getAttribute('data-session-id')
  expect(sessionId, '新会话应有 data-session-id（注册表会话域闸前提）').toBeTruthy()

  // —— 状态 1：单胶囊运行中 ——
  // detached 流时序（首轮实证）：spawn 后主代理落罐头回复「已派后台子代理
  // 任务…」，而聊天里下一条可见回复就是子代理完成本身——所以**不能**先等
  // 最终回复再轮询（轮询开始时子代理已 done）。批准后立即轮询注册表。
  await sendChat(page, 'E2E_TOOL_SPAWN 帮我后台分析任务一')
  const approveBtn = page.locator('.approval-card button.btn-success').first()
  await expect(approveBtn).toBeVisible({ timeout: 30_000 })
  await approveBtn.click()
  await expect(approveBtn).toBeHidden({ timeout: 15_000 })
  // 注册表 running 行先于前端轮询出现（闸门：硬闸 status==='running' 生效中）。
  await expect
    .poll(async () => (await registryTasks(page)).filter((t) => t.status === 'running').length, {
      timeout: 30_000,
      intervals: [1_000],
    })
    .toBe(1)
  const capsules = page.locator('.subagent-capsule')
  await expect(capsules).toHaveCount(1, { timeout: 15_000 })
  // 胶囊四件套：spinner + 任务文本 + 用时 + 停止钮。
  const cap1 = capsules.first()
  await expect(cap1.locator('.sc-spinner')).toBeVisible()
  await expect(cap1.locator('.sc-task')).toContainText('子代理胶囊视觉验证任务一')
  expect((await cap1.locator('.sc-elapsed').textContent()) ?? '').toMatch(/\d+[ms]/)
  await expect(cap1.locator('.sc-stop')).toBeAttached()
  // 终态行不进 live 容器：容器里没有已完成文案。
  const strip1 = page.locator('.subagent-capsules')
  await expect(strip1).not.toContainText('已完成')
  await shot(page, 'state1-running-capsule.png')
  await strip1.screenshot({ path: path.join(SHOT_DIR, 'state1-capsules-strip.png') })

  // 会话已建立（首条消息已落）→ 开会话级全部放行（真实 UI 路径；第二条
  // spawn 免卡，不用再点批准）。R6160 修复批（2026-11-24 三键迁移资源窗）：
  // 放行钮随 voice-toolbar 迁入资源窗「会话工具」分节——先开资源窗再点。
  // R6160 修复批二：1920 视口首屏 resolveResourcesWide 判宽（≥
  // RESOURCES_OPEN_AT 1284）→ 资源窗**自动并排打开**，「打开资源窗」按钮
  // 被 voice-toolbar 的 v-if="!resourcesCtl" 摘除——按现场状态二选一。
  // R6160 修复批三：发 任务二 前等 turn 1 收尾（btn-stop 灯灭）——busy 中
  // 发消息被前端转 steer（! 前缀插队，CI 快照实证「[steer] E2E_TOOL_SPAWN2」
  // 到场形态），任务二永不 spawn → toBe(2) 假红。后台子代理比主 turn 长寿
  // （罐头回复即收 turn，20s 慢速臂还在跑）——等灯灭不伤「多任务并列」前提。
  await expect(page.locator('button.btn-stop')).toBeHidden({ timeout: 30_000 })
  const resourcesPanel = page.locator('.chat-resources-panel')
  if (!(await resourcesPanel.isVisible().catch(() => false))) {
    await page.locator('.page-chat button[title="打开资源窗"]').click()
  }
  await resourcesPanel.waitFor({ state: 'visible' })
  const allowBtn = page.locator('.chat-resources-panel button[title^="会话全部放行"]')
  await expect(allowBtn).toBeEnabled({ timeout: 15_000 })
  await allowBtn.click()
  await expect(allowBtn).toHaveClass(/active/, { timeout: 10_000 })

  // —— 状态 2（新任务 + 终态行隔离）：turn 1 收尾后发第二条 ——
  // R6160 重塑（park insurance 语义）：background spawn 走 continuation park
  //（网关日志实证「Continuation saved for background subagent (park
  // insurance)」）——turn 1 存活到子代理完成，busy 中发第二条会被前端转
  // steer 且轮边界 claim 也要等 park 交付，「两条胶囊并列」在同会话内结构性
  // 不可得（capsule strip 会话过滤 + status==='running' 硬闸）。重塑后的
  // 状态 2 验证：任务一终态入台账后，任务二 running → strip 只含任务二、
  // 任务一（终态行）不进 live 容器（终态隔离不变量——本 spec 核心回归的
  // 更锐形态），注册表 newest-first。
  await sendChat(page, 'E2E_TOOL_SPAWN2 帮我后台编排回归测试')
  await expect
    .poll(
      async () => {
        const tasks = await sessionTasks(page, sessionId!)
        return (
          tasks.some((t) => t.status === 'running' && t.task.includes('任务二')) &&
          tasks.some((t) => t.status === 'done' && t.task.includes('任务一'))
        )
      },
      { timeout: 30_000, intervals: [1_000] },
    )
    .toBe(true)
  await expect(capsules).toHaveCount(1, { timeout: 15_000 })
  // live 容器只有 running 的任务二；任务一终态行不进 strip（A1 数据闸）。
  await expect(capsules.filter({ hasText: '任务二' })).toHaveCount(1, { timeout: 15_000 })
  await expect(capsules.filter({ hasText: '任务一' })).toHaveCount(0, { timeout: 15_000 })
  await expect(strip1).not.toContainText('已完成')
  await shot(page, 'state2-running-capsule-terminal-isolated.png')

  // —— 状态 3：完成后消失（慢速臂 15s，任务二窗口收尾）——
  // BUG-20261215-005（R6175 CI 红定性）：终态计数闸必须收窄到本会话——
  // 注册表是 gateway 全 run 共享台账（容量 500 保留终态行），字母序先跑的
  // executors-redirect 会留同文 done 行（mock SPAWN_TASKS 文本全仓固定，
  // redirect 的「任务一」与本 spec 逐字相同，文本过滤无法去重）；无域闸的
  // done≥2 被「任务一 done + 他 spec 残留 done」提前放行（任务二 15s 慢速
  // 臂仍在跑），strip 断言 15s 预算对上「剩余慢速臂 + 5s 前端轮询栅格」的
  // 边缘竞速，CI 慢机必输（run 49357980868 实录：33 轮恒 1，失败截图时
  // 运行中已归 0 = 差 ≤5s）。
  await expect
    .poll(
      async () => {
        const tasks = await sessionTasks(page, sessionId!)
        return tasks.filter(
          (t) => t.status === 'done' && (t.task.includes('任务一') || t.task.includes('任务二')),
        ).length
      },
      { timeout: 90_000, intervals: [2_000] },
    )
    .toBeGreaterThanOrEqual(2)
  // 台账已终态 → 胶囊随轮询/推帧收走（无宽限窗）。
  await expect(page.locator('.subagent-capsules')).toHaveCount(0, { timeout: 15_000 })
  await shot(page, 'state3-completed-gone.png')

  // —— 状态 4：历史工作块 spawn 行钻取 ——
  await page.reload()
  const headers = page.locator('.wt-header')
  await expect(headers.last()).toBeVisible({ timeout: 20_000 })
  // 落地态默认折叠：点开最后一块（任务二那轮）。
  await headers.last().click()
  const spawnRow = page.locator('.wt-tool-spawn').last()
  await expect(spawnRow).toBeVisible()
  await expect(spawnRow.locator('.wt-tool-task')).toContainText('任务二')
  await shot(page, 'state4-work-block-expanded.png')
  // pushState 捕获：消费端（SubagentsView）openDetail 后立即剥掉 focus 参
  // （URL 清理），落地 URL 不含 focus——断言时机落在剥参之后就永远等不到。
  // 在点击前包一层 pushState 记录，确定性捕获路由带过的 URL（无竞态）。
  await page.evaluate(() => {
    const w = window as unknown as { __pushUrls?: string[] }
    w.__pushUrls = []
    const orig = history.pushState.bind(history)
    history.pushState = function (...args: Parameters<History['pushState']>) {
      w.__pushUrls!.push(String(args[2] ?? ''))
      return orig(...args)
    }
  })
  await spawnRow.click()
  // toHaveURL（轮询）而非 waitForURL：webkit same-document hash 导航事件
  // 间歇不可见（见 processes-visual 同款注记）。
  await expect(page).toHaveURL(/\/executors/, { timeout: 15_000 })
  // 深链 focus=<id> → 台账详情模态自动打开、聚焦被点任务（模态打开本身
  // 就是 focus 送达并消费的证据——openDetail 只由 route.query.focus 触发）。
  await expect(page.locator('.modal-wide')).toBeVisible({ timeout: 15_000 })
  await expect(page.locator('.modal-wide')).toContainText('任务二')
  await shot(page, 'state4-subagents-focus-detail.png')
  // 路由层证据：pushState 确实带过 /executors?tab=subagents&focus=<id> 深链。
  const pushUrls = await page.evaluate(
    () => (window as unknown as { __pushUrls?: string[] }).__pushUrls ?? [],
  )
  expect(pushUrls.some((u) => /\/executors\?tab=subagents&focus=/.test(u))).toBeTruthy()
})

test('胶囊停止钮真实取消链路 + 深色主题胶囊形态', async ({ browser }) => {
  test.setTimeout(180_000)
  fs.mkdirSync(SHOT_DIR, { recursive: true })
  const page = await newAuthedPage(browser)
  // R6160 修复批：1920 视口保证资源窗并排形态（同上，overlay 遮输入区）。
  await page.setViewportSize({ width: 1920, height: 1080 })
  // stop() 的 window.confirm 原生守卫——Playwright 默认 dismiss（=取消），
  // 必须显式接受，否则 subagents.cancel 永远发不出（真实链路的关键一环）。
  page.on('dialog', (d) => d.accept())

  // 本 spec 与主四态 test 共用 gateway 的默认会话：若主 test 已开会话级全部
  // 放行（sidecar 持久 + 本页水合），spawn 会被自动批准不发审批卡。真实 UI
  // 点掉它再走卡批准（顺带覆盖全部放行的关闭路径）。R6160 修复批：放行钮
  // 在资源窗「会话工具」分节（2026-11-24 三键迁移）——先开资源窗再点
  // （1920 首屏自动并排打开，见主 test 同款注记：按现场状态二选一）。
  // R6160 修复批三：发消息前等前一个 turn 收尾（与本文件主 test 同根——
  // 主 test 的 steer 连锁会把 busy 状态带进本 test，消息转 steer 后审批卡
  // 永不来）。
  const resourcesPanel = page.locator('.chat-resources-panel')
  if (!(await resourcesPanel.isVisible().catch(() => false))) {
    await page.locator('.page-chat button[title="打开资源窗"]').click()
  }
  await resourcesPanel.waitFor({ state: 'visible' })
  await expect(page.locator('button.btn-stop')).toBeHidden({ timeout: 60_000 })
  const allowBtn = page.locator('.chat-resources-panel button[title^="会话全部放行"]')
  await expect(allowBtn).toBeEnabled({ timeout: 15_000 })
  if (await allowBtn.evaluate((el) => el.classList.contains('active'))) {
    await allowBtn.click()
    await expect(allowBtn).not.toHaveClass(/active/, { timeout: 10_000 })
  }

  await sendChat(page, 'E2E_TOOL_SPAWN 帮我后台分析任务一')
  const approveBtn = page.locator('.approval-card button.btn-success').first()
  await expect(approveBtn).toBeVisible({ timeout: 30_000 })
  await approveBtn.click()
  await expect
    .poll(async () => (await registryTasks(page)).filter((t) => t.status === 'running').length, {
      timeout: 30_000,
      intervals: [1_000],
    })
    .toBe(1)
  const capsule = page.locator('.subagent-capsule')
  await expect(capsule).toHaveCount(1, { timeout: 15_000 })

  // 深色主题下的胶囊形态（data-theme 属性 + CSS 变量即时生效，无需 reload）。
  await page.evaluate(() => {
    localStorage.setItem('nemesisbot_theme', 'dark')
    document.documentElement.setAttribute('data-theme', 'dark')
  })
  await expect(capsule.locator('.sc-spinner')).toBeVisible()
  await shot(page, 'state5-dark-running-capsule.png')

  // 真实点击停止钮（hover 显现；click 自带 hover）→ confirm 接受 →
  // subagents.cancel → 注册表 cancelled → 终态行不进 live 容器（胶囊消失）。
  await capsule.locator('.sc-stop').click()
  await expect
    .poll(async () => (await registryTasks(page)).filter((t) => t.status === 'cancelled').length, {
      timeout: 30_000,
      intervals: [1_000],
    })
    .toBeGreaterThanOrEqual(1)
  await expect(page.locator('.subagent-capsules')).toHaveCount(0, { timeout: 15_000 })
  await shot(page, 'state5-cancelled-gone.png')
})
