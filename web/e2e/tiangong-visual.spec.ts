/**
 * 天工知识库生成面视觉自测（2026-12-03 计划 B2，UI 视觉自测纪律）。
 *
 * 截图七景人工看图（test-results/tiangong-visual/shots/）：
 *   1. /#/tiangong TAB1 空态（tiangong-empty + 配对设置入口）
 *   2. 四状态列表（已完成 v3 / 预算停车+继续 / 未生成 / stall 暂停+继续）
 *      + 停车对全量重发 confirm 打关（dialog 文案捕获 + 拒绝后无发车）
 *   3. TAB2 预算停车任务态（状态卡 + 缺口清单 + 历史表 + 续跑）
 *      + 选择卡知识库路径/打开项目·天工库两钮在场
 *   3b. TAB2 stall 停车任务态（2026-12-04 边界批——pause_reason 停车原因
 *       注记 + 续跑指引截图）
 *   3c. TAB2 历史备份（2026-12-04 第二轮自查 P4/P5——归属行 + 孤儿徽标
 *       + 恢复禁用 + 恢复/删除 confirm 文案捕获与拒绝）
 *   4. TAB2 未生成诚实态（task-not-generated）
 *   5. TAB3 配对编辑面（knowledge.get/set 一等 TAB）+ 保存回写
 *   6. 侧栏「天工系统」条目（能力组）
 *
 * 数据种子：直写盘上真相源（config/config.knowledge.json 三 pairs +
 * 各 info_root/tiangong.meta.json）——引擎 list/status 每请求重读盘
 * （磁盘=真相），无需真跑生成即可得到 done/parked/idle 视觉态；
 * spec 结束恢复现场。
 *
 * 端到端抹键修复断言（景 5 内）：TAB3 配对保存 → 读回
 * config.knowledge.json → tiangong 段仍在 + 三配对原样——typed save
 * 抹键教训的真机回归锁。
 */
import { test, expect } from './fixtures'
import path from 'node:path'
import fs from 'node:fs'
import { newAuthedPage, gotoRoute } from './helpers'
import { E2E, WORKSPACE_DIR } from './env'

const SHOT_DIR = path.join('test-results', 'tiangong-visual', 'shots')
const KB_CONFIG = path.join(WORKSPACE_DIR, 'config', 'config.knowledge.json')
// 种盘根必须在 workspace 外（P3 2026-12-04 第二轮自查：code_root 与 bot
// 工作区重叠会被 resolve_pair 拒绝——「项目目录必须在工作区之外」）。
// 放 target/ 下不污染仓库树。
const VISUAL_ROOT = path.join(E2E.repoRoot, 'target', 'e2e-tiangong-visual')
const BACKUP_DIR = path.join(WORKSPACE_DIR, 'logs', 'tiangong', 'backups')

const CODE_A = path.join(VISUAL_ROOT, 'code-a')
const CODE_B = path.join(VISUAL_ROOT, 'code-b')
const CODE_C = path.join(VISUAL_ROOT, 'code-c')
const CODE_D = path.join(VISUAL_ROOT, 'code-d')
const INFO_A = path.join(VISUAL_ROOT, 'info-a')
const INFO_B = path.join(VISUAL_ROOT, 'info-b')
const INFO_C = path.join(VISUAL_ROOT, 'info-c')
const INFO_D = path.join(VISUAL_ROOT, 'info-d')

const TIANGONG_SECTION = {
  max_files_per_run: 2000,
  concurrency: 4,
  file_retry: 2,
  single_file_read_cap_bytes: 524288,
}

function meta(over: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    version: 0,
    anchored_commit: null,
    generated_at: null,
    model: null,
    status: 'idle',
    phase: 'idle',
    files: { done: [], gap: [], synth_done: [] },
    inventory: { dirs: [], truncated: false },
    history: [],
    ...over,
  }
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
  try {
    fs.rmSync(BACKUP_DIR, { recursive: true, force: true })
  } catch {
    /* ignore */
  }
}

