/**
 * e2e/markdown-link-boundary.spec.ts — assistant 气泡 markdown 管线的 URL/路径
 * 识别边界 + 链接点击行为面（真实 gateway 活体）。
 *
 * 回归对象（2026-12-28 链接撕裂修复）：盘符臂裸子串匹配在 `http://` 的 `p:`
 * 处命中 → 网页 URL 被撕成 file-link `p://…`（点击走 fs.open 永远打不开）；
 * 第二腐蚀源 = normalizeAnchors 把带 scheme 的 href 误收编 file-link。
 * 纯函数契约由 web/src/utils/__tests__/markdown.spec.ts 钉住；本 spec 钉
 * 同一契约在真实链路上的落地（session_log → SSE 流式 → 气泡 v-html →
 * 点击委托 → WSAPI → 后端 fs）：
 *   - 渲染：http URL 成外链（target=_blank + noopener noreferrer）、
 *     行内代码里的 ftp:// 段由管线兜底成外链（v3：ftp + 双分隔符属外链集）、
 *     host:port / 单斜杠 URL / POSIX 绝对路径词头三类禁区原样纯文本不成链、
 *     authored ftp 链接外部地址待遇不收编（第二腐蚀源）、DOMPurify 摘 href
 *     的死锚解包为纯文本、盘符路径正例仍成 file-link、气泡内 anchor 集合
 *     精确 = 1 file-link + 5 外链（无 p:// 残片）；
 *   - 点击外链：新标签页导航到该 URL（context 路由拦截应答，零外网），
 *     Dashboard 自身不被导航走（两个 http 外链实点；ftp 外链只断言 DOM
 *     属性——Playwright 路由拦不到 ftp scheme，点了会出引擎相关错误页）；
 *   - 点击 file-link：打到后端 fs 的 containment 拒绝面（error toast 带后端
 *     归一化路径回显），不开新页；
 *   - 刷新回会话：历史回放渲染与 live 逐字节一致，链接照常可点。
 *
 * 样例输出来源 = mock 回显臂（scripts/verify-mock-llm.mjs 的 E2E_MD_ECHO）：
 * 用户消息形如 `E2E_MD_ECHO\n<载荷>`，载荷原样成为 assistant 回复——
 * 样例原文只在 PAYLOAD 一处持有（VISIBLE_TEXT 由它派生）。
 *
 * ⚠️ 桌面安全互锁：fs.open 对工作区内路径会真开应用/资源管理器。本 spec
 * 的 file-link 载荷是工作区外绝对路径（containment 直接拒绝、不 spawn），
 * 且点击前先用纯决策面 fs.resolve（同解析阶梯、不 spawn）核实后端会拒——
 * 决策面放行（如对已在跑的实例跑且开了 Full Access）就不点，直接失败。
 */
import fs from 'node:fs'
import path from 'node:path'
import { expect, test, type Locator, type Page } from './fixtures'
import {
  evidenceCount,
  evidenceSince,
  newAuthedPage,
  openSessionSidebar,
  sendChat,
  waitAssistantReply,
  wsapi,
  type WsapiResult,
} from './helpers'

/** 工作区外的绝对路径（file-link 点击验收载荷）：后端 containment 必拒。 */
const OUTSIDE_PATH = 'C:\\Temp\\报.md'
/** 后端归一化回显形态（fs.rs normalize_click_path：`\`→`/`）。 */
const OUTSIDE_PATH_NORM = 'C:/Temp/报.md'
/** 行内代码里的 http URL——原始腐蚀形态（旧实现撕成 `p://…` file-link）。 */
const EXT_INLINE = 'http://example.com/docs/report.md'
/** 裸文本 http URL（marked autolink）。 */
const EXT_BARE = 'http://example.com/status'
/**
 * 行内代码里的 ftp:// 段：marked 不在 code span 内 autolink，判定归本方
 * 管线——v3 契约 = ftp + 双分隔符属外链集，管线兜底成外链（href 带
 * target=_blank，锚在 <code> 内）。
 */
