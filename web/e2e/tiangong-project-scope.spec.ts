/**
 * 天工项目作用域真实网关链路 e2e（2026-12-08 三轮 dirty guard 批）。
 *
 * 与 tiangong-scope-visual.spec.ts（纯视觉、不注册项目）互补：本 spec 注册
 * 真实项目走完整后端链路，实证四点——
 *   1. projects.create 返回 OK 即镜像记录在场（spawn_project 在 loop 构建
 *      前同步 sync_project_agents）→ knowledge.get {project_id} 立即可用，
 *      config_path 落 agents 镜像 home 域；
 *   2. 项目作用域 knowledge.set 效果面：config_path 真实落盘、内容含启用
 *      态 + 配对，且主工作区 config 零写入（作用域隔离）；
 *   3. tiangong.list 跨作用域合并投影：项目配对带 scope==project_id，
 *      TAB1 卡片作用域徽标显示项目名、生成按钮可用；
 *   4. dirty guard（切作用域未保存修改守卫）真浏览器交互：confirm 文案
 *      捕获 → dismiss 拨回 + 编辑保留 → accept 正常切换。逻辑面（净态不
 *      打关 / 基线重锚 / 保存在途）由 TiangongView vitest 30 用例钉住，
 *      这里只验真实浏览器里 dialog 事件链与 DOM 拨回确实发生。
 *
 * 收尾清理：projects.remove + 自建目录删除；e2e home 每轮全局重置兜底。
 */
import { test, expect } from './fixtures'
import path from 'node:path'
import fs from 'node:fs'
import { newAuthedPage, gotoRoute, wsapi } from './helpers'
import { E2E, WORKSPACE_DIR } from './env'

const SHOT_DIR = path.join('test-results', 'tiangong-project-scope', 'shots')
// 项目目录：e2e home 直下（workspace 外——注册校验拒与工作区重叠，与
// project-history.spec 同款落点）；配对根在 target/ 下、两目录互不嵌套。
const PROJ_DIR = path.join(E2E.home, 'e2e-tiangong-scope-project')
const PAIR_ROOT = path.join(E2E.repoRoot, 'target', 'e2e-tiangong-projscope')
const CODE_B = path.join(PAIR_ROOT, 'code-b')
const INFO_B = path.join(PAIR_ROOT, 'info-b')
const CODE_MAIN = path.join(PAIR_ROOT, 'code-main')
const KB_MAIN = path.join(WORKSPACE_DIR, 'config', 'config.knowledge.json')

