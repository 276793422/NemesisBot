/**
 * e2e/gateway-supervisor.mjs — gateway 拥有者进程（e2e 专用）。
 *
 * 为什么存在：Playwright worker 进程在 Windows 上带 job object 清理语义，
 * spec 内直接 spawn 的 gateway 会在 worker 回收（文件边界）时被连带杀掉
 * （实录：project-history 重启后 gateway 恰在下一 spec 开始时消失，
 * ERR_CONNECTION_REFUSED 三连）。global-setup（主 runner 血统）拉起的
 * 进程实证活过整个 suite——所以 gateway 的 spawn 权收归本 supervisor
 * （也由 global-setup 拉起），spec 内重启走 HTTP 请求本进程执行。
 *
 * API：
 *   GET  /health   → 200 {gatewayPid}
 *   POST /restart  → 杀旧 gateway → 等端口释放 → 起新 gateway → 等
 *                    gateway health OK → 更新 state 文件 → 200 {pid}
 *                    （失败 500 + gateway 日志尾，失败信息自带现场）
 *
 * gateway PID 每次变更都回写 e2e-state.json（teardown 按它收尾）。
 */
import { spawn, spawnSync } from 'node:child_process'
import fs from 'node:fs'
import http from 'node:http'
import net from 'node:net'
import path from 'node:path'

const args = process.argv.slice(2)
function argOf(name, fallback) {
  const i = args.indexOf(name)
  return i >= 0 && i + 1 < args.length ? args[i + 1] : fallback
}

const PORT = Number(argOf('--port', '18902'))
const BIN = argOf('--bin')
const HOME = argOf('--home')
const STATE_FILE = argOf('--state')
const LOG_FILE = argOf('--log')
const HEALTH_URL = argOf('--health-url')
const WEB_PORT = Number(argOf('--web-port', '0'))

if (!BIN || !HOME || !STATE_FILE || !HEALTH_URL) {
  console.error('[gateway-supervisor] 缺参数：--bin/--home/--state/--health-url 必填')
  process.exit(1)
}

const HEALTH_PORT = Number(new URL(HEALTH_URL).port)

const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

// 端口可 bind 探测（TIME_WAIT 容忍，2026-11-07 充分测试战役加固）。
// taskkill 后服务端套接字内核滞留 ~46-60s；gateway 的 web server 撞 busy
// 会静默 bump +1（bind_with_port_walk，端口漂移让后续断言全空）而 health
// server 无走查 = bind 失败即启动死亡。spawn 前等两个端口都能以临时 socket
// bind 成功（bind 即关——listener 关闭不产生 TIME_WAIT），把「端口就绪」
// 从猜测变成确定性前提。覆盖两个场景：initial spawn（零间隙链式 invocation，
// 上一轮 teardown 刚 taskkill）与 /restart（mid-run 断线重连 spec）。
function probeBind(port) {
  return new Promise((resolve) => {
    const srv = net.createServer()
    srv.once('error', () => resolve(false))
    srv.listen(port, '127.0.0.1', () => {
      srv.close(() => resolve(true))
    })
  })
}

async function portsBindable(deadlineMs) {
  if (!WEB_PORT) return true // 未传 --web-port（旧行为兼容）：跳过探测
  const deadline = Date.now() + deadlineMs
  for (;;) {
    const ok = (await probeBind(WEB_PORT)) && (await probeBind(HEALTH_PORT))
    if (ok) return true
    if (Date.now() > deadline) return false
    await sleep(500)
  }
}

let gatewayProc = null

function readState() {
  try {
    return JSON.parse(fs.readFileSync(STATE_FILE, 'utf-8'))
  } catch {
    return {}
  }
}

function writeState(patch) {
  const state = { ...readState(), ...patch }
  fs.writeFileSync(STATE_FILE, JSON.stringify(state, null, 2))
}

function killGateway() {
  if (!gatewayProc || !gatewayProc.pid || gatewayProc.exitCode !== null) return
  if (process.platform === 'win32') {
    spawnSync('taskkill', ['/F', '/T', '/PID', String(gatewayProc.pid)], { stdio: 'ignore' })
  } else {
    try {
      gatewayProc.kill('SIGKILL')
    } catch {
      /* ignore */
    }
  }
  gatewayProc = null
}

async function gatewayGone(deadlineMs) {
  const deadline = Date.now() + deadlineMs
  for (;;) {
    let alive = true
    try {
      const res = await fetch(HEALTH_URL)
      alive = res.ok
    } catch {
      alive = false
    }
    if (!alive) return true
    if (Date.now() > deadline) return false
    await sleep(300)
  }
}

async function gatewayReady(deadlineMs) {
  const deadline = Date.now() + deadlineMs
  for (;;) {
    try {
      const res = await fetch(HEALTH_URL)
      if (res.ok) return true
    } catch {
      /* 未就绪 */
    }
    if (Date.now() > deadline) return false
    await sleep(500)
  }
}

