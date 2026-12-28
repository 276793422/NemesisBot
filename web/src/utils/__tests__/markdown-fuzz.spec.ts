import { describe, expect, it } from 'vitest'
import { renderMarkdownHtml } from '../markdown'

// ---- 链接识别黑盒不变量（确定性 fuzz 固化）----
// 派生自 2026-12-28 撕裂修复的临时黑盒 fuzz 探针（已删）：该探针以 200K 输入
// ×6 种子全量验证（13 不变量含文本守恒/幂等/撕裂，详见交付报告）；本套件以
// 千级确定性输入固化**结构性不变量**子集，作为链接管线改动的常驻回归网。
// 判据全部独立复刻（不 import 生产内部符号），生产改动若破坏区间互斥/
// 外链契约/死锚清理，这里会红。
//
// 生成器：LCG 确定性伪随机 + 片段池拼接（与临时探针同构，池缩编）。
// 覆盖形态：盘符/相对/中文路径、http(s)/ftp/自定义 scheme、host:port、
// 行内码、authored 链接、尖括号 autolink、反斜杠/JSON 转义残留、CJK 标点。

function lcg(seed: number): () => number {
  let s = seed >>> 0
  return () => {
    s = (s * 1664525 + 1013904223) >>> 0
    return s / 4294967296
  }
}

const FRAGS = [
  'http://example.com/a.md',
  'http://evil.com/README.md，看下',
  'https://x.md',
  'https:\\\\x.md',
  'https:\\/\\/x.md',
  'http:///x.md',
  'http://',
  'http://，',
  'ftp://evil.com/file.md',
  'p://y/file.md',
  'C://Temp/a.md',
  'C:\\Temp\\a.md',
  'C:\\Temp\\日志.txt',
  '打开C:\\Temp\\日志.txt',
  'xxC:\\Temp\\a.md',
  'docs/总结.md',
  './reports/x.log',
  'README.md',
  '/home/user/proj/a.md',
  '//server/share/x.md',
  '~/docs/a.md',
  '…/docs/a.md',
  '${WS}/docs/a.md',
  'localhost:8080/docs/report.md',
  '127.0.0.1:8000/README.md',
  '[::1]:8080/a.md',
  '`http://123.123.123.1:8080/api`',
  '`C:\\Temp\\报.md`',
  '[x](ftp://evil.com/file.md)',
  '[x](p://y)',
  '[打开](C:\\Temp\\a.md)',
  '<ftp://evil.com/file.md>',
  '<https://example.com/x>',
  'myapp://open/settings',
  'file:/C:/Temp/a.md',
  'http:/example.com/docs/report.md',
  '正文。',
  '中文文本带逗号，与句号。',
  'a b c   spaces',
  '**加粗** 与 `code`',
  'x'.repeat(40),
  'a.'.repeat(12),
]

function gen(rnd: () => number): string {
  const n = 1 + Math.floor(rnd() * 3)
  const parts: string[] = []
  for (let i = 0; i < n; i++) {
    parts.push(FRAGS[Math.floor(rnd() * FRAGS.length)])
    parts.push([' ', '，', '；', '\n', '、'][Math.floor(rnd() * 5)])
  }
  return parts.join('')
}

// 独立判据：URL 结构段起头（scheme+分隔符 或 host:port）——与生产同形但
// 独立定义，防「生产改判据、断言跟着漂」。
const URLISH_HEAD_RE =
  /^(?:[A-Za-z][A-Za-z0-9+.-]+:[\\/]|(?:[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*|\[[0-9A-Fa-f:.]+\]):\d{2,5}(?=[\\/]))/

interface Ctx {
  seed: number
  input: string
}

function checkOutputHtml(html: string, ctx: Ctx): void {
  const holder = document.createElement('div')
  holder.innerHTML = html
  for (const a of Array.from(holder.querySelectorAll('a'))) {
    // 嵌套锚 = 解析器把未闭合标签叠进了彼此（I12）
    expect(a.querySelector('a'), `nested anchor seed=${ctx.seed} in=${JSON.stringify(ctx.input)}`).toBeNull()
    const href = a.getAttribute('href')
    const isFile = a.hasAttribute('data-path')
    if (!href && !isFile) {
      // 死锚 = DOMPurify 摘 href 后残留 <a>（假可点击观感）——normalizeAnchors
      // 必须已解包（I8）。file-link 是无 href 锚（data-path 承载），不算死锚。
      expect(
        false,
        `dead anchor seed=${ctx.seed} in=${JSON.stringify(ctx.input)} html=${a.outerHTML}`,
      ).toBe(true)
      continue
    }
    if (isFile) {
      const p = a.getAttribute('data-path') ?? ''
      // file-link 的 path 不得以 URL 结构起头（区间互斥的输出面投影，I4b）
      expect(
        URLISH_HEAD_RE.test(p),
        `file-link path is URL-ish seed=${ctx.seed} path=${JSON.stringify(p)} in=${JSON.stringify(ctx.input)}`,
      ).toBe(false)
      expect(p.length, `empty data-path seed=${ctx.seed} in=${JSON.stringify(ctx.input)}`).toBeGreaterThan(0)
    } else {
      // 外链 href 必带 scheme（I9）+ target/rel 契约（I10）
      expect(
        href,
        `ext link without scheme seed=${ctx.seed} href=${JSON.stringify(href)} in=${JSON.stringify(ctx.input)}`,
      ).toMatch(/^[a-z][a-z0-9+.-]*:/i)
      expect(a.getAttribute('target'), `ext target seed=${ctx.seed} in=${JSON.stringify(ctx.input)}`).toBe('_blank')
      const rel = a.getAttribute('rel') ?? ''
      expect(rel, `ext rel seed=${ctx.seed} in=${JSON.stringify(ctx.input)}`).toContain('noopener')
      expect(rel, `ext rel noreferrer seed=${ctx.seed} in=${JSON.stringify(ctx.input)}`).toContain('noreferrer')
    }
  }
}

describe('链接识别黑盒不变量（确定性 fuzz 固化）', () => {
  it('管线输出：无死锚/无嵌套锚/外链带 scheme 与 target+rel/file-link 不落 URL 结构段', () => {
    const rnd = lcg(20261228)
    let checked = 0
    for (let i = 0; i < 900; i++) {
      const input = gen(rnd)
      checkOutputHtml(renderMarkdownHtml(input), { seed: i, input })
      checked++
    }
    expect(checked).toBe(900)
  })

  it('同种子同输入：输出确定可复现（防隐藏状态泄漏）', () => {
    const a = gen(lcg(7))
    const b = gen(lcg(7))
    expect(a).toBe(b)
    for (let i = 0; i < 50; i++) {
      const input = gen(lcg(100 + i))
      expect(renderMarkdownHtml(input)).toBe(renderMarkdownHtml(input))
    }
  })
})