const FTP_TEXT = 'ftp://example.com/README.md'
/**
 * authored 链接（markdown 链接语法）指向 ftp://——第二腐蚀源：旧
 * normalizeAnchors 把带 scheme 的 href 落 scheme-less 桶误收编 file-link。
 * 现行契约 = 外部地址待遇（target=_blank + noopener noreferrer），不收编。
 */
const AUTHORED_FTP_LABEL = 'README 镜像'
/**
 * 反斜杠分隔外链（行内码，v3 外链集 `\` 与 `/` 同权）：WHATWG 解析 `\` 当
 * `/`，点击可达；marked 不接手，管线兜底。
 */
const BS_EXT = 'https:\\\\x.md'
/**
 * 禁区行（三形态，v3 契约 = 原样纯文本，不成任何链）：
 * host:port 无 scheme 开发地址 / 单斜杠 URL（marked 不链接的形态，不擅自
 * 升格）/ POSIX 绝对路径词头（相对路径命中的丢头尾巴）。
 */
const HOSTPORT_TEXT = 'localhost:8080/docs/report.md'
const SLASH1_TEXT = 'http:/example.com/docs/report.md'
const POSIX_TEXT = '/home/user/proj/a.md'
/**
 * 死锚：`[x](p://y)` 的 href 被 DOMPurify 摘掉后残留裸 <a>——有链接样式
 * 点不动的假可点击观感；现行契约 = 解包为纯文本。
 */
const DEAD_LABEL = 'x'
const DEAD_HREF = 'p://y'
/** 载荷末行：waitAssistantReply 的落账锚（它是载荷最后一个 token）。 */
const END_MARK = 'E2E_LINK_BOUNDARY_END'

/**
 * markdown 样例（单段多行；`breaks:true` 下每行一个 `<br>`）。
 * 裸 URL 后不接中文标点——marked autolink 尾标点回退不含 CJK 标点是
 * 已知残留（单测已钉），不把它编进本 spec 的断言面。
 */
const PAYLOAD = [
  '链接边界样例：',
  `服务地址 \`${EXT_INLINE}\` 请查阅`,
  `镜像说明 \`${FTP_TEXT}\` 仅供参考`,
  `报告在 ${OUTSIDE_PATH} 目录下`,
  `状态页 ${EXT_BARE}`,
  `开发地址 ${HOSTPORT_TEXT} 本机调试`,
  `孤斜杠 ${SLASH1_TEXT} 形态`,
  `系统配置 ${POSIX_TEXT} 只读`,
  `反斜杠站 \`${BS_EXT}\` 直达`,
  `authored 链接 [${AUTHORED_FTP_LABEL}](${FTP_TEXT})`,
  `死锚 [${DEAD_LABEL}](${DEAD_HREF}) 样例`,
  END_MARK,
].join('\n')
/**
 * 渲染后可见文本：行内代码定界符 ` 不进 text；authored 链接只剩 label；
 * 死锚解包只剩 label（dest `p://y` 整个不进 DOM）。
 */
