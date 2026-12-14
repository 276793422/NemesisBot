/**
 * 天工知识库作用域面视觉自测（2026-12-07 知识库创建流程检查批，UI 视觉自测纪律）。
 *
 * 截图四景（test-results/tiangong-scope-visual/shots/）：
 *   1. TAB1 配对卡作用域徽标（主工作区 chip）+ 作用域叙事头文案
 *   2. TAB3 配对作用域下拉（kb-scope-select）+「以知识库为主」新文案 +
 *      开关「主工作区作用域总开关」标签
 *   3. 作用域总开关关闭 → 生成/增量禁用 + 徽标 title 未启用提示
 *   4. 会话资源面板知识库设置弹窗 hint（三轮 2026-12-08 补：文案③弹窗面
 *      此前零 e2e 覆盖）——edit_file 精确表述的文案锁
 *
 * 文案锁（三轮精确化，TAB3 + 弹窗同款）：「首次写入（write_file）会在镜像侧
 * 创建，编辑已有本地副本（edit_file）需先用 write_file 写入镜像侧」——
 * 本地副本在场 + 镜像缺席时 edit_file 是报错指路而非自动落镜像，初版
 * 「首次写自动落镜像」对 edit_file 不成立。
 *
 * 数据种子：直写盘上真相源（config/config.knowledge.json 单 pair）——
 * 引擎 list 每请求重读盘（磁盘=真相），无需真跑生成；spec 结束恢复现场。
 * 项目作用域不下种（项目注册表 + agent 镜像 home 种盘过重）：e2e home
 * 无注册项目，下拉恒只有主工作区一项——作用域切换逻辑由 TiangongView
 * vitest 单测钉住，这里只做视觉确认。
 */
import { test, expect } from './fixtures'
import path from 'node:path'
import fs from 'node:fs'
import { newAuthedPage, gotoRoute, openSessionSidebar, wsapi, wsChatSend } from './helpers'
import { E2E, WORKSPACE_DIR } from './env'

const SHOT_DIR = path.join('test-results', 'tiangong-scope-visual', 'shots')
const KB_CONFIG = path.join(WORKSPACE_DIR, 'config', 'config.knowledge.json')
// 种盘根必须在 workspace 外（code_root 与 bot 工作区重叠会被 resolve 拒）。
const VISUAL_ROOT = path.join(E2E.repoRoot, 'target', 'e2e-tiangong-scope-visual')
const CODE_A = path.join(VISUAL_ROOT, 'code-a')
const INFO_A = path.join(VISUAL_ROOT, 'info-a')

function seedKb(enabled: boolean): void {
  fs.mkdirSync(path.dirname(KB_CONFIG), { recursive: true })
  fs.writeFileSync(
    KB_CONFIG,
    JSON.stringify(
      {
        enabled,
        pairs: [{ code_root: CODE_A, info_root: INFO_A, tiangong_load: 'pointer' }],
        tiangong: { max_files_per_run: 2000, concurrency: 4, file_retry: 2, single_file_read_cap_bytes: 524288 },
      },
      null,
      2,
    ),
  )
}

function cleanupSeed(): void {
  try {
    fs.rmSync(KB_CONFIG, { force: true })
  } catch {
    /* ignore */
  }
  try {
    fs.rmSync(VISUAL_ROOT, { recursive: true, force: true })
  } catch {
    /* ignore */
  }
}

test('tiangong 作用域视觉自测：TAB1 徽标 / TAB3 下拉与文案 / 总开关关闭禁用态', async ({ browser }) => {
  const page = await newAuthedPage(browser)
  await page.setViewportSize({ width: 1440, height: 1600 })
  const consoleErrs: string[] = []
  page.on('console', (m) => {
    if (m.type() === 'error') consoleErrs.push(m.text().slice(0, 300))
  })
  page.on('pageerror', (e) => consoleErrs.push('PAGE-ERR: ' + String(e).slice(0, 400)))

  // —— 景 1：TAB1 作用域徽标（main 启用态）——
  cleanupSeed()
  seedKb(true)
  fs.mkdirSync(CODE_A, { recursive: true })
  fs.mkdirSync(INFO_A, { recursive: true })
  await gotoRoute(page, '/#/tiangong')
  await page.locator('[data-testid="pair-card-0"]').waitFor({ state: 'visible' })
  // 作用域徽标：主工作区 + 正常态 title。
  await expect(page.locator('[data-testid="pair-scope-0"]')).toContainText('主工作区')
  await expect(page.locator('[data-testid="pair-scope-0"]')).toHaveAttribute('title', /配对存放在/)
  // 生成可用（作用域启用 + 有锚）。
  await expect(page.locator('[data-testid="pair-generate-0"]')).toBeEnabled()
  // 头文案带作用域叙事。
  await expect(page.locator('[data-testid="tiangong-tab-kb"]')).toBeVisible()
  await page.screenshot({ path: path.join(SHOT_DIR, '1-scope-tab1.png'), fullPage: true })

  // —— 景 2：TAB3 作用域下拉 + 新文案 ——
  await page.locator('[data-testid="tiangong-tab-kb"]').click()
  await page.locator('[data-testid="kbtab-card"]').waitFor({ state: 'visible' })
  // 下拉在场、默认 main、选项含主工作区。R6160 CI 实录：跑在全量套件里
  // 时 tiangong-project-scope 会先留下项目作用域（下拉 option = 主工作区 +
  // 项目项 ≥2 个），裸 option locator 触发 strict violation——按 value 锚定
  // main 项。
  await expect(page.locator('[data-testid="kb-scope-select"]')).toBeVisible()
  await expect(page.locator('[data-testid="kb-scope-select"] option[value="main"]')).toContainText('主工作区')
  // 开关标签带作用域限定。
  await expect(page.locator('[data-testid="tiangong-tab-kb"]')).toBeVisible()
  const switchLabel = page.locator('label', { has: page.locator('[data-testid="kbtab-enabled"]') })
  await expect(switchLabel).toContainText('主工作区作用域总开关')
  // 「以知识库为主」hint 文案锁（三轮精确化：edit_file 表述如实）。
  const tab3Hint = page.locator('[data-testid="kbtab-card"] p.hint', { hasText: '以知识库为主' })
  await expect(tab3Hint).toContainText('首次写入（write_file）会在镜像侧创建')
  await expect(tab3Hint).toContainText('编辑已有本地副本（edit_file）需先用 write_file 写入镜像侧')
  await page.screenshot({ path: path.join(SHOT_DIR, '2-scope-tab3.png'), fullPage: true })

  // —— 景 3：总开关关闭 → 生成/增量禁用（发现⑤门控视觉态）——
  seedKb(false)
  await gotoRoute(page, '/#/tiangong')
  await page.locator('[data-testid="pair-card-0"]').waitFor({ state: 'visible' })
  await expect(page.locator('[data-testid="pair-generate-0"]')).toBeDisabled()
  await expect(page.locator('[data-testid="pair-incremental-0"]')).toBeDisabled()
  await expect(page.locator('[data-testid="pair-scope-0"]')).toHaveAttribute('title', /知识库功能未启用/)
  await page.screenshot({ path: path.join(SHOT_DIR, '3-scope-disabled.png'), fullPage: true })

  cleanupSeed()
  expect(consoleErrs).toEqual([])
})

