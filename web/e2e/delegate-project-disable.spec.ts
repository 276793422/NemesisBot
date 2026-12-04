/**
 * e2e/delegate-project-disable.spec.ts — BUG-20261204-012 真窗目检：
 * 项目会话委派按钮诚实禁用。
 *
 * 背景：项目 loop 无 spawn 槽（v1 边界，sub-agent 仅主 gateway loop 开放）。
 * 此前项目会话委派按钮可点 → DelegateDialog 读 roles.list 展示主 loop 角色
 * 面（跨 loop 错位）→ 提交 chat.spawn 落项目 loop 必失败（诚实 Err），
 * 用户白填任务。修复：SessionResourcesPanel 委派按钮对项目会话 disabled +
 * title 诚实提示；主对话组会话照常可点。
 *
 * 截图人工看图（test-results/delegate-project-disable/shots/）。
 */
import fs from 'node:fs'
import path from 'node:path'
import { expect, test } from './fixtures'
import { E2E } from './env'
import { newAuthedPage, openSessionSidebar, wsapi, wsChatSend } from './helpers'

const PROJ_NAME = '委派-e2e'
const PROJ_DIR = path.join(E2E.home, 'e2e-delegate-project')
const SHOT_DIR = path.join('test-results', 'delegate-project-disable', 'shots')

function shotPath(name: string): string {
  return path.join(SHOT_DIR, name)
}

async function openResourcesPanel(page: import('@playwright/test').Page): Promise<void> {
  // 面板已开时收起态 rail 不渲染（ChatView 单测同款形态）——先探面板再用 rail
  const open = await page.locator('.chat-resources-panel').isVisible().catch(() => false)
  if (open) return
  await page.locator('.chat-resources-rail').click()
  await page.locator('.chat-resources-panel').waitFor({ state: 'visible' })
}

function delegateButton(page: import('@playwright/test').Page) {
  return page.locator('button.srp-tool-btn', { hasText: '委派' })
}

test('项目会话委派按钮 disabled + 主对话组会话 enabled', async ({ browser }) => {
  test.setTimeout(180_000)
  fs.mkdirSync(PROJ_DIR, { recursive: true })
  const page = await newAuthedPage(browser)
  await page.setViewportSize({ width: 1920, height: 1080 })
  await expect(page.locator('.chat-input-area textarea')).toBeVisible({ timeout: 20_000 })

  // ---- 种子：项目 + 项目会话 + 主对话组会话 ----
  const pc = await wsapi(page, 'projects', 'create', { name: PROJ_NAME, path: PROJ_DIR })
  expect(pc.ok, `projects.create 失败: ${pc.error}`).toBe(true)
  const projectId = (pc.data as { project: { id: string } }).project.id

  const sc = await wsapi(page, 'sessions', 'create', { title: 'e2e-delegate-proj-session', project_id: projectId })
  expect(sc.ok, `项目会话创建失败: ${sc.error}`).toBe(true)
  const projSid = (sc.data as { session_id: string }).session_id

  const sm = await wsapi(page, 'sessions', 'create', { title: 'e2e-delegate-main-session' })
  expect(sm.ok, `主对话组会话创建失败: ${sm.error}`).toBe(true)
  const mainSid = (sm.data as { session_id: string }).session_id

  // sessions.list 只列落账会话（零消息会话不进侧栏，产品行为）：
  // 各发一条消息让会话显形（mock LLM 毫秒级往返）。
  const r1 = await wsChatSend(page, projSid, '委派-e2e 项目会话种子消息')
  expect(r1).toContain('E2E_MOCK_TEXT_REPLY')
  const r2 = await wsChatSend(page, mainSid, '委派-e2e 主对话会话种子消息')
  expect(r2).toContain('E2E_MOCK_TEXT_REPLY')

  // 刷新侧栏数据（reload 拿全新 sessions.list——项目行带 projectId）
  await page.reload()
  await expect(page.locator('.chat-input-area textarea')).toBeVisible({ timeout: 20_000 })
  await openSessionSidebar(page)
  await expect(page.locator('.group-header').first()).toBeVisible({ timeout: 20_000 })

  // ---- 臂 1：项目会话 → 委派按钮 disabled + title 诚实提示 ----
  const projGroup = page.locator('.group-header', { hasText: PROJ_NAME }).first()
  await expect(projGroup).toBeVisible({ timeout: 20_000 })
  const projSessionRow = projGroup
    .locator('xpath=following-sibling::div[contains(@class,"group-body")][1]')
    .locator('.session-item')
    .first()
  await expect(projSessionRow).toBeVisible({ timeout: 20_000 })
  await projSessionRow.click()
  await expect(page.locator('.chat-input-area textarea')).toBeVisible({ timeout: 20_000 })

  await openResourcesPanel(page)
  const projBtn = delegateButton(page)
  await expect(projBtn).toBeVisible()
  // 面板数据落地再断言/截图（identity title 出现 = session.resources 往返完成，
  // 避免拍在会话切换的 fetch 瞬态窗口）
  await expect(page.locator('.chat-resources-panel').getByText('e2e-delegate-proj-session', { exact: true })).toBeVisible({ timeout: 15_000 })
  await expect(projBtn).toBeDisabled()
  await expect(projBtn).toHaveAttribute('title', /项目会话不支持委派/)
  await page.screenshot({ path: shotPath('1-project-session-disabled.png') })

  // ---- 臂 2：主对话组会话 → 委派按钮 enabled（现状不变）----
  const mainRow = page.locator(`.session-item[data-session-id="${mainSid}"]`)
  await expect(mainRow).toBeVisible({ timeout: 20_000 })
  await mainRow.click()
  await expect(page.locator('.chat-input-area textarea')).toBeVisible({ timeout: 20_000 })
  // 面板随会话切换保持展开（若被收起则重开）
  const panelVisible = await page.locator('.chat-resources-panel').isVisible().catch(() => false)
  if (!panelVisible) await openResourcesPanel(page)
  const mainBtn = delegateButton(page)
  await expect(mainBtn).toBeVisible()
  await expect(page.locator('.chat-resources-panel').getByText('e2e-delegate-main-session', { exact: true })).toBeVisible({ timeout: 15_000 })
  await expect(mainBtn).toBeEnabled()
  await expect(mainBtn).toHaveAttribute('title', /委派任务给子代理/)
  await page.screenshot({ path: shotPath('2-main-session-enabled.png') })

  // ---- 清理（workers=1 共享 gateway：hard 删会话 + remove 项目，防串页）----
  await wsapi(page, 'sessions', 'delete', { session_id: projSid, hard: true })
  await wsapi(page, 'sessions', 'delete', { session_id: mainSid, hard: true })
  const pr = await wsapi(page, 'projects', 'remove', { project_id: projectId })
  expect(pr.ok, `projects.remove 失败: ${pr.error}`).toBe(true)
  fs.rmSync(PROJ_DIR, { recursive: true, force: true })
})