const VISIBLE_TEXT = PAYLOAD.replace(/`/g, '')
  .replace(`[${AUTHORED_FTP_LABEL}](${FTP_TEXT})`, AUTHORED_FTP_LABEL)
  .replace(`[${DEAD_LABEL}](${DEAD_HREF})`, DEAD_LABEL)
const USER_TEXT = `E2E_MD_ECHO\n${PAYLOAD}`

const SHOT_DIR = path.join('test-results', 'markdown-link-boundary', 'shots')
/** 外链点击桩：example.com 全部由本 context 的路由拦截应答。 */
const POPUP_BODY_MARK = 'E2E_POPUP_STUB'
const POPUP_HTML = `<!doctype html><html><head><meta charset="utf-8"><title>stub</title></head><body><h1>${POPUP_BODY_MARK}</h1></body></html>`

/** 去全部空白（行分隔 `<br>` 不进 textContent——行拼接形态不进断言面）。 */
function squash(s: string): string {
  return s.replace(/\s+/g, '')
}

/** sessions.list 响应里的裸 sid 集合（data = { sessions: [{id,...}], bindings }） */
function sessionIds(r: WsapiResult): string[] {
  const arr = (r.data as { sessions?: { id?: string }[] } | null)?.sessions ?? []
  return arr.map((s) => s.id ?? '')
}

/** 最后一条 assistant 气泡（waitAssistantReply 同款定位）。 */
function lastBubble(page: Page): Locator {
  return page.locator('.message.assistant .message-bubble').last()
}

/** 气泡内 anchor 全量投影（渲染断言的唯一读数面）。 */
interface LinkDom {
  html: string
  text: string
  anchorCount: number
  fileLinkPaths: string[]
  extLinks: { href: string; rel: string }[]
}

async function readLinkDom(page: Page): Promise<LinkDom> {
  return lastBubble(page)
    .locator('.markdown-body')
    .evaluate((el) => {
      const anchors = [...el.querySelectorAll('a')]
      return {
        html: el.innerHTML,
        text: el.textContent ?? '',
        anchorCount: anchors.length,
        fileLinkPaths: anchors
          .filter((a) => a.classList.contains('file-link'))
          .map((a) => (a as HTMLElement).dataset.path ?? ''),
        extLinks: anchors
          .filter((a) => a.getAttribute('target') === '_blank')
          .map((a) => ({ href: a.getAttribute('href') ?? '', rel: a.getAttribute('rel') ?? '' })),
      }
    })
}

/** 渲染契约（live 与回放两条路径共用）。 */
async function assertLinkDom(page: Page, label: string): Promise<void> {
  const dom = await readLinkDom(page)
  // 全文逐字在场（零丢失零重复；markdown 语法字符按 VISIBLE_TEXT 口径消解）。
  expect(squash(dom.text), `${label}：载荷全文在`).toBe(squash(VISIBLE_TEXT))
  expect(dom.fileLinkPaths, `${label}：file-link 恰 1 = 盘符路径正例`).toEqual([OUTSIDE_PATH])
  // 外链 = 行内代码 URL + 行内码 ftp（v3 兜底）+ 裸 URL + 反斜杠站（v3）+
  // authored ftp（第二腐蚀源：外部地址待遇不收编，href 与行内码 ftp 同值）。
  expect(
    dom.extLinks.map((l) => l.href),
    `${label}：外链 href 精确 = 行内 URL + 行内码 ftp + 裸 URL + 反斜杠站 + authored ftp`,
  ).toEqual([EXT_INLINE, FTP_TEXT, EXT_BARE, BS_EXT, FTP_TEXT])
  for (const l of dom.extLinks) {
    expect(l.rel.split(/\s+/), `${label}：外链 ${l.href} 的 rel`).toEqual(
      expect.arrayContaining(['noopener', 'noreferrer']),
    )
  }
  // anchor 集合封闭：1 file-link + 5 外链 = 行内码 ftp 被兜底成外链、死锚已
  // 解包、三类禁区行未成链、没有 p:// 残片。
  expect(dom.anchorCount, `${label}：anchor 总数 = 1 file-link + 5 外链`).toBe(6)
  const targets = [...dom.fileLinkPaths, ...dom.extLinks.map((l) => l.href)]
  expect(
    targets.filter((v) => v.startsWith('p://') || v.startsWith(DEAD_HREF)),
    `${label}：无 p:// 撕裂残片`,
  ).toEqual([])
  expect(
    dom.fileLinkPaths.filter((v) => v.includes('://')),
    `${label}：file-link 目标里没有 scheme:// 形态`,
  ).toEqual([])
  // DOM 全量兜底（不看 class/target——任何形态的 p:// 链接目标都算）。
  expect(dom.html, `${label}：html 里没有 p:// 链接目标`).not.toMatch(/(?:href|data-path)="p:\/\//)
  // 行内码 ftp 段：v3 兜底成外链——<code> 内是完整外链锚。
  expect(dom.html, `${label}：行内码 ftp 成 <code> 内外链锚`).toContain(
    `<code><a href="${FTP_TEXT}" target="_blank" rel="noopener noreferrer">${FTP_TEXT}</a></code>`,
  )
  // 三类禁区行原样纯文本：不进任何链接目标（href/data-path 都查）。
  for (const z of [HOSTPORT_TEXT, SLASH1_TEXT, POSIX_TEXT]) {
    expect(dom.html, `${label}：禁区 ${z} 不进链接目标`).not.toContain(`href="${z}`)
    expect(dom.html, `${label}：禁区 ${z} 不成 file-link`).not.toContain(`data-path="${z}`)
  }
  // 死锚解包：dest 整个不进 DOM，label 作纯文本留在句中。
  expect(dom.html, `${label}：死锚 dest 不进 DOM`).not.toContain(DEAD_HREF)
  expect(dom.html, `${label}：死锚解包为纯文本`).toContain(`死锚 ${DEAD_LABEL} 样例`)
}

