// BUG-20261218-006：读失败错误态组合函数——rejection 归一 + 失败持久化 +
// 重试清除。
import { describe, it, expect } from 'vitest'
import { errMsg, useLoadError } from '../useLoadError'

describe('errMsg', () => {
  it('字符串原样透传（useWSAPI request 的 rejection 形态）', () => {
    expect(errMsg('timeout: security.config.get')).toBe('timeout: security.config.get')
  })

  it('Error 取 message', () => {
    expect(errMsg(new Error('boom'))).toBe('boom')
  })

  it('空值不返回空串（空串 = 「无错误」哨兵，会被误判成功）', () => {
    expect(errMsg(null)).not.toBe('')
    expect(errMsg(undefined)).not.toBe('')
    expect(errMsg('')).not.toBe('')
  })

  it('对象形态取 message，无 message 回落 JSON', () => {
    expect(errMsg({ message: 'm' })).toBe('m')
    expect(errMsg({ code: 7 })).toBe('{"code":7}')
  })
})

describe('useLoadError', () => {
  it('成功：无错误、值透传', async () => {
    const { error, failed, run } = useLoadError()
    const v = await run(async () => 42)
    expect(v).toBe(42)
    expect(error.value).toBe('')
    expect(failed.value).toBe(false)
  })

  it('失败：错误持久化 + 返回 undefined（不抛出）', async () => {
    const { error, failed, run } = useLoadError()
    const v = await run(async () => {
      throw 'connection lost: websocket disconnected'
    })
    expect(v).toBeUndefined()
    expect(error.value).toBe('connection lost: websocket disconnected')
    expect(failed.value).toBe(true)
  })

  it('重试成功清除错误态', async () => {
    const { error, failed, run } = useLoadError()
    await run(async () => {
      throw 'timeout: x.y'
    })
    expect(failed.value).toBe(true)
    await run(async () => 'ok')
    expect(failed.value).toBe(false)
    expect(error.value).toBe('')
  })

  it('成功值合法为 null 时不置错误（空值 ≠ 失败）', async () => {
    const { failed, run } = useLoadError()
    const v = await run(async () => null)
    expect(v).toBeNull()
    expect(failed.value).toBe(false)
  })

  it('重试在飞期间保持错误态（失败基底上不得短暂重开编辑面）', async () => {
    const { error, failed, run } = useLoadError()
    await run(async () => {
      throw 'timeout: x.y'
    })
    expect(failed.value).toBe(true)
    let release!: (v: string) => void
    const inFlight = run(
      () =>
        new Promise<string>((resolve) => {
          release = resolve
        }),
    )
    // 重试已发出、响应未回：错误态仍在（此时编辑面不得重开）
    await Promise.resolve()
    expect(failed.value).toBe(true)
    expect(error.value).toBe('timeout: x.y')
    release('ok')
    expect(await inFlight).toBe('ok')
    expect(failed.value).toBe(false)
    expect(error.value).toBe('')
  })

  it('重试再次失败：错误态保持且换成最新原因', async () => {
    const { error, failed, run } = useLoadError()
    await run(async () => {
      throw 'timeout: x.y'
    })
    const v = await run(async () => {
      throw 'connection lost: websocket disconnected'
    })
    expect(v).toBeUndefined()
    expect(failed.value).toBe(true)
    expect(error.value).toBe('connection lost: websocket disconnected')
  })
})