// ── 备份景种子辅助（P4/P5 2026-12-04 第二轮自查）────────────────────────
// 引擎备份文件名 = `{sanitize_path_segment(code_root)}_v{version:06}_{ts}.zip`，
// 归属匹配 = backups() 按当前 config pairs 的 sanitize(code_root) 前缀正算。
// spec 内复刻 ≤80/超限两分支（白名单替换 + FNV-1a64 hex16 后缀）——复刻
// 有误只会让合法行误判孤儿 → 景 3c 断言响亮失败，不会静默假绿。

function fnv1a64(buf: Buffer): bigint {
  let h = 0xcbf29ce484222325n
  for (const b of buf) {
    h ^= BigInt(b)
    h = (h * 0x100000001b3n) & 0xffffffffffffffffn
  }
  return h
}

function sanitizeSeg(raw: string): string {
  let out = ''
  for (const c of raw) {
    const ok = /[a-zA-Z0-9_-]/.test(c) || (c === '.' && /[a-zA-Z0-9]$/.test(out))
    out += ok ? c : '_'
  }
  const trimmed = out.replace(/\.+$/, '')
  const hashForm = /^[ -~]{60}__[0-9a-f]{16}$/.test(trimmed) && trimmed.length === 78
  if (out.length <= 80 && !hashForm) return trimmed
  const head = out.slice(0, 60)
  return `${head}__${fnv1a64(Buffer.from(out, 'utf8')).toString(16).padStart(16, '0')}`
}

/** 种备份目录：一合法（prefix=sanitizeSeg(CODE_A)，归属行）+ 一孤儿。 */
function seedBackups(): void {
  fs.mkdirSync(BACKUP_DIR, { recursive: true })
  const prefix = sanitizeSeg(CODE_A)
  fs.writeFileSync(path.join(BACKUP_DIR, `${prefix}_v000003_20261204-100000.000.zip`), 'demo-zip-a')
  fs.writeFileSync(path.join(BACKUP_DIR, 'legacy-old-root_v000001_20261201-080000.000.zip'), 'demo-zip-orphan')
}

function seedAll(): void {
  cleanupSeed()
  for (const d of [CODE_A, CODE_B, CODE_C, CODE_D, INFO_A, INFO_B, INFO_C, INFO_D]) {
    fs.mkdirSync(d, { recursive: true })
  }
  fs.mkdirSync(path.dirname(KB_CONFIG), { recursive: true })
  fs.writeFileSync(
    KB_CONFIG,
    JSON.stringify(
      {
        enabled: true,
        pairs: [
          { code_root: CODE_A, info_root: INFO_A, tiangong_load: 'pointer' },
          { code_root: CODE_B, info_root: INFO_B, tiangong_load: 'full' },
          { code_root: CODE_C, info_root: INFO_C, tiangong_load: 'pointer' },
          { code_root: CODE_D, info_root: INFO_D, tiangong_load: 'pointer' },
        ],
        tiangong: TIANGONG_SECTION,
      },
      null,
      2,
    ),
  )
  // A：done v3（12 文件 / 1 缺口 + 两轮历史）。
  fs.writeFileSync(
    path.join(INFO_A, 'tiangong.meta.json'),
    JSON.stringify(
      meta({
        version: 3,
        status: 'done',
        phase: 'done',
        generated_at: '2026-12-03T10:00:00Z',
        model: 'tiangong-visual-model',
        files: {
          done: Array.from({ length: 12 }, (_, i) => `src/file${i}.rs`),
          gap: [{ path: 'src/broken.rs', reason: '读超限' }],
          synth_done: ['.'],
        },
        history: [
          { version: 2, mode: 'full', at: '2026-12-02T09:00:00Z', outcome: 'done', files_done: 10, gap: 0 },
          { version: 3, mode: 'resume', at: '2026-12-03T10:00:00Z', outcome: 'done', files_done: 12, gap: 1 },
        ],
      }),
      null,
      2,
    ),
  )
  // B：预算停车（可续跑；phase=summarizing + 缺口两条 + resume 历史）。
  fs.writeFileSync(
    path.join(INFO_B, 'tiangong.meta.json'),
    JSON.stringify(
      meta({
        version: 1,
        status: 'budget_parked',
        phase: 'summarizing',
        generated_at: '2026-12-03T11:00:00Z',
        model: 'tiangong-visual-model',
        files: {
          done: ['a.rs', 'b.rs', 'c.rs', 'd.rs'],
          gap: [
            { path: 'big.rs', reason: '单文件读超限' },
            { path: 'nested/x.rs', reason: '摘要重试耗尽' },
          ],
          synth_done: [],
        },
        history: [
          { version: 1, mode: 'resume', at: '2026-12-03T11:00:00Z', outcome: 'budget_parked', files_done: 4, gap: 2 },
        ],
      }),
      null,
      2,
    ),
  )
  // C：无 meta（未生成 v0 空态）。
  // D：stall 停车（可续跑；2026-12-04 边界批——pause_reason 观察面截图景）。
  fs.writeFileSync(
    path.join(INFO_D, 'tiangong.meta.json'),
    JSON.stringify(
      meta({
        version: 2,
        status: 'paused',
        phase: 'synthesizing',
        generated_at: '2026-12-04T09:00:00Z',
        model: 'tiangong-visual-model',
        pause_reason: 'LLM 调用重试耗尽（限流/上游故障）',
        files: {
          done: ['src/a.rs', 'src/b.rs'],
          gap: [],
          synth_done: [],
        },
        history: [
          { version: 1, mode: 'full', at: '2026-12-04T08:00:00Z', outcome: 'done', files_done: 2, gap: 0 },
        ],
      }),
      null,
      2,
    ),
  )
  // 历史备份（P4/P5 2026-12-04 第二轮自查）：一合法 + 一孤儿（景 3c）。
  seedBackups()
}