/**
 * 等最后一条 assistant 气泡渲染稳定（流式增量落完）：.markdown-body 的
 * innerHTML 连续 3 次采样（间隔 150ms）不变。返回稳定后的 innerHTML——
 * live 与回放的逐字节比对以此为 live 侧读数。
 */
async function stableMarkdownHtml(page: Page): Promise<string> {
  const body = lastBubble(page).locator('.markdown-body')
  let last = ''
  let stable = 0
  await expect(async () => {
    const cur = await body.innerHTML()
    stable = cur === last && cur.length > 0 ? stable + 1 : 0
    last = cur
    expect(stable, 'assistant 气泡渲染未稳定').toBeGreaterThanOrEqual(3)
  }).toPass({ timeout: 15_000, intervals: [150] })
  return last
}

/**
 * 造一条带样例回复的会话：显式新建会话 → UI 发送 → mock 回显臂回样例。
 * 返回会话 id（sessions.list 前后差分——create 是乐观插入，文件首条消息
 * 才物化，差分必须放发送后，resync.spec 同款）与 live 侧稳定 innerHTML。
 */
async function seedSample(page: Page): Promise<{ sid: string; liveHtml: string }> {
  await expect(page.locator('.chat-input-area textarea')).toBeVisible({ timeout: 20_000 })
  await openSessionSidebar(page)

  const before = new Set(sessionIds(await wsapi(page, 'sessions', 'list')))
  const prevActive = await page
    .locator('.session-item.active')
    .getAttribute('data-session-id')
    .catch(() => null)
  await page.locator('.fn-new-chat').click()
  // 等新会话切换真正落地（active 行可见且 id 已变）再 fill——fill 与
  // ChatPanel reset 竞速会清空输入（resync.spec 注记）。
  await expect(async () => {
    const row = page.locator('.session-item.active')
    await expect(row.first()).toBeVisible({ timeout: 2_000 })
    const id = await row.first().getAttribute('data-session-id', { timeout: 1_000 })
    expect(id, `active id 未变：${prevActive}`).not.toBe(prevActive)
  }).toPass({ timeout: 15_000 })
  await expect(page.locator('.message.user')).toHaveCount(0, { timeout: 15_000 })

  const evidenceBefore = evidenceCount()
  await sendChat(page, USER_TEXT)
  await waitAssistantReply(page, END_MARK, 45_000)
  const liveHtml = await stableMarkdownHtml(page)
  // 回复确实出自回显臂（mock 每请求落一行证据，route= 按路由结果记）。
  await expect
    .poll(() => evidenceSince(evidenceBefore).some((l) => l.includes('route=md_echo')), {
      message: 'mock 证据行应有 route=md_echo（回复出自回显臂）',
      timeout: 10_000,
    })
    .toBe(true)

  let sid = ''
  await expect(async () => {
    const added = sessionIds(await wsapi(page, 'sessions', 'list')).filter((id) => !before.has(id))
    expect(added, `新建会话差分: before=${before.size}条 added=${JSON.stringify(added)}`).toHaveLength(1)
    sid = added[0]
  }).toPass({ timeout: 15_000 })
  const activeId = await page.locator('.session-item.active').first().getAttribute('data-session-id')
  expect(activeId, '侧栏 active 行 id = 差分 sid（断言落在同一会话上）').toBe(sid)
  return { sid, liveHtml }
}

