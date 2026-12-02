import { useAuthStore } from '../stores/auth'
import { appBase } from '../lib/appBase'

/**
 * 配置备份传输面（2026-12-03 off 档批后补）：备份 zip 上传（config.import
 * 的浏览器通道）+ 导出包下载取件。
 *
 * 协议：
 * - `POST /api/upload/config-zip?name=<原始文件名>`（raw body，`X-Auth-Token`
 *   同 Dashboard 约定），返回 `{id, path, size}`——`path` 是服务器上的绝对
 *   路径，直接喂 WSAPI `config.import {path}`。
 * - `GET /api/config/export/download?name=<file_name>`（config.export 响应
 *   的 `file_name`），带鉴权头走 fetch → blob → a[download] 存盘。
 *
 * 后端校验（.zip 扩展名 / 64MB 上限 / ZIP magic）是真相源；这里的前置校验
 * 只为即时 UX 反馈。
 */

/** 与后端 CONFIG_ZIP_MAX_BYTES 一致的上限（64MB = 导入整包 cap）。 */
export const CONFIG_ZIP_MAX_BYTES = 64 * 1024 * 1024

export interface UploadedZip {
  id: string
  path: string
  size: number
}

function backendBase(): string {
  // 与 useImageUpload.backendBase 同源：desktop 内嵌窗口走注入的后端地址。
  const backend = (window as any).__DASHBOARD_BACKEND__
  if (backend) return 'http://' + backend
  // 经桥远程访问时页面在 `/d/<node_id>/` 子路径下（appBase 读 <base>）。
  return window.location.origin + appBase()
}

/** 前置校验：返回错误文案；null = 通过（后端仍会再验一遍）。 */
export function validateConfigZip(file: File): string | null {
  if (!file.name.toLowerCase().endsWith('.zip')) {
    return `仅支持 .zip 配置包：${file.name}`
  }
  if (file.size > CONFIG_ZIP_MAX_BYTES) {
    return `配置包超过 64MB 上限：${file.name}`
  }
  return null
}

/** 上传配置备份 zip，成功返回 `{id, path, size}`。 */
export async function uploadConfigZip(file: File): Promise<UploadedZip> {
  const invalid = validateConfigZip(file)
  if (invalid) throw new Error(invalid)
  const auth = useAuthStore()
  const resp = await fetch(
    `${backendBase()}/api/upload/config-zip?name=${encodeURIComponent(file.name)}`,
    { method: 'POST', headers: { 'X-Auth-Token': auth.token }, body: file },
  )
  if (!resp.ok) {
    throw new Error(`配置包上传失败：${await errorDetail(resp)}`)
  }
  return resp.json()
}

/** 下载导出包：fetch 带 X-Auth-Token → blob → a[download] 触发存盘
 *  （自定义 header 不能走 <a href> 直链，blob 中转是标准做法）。 */
export async function downloadConfigExport(name: string): Promise<void> {
  const auth = useAuthStore()
  const url = `${backendBase()}/api/config/export/download?name=${encodeURIComponent(name)}`
  const resp = await fetch(url, { headers: { 'X-Auth-Token': auth.token } })
  if (!resp.ok) {
    throw new Error(`下载失败：${await errorDetail(resp)}`)
  }
  const blob = await resp.blob()
  const objUrl = URL.createObjectURL(blob)
  const a = document.createElement('a')
  a.href = objUrl
  a.download = name
  document.body.appendChild(a)
  a.click()
  a.remove()
  URL.revokeObjectURL(objUrl)
}

/** 错误体 JSON 解析降级 HTTP 状态码文案（与 useImageUpload 同款）。 */
async function errorDetail(resp: Response): Promise<string> {
  try {
    const j = await resp.json()
    if (j?.message) return j.message
    if (j?.error) return j.error
  } catch {
    // 非 JSON 错误体，保留 HTTP 状态码文案
  }
  return `HTTP ${resp.status}`
}
