/**
 * e2e/extra-dirs-visibility-visual.spec.ts — 项目附加目录（extra_dirs）
 * LLM 可见性 + 重启生效提示 UX 端到端与视觉自测（2026-12-08）。
 *
 * 覆盖三段真实链路：
 *   1. UI + 视觉截图（add-dir 弹窗初始态 → 添加后待重启强调态 + warn toast
 *      → SessionResourcesPanel 附加行与 tooltip），截图落
 *      `test-results/extra-dirs-visibility-visual/shots/`；
 *   2. 重启前负对照：在跑项目 loop 尚未加载新附加目录 → mock 请求
 *      `extra_dirs=false`（印证不热生效真实存在）；
 *   3. 重启后真注入验证：`restartGateway()` 后向同一项目会话发消息 →
 *      mock 请求 `extra_dirs=true` 且 `last-request.json` 中：
 *        - `messages[0]`（人格 system prompt）不含 `extra_dirs`（保护
 *          prompt cache）；稳定前缀拆分（f67169301）后 env 是独立
 *          system 消息（`# Environment` 帧），extra_dirs 挂在那里；
 *        - `# Environment` 帧准确列出 `extra_dirs` 与真实绝对路径。
 */
import fs from 'node:fs'
import path from 'node:path'
import { expect, test } from './fixtures'
import { E2E, EVIDENCE_LAST_REQUEST } from './env'
import {
  evidenceCount,
  evidenceSince,
  newAuthedPage,
  openSessionSidebar,
  restartGateway,
  wsapi,
  wsChatSend,
} from './helpers'

const SHOT_DIR = path.join('test-results', 'extra-dirs-visibility-visual', 'shots')
const PROJ_NAME = '附加目录验证项目'
const PROJ_DIR = path.join(E2E.home, 'e2e-extra-vis-proj')
const EXTRA_DIR = path.join(E2E.home, 'e2e-extra-vis-assets')