/**
 * 等 selector 命中的全部元素的入场动画落定。toast 的入场动画
 * （toastIn：translateX(100%) → 0）中途帧是半透明 + 右半在屏外——
 * 量框与截图都必须在落定后做，否则证据帧会把动画中途误读成布局缺陷。
 */
async function settleAnimations(page: Page, selector: string): Promise<void> {
  await page.waitForFunction(
    (sel) => {
      const els = [...document.querySelectorAll(sel)]
      return els.length > 0 && els.every((el) => el.getAnimations().every((a) => a.playState === 'finished'))
    },
    selector,
    { timeout: 10_000 },
  )
}

/**
 * 点击 file-link → 后端 containment 拒绝面（不开窗、不开新页、不导航）。
 * 先走纯决策面互锁（见文件头 ⚠️）：决策面放行就不点。
 */
async function assertFileLinkClickRejected(page: Page, sid: string, shot: string): Promise<void> {
  const context = page.context()
  const mainUrl = page.url()
  const decision = await wsapi(page, 'fs', 'resolve', { path: OUTSIDE_PATH, session_id: sid })
  expect(
    decision.ok,
    `互锁：fs.resolve 对工作区外路径必须拒绝（实际 ok=${decision.ok} data=${JSON.stringify(decision.data)}）——` +
      '决策面放行则点击会真开应用/资源管理器，本 spec 不点',
  ).toBe(false)
  expect(decision.error).toContain('越出 workspace')

  const pagesBefore = context.pages().length
  await lastBubble(page).locator('a.file-link').click()
  const card = page.locator('.toast-container .toast.error').filter({ hasText: '打开失败' }).last()
  const toast = card.locator('.toast-message')
  await expect(toast).toBeVisible({ timeout: 10_000 })
  await expect(toast).toContainText('越出 workspace')
  await expect(toast, '后端归一化路径回显 = 点击真打到了 fs.open').toContainText(OUTSIDE_PATH_NORM)
  // 入场动画落定后量框：拒绝提示完整落在视口内（全文可读，不被裁出屏外）。
  await settleAnimations(page, '.toast-container .toast.error')
  const box = await card.boundingBox()
  const viewport = page.viewportSize()
  expect(box, 'toast 卡片有布局框').not.toBeNull()
  expect(viewport, '视口尺寸已知').not.toBeNull()
  if (box && viewport) {
    expect(box.x, 'toast 左缘不出屏').toBeGreaterThanOrEqual(0)
    expect(box.x + box.width, 'toast 右缘不出屏').toBeLessThanOrEqual(viewport.width)
    expect(box.y + box.height, 'toast 下缘不出屏').toBeLessThanOrEqual(viewport.height)
  }
  await page.screenshot({ path: path.join(SHOT_DIR, shot) })
  expect(context.pages().length, 'file-link 点击不得开新页').toBe(pagesBefore)
  expect(page.url(), 'file-link 点击不得导航 Dashboard').toBe(mainUrl)
}