test('tiangong 作用域视觉自测：会话面板知识库设置弹窗 hint 文案（三轮精确化文案锁）', async ({
  browser,
}) => {
  const page = await newAuthedPage(browser)
  await page.setViewportSize({ width: 1920, height: 1080 })
  const consoleErrs: string[] = []
  page.on('console', (m) => {
    if (m.type() === 'error') consoleErrs.push(m.text().slice(0, 300))
  })
  page.on('pageerror', (e) => consoleErrs.push('PAGE-ERR: ' + String(e).slice(0, 400)))

  cleanupSeed()
  seedKb(true)
  fs.mkdirSync(CODE_A, { recursive: true })
  fs.mkdirSync(INFO_A, { recursive: true })
  // 资源窗的知识库卡与会话绑定（fetchKnowledge 无 sessionId 直接返回，
  // 卡流在 session.resources 未到前停在「加载中…」）——先种一个落账会话：
  // sessions.create + 一条 mock 往返消息（零消息会话不进侧栏，产品行为）。
  const sc = await wsapi(page, 'sessions', 'create', { title: 'e2e-tiangong-modal-hint' })
  expect(sc.ok, `sessions.create 失败: ${sc.error}`).toBe(true)
  const sid = (sc.data as { session_id: string }).session_id
  try {
    const seeded = await wsChatSend(page, sid, 'tiangong-modal-hint 种子消息')
    expect(seeded).toContain('E2E_MOCK_TEXT_REPLY')

    // reload 拿全新 sessions.list → 侧栏点中该会话 → 宽屏下资源窗默认展开。
    await page.reload()
    await expect(page.locator('.chat-input-area textarea')).toBeVisible({ timeout: 20_000 })
    await openSessionSidebar(page)
    const row = page.locator(`.session-item[data-session-id="${sid}"]`)
    await expect(row).toBeVisible({ timeout: 20_000 })
    await row.click()
    await expect(page.locator('.chat-input-area textarea')).toBeVisible({ timeout: 20_000 })

    // 知识库伪卡「⚙ 设置」开设置窗（knowledge.get 往返完成 = 按钮可见）。
    const settingsBtn = page.locator('.srp-knowledge-settings')
    await settingsBtn.waitFor({ state: 'visible', timeout: 15_000 })
    await settingsBtn.click()
    const modal = page.locator('.modal-backdrop .modal')
    await modal.waitFor({ state: 'visible' })
    // hint 文案锁：与 TAB3 同款精确表述（edit_file 报错指路而非自动落镜像）。
    const hint = modal.locator('p.hint', { hasText: '以知识库为主' })
    await expect(hint).toContainText('首次写入（write_file）会在镜像侧创建')
    await expect(hint).toContainText('编辑已有本地副本（edit_file）需先用 write_file 写入镜像侧')
    await expect(hint).toContainText('当前会话所属作用域')
    // .modal 入场是 scaleIn 弹性动画——animations:'disabled' 快进到终态再拍，
    // 免得截在动画中途（实测底部按钮区呈半透明）。先整页看布局，再元素级看文案细节。
    await page.screenshot({ path: path.join(SHOT_DIR, '4-scope-modal-hint.png'), animations: 'disabled' })
    await modal.screenshot({ path: path.join(SHOT_DIR, '4-scope-modal-hint-modal.png'), animations: 'disabled' })
  } finally {
    // workers=1 共享 gateway：hard 删会话，防后续 spec 侧栏串页。
    await wsapi(page, 'sessions', 'delete', { session_id: sid, hard: true }).catch(() => undefined)
    cleanupSeed()
  }
  expect(consoleErrs).toEqual([])
})