test('项目附加目录：醒目重启横幅视觉自测 + 重启后 LLM 请求体真实携带 extra_dirs 且不破坏 system prompt', async ({
  browser,
}) => {
  test.setTimeout(180_000)

  fs.mkdirSync(PROJ_DIR, { recursive: true })
  fs.mkdirSync(EXTRA_DIR, { recursive: true })
  fs.writeFileSync(path.join(EXTRA_DIR, 'guide.txt'), 'extra asset sample', 'utf-8')
  fs.mkdirSync(SHOT_DIR, { recursive: true })

  let projectId: string | null = null
  const page = await newAuthedPage(browser, { viewport: { width: 1920, height: 1080 } })

  try {
    await expect(page.locator('.chat-input-area textarea')).toBeVisible({ timeout: 20_000 })

    // 1. 建项目 + 建项目会话 + 先发一轮负对照消息（同时把会话落盘，供侧栏显示）
    const pc = await wsapi(page, 'projects', 'create', { name: PROJ_NAME, path: PROJ_DIR })
    expect(pc.ok, `projects.create 失败: ${pc.error}`).toBe(true)
    projectId = (pc.data as { project: { id: string } }).project.id

    const sc = await wsapi(page, 'sessions', 'create', { title: '附加目录会话', project_id: projectId })
    expect(sc.ok, `sessions.create 失败: ${sc.error}`).toBe(true)
    const sid = (sc.data as { session_id: string }).session_id

    const beforePre = evidenceCount()
    const preReply = await wsChatSend(page, sid, '添加附加目录前的探测消息')
    expect(preReply).toContain('E2E_MOCK_TEXT_REPLY')
    const preLines = evidenceSince(beforePre)
    expect(preLines.length).toBeGreaterThan(0)
    expect(preLines.some((l) => l.includes('extra_dirs=false'))).toBe(true)

    // reload 让前端侧栏同步到刚创建的项目与已落盘会话
    await page.reload()
    await expect(page.locator('.chat-input-area textarea')).toBeVisible({ timeout: 20_000 })
    await openSessionSidebar(page)

    const projGroup = page.locator('.group-header', { hasText: PROJ_NAME }).first()
    await expect(projGroup).toBeVisible({ timeout: 20_000 })
    const sessionRow = projGroup
      .locator('xpath=following-sibling::div[contains(@class,"group-body")][1]')
      .locator('.session-item')
      .first()
    await expect(sessionRow).toBeVisible({ timeout: 20_000 })
    await sessionRow.click()

    // 收起左侧会话栏，让右侧资源盘点面板完整舒展，便于视觉截图核查
    await page.locator('.toolbar-toggle[title="隐藏会话列表"]').first().click()

    // 2. 确认右侧资源盘点面板可见，点击「＋项目」打开 add-dir 模式弹窗
    const panel = page.locator('.chat-resources-panel')
    await expect(panel).toBeVisible({ timeout: 15_000 })
    await expect(panel.locator('.srp-add-project')).toBeVisible({ timeout: 10_000 })
    await panel.locator('.srp-add-project').click()

    const modal = page.locator('.modal')
    await expect(modal).toBeVisible({ timeout: 10_000 })
    await expect(modal.locator('.modal-header h3')).toContainText('添加目录')
    const banner = modal.locator('[data-test="restart-notice"]')
    await expect(banner).toBeVisible()
    await expect(banner).not.toHaveClass(/is-pending/)
    await expect(banner).toContainText('重启网关')
    await expect(banner).toContainText('模型可见目录清单')

    // 视觉截图 1：初始态 add-dir 弹窗（常驻温和琥珀色横幅）
    await page.screenshot({ path: path.join(SHOT_DIR, '1-add-dir-initial.png') })

    // 3. 在弹窗内填入附加目录绝对路径并提交
    await modal.locator('.form-input').fill(EXTRA_DIR)
    await modal.locator('.btn.primary').click()

    await expect(banner).toHaveClass(/is-pending/, { timeout: 15_000 })
    await expect(banner).toContainText('已写入项目配置')
    await expect(modal.locator('.extra-row')).toHaveCount(1, { timeout: 15_000 })
    await expect(modal.locator('.extra-row').first()).toContainText(EXTRA_DIR)

    // 视觉截图 2：提交后待重启强调态（.is-pending 横幅 + 已添加行 + warn toast）
    await page.screenshot({ path: path.join(SHOT_DIR, '2-add-dir-pending.png') })

    // 关闭弹窗，核对资源面板附加行与 tooltip
    await modal.locator('.close-btn').click()
    await expect(modal).toBeHidden()
    const srpExtra = panel.locator('[data-test="srp-extra-dir"]').first()
    await expect(srpExtra).toBeVisible({ timeout: 10_000 })
    // 长路径行文本在窄卡里按尾部省略展示，完整绝对路径在 title 属性
    await expect(srpExtra).toContainText(path.basename(EXTRA_DIR))
    expect(await srpExtra.getAttribute('title')).toContain(EXTRA_DIR)
    expect(await srpExtra.getAttribute('title')).toContain('重启网关后围栏与模型目录清单生效')

    // 视觉截图 3：关闭弹窗后的资源盘点面板（显示附加目录行）
    await page.screenshot({ path: path.join(SHOT_DIR, '3-resources-panel-extra-dir.png') })

    // 4. 添加后但重启前负对照：在跑的项目 loop 不热生效，请求体仍不含 extra_dirs
    const beforeMid = evidenceCount()
    const midReply = await wsChatSend(page, sid, '重启前探测消息')
    expect(midReply).toContain('E2E_MOCK_TEXT_REPLY')
    const midLines = evidenceSince(beforeMid)
    expect(midLines.length).toBeGreaterThan(0)
    expect(midLines.some((l) => l.includes('extra_dirs=false'))).toBe(true)

    // 5. 重启网关 → 项目 loop 携 extra_dirs 重建 → 真实发消息验证 LLM 请求体
    await restartGateway()
    await page.reload()
    await expect(page.locator('.chat-input-area textarea')).toBeVisible({ timeout: 20_000 })

    const beforePost = evidenceCount()
    const postReply = await wsChatSend(page, sid, '重启后请读取附加目录里的文件')
    expect(postReply).toContain('E2E_MOCK_TEXT_REPLY')
    const postLines = evidenceSince(beforePost)
    expect(
      postLines.some((l) => l.includes('extra_dirs=true')),
      `重启后项目会话请求应携带 extra_dirs=true，实际证据行: ${JSON.stringify(postLines)}`,
    ).toBe(true)

    // 读取 mock LLM 落盘的真实请求体：验证 prompt cache 保护 + 注入位置。
    // R6160 verify11 二次重锚：稳定前缀拆分（f67169301）后 wire 形态再变——
    // env（含 extra_dirs）是**独立 system 消息**（[1]，`# Environment` 帧，
    // 会话期稳定、重启才重建）；user 角色 reminder 帧只剩时间快照
    // （`# Current Time / Environment snapshot` + 取代注记，无 env 明细）。
    // 旧断言在 reminder 帧里找 env 明细，帧里没有 `# Environment` 小节 →
    // indexOf -1 假红。
    const reqJson = JSON.parse(fs.readFileSync(EVIDENCE_LAST_REQUEST, 'utf-8')) as {
      messages: Array<{ role: string; content: unknown }>
    }
    expect(reqJson.messages.length).toBeGreaterThanOrEqual(2)
    expect(reqJson.messages[0].role).toBe('system')
    const sysText =
      typeof reqJson.messages[0].content === 'string'
        ? reqJson.messages[0].content
        : JSON.stringify(reqJson.messages[0].content)
    expect(sysText, 'system prompt 不得混入 extra_dirs（保护 prompt cache 断点）').not.toContain(
      'extra_dirs',
    )

    // R6160 verify12 二次修正：人格 system prompt 本身在 5828 处也含
    // `# Environment` 字样（L1 命令注册等段落），裸 includes 会先命中
    // messages[0] → extra_dirs 恒 -1 假红。env 帧以 `# Environment` 开头，
    // 用 startsWith 唯一锚定。
    const envMsg = reqJson.messages.find((m) => {
      const s = typeof m.content === 'string' ? m.content : JSON.stringify(m.content)
      return m.role === 'system' && s.trimStart().startsWith('# Environment')
    })
    expect(envMsg, '请求体必须包含 # Environment 系统帧（env 独立消息形态）').toBeTruthy()
    const envText =
      typeof envMsg!.content === 'string' ? envMsg!.content : JSON.stringify(envMsg!.content)
    const headIdx = envText.indexOf('# Environment')
    const extraIdx = envText.indexOf('extra_dirs (')
    expect(headIdx).toBeGreaterThan(-1)
    expect(extraIdx).toBeGreaterThan(headIdx)
    // Windows 路径分隔符兼容校验（canonical/原样均含目录末段名与路径主体）
    const normEnv = envText.replace(/\\/g, '/').toLowerCase()
    const normExtra = EXTRA_DIR.replace(/\\/g, '/').toLowerCase()
    expect(normEnv).toContain(normExtra)
  } finally {
    if (projectId) {
      // R6160 verify11 实录：handler 读 `project_id`（handlers/projects.rs
      // remove 臂），旧参数 `id` 整条报错被 .catch 吞掉 → 项目会话从未删除
      // → 后续 spec 的 fresh page 自动选中这个 exec_root 已被下方 rmSync
      // 删除的项目会话（ChatView 自动选中序：legacy 优先，否则 sessions[0]）
      // → background_start 等 cwd 类工具 os error 267 全灭。
      await wsapi(page, 'projects', 'remove', { project_id: projectId, delete_sessions: true }).catch(() => {})
    }
    fs.rmSync(PROJ_DIR, { recursive: true, force: true })
    fs.rmSync(EXTRA_DIR, { recursive: true, force: true })
  }
})