/** 点外链 → 新标签页导航到该 URL（桩应答）。返回新页供断言方取证。 */
async function clickExtLinkExpectNewPage(page: Page, href: string): Promise<Page> {
  const link = lastBubble(page).locator(`a[target="_blank"][href="${href}"]`)
  // context 级事件：rel=noopener 下新页无 opener，page 级 popup 事件不可靠。
  const [popup] = await Promise.all([
    page.context().waitForEvent('page', { timeout: 15_000 }),
    link.click(),
  ])
  await popup.waitForLoadState('load')
  return popup
}

/** 点击行为面（live 与回放两条路径共用）：file-link 拒绝 + 两个外链新页。 */
async function assertClicks(page: Page, sid: string, label: string): Promise<void> {
  const context = page.context()
  const mainUrl = page.url()

  await assertFileLinkClickRejected(page, sid, `file-link-toast-${label}.png`)

  for (const [i, href] of [EXT_INLINE, EXT_BARE].entries()) {
    const popup = await clickExtLinkExpectNewPage(page, href)
    expect(popup.url(), `${label}：外链 ${href} 新页 URL`).toBe(href)
    await expect(popup.locator('body'), `${label}：新页由本 context 路由桩应答`).toContainText(
      POPUP_BODY_MARK,
    )
    expect(await popup.evaluate(() => window.opener), `${label}：noopener = 新页无 opener`).toBeNull()
    await popup.screenshot({ path: path.join(SHOT_DIR, `popup-${i + 1}-${label}.png`) })
    await popup.close()
  }
  expect(context.pages().length, `${label}：桩页已关，context 只剩 Dashboard`).toBe(1)
  expect(page.url(), `${label}：点外链不得导航 Dashboard 自身`).toBe(mainUrl)
}

/** 每条用例的前置：截图目录 + 外链点击桩（example.com 路由拦截，零外网）。 */
async function newPageWithPopupStub(browser: Parameters<typeof newAuthedPage>[0]): Promise<Page> {
  fs.mkdirSync(SHOT_DIR, { recursive: true })
  const page = await newAuthedPage(browser, { viewport: { width: 1280, height: 900 } })
  await page.context().route('http://example.com/**', (route) =>
    route.fulfill({ status: 200, contentType: 'text/html', body: POPUP_HTML }),
  )
  return page
}

test('链接边界（live）：气泡 anchor 集合精确，点击外链开新页 / file-link 打到后端拒绝面', async ({ browser }) => {
  test.setTimeout(150_000)
  const page = await newPageWithPopupStub(browser)

  const { sid } = await seedSample(page)
  await expect(page.locator('.message.user').last()).toContainText('E2E_MD_ECHO')

  await assertLinkDom(page, 'live')
  await page.screenshot({ path: path.join(SHOT_DIR, 'bubble-live.png') })
  await assertClicks(page, sid, 'live')
})

test('链接边界（刷新回会话）：历史回放渲染与 live 逐字节一致，链接照常可点', async ({ browser }) => {
  test.setTimeout(150_000)
  const page = await newPageWithPopupStub(browser)

  const { sid, liveHtml } = await seedSample(page)

  // 刷新（currentId 不持久化 → 重载后按 data-session-id 重新选中会话）。
  await page.reload()
  await expect(page.locator('.chat-input-area textarea')).toBeVisible({ timeout: 20_000 })
  await openSessionSidebar(page)
  const row = page.locator(`.session-item[data-session-id="${sid}"]`)
  await expect(row).toBeVisible({ timeout: 20_000 })
  await row.click()

  await expect(lastBubble(page)).toContainText(END_MARK, { timeout: 30_000 })
  const replayHtml = await stableMarkdownHtml(page)
  expect(replayHtml, '回放渲染必须与 live 逐字节一致').toBe(liveHtml)
  await expect(page.locator('.message.user').last()).toContainText('E2E_MD_ECHO')

  await assertLinkDom(page, 'replay')
  await page.screenshot({ path: path.join(SHOT_DIR, 'bubble-replay.png') })
  await assertClicks(page, sid, 'replay')
})
