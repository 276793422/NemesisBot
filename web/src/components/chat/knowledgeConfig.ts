/**
 * 知识库配置编辑共享逻辑（天工系统，2026-12-04 抽取）。
 *
 * 消费方：KnowledgeSettingsModal.vue（聊天资源窗弹窗）+ TiangongView.vue
 * 【配对】TAB——两处 UI 同真相源：同一份 knowledge.get/set 配置 +
 * 同一套校验/透传逻辑（单一真相源纪律；抹键回归 B2 的逻辑面收口，
 * 两处各自手写保存载荷 = 抹键类缺陷的双头漂移温床）。
 *
 * 程序不理解「知识库」：这里只编辑一份声明式配置（总开关 + code_root/
 * info_root 配对 + 注入模式），保存后后端机械执行（TIANGONG 存在性声明
 * 注入 + read/write/edit/multiedit 路径重定向），语义由 LLM 从声明与
 * TIANGONG 内容获得。
 */

export interface KnowledgePair {
  code_root: string
  info_root: string
  tiangong_load: string
}

export interface KnowledgeConfigFront {
  enabled: boolean
  pairs: KnowledgePair[]
  /** 既有配置中的其余键（typed `tiangong` 段等）原样透传。保存时必须
   *  spread 回传：knowledge.set 走 typed 整档保存，只裁 enabled/pairs
   *  两键——漏透传 = tiangong 段被静默抹除（B2 修复，回归测试钉住）。 */
  tiangong?: unknown
}

/** 绝对路径形态：Windows 盘符或 POSIX 根（仅形态校验，存在性/重叠由
 *  后端 validate_knowledge_config 权威判定）。 */
export function isAbsolutePath(p: string): boolean {
  return /^[A-Za-z]:[\\/]/.test(p) || p.startsWith('/')
}

/** 有效配对：两路径都填且都是绝对路径形态。 */
export function isPairValid(p: KnowledgePair): boolean {
  return !!p.code_root.trim() && !!p.info_root.trim()
    && isAbsolutePath(p.code_root.trim()) && isAbsolutePath(p.info_root.trim())
}

/** 后端原始 pairs → 编辑行（缺字段兜底 + 注入模式归一）。 */
export function normalizePairRows(raw: KnowledgePair[] | undefined): KnowledgePair[] {
  return (raw ?? []).map(p => ({
    code_root: p.code_root ?? '',
    info_root: p.info_root ?? '',
    tiangong_load: p.tiangong_load === 'full' ? 'full' : 'pointer',
  }))
}

/** 保存前形态校验（后端 validate 是权威，这里先拦明显残缺降低往返）。
 *  返回错误文案；'' = 通过。 */
export function validatePairRows(pairs: KnowledgePair[]): string {
  for (let i = 0; i < pairs.length; i++) {
    const p = pairs[i]
    if (!p.code_root.trim() && !p.info_root.trim()) continue // 空行跳过（保存时剔除）
    if (!isAbsolutePath(p.code_root.trim()) || !isAbsolutePath(p.info_root.trim())) {
      return `配对 ${i + 1}：项目目录与知识库目录都必须是绝对路径（如 C:\\works\\proj 或 /home/me/kb）`
    }
  }
  return ''
}

/** 保存载荷的配对行归一：空行剔除 + trim + 注入模式归一。保存载荷与
 *  TiangongView 的「未保存修改」判定共用同一函数——判定与落盘同构
 *  （空行/首尾空白/模式拼写归一不算未保存修改，两处各写一份 = 判定
 *  与落盘漂移后「明明没改却打关」或「改了却不拦」）。 */
export function savedPairRows(pairs: KnowledgePair[]): KnowledgePair[] {
  return pairs
    .filter(p => p.code_root.trim() || p.info_root.trim())
    .map(p => ({
      code_root: p.code_root.trim(),
      info_root: p.info_root.trim(),
      tiangong_load: p.tiangong_load === 'full' ? 'full' : 'pointer',
    }))
}

/** 保存载荷构造：行归一（savedPairRows）+ spread 既有配置（其余键原样透传）。 */
export function buildSavedConfig(
  config: KnowledgeConfigFront,
  enabled: boolean,
  pairs: KnowledgePair[],
): KnowledgeConfigFront {
  return { ...config, enabled, pairs: savedPairRows(pairs) }
}

/** knowledge.set 落盘。作用域路由（2026-12-07 发现①作用域错配修复）：
 *  projectId 非空 = 项目作用域（`project_id` 显式臂——天工页按项目写
 *  各自项目镜像 home 域配置）；否则按 sessionId（空串 = 主域）。
 *  返回合并后配置供 saved 事件/父组件原位刷新。 */
export async function saveKnowledgeConfig(
  request: (m: string, c: string, d?: unknown) => Promise<any>,
  sessionId: string,
  config: KnowledgeConfigFront,
  enabled: boolean,
  pairs: KnowledgePair[],
  projectId?: string,
): Promise<KnowledgeConfigFront> {
  const merged = buildSavedConfig(config, enabled, pairs)
  await request('knowledge', 'set', {
    session_id: projectId ? '' : sessionId || '',
    project_id: projectId || undefined,
    config: merged,
  })
  return merged
}