test('tiangong 视觉自测：空态/三态列表/停车任务态/未生成态/配对TAB回写/侧栏条目', async ({ browser }) => {
  const page = await newAuthedPage(browser)
  await page.setViewportSize({ width: 1440, height: 2200 })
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

  // —— 景 1：空态 ——
  cleanupSeed()
  await gotoRoute(page, '/#/tiangong')
  await page.locator('[data-testid="tiangong-empty"]').waitFor({ state: 'visible' })
  await expect(page.locator('[data-testid="tiangong-tab-kb"]')).toBeVisible()
  await page.screenshot({ path: path.join(SHOT_DIR, '1-tiangong-empty.png'), fullPage: true })

  // —— 景 2：四状态列表（种盘 → 整页重载）——
  seedAll()
  await gotoRoute(page, '/#/tiangong')
  await page.locator('[data-testid="pair-card-0"]').waitFor({ state: 'visible' })
  expect(await page.locator('[data-testid^="pair-card-"]').count()).toBe(4)
  await expect(page.locator('[data-testid="pair-status-0"]')).toContainText('已完成')
  await expect(page.locator('[data-testid="pair-status-1"]')).toContainText('预算停车')
  await expect(page.locator('[data-testid="pair-status-2"]')).toContainText('未生成')
  await expect(page.locator('[data-testid="pair-status-3"]')).toContainText('已暂停')
  // A：done → 无继续；B：parked → 继续；C：idle → 无继续；D：stall paused → 继续。
  await expect(page.locator('[data-testid="pair-resume-0"]')).toHaveCount(0)
  await expect(page.locator('[data-testid="pair-resume-1"]')).toBeVisible()
  await expect(page.locator('[data-testid="pair-resume-2"]')).toHaveCount(0)
  await expect(page.locator('[data-testid="pair-resume-3"]')).toBeVisible()
  await expect(page.locator('[data-testid="pair-progress-0"]')).toContainText('12 文件')
  await expect(page.locator('[data-testid="pair-progress-0"]')).toContainText('1 缺口')
  // B（parked）：生成按钮 confirm 打关——按钮不禁用（合法重建路径保留）但
  // 带提示；点击弹 confirm，拒绝后无发车（真机证据：dialog 文案 + toast 缺席；
  // 若闸回归丢失，此处会真发车弹不出 dialog → 断言响亮失败）。
  await expect(page.locator('[data-testid="pair-generate-1"]')).not.toBeDisabled()
  await expect(page.locator('[data-testid="pair-generate-1"]')).toHaveAttribute('title', /作废停车进度/)
  const dialogMsgs: string[] = []
  page.on('dialog', (d) => {
    dialogMsgs.push(d.message())
    void d.dismiss()
  })
  await page.locator('[data-testid="pair-generate-1"]').click()
  await page.waitForTimeout(500)
  expect(dialogMsgs).toHaveLength(1)
  expect(dialogMsgs[0]).toContain('预算停车')
  expect(dialogMsgs[0]).toContain('作废')
  await expect(page.getByText('已发起生成')).toHaveCount(0)
  await page.screenshot({ path: path.join(SHOT_DIR, '2-tiangong-list-3status.png'), fullPage: true })

  // —— 景 3：TAB2 预算停车任务态（查看任务按钮路由）——
  await page.locator('[data-testid="pair-inspect-1"]').click()
  await page.locator('[data-testid="task-status-card"]').waitFor({ state: 'visible' })
  // 选择卡：知识库路径展示 + 打开项目/天工库两钮（只断言在场——真点会
  // 弹 explorer 窗干扰桌面；活体打开动作由 41400 部署环境人工点验）。
  await expect(page.locator('[data-testid="task-info-root"]')).toContainText('info-b')
  await expect(page.locator('[data-testid="task-open-code"]')).toBeVisible()
  await expect(page.locator('[data-testid="task-open-info"]')).toBeEnabled()
  await expect(page.locator('[data-testid="task-status"]')).toContainText('预算停车')
  await expect(page.locator('[data-testid="task-phase"]')).toContainText('逐文件摘要')
  await expect(page.locator('[data-testid="task-gap-count"]')).toHaveText('2')
  await expect(page.locator('[data-testid="task-gap-list"]')).toContainText('big.rs')
  await expect(page.locator('[data-testid="task-gap-list"]')).toContainText('单文件读超限')
  await expect(page.locator('[data-testid="task-history"]')).toContainText('v1')
  await expect(page.locator('[data-testid="task-resume"]')).toBeVisible()
  await expect(page.locator('[data-testid="task-feed-empty"]')).toBeVisible()
  await page.screenshot({ path: path.join(SHOT_DIR, '3-tiangong-task-parked.png'), fullPage: true })

  // —— 景 3c：TAB2 历史备份（P4/P5 第二轮自查——归属行 + 孤儿徽标 +
  //    恢复/删除 confirm 打关）——
  // 行序按后端 archives 字典序降序（tiangong_engine.rs backups），大写 C_
  // 前缀 < 小写 legacy → 孤儿在前——spec 用内容定位行，不依赖字典序巧合。
  dialogMsgs.length = 0
  await expect(page.locator('[data-testid="task-backups-card"]')).toBeVisible()
  const bkRows = page.locator('[data-testid^="backup-row-"]')
  await expect(bkRows).toHaveCount(2)
  const legitRow = bkRows.filter({ hasText: 'v3' })
  const orphanRow = bkRows.filter({ hasText: 'legacy-old-root' })
  await expect(legitRow).toHaveCount(1)
  await expect(orphanRow).toHaveCount(1)
  // 合法行（sanitize 前缀正算命中 pair A）：非孤儿 + 恢复可用。
  await expect(legitRow.locator('[data-testid="backup-orphan"]')).toHaveCount(0)
  await expect(legitRow.locator('button').first()).toBeEnabled()
  // 孤儿行：徽标 + 恢复禁用 + 删除可用。
  await expect(orphanRow.locator('[data-testid="backup-orphan"]')).toBeVisible()
  await expect(orphanRow.locator('[data-testid="backup-orphan"]')).toContainText('旧库目录')
  await expect(orphanRow.locator('button').first()).toBeDisabled()
  await expect(orphanRow.locator('button').nth(1)).toBeEnabled()
  // 恢复 confirm 打关：dismiss → 无恢复请求（toast 缺席=真机证据）。
  await legitRow.locator('button').first().click()
  await page.waitForTimeout(400)
  expect(dialogMsgs).toHaveLength(1)
  expect(dialogMsgs[0]).toContain('覆盖知识库目录')
  expect(dialogMsgs[0]).toContain('自动 zip 备份')
  await expect(page.getByText('已恢复备份')).toHaveCount(0)
  // 删除 confirm 打关（孤儿可删）：dismiss → 无删除。
  await orphanRow.locator('button').nth(1).click()
  await page.waitForTimeout(400)
  expect(dialogMsgs).toHaveLength(2)
  expect(dialogMsgs[1]).toContain('legacy-old-root_v000001_20261201-080000.000.zip')
  await page.screenshot({ path: path.join(SHOT_DIR, '3c-tiangong-task-backups.png'), fullPage: true })

  // —— 景 3b：TAB2 stall 停车任务态（2026-12-04 边界批——pause_reason 观察面）——
  await page.locator('[data-testid="task-root-select"]').selectOption(CODE_D)
  await page.locator('[data-testid="task-status-card"]').waitFor({ state: 'visible' })
  await expect(page.locator('[data-testid="task-status"]')).toContainText('已暂停')
  await expect(page.locator('[data-testid="task-pause-reason"]')).toContainText('LLM 调用重试耗尽')
  await expect(page.locator('[data-testid="task-pause-reason"]')).toContainText('继续')
  await expect(page.locator('[data-testid="task-resume"]')).toBeVisible()
  await page.screenshot({ path: path.join(SHOT_DIR, '3b-tiangong-task-stalled.png'), fullPage: true })

  // —— 景 4：TAB2 未生成诚实态（选 C）——
  await page.locator('[data-testid="task-root-select"]').selectOption(CODE_C)
  await page.locator('[data-testid="task-not-generated"]').waitFor({ state: 'visible' })
  await expect(page.locator('[data-testid="task-not-generated"]')).toContainText('尚未生成过知识库')
  await page.screenshot({ path: path.join(SHOT_DIR, '4-tiangong-task-not-generated.png'), fullPage: true })

  // —— 景 5：TAB3 配对编辑面 + 保存回写（端到端抹键修复真机锁）——
  await page.locator('[data-testid="tiangong-tab-kb"]').click()
  await page.locator('[data-testid="kbtab-card"]').waitFor({ state: 'visible' })
  await expect(page.locator('[data-testid="kbtab-enabled"]')).toBeChecked()
  expect(await page.locator('[data-testid="kbtab-pair"]').count()).toBe(4)
  await page.screenshot({ path: path.join(SHOT_DIR, '5-tiangong-kb-tab.png'), fullPage: true })
  await page.locator('[data-testid="kbtab-save"]').click()
  await page.waitForTimeout(1500)
  // 读回盘上真相：tiangong 段仍在 + 三配对原样（typed save 抹键回归锁）。
  const after = JSON.parse(fs.readFileSync(KB_CONFIG, 'utf-8'))
  expect(after.tiangong).toEqual(TIANGONG_SECTION)
  expect(after.pairs).toHaveLength(4)
  expect(after.enabled).toBe(true)

  // —— 景 6：侧栏「天工系统」条目（能力组）——
  await gotoRoute(page, '/#/tiangong')
  await page.locator('[data-testid="pair-card-0"]').waitFor({ state: 'visible' })
  const sideLink = page.locator('aside').getByText('天工系统', { exact: true })
  await expect(sideLink).toBeVisible()
  await page.screenshot({ path: path.join(SHOT_DIR, '6-tiangong-nav.png'), fullPage: false })

  cleanupSeed()
  if (consoleErrs.length > 0) {
    console.log('CONSOLE ERRORS:\n' + consoleErrs.join('\n'))
  }
  expect(consoleErrs).toEqual([])
})