function spawnGateway() {
  fs.mkdirSync(HOME, { recursive: true })
  const out = fs.openSync(LOG_FILE, 'a')
  // 桌宠通道隔离（channels.desktoppet 缺省开，2026-12-25）：playwright 拉起的
  // gateway 不得连上本机真实桌宠（上行广播各收一份/回复各写一份）——注入
  // 指向不存在路径的私有端口文件落点（与 test-harness::isolate_desktop_pet_port_file
  // 同款纪律；执行体侧壳配置的 NEMESIS_DESKTOPPET_PORT_FILE 是另一个 env，
  // 测试 gateway 不装载插件壳，无需同值）。
  const env = {
    ...process.env,
    DESKTOP_PET_PORT_FILE: path.join(HOME, 'desktop-pet.port.isolated'),
  }
  const child = spawn(BIN, ['gateway', '--local'], {
    cwd: HOME,
    env,
    stdio: ['ignore', out, out],
  })
  // 闭包捕获 child：旧实例的 exit 事件晚于新实例 spawn 到达时不得误清新句柄
  child.on('exit', (code) => {
    console.error(`[gateway-supervisor] gateway 进程退出（code=${code}）`)
    if (gatewayProc === child) gatewayProc = null
  })
  // spawn 本身失败（bin 消失/ENOENT）：无人监听 error 事件 = supervisor 整个崩掉
  child.on('error', (err) => {
    console.error(`[gateway-supervisor] gateway spawn 失败: ${err}`)
    if (gatewayProc === child) gatewayProc = null
  })
  gatewayProc = child
  writeState({ gatewayPid: child.pid ?? null })
  return child.pid
}

function logTail(lines = 40) {
  try {
    return fs.readFileSync(LOG_FILE, 'utf-8').split(/\r?\n/).slice(-lines).join('\n')
  } catch {
    return '<无日志>'
  }
}

async function restart() {
  killGateway()
  // 端口释放确认：web server 撞 busy 会静默 bump +1，端口漂移让后续断言全空
  if (!(await gatewayGone(15_000))) {
    throw new Error('旧 gateway 15s 未退出（端口未释放，web 端口可能漂移）')
  }
  // TIME_WAIT 容忍 + spawn 验证重试（≤3 次）：health bind 撞 TIME_WAIT 会
  // 让 gateway 启动即退，gatewayReady 永不满足——重杀重等重 spawn，不把
  // 级联失败直接抛给测试。
  let lastErr = ''
  for (let attempt = 1; attempt <= 3; attempt++) {
    if (!(await portsBindable(60_000))) {
      lastErr = `端口 ${WEB_PORT}/${HEALTH_PORT} 60s 不可 bind（TIME_WAIT 未退）`
      console.error(`[gateway-supervisor] restart 第 ${attempt} 次尝试失败：${lastErr}`)
      continue
    }
    const pid = spawnGateway()
    if (await gatewayReady(90_000)) return pid
    lastErr = `gateway 重启后 90s 未就绪（pid=${pid}）`
    console.error(`[gateway-supervisor] restart 第 ${attempt} 次尝试失败：${lastErr}\n--- gateway log tail ---\n${logTail()}`)
    killGateway()
  }
  throw new Error(`restart 三次尝试全败：${lastErr}\n--- gateway log tail ---\n${logTail()}`)
}

const server = http.createServer((req, res) => {
  const respond = (code, body) => {
    res.writeHead(code, { 'content-type': 'application/json' })
    res.end(JSON.stringify(body))
  }
  if (req.method === 'GET' && req.url === '/health') {
    respond(200, { ok: true, gatewayPid: gatewayProc?.pid ?? null })
    return
  }
  if (req.method === 'POST' && req.url === '/restart') {
    restart()
      .then((pid) => respond(200, { ok: true, pid }))
      .catch((e) => respond(500, { ok: false, error: String(e?.message ?? e) }))
    return
  }
  respond(404, { ok: false, error: 'not found' })
})

// 启动即拉起首个 gateway（global-setup 不再直接持有 gateway）。零间隙链式
// invocation 时上一轮 gateway 可能刚被 teardown taskkill（TIME_WAIT 滞留）——
// 先等端口可 bind 再 spawn；listener 先起（supervisor /health 恒可达，
// global-setup 的 waitHttp 不被端口等待窗口拖爆）。
;(async () => {
  if (!(await portsBindable(60_000))) {
    console.error('[gateway-supervisor] 初始 spawn：端口 60s 未就绪，仍尝试 spawn')
  }
  spawnGateway()
})()
server.listen(PORT, '127.0.0.1', () => {
  console.log(`[gateway-supervisor] listening on 127.0.0.1:${PORT} (gateway pid=${gatewayProc?.pid ?? '?'})`)
})

process.on('SIGTERM', () => {
  killGateway()
  server.close()
  process.exit(0)
})
process.on('SIGINT', () => {
  killGateway()
  process.exit(0)
})