test('tiangong 项目作用域真实链路：镜像即时可用 / 项目域落盘 / 跨作用域投影 / dirty guard', async ({ browser }) => {
  const page = await newAuthedPage(browser)
  await page.setViewportSize({ width: 1440, height: 1600 })
  const consoleErrs: string[] = []
  page.on('console', (m) => {
    if (m.type() === 'error') consoleErrs.push(m.text().slice(0, 300))
  })
  page.on('pageerror', (e) => consoleErrs.push('PAGE-ERR: ' + String(e).slice(0, 400)))

  // dirty guard 真浏览器 dialog 捕获（注册于任何触发动作之前；acceptNext
  // 控制下一枚 confirm 是接受还是拒绝）。Playwright 默认自动 dismiss，
  // 注册 listener 后处置权归本 handler。
  const dialogs: string[] = []
  let acceptNext = false
  page.on('dialog', (d) => {
    dialogs.push(d.message())
    if (acceptNext) void d.accept()
    else void d.dismiss()
  })

  // —— 前置：目录 + 项目注册 ——
  fs.mkdirSync(CODE_B, { recursive: true })
  fs.mkdirSync(INFO_B, { recursive: true })
  fs.mkdirSync(PROJ_DIR, { recursive: true })
  const pc = await wsapi(page, 'projects', 'create', { name: 'tiangong-scope-e2e', path: PROJ_DIR })
  expect(pc.ok, `projects.create 失败: ${pc.error}`).toBe(true)
  const projectId = (pc.data as { project: { id: string } }).project.id

  try {
    // —— 实证 1：create 返回 OK 即镜像记录在场 → knowledge.get 立即可用 ——
    const g = await wsapi(page, 'knowledge', 'get', { project_id: projectId })
    expect(g.ok, `knowledge.get(project) 失败: ${g.error}`).toBe(true)
    const gData = g.data as { config_path: string; config: { enabled: boolean; pairs: unknown[] } }
    expect(gData.config_path).toContain('agents')
    expect(gData.config_path.replace(/\\/g, '/').endsWith('config.knowledge.json')).toBe(true)
    const configPathProj = gData.config_path
    expect(gData.config.enabled).toBe(false)

    // —— TAB3：下拉含项目作用域（store 拉到 projects.list 后才出现）——
    await gotoRoute(page, '/#/tiangong')
    await page.locator('[data-testid="tiangong-tab-kb"]').click()
    await page.locator('[data-testid="kbtab-card"]').waitFor({ state: 'visible' })
    const sel = page.locator('[data-testid="kb-scope-select"]')
    await expect
      .poll(
        () => sel.locator('option').evaluateAll((os) => os.map((o) => (o as HTMLOptionElement).value)),
        { timeout: 15_000 },
      )
      .toContain(projectId)

    // —— 净态往返：无编辑切走 / 切回不打关 ——
    await sel.selectOption(projectId)
    await expect(sel).toHaveValue(projectId)
    await expect(page.locator('[data-testid="kbtab-path"]')).toContainText('agents')
    await sel.selectOption('main')
    await expect(sel).toHaveValue('main')
    expect(dialogs.length, `净态往返不应打关，实际 dialogs=${JSON.stringify(dialogs)}`).toBe(0)

    // —— dirty guard 拒绝臂：main 加行不保存 → 切项目 → confirm 打关 →
    //    拨回 main + 编辑保留 ——
    await page.locator('[data-testid="kbtab-add"]').click()
    const rowInput = page.locator('[data-testid="kbtab-pair"] input').first()
    await rowInput.fill(CODE_MAIN)
    await sel.selectOption(projectId)
    await expect.poll(() => dialogs.length).toBe(1)
    expect(dialogs[0]).toContain('未保存')
    await expect(sel).toHaveValue('main')
    await expect(rowInput).toHaveValue(CODE_MAIN)
    await page.screenshot({ path: path.join(SHOT_DIR, '1-dirty-guard-reject.png'), fullPage: true })

    // —— dirty guard 接受臂：接受后正常切换（main 未保存行被丢弃）——
    acceptNext = true
    await sel.selectOption(projectId)
    await expect.poll(() => dialogs.length).toBe(2)
    await expect(sel).toHaveValue(projectId)
    // 项目作用域 fresh 空配置：main 的未保存行不再出现。
    await expect(page.locator('[data-testid="kbtab-pair"]')).toHaveCount(0)
    acceptNext = false
    await page.screenshot({ path: path.join(SHOT_DIR, '2-project-scope-loaded.png'), fullPage: true })

    // —— 实证 2：项目作用域保存 → agents 镜像 home 域落盘 ——
    await page.locator('[data-testid="kbtab-enabled"]').check()
    await page.locator('[data-testid="kbtab-add"]').click()
    await page.locator('[data-testid="kbtab-pair"] input').nth(0).fill(CODE_B)
    await page.locator('[data-testid="kbtab-pair"] input').nth(1).fill(INFO_B)
    await page.locator('[data-testid="kbtab-save"]').click()
    await expect
      .poll(() => fs.existsSync(configPathProj), { timeout: 15_000 })
      .toBe(true)
    const saved = JSON.parse(fs.readFileSync(configPathProj, 'utf-8')) as {
      enabled: boolean
      pairs: { code_root: string; info_root: string }[]
    }
    expect(saved.enabled).toBe(true)
    expect(saved.pairs).toHaveLength(1)
    expect(saved.pairs[0].code_root.toLowerCase()).toBe(CODE_B.toLowerCase())
    expect(saved.pairs[0].info_root.toLowerCase()).toBe(INFO_B.toLowerCase())
    await expect(page.locator('[data-testid="kbtab-error"]')).toHaveCount(0)
    // 主工作区 config 零写入（作用域隔离的效果面断言）。
    expect(fs.existsSync(KB_MAIN), '主工作区不应被项目作用域保存写穿').toBe(false)

    // —— 实证 3：tiangong.list 跨作用域投影 + TAB1 徽标 / 生成可用 ——
    const tl = await wsapi(page, 'tiangong', 'list', {})
    expect(tl.ok, `tiangong.list 失败: ${tl.error}`).toBe(true)
    const rows = (tl.data as { pairs: { scope: string; code_root: string }[] }).pairs
    const projRow = rows.find(
      (r) => r.scope === projectId && r.code_root.toLowerCase() === CODE_B.toLowerCase(),
    )
    expect(
      projRow,
      `tiangong.list 缺项目作用域行: ${JSON.stringify(rows.map((r) => [r.scope, r.code_root]))}`,
    ).toBeTruthy()

    await gotoRoute(page, '/#/tiangong')
    await page.locator('[data-testid="pair-card-0"]').waitFor({ state: 'visible' })
    await expect(page.locator('[data-testid="pair-scope-0"]')).toContainText('tiangong-scope-e2e')
    await expect(page.locator('[data-testid="pair-generate-0"]')).toBeEnabled()
    await page.screenshot({ path: path.join(SHOT_DIR, '3-tab1-project-pair.png'), fullPage: true })
  } finally {
    acceptNext = false
    await wsapi(page, 'projects', 'remove', { project_id: projectId }).catch(() => undefined)
    for (const p of [PAIR_ROOT, PROJ_DIR]) {
      try {
        fs.rmSync(p, { recursive: true, force: true })
      } catch {
        /* ignore */
      }
    }
  }
  expect(consoleErrs).toEqual([])
})
