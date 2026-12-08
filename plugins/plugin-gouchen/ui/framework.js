/* ============================================================
 * 勾陈上宫天皇大帝系统 · UI 框架运行时（GCUI）
 *
 * 框架职责（宿主 PluginUiShell 只画导航 + 拉 iframe，页面内一切归本框架）：
 *   1. 桥接引导：npui-ready 握手 → npui-ticket → 一次性票据兑换作用域
 *      凭据 → WS 作用域会话（plugins.native 直调）+ 每插件 SSE 事件流；
 *      四步全程亮灯自证（顶栏状态灯），失败诚实标红不假装成功。断线自愈
 *      （指数退避重连 / 凭据失效自动换票 / 心跳裁定半开连接 / 预算耗尽
 *      转终止态）见「桥接引导」节的三条不变量。
 *   2. 分区路由：location.hash `#/<分区id>` → 渲染器（宿主每次分区切换
 *      重载 iframe，页面间无共享运行时——职责边界的一部分）。
 *      P1 批次 D 版面：home/overview 独立 + WEB 方向组四枚（web_detect
 *      活体）+ 防守独立组八项（灰置占位）+ settings。灰置分区渲染占位
 *      说明卡带里程碑注记（宿主 shell 零 diff，不在导航上做灰）。
 *   3. 主题解析：?theme= 查询参数（宿主下发）> prefers-color-scheme 兜底。
 *   4. 微型 DOM 工具 + 分区渲染器注册表（SECTIONS——新增分区 = 加渲染器
 *      + manifest 声明，框架机制不动）。
 *
 * 工具直调数据面：plugins.native.call {plugin, tool:'action'|'defense', args}
 * （双工具分区纪律——call/dcall 首参是子动作名并入 args.action；作用域会话
 * 只可绑定自身插件；操作安全闸全在宿主框架后端——审批/审计/estop 不经页面）。
 * 页面实时性（P1）：数据桥轮询 + native_tool.finished 零内容体事件投影
 * （宿主 EventHub 无插件发布槽——P1 不做插件侧 SSE 发布）。
 * ============================================================ */
(function () {
  'use strict';

  var PLUGIN = 'plugin_gouchen';
  // 页面品牌名（宿主 shell 导航头 / 侧栏入口走 manifest title——同一真相源
  // 在插件 lib.rs UI_MANIFEST_JSON；此处只管页面顶栏自绘部分）。
  var TITLE = '勾陈上宫天皇大帝系统';

  // ------------------------------------------------------------------
  // 主题解析
  // ------------------------------------------------------------------

  function resolveTheme() {
    try {
      var m = location.search.match(/[?&]theme=(light|dark)/);
      if (m) return m[1];
    } catch (e) { /* ignore */ }
    if (window.matchMedia && window.matchMedia('(prefers-color-scheme: light)').matches) {
      return 'light';
    }
    return 'dark';
  }

  function applyTheme() {
    document.documentElement.setAttribute('data-theme', resolveTheme());
  }

  // ------------------------------------------------------------------
  // 微型 DOM 工具
  // ------------------------------------------------------------------

  function h(tag, attrs, kids) {
    var el = document.createElement(tag);
    if (attrs) {
      Object.keys(attrs).forEach(function (k) {
        var v = attrs[k];
        if (v === null || v === undefined) return;
        if (k === 'class') el.className = v;
        else if (k === 'text') el.textContent = v;
        else if (k.slice(0, 2) === 'on') el.addEventListener(k.slice(2), v);
        else el.setAttribute(k, v);
      });
    }
    (kids || []).forEach(function (c) { el.appendChild(c); });
    return el;
  }

  function clear(el) { while (el.firstChild) el.removeChild(el.firstChild); }

  function fmtUptime(secs) {
    if (secs === null || secs === undefined) return '—';
    var d = Math.floor(secs / 86400), hh = Math.floor((secs % 86400) / 3600),
        mm = Math.floor((secs % 3600) / 60), ss = secs % 60;
    var p = function (n) { return (n < 10 ? '0' : '') + n; };
    return (d ? d + '天 ' : '') + p(hh) + ':' + p(mm) + ':' + p(ss);
  }

  function fmtTs(ms) {
    try {
      var t = new Date(ms);
      var p = function (n) { return (n < 10 ? '0' : '') + n; };
      return p(t.getHours()) + ':' + p(t.getMinutes()) + ':' + p(t.getSeconds());
    } catch (e) { return String(ms); }
  }

  function badge(text, cls) {
    return h('span', { class: 'gc-badge ' + (cls || ''), text: text });
  }

  // ------------------------------------------------------------------
  // 桥接引导（四步自证链）
  // ------------------------------------------------------------------

  var bridge = {
    phase: 'boot',        // 最近一次步进（boot → handshake → exchanged → ws → sse）——信息性，不作状态裁决
    credential: null,
    ticketed: false,      // 本轮握手是否已收到票据（票据灯与兑换灯分开如实亮）
    ws: null,
    wsReady: false,
    wsReadyAt: 0,         // 会话建立时刻（退避归零判据：稳住 STABLE_MS 才算健康连接）
    wsLastRx: 0,          // 会话最近收帧时刻（半开连接裁定的依据）
    sseReady: false,
    sseReadyAt: 0,
    sseLastRx: 0,         // 事件流最近收块时刻（保活注释 15s 一拍——静默超时判死）
    sseLastId: 0,
    eventCount: 0,
    whoami: null,         // 作用域自证结果 {plugin, scope}
    failReason: null,     // 终止态病因（恢复预算耗尽；非空 = 已停止自动重试）
    recover: null,        // 自愈中病因（非空 = 正在恢复；会话 + 事件流双就绪即清空）
  };

  // 监听器双作用域：bridge/event = 壳级（随文档常驻）；sbridge/sevent =
  // 分区级——renderSection 每次分区切换清空。页内分区导航（GCUI.navigate
  // 契约）下不再整页重载，若分区监听不随切随清，旧分区闭包会跨分区积累
  // （每切一次多挂一批，SSE 事件越派越慢 = 切换越用越卡的根因）。
  // 注册落哪个作用域由 sectionScope 活动旗决定（onBridge/onEvent 处）。
  var listeners = { bridge: [], event: [], sbridge: [], sevent: [] };
  var sectionScope = false;
  function emit(kind, payload) {
    listeners[kind].forEach(function (fn) {
      try { fn(payload); } catch (e) { /* 渲染器异常不拖垮框架 */ }
    });
    listeners['s' + kind].forEach(function (fn) {
      try { fn(payload); } catch (e) { /* 渲染器异常不拖垮框架 */ }
    });
  }

  function step(name, state) {
    // state: wait | ok | fail
    bridge.phase = name;
    emit('bridge', { step: name, state: state });
  }

  // 恢复参数（桥接自愈的三条不变量——2026-12-08 重写的裁决依据；此前实现
  // 「设计注释里有重连、代码里没有」：WS 只在就绪后掉线时重试一次（固定
  // 3s）、SSE 断了不重连、凭据失效没有重新要票的路 → 网关任何一次重启，所有
  // 开着的页签永久失联，只能手刷）：
  //   ① 顶栏状态灯如实反映传输态——连接死了不许亮绿灯（半开连接靠心跳
  //      应答裁定，不靠灯猜）；
  //   ② 常驻页签自愈：网关重启 / 网络抖动 / 睡眠唤醒后，无需手刷回到
  //      「会话 + 事件流双就绪」，分区数据随 ws ok 步进自动重拉；
  //   ③ 恢复链自身不得成为风暴源：每条传输单飞（旧连接先拆再连新的、
  //      迟到回调一律按 owner 判废）、指数退避封顶、稳住 STABLE_MS 才归零
  //      退避（连上即断的抖动连接持续退避）、要票有预算有节流地板、预算
  //      耗尽诚实转终止态（红灯 + 重试钮），不无限循环。
  // 凭据事实（服务端 plugins_ui.rs）：凭据注册表在网关进程内存、12h 绝对
  // TTL，且只在 WS 首帧 auth 与 SSE 连接两处校验（已建立的会话/流不复验）
  // ——所以不做定时预续换：活着的连接到不了期，真掉线重连时 auth_err /
  // 401 触发重新要票即可。
  var HS_INTERVAL = 500;          // 要票重拍间隔
  var HS_MAX_TRIES = 240;         // 单轮要票预算（~120s 宿主 shell 无应答 = 终止）
  var HS_MAX_FAILS = 8;           // 一段恢复内连续失败上限（兑换被拒 / 新凭据再被拒）
  var HS_ROUND_GAP = 2000;        // 两轮要票的最小间隔（节流地板，逐轮翻倍）
  var HS_GAP_MAX = 10000;
  var BACKOFF_MIN = 1000;         // WS / SSE 重连首拍退避
  var BACKOFF_MAX = 10000;        // 退避封顶
  var STABLE_MS = 30000;          // 连接稳住多久才算健康（此后掉线退避才归零）
  var CONNECT_TIMEOUT_MS = 15000; // 连接看门狗（WS 未认证 / fetch 无响应头 / 流首块未到）
  var HB_INTERVAL = 30000;        // 会话心跳间隔
  var HB_MIN_GAP = 5000;          // 两次心跳探针的最小间隔（回前台补拍限频）
  var PROBE_GRACE_MS = 10000;     // 心跳应答宽限
  var SSE_STALE_MS = 90000;       // 事件流静默判死（服务端保活注释 15s 一拍——连丢 6 拍）

  // ---- 第 1 步：向宿主 shell 要票据 ----
  // iframe 发起——防票据早于页面就绪丢失。握手可重入（凭据失效时回本步
  // 重走），三条纪律：单飞（同一时刻只有一轮）、有预算（单轮无应答 +
  // 连续失败上限 → 诚实转终止态，不无限要票）、有节流地板（轮与轮之间
  // ≥ HS_ROUND_GAP 且逐轮翻倍——即使服务端刚签的凭据转头就拒也打不满）。
  var hsTimer = null;       // 轮内重拍定时器
  var hsDelayTimer = null;  // 轮间节流定时器
  var hsTries = 0;
  var hsFails = 0;          // 一段恢复内连续失败轮数（双就绪归零）
  var hsLastRound = 0;
  var hsGap = HS_ROUND_GAP;
  var hostListenerOn = false;

  function hsRunning() { return hsTimer !== null || hsDelayTimer !== null; }

  function postReady() {
    parent.postMessage({ type: 'npui-ready', plugin: PLUGIN }, location.origin);
  }

  function stopHandshake() {
    if (hsTimer !== null) { clearInterval(hsTimer); hsTimer = null; }
    if (hsDelayTimer !== null) { clearTimeout(hsDelayTimer); hsDelayTimer = null; }
  }

  function handshakeGiveUp(msg) {
    stopHandshake();
    bridge.recover = null;
    bridge.failReason = msg + '——已停止自动重试（点「重试」或刷新页面）';
    emit('bridge', { step: 'recover', state: 'fail', reason: bridge.failReason });
  }

  // fresh = 人工重试 / 回前台自动重试：失败预算重置。
  function startHandshake(fresh) {
    if (hsRunning()) return;
    if (!hostListenerOn) {
      // 收帧监听随文档只挂一次（重入握手不重复挂）。
      hostListenerOn = true;
      window.addEventListener('message', onHostMessage);
    }
    if (fresh) { hsFails = 0; hsGap = HS_ROUND_GAP; }
    bridge.failReason = null;
    step('handshake', 'wait');
    var begin = function () {
      hsDelayTimer = null;
      hsTries = 0;
      hsLastRound = Date.now();
      // 首拍立即——setInterval 首拍要等满 500ms，整段票据握手白等半秒
      //（重载路径首载体感的主项之一）。
      postReady();
      hsTimer = setInterval(function () {
        postReady();
        if (++hsTries >= HS_MAX_TRIES) {
          handshakeGiveUp('要票超时（宿主 shell ' + Math.round(HS_MAX_TRIES * HS_INTERVAL / 1000) + 's 未应答）');
        }
      }, HS_INTERVAL);
    };
    var wait = Math.max(0, hsGap - (Date.now() - hsLastRound));
    if (wait > 0) hsDelayTimer = setTimeout(begin, wait);
    else begin();
  }

  function onHostMessage(ev) {
    // 只认宿主 shell（父窗口）且同源：同源兄弟 iframe（别的插件页）持
    // frames[] 引用也能往本窗口 postMessage——伪造票据轻则让本页拿去兑换
    // 被拒（票据与插件绑定，换不出凭据）、重则握手被打断。
    if (ev.source !== parent || ev.origin !== location.origin) return;
    var d = ev.data || {};
    if (d.type !== 'npui-ticket') return;
    // 无要票在途 / 轮间节流中 = 迟到或重复票据（宿主对每次 npui-ready 都回
    // 一张、票据 60s TTL）：丢弃——拿它兑换会把活连接拆掉重来。
    if (hsTimer === null) return;
    stopHandshake();
    bridge.ticketed = true;
    exchange(String(d.ticket || ''));
  }

  // ---- 第 2 步：一次性票据兑换作用域凭据（60s TTL 票据，兑换后即作废）----
  // 失败不再终止：票据过期 / 网关重启（票据与凭据同在网关进程内存）都会
  // 让一张票作废——回握手再要（预算内）。
  function exchange(ticket) {
    fetchWithWatchdog('/api/plugins/' + PLUGIN + '/ui/exchange', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ ticket: ticket }),
    }).then(function (r) {
      if (!r.ok) throw new Error('HTTP ' + r.status);
      return r.json();
    }).then(function (j) {
      if (!j || !j.credential) throw new Error('兑换响应缺凭据');
      adoptCredential(String(j.credential));
    }).catch(function (e) {
      recoverFailed('票据兑换失败: ' + errText(e));
    });
  }

  // 新凭据落位：旧传输先拆后连新的——旧 SSE 流不拆 = 新旧双流对同一事件
  // 重复派发；在途请求全部落败（应答回不到新连接，留着只会白等 15s 超时）。
  function adoptCredential(cred) {
    teardownTransports();
    bridge.credential = cred;
    wsBackoff = BACKOFF_MIN;
    sseBackoff = BACKOFF_MIN;
    step('exchanged', 'ok');
    wsConnect(cred);
    sseConnect(cred);
  }

  // 要票/换票链上的一次失败（兑换被拒 / 刚换的凭据又被拒）：计入预算，
  // 预算内回握手重试（轮间隔翻倍），耗尽即终止态。
  function recoverFailed(msg) {
    hsFails += 1;
    if (hsFails >= HS_MAX_FAILS) { handshakeGiveUp(msg); return; }
    hsGap = Math.min(hsGap * 2, HS_GAP_MAX);
    setRecover(msg);
    startHandshake(false);
  }

  // 凭据失效（WS auth_err / SSE 401）：拆传输、丢旧凭据、回握手重新要票。
  function rehandshake(reason) {
    teardownTransports();
    bridge.credential = null;
    bridge.whoami = null;
    bridge.ticketed = false;
    recoverFailed(reason);
  }

  function setRecover(reason) {
    bridge.recover = reason;
    emit('bridge', { step: 'recover', state: 'wait', reason: reason });
  }

  // 双就绪 = 恢复完成：清自愈病因、恢复预算归零。
  function maybeRecovered() {
    if (!bridge.wsReady || !bridge.sseReady) return;
    hsFails = 0;
    hsGap = HS_ROUND_GAP;
    if (bridge.recover !== null) {
      bridge.recover = null;
      emit('bridge', { step: 'recovered', state: 'ok' });
    }
  }

  // 带连接看门狗的 fetch：CONNECT_TIMEOUT_MS 内无响应头 = 按连接失败处理
  //（网关挂起 / 黑洞路由下 fetch 可能长时间不落定——没有看门狗 = 恢复链
  // 自己卡死在半路）。响应头一到即撤看门狗（SSE 长流不受限）。
  function fetchWithWatchdog(url, opts) {
    var o = {};
    Object.keys(opts || {}).forEach(function (k) { o[k] = opts[k]; });
    var timer = null;
    if (typeof AbortController !== 'undefined') {
      var ctl = new AbortController();
      o.signal = ctl.signal;
      timer = setTimeout(function () { ctl.abort(); }, CONNECT_TIMEOUT_MS);
    }
    return fetch(url, o).then(function (r) {
      if (timer !== null) clearTimeout(timer);
      return r;
    }, function (e) {
      if (timer !== null) clearTimeout(timer);
      throw e;
    });
  }

  function errText(e) {
    if (e && e.name === 'AbortError') return '连接超时（' + Math.round(CONNECT_TIMEOUT_MS / 1000) + 's 无响应）';
    return (e && e.message) || String(e);
  }

  // 取消流读取 / 响应体：cancel() 返回的 Promise 在流已出错时会落败——挂
  // 空接手，免得拆流在控制台报未处理落败（拆流是本端主动行为，不是错误）。
  function cancelStream(s) {
    try {
      var p = s.cancel();
      if (p && p.catch) p.catch(function () { /* ignore */ });
    } catch (e) { /* ignore */ }
  }

  // 拆掉全部传输（换凭据 / 终止前）：看门狗、心跳、重连排程一并清——排程
  // 回调虽各自带「有凭据才连」闸，留着 = 终止态下还有定时器在醒。
  function teardownTransports() {
    stopHeartbeat();
    if (wsTimer !== null) { clearTimeout(wsTimer); wsTimer = null; }
    if (sseTimer !== null) { clearTimeout(sseTimer); sseTimer = null; }
    var ws = bridge.ws;
    bridge.ws = null;
    bridge.wsReady = false;
    if (ws) { try { ws.close(); } catch (e) { /* ignore */ } }
    var t = sseToken;
    sseToken = null;
    if (t) {
      t.alive = false;
      if (t.watchdog !== null) { clearTimeout(t.watchdog); t.watchdog = null; }
      if (t.reader) cancelStream(t.reader);
    }
    bridge.sseReady = false;
    failPending('作用域会话已断开');
  }

  // 第 3 步：作用域 WS 会话（首帧 auth；请求-响应 reqId 关联）。
  var pending = {};
  var reqSeq = 0;
  var wsTimer = null;       // 重连排程（单飞）
  var wsBackoff = BACKOFF_MIN;

  function wsConnect(cred) {
    var proto = location.protocol === 'https:' ? 'wss' : 'ws';
    var ws = new WebSocket(proto + '://' + location.host + '/ws');
    bridge.ws = ws;
    var authed = false;
    // 连接看门狗：CONNECT_TIMEOUT_MS 内没走到 auth_ok = 按掉线处理（黑洞
    // 路由 / 网关挂起下浏览器自己的连接超时以分钟计，页面会一直「等」）。
    var watchdog = setTimeout(function () {
      if (!authed) wsLost(ws, '会话连接超时');
    }, CONNECT_TIMEOUT_MS);
    ws.onopen = function () {
      if (bridge.ws !== ws) return;
      ws.send(JSON.stringify({ type: 'auth', token: cred }));
    };
    ws.onmessage = function (ev) {
      // owner 判定：被新一轮取代的旧连接，迟到帧一律作废。
      if (bridge.ws !== ws) return;
      bridge.wsLastRx = Date.now();
      var m = {};
      try { m = JSON.parse(ev.data); } catch (e) { return; }
      if (m.type === 'auth_err') {
        // 凭据被拒（网关重启清空凭据注册表 / 12h 到期）——不是终止态：回握手
        // 重新要票。服务端 auth_err 后不主动断连，拆除由本端负责。
        rehandshake('会话凭据失效——重新要票');
        return;
      }
      if (m.type === 'auth_ok') {
        if (authed) return;
        authed = true;
        clearTimeout(watchdog);
        bridge.wsReady = true;
        bridge.wsReadyAt = Date.now();
        step('ws', 'ok');
        startHeartbeat();
        // 作用域自证：whoami 回读绑定插件（fail-closed 闸的活体确认）。
        request('plugins.ui', 'whoami', {}).then(function (d) {
          bridge.whoami = d;
          emit('bridge', { step: 'whoami', state: 'ok' });
        }).catch(function () { /* 自证失败不阻断主链 */ });
        maybeRecovered();
        return;
      }
      var p = m.reqId && pending[m.reqId];
      if (p) {
        delete pending[m.reqId];
        // 宿主 WSAPI 响应契约：成功 = data 本体、不带 error 字段；失败 =
        // error 字符串（data 缺席）。**没有 ok 字段**——按 error 在场与否
        // 裁决（按 ok===false 判失败 = 失败被当成功 resolve，错误静默）。
        if (m.error !== undefined && m.error !== null) p.reject(new Error(String(m.error)));
        else p.resolve(m.data);
      }
    };
    ws.onclose = function () { wsLost(ws, '连接断开'); };
  }

  // 当前连接掉线结算——每连接只结算一次（owner 判定）：旧连接迟到的 close /
  // 看门狗回调一律作废，否则旧连接的 close 会拆掉新连接（Dashboard
  // useWebSocket W7 同款坑）。无论是否曾就绪都重连（旧实现「就绪后才重连
  // 一次」= 首连失败或第二次掉线即永久失联）。
  function wsLost(ws, reason) {
    if (!ws || bridge.ws !== ws) return;
    bridge.ws = null;
    var wasReady = bridge.wsReady;
    bridge.wsReady = false;
    stopHeartbeat();
    failPending('作用域会话已断开');
    // 退避归零判据：上一次连接稳住过才算健康——连上即断的抖动连接持续
    // 退避到封顶（不归零 = 不打满）。
    if (wasReady && Date.now() - bridge.wsReadyAt >= STABLE_MS) wsBackoff = BACKOFF_MIN;
    try { ws.close(); } catch (e) { /* ignore */ }
    if (wasReady) emit('bridge', { step: 'ws', state: 'fail', reason: reason });
    setRecover(reason);
    scheduleWs();
  }

  function scheduleWs() {
    if (wsTimer !== null) return;
    wsTimer = setTimeout(function () {
      wsTimer = null;
      if (bridge.credential) wsConnect(bridge.credential);
    }, wsBackoff);
    wsBackoff = Math.min(wsBackoff * 2, BACKOFF_MAX);
  }

  // ---- 会话心跳（半开连接裁定）----
  // 睡眠唤醒 / 切网 / NAT 超时后的连接在浏览器侧仍是 OPEN，发得出去收不回
  // ——不探就是「绿灯全亮但页面已死」。探针用作用域内自证命令
  // plugins.ui.whoami：作用域会话只可调本插件模块 + plugins.ui +
  // plugins.native（Dashboard 的 system.heartbeat.ping 会被拒）；whoami
  // 不经 plugins.native 串行车道、不落账本。裁定按应答：宽限内收到任何帧
  // = 通路活（应答慢是排队不是断线）；一帧未收 = 半开，拆掉重连。
  var hbTimer = null;
  var hbLast = 0;
  var probeAt = null;
  var probeTimer = null;

  function startHeartbeat() {
    if (hbTimer !== null) return;
    hbTimer = setInterval(heartbeatTick, HB_INTERVAL);
  }

  function stopHeartbeat() {
    if (hbTimer !== null) { clearInterval(hbTimer); hbTimer = null; }
    stopProbe();
  }

  function heartbeatTick() {
    sseStaleCheck();
    if (!bridge.wsReady || probeAt !== null) return;
    if (Date.now() - hbLast < HB_MIN_GAP) return;
    hbLast = Date.now();
    probeAt = Date.now();
    probeTimer = setTimeout(probeVerdict, PROBE_GRACE_MS);
    request('plugins.ui', 'whoami', {}).then(function (d) {
      if (d) bridge.whoami = d; // 应答到 = 通路活，顺带续作用域自证
      stopProbe();
    }, function () { /* 失败交裁决拍判——提前清账 = 请求超时反成免检 */ });
  }

  function stopProbe() {
    probeAt = null;
    if (probeTimer !== null) { clearTimeout(probeTimer); probeTimer = null; }
  }

  function probeVerdict() {
    probeTimer = null;
    if (probeAt === null) return;
    var sentAt = probeAt;
    probeAt = null;
    if (bridge.wsLastRx >= sentAt) return;
    wsLost(bridge.ws, '会话无响应（半开连接）');
  }

  function request(module, cmd, data) {
    return new Promise(function (resolve, reject) {
      var ws = bridge.ws;
      if (!bridge.wsReady || !ws) { reject(new Error('作用域会话未就绪')); return; }
      var reqId = 'gc-' + (++reqSeq) + '-' + Date.now();
      pending[reqId] = { resolve: resolve, reject: reject };
      try {
        ws.send(JSON.stringify({
          type: 'request', module: module, cmd: cmd,
          reqId: reqId, data: data || {},
        }));
      } catch (e) {
        delete pending[reqId];
        reject(new Error('作用域会话已断开'));
        return;
      }
      setTimeout(function () {
        if (pending[reqId]) {
          delete pending[reqId];
          reject(new Error('请求超时: ' + module + '.' + cmd));
        }
      }, 15000);
    });
  }

  // 在途请求全部落败：应答绑在掉线的那条连接上，回不到新连接——留着只会
  // 白等 15s 超时（Dashboard 断线 failAllPendingRequests 同款）。
  function failPending(reason) {
    Object.keys(pending).forEach(function (id) {
      var p = pending[id];
      delete pending[id];
      p.reject(new Error(reason));
    });
  }

  // 直调本插件工具（宿主框架后端全闸生效：作用域闸/信任阶梯/安全 8 层/审批）。
  // **双工具分区纪律（2026-12-07 批次四 D1 拍板）**：插件导出两个裸名工具
  // （attack 面 action 83 子动作 / defense 面 defense 独立生长），call()
  // 首参是 attack 子动作名并入 args.action；dcall() 是 defense 面同构包装
  // （tool: 'defense'——宿主注册 gouchen_defense，子动作并入 args.action）。
  // P1 八子动作：status/scan_start/scan_status/scan_cancel/issue_list/
  // issue_get/issue_feedback/issue_rejudge。
  function call(action, args) {
    var a = args || {};
    var merged = {};
    Object.keys(a).forEach(function (k) { merged[k] = a[k]; });
    merged.action = action;
    return request('plugins.native', 'call', { plugin: PLUGIN, tool: 'action', args: merged });
  }

  // 防守翼直调（dcall——defense 工具子动作分发；与 call 同信封/同 unwrap）。
  function dcall(action, args) {
    var a = args || {};
    var merged = {};
    Object.keys(a).forEach(function (k) { merged[k] = a[k]; });
    merged.action = action;
    return request('plugins.native', 'call', { plugin: PLUGIN, tool: 'defense', args: merged });
  }

  // 工具结果信封解包：NpToolResult {is_error, content}——content 是子动作
  // 的 JSON 载荷；is_error 时抛错（错误文本在 content）。
  function unwrap(r) {
    var payload = r && typeof r.content === 'string' ? safeJson(r.content) : r;
    if (r && r.is_error) throw new Error(payload && payload.message || r.content || '工具执行失败');
    return payload;
  }

  // 第 4 步：每插件 SSE 事件流（fetch 流读取——EventSource 设不了自定义头；
  // Last-Event-ID 断点续传由本端手工回传）。断流自动重连：每次重连都回传
  // last-event-id（服务端按游标补拉，缺口不丢）；401 = 凭据失效，回握手
  // 重新要票（同 WS auth_err）；其余（网关重启 / 429 / 网络错）指数退避重排。
  var sseToken = null;      // 当前流 {alive, reader, watchdog}
  var sseTimer = null;      // 重连排程（单飞）
  var sseBackoff = BACKOFF_MIN;

  function scheduleSse() {
    if (sseTimer !== null) return;
    sseTimer = setTimeout(function () {
      sseTimer = null;
      if (bridge.credential) sseConnect(bridge.credential);
    }, sseBackoff);
    sseBackoff = Math.min(sseBackoff * 2, BACKOFF_MAX);
  }

  // 当前流结算（owner 纪律同 WS：token 已不是当前流 = 迟到回调作废）。
  function sseFail(token, reason, reauth) {
    if (sseToken !== token) return;
    sseToken = null;
    token.alive = false;
    if (token.watchdog !== null) { clearTimeout(token.watchdog); token.watchdog = null; }
    if (token.reader) cancelStream(token.reader);
    var wasReady = bridge.sseReady;
    if (wasReady) {
      bridge.sseReady = false;
      emit('bridge', { step: 'sse', state: 'fail', reason: reason });
      if (Date.now() - bridge.sseReadyAt >= STABLE_MS) sseBackoff = BACKOFF_MIN;
    }
    setRecover(reason);
    if (reauth) rehandshake(reason); else scheduleSse();
  }

  // 事件流静默判死：保活注释 15s 一拍，连丢 6 拍 = 流已死（对端没了 / 中间
  // 层吞了）——读 Promise 还挂着不等于活着，主动拆掉重连。
  function sseStaleCheck() {
    if (!bridge.sseReady || Date.now() - bridge.sseLastRx <= SSE_STALE_MS) return;
    if (sseToken) sseFail(sseToken, '事件流静默超时', false);
  }

  function sseConnect(cred) {
    if (sseToken) return;   // 单飞
    var token = { alive: true, reader: null, watchdog: null };
    sseToken = token;
    fetchWithWatchdog('/api/plugins/' + PLUGIN + '/events/stream', {
      headers: { 'x-auth-token': cred, 'last-event-id': String(bridge.sseLastId || 0) },
    }).then(function (r) {
      if (sseToken !== token) { cancelStream(r.body); return; }
      if (r.status === 401 || r.status === 403) {
        cancelStream(r.body);
        rehandshake('事件流凭据失效——重新要票');
        return;
      }
      if (!r.ok) throw new Error('HTTP ' + r.status);
      token.reader = r.body.getReader();
      // 首块看门狗：响应头到了但首块迟迟不来（流被中间层挂住）同样按失败重排。
      token.watchdog = setTimeout(function () { sseFail(token, '事件流首块超时', false); }, CONNECT_TIMEOUT_MS);
      var decoder = new TextDecoder();
      var buf = '';
      var cur = null; // {event, id, data[]}
      function dispatch() {
        if (!cur || !cur.data.length) { cur = null; return; }
        var type = cur.event || 'message';
        var raw = cur.data.join('\n');
        cur = null;
        if (type === 'heartbeat') return; // 心跳只保活，不进事件面
        bridge.eventCount += 1;
        var payload = null;
        try { payload = JSON.parse(raw); } catch (e) { /* 非 JSON 载荷原样上抛 */ }
        emit('event', { type: type, payload: payload, raw: raw });
      }
      function handleLine(line) {
        if (line === '') { dispatch(); return; }
        if (line.indexOf('id:') === 0) {
          // SSE 规范：id 行是下一事件（或本流游标）的权威 seq——重连时经
          // Last-Event-ID 头回传，服务端据此断点补拉。
          var n = parseInt(line.slice(3).trim(), 10);
          if (!isNaN(n)) bridge.sseLastId = n;
          return;
        }
        if (line.indexOf('event:') === 0) {
          if (!cur) cur = { event: '', id: 0, data: [] };
          cur.event = line.slice(6).trim();
          return;
        }
        if (line.indexOf('data:') === 0) {
          if (!cur) cur = { event: '', id: 0, data: [] };
          cur.data.push(line.slice(5).trim());
        }
      }
      function pump() {
        token.reader.read().then(function (chunk) {
          if (!token.alive) return; // 已被新一轮取代——静默退出
          if (token.watchdog !== null) { clearTimeout(token.watchdog); token.watchdog = null; }
          bridge.sseLastRx = Date.now();
          if (chunk.done) { sseFail(token, '事件流关闭', false); return; }
          if (!bridge.sseReady) {
            bridge.sseReady = true;
            bridge.sseReadyAt = Date.now();
            step('sse', 'ok');
            maybeRecovered();
          }
          buf += decoder.decode(chunk.value, { stream: true });
          var lines = buf.split('\n');
          buf = lines.pop();
          lines.forEach(function (l) { handleLine(l.replace(/\r$/, '')); });
          pump();
        }).catch(function () { sseFail(token, '事件流读取失败', false); });
      }
      pump();
    }).catch(function (e) {
      sseFail(token, '事件流连接失败: ' + errText(e), false);
    });
  }

  // ------------------------------------------------------------------
  // 分区渲染器注册表（分区集 = manifest sections 同序同键——ui_tests 钉）
  // ------------------------------------------------------------------

  var SECTIONS = {
    home:            { title: '首页', render: renderHome },
    overview:        { title: '总览', render: renderOverview },
    web_recon:       { title: '信息收集', render: renderWebRecon },
    web_detect:      { title: '检测研判', render: renderWebDetect },
    web_action:      { title: '攻击行动', render: renderWebAction },
    web_flag:        { title: '得分物', render: renderWebFlag },
    web_cs:          { title: '回连', render: renderWebCs },
    web_records:     { title: '行动记录', render: renderWebRecords },
    defense_monitor: { title: '文件监控', render: renderDefenseMonitor },
    defense_traffic: { title: '流量与日志', render: renderDefenseTraffic },
    defense_handle:  { title: '处置', render: renderDefenseHandle },
    defense_harden:  { title: '加固', render: renderDefenseHarden },
    defense_backup:  { title: '备份恢复', render: renderDefenseBackup },
    defense_asset:   { title: '现场件', render: renderDefenseAsset },
    defense_hook:    { title: 'hook', render: renderDefenseHook },
    defense_judge:   { title: '防守研判视图', render: renderDefenseJudge },
    settings:        { title: '设置', render: renderSettings },
  };

  // ------------------------------------------------------------------
  // 骨架（顶栏 + 分区体）
  // ------------------------------------------------------------------

  var bodyEl = null;
  var sectionTitleEl = null;
  var shellMounted = false;

  // 分区体渲染（每次分区切换跑）。页内 hash 导航（GCUI.navigate 契约）下
  // 不再整页重载——桥接会话/凭据/SSE 全程存活，只换 bodyEl 内容。分区级
  // 监听随切随清：先清空 sbridge/sevent 再渲染，本分区注册的监听只活到
  // 下一次切换，跨分区不积累（否则每切一次多挂一批旧分区闭包，SSE 事件
  // 派发越派越慢 = 切换越用越卡的根因）。
  function renderSection(sectionId) {
    var sec = SECTIONS[sectionId];
    listeners.sbridge.length = 0;
    listeners.sevent.length = 0;
    clear(bodyEl);
    if (sectionTitleEl) sectionTitleEl.textContent = TITLE + ' · ' + (sec ? sec.title : sectionId);
    if (sec) {
      sectionScope = true;
      try { sec.render(bodyEl); } finally { sectionScope = false; }
    } else {
      bodyEl.appendChild(emptyBanner('未知分区', '清单里没有这个分区：' + sectionId));
    }
    paintTopTarget();
  }

  function renderShell(sectionId) {
    if (!shellMounted) {
      shellMounted = true;
      var root = document.getElementById('gc-root');
      clear(root);
      var sec = SECTIONS[sectionId];
      var bridgeBar = h('div', { class: 'gc-bridge' });
      var topTarget = h('span', { class: 'gc-topbar-target' });
      topbarTargetEl = topTarget;
      sectionTitleEl = h('span', { class: 'gc-title', text: TITLE + ' · ' + (sec ? sec.title : sectionId) });
      bodyEl = h('div', { class: 'gc-body' });
      root.appendChild(h('div', { class: 'gc-shell' }, [
        h('div', { class: 'gc-topbar' }, [
          sectionTitleEl,
          topTarget,
          h('span', { class: 'gc-phase', text: 'GCUI ' + (window.GCUI_VERSION || '') }),
          h('span', { class: 'gc-spacer' }),
          bridgeBar,
        ]),
        bodyEl,
      ]));
      paintBridge(bridgeBar);
      paintTopTarget();
      // 顶栏桥接状态条必须随阶段推进重绘（只在装配时刻画一次会永远停在
      // wait——活体桥接全绿、UI 显示滞后，真浏览器首载抓到的回归）。
      // 壳级监听随文档只挂一次（此时 sectionScope=false → 落壳级注册表）；
      // 分区渲染期间的注册落分区注册表、每切随清——两作用域互不污染。
      onBridge(function () { paintBridge(bridgeBar); paintTopTarget(); });
      onWsReady(function () { refreshStatus().then(paintTopTarget).catch(function () { /* ignore */ }); });
      // 页内分区导航：宿主壳经 GCUI.navigate 改本页 hash → 就地换分区体；
      // 首次整页装载仍走 boot → renderShell（本监听只管后续切换）。
      window.addEventListener('hashchange', function () { renderSection(parseSection()); });
    }
    renderSection(sectionId);
  }

  // 顶栏状态灯：裁决只看传输态（ticketed / credential / wsReady / sseReady）
  // + 终止态标记——failReason 非空 = 已停止自动重试，未就绪的步一律红；
  // 否则黄（等待 / 恢复中）。此前按 failReason 文本前缀猜哪一步红（换句
  // 文案灯就错位），且握手超时不置 failReason = 四灯全黄无任何红。
  function paintBridge(bar) {
    clear(bar);
    var dead = !!bridge.failReason;
    var state = function (ok) { return ok ? 'ok' : (dead ? 'fail' : 'wait'); };
    var steps = [
      ['票据', state(bridge.ticketed)],
      ['兑换', state(bridge.credential !== null)],
      ['会话', state(bridge.wsReady)],
      ['事件流', state(bridge.sseReady)],
    ];
    steps.forEach(function (s) {
      bar.appendChild(h('span', { class: 'gc-step', 'data-state': s[1], title: s[0] }, [
        h('span', { class: 'gc-dot ' + s[1] }),
        document.createTextNode(s[0]),
      ]));
    });
    if (bridge.recover !== null) {
      bar.appendChild(h('span', {
        class: 'gc-step gc-step-text', 'data-state': 'wait', title: bridge.recover, text: '↻ ' + bridge.recover,
      }));
    }
    if (bridge.failReason) {
      bar.appendChild(h('span', {
        class: 'gc-step gc-step-text', 'data-state': 'fail', title: bridge.failReason, text: bridge.failReason,
      }));
      // 宿主 shell 没有刷新钮——终止态自带重试入口（预算重置后再走一轮握手）。
      bar.appendChild(h('button', {
        class: 'gc-btn gc-bridge-retry', text: '重试',
        onclick: function () { startHandshake(true); },
      }));
    }
  }

  function emptyBanner(title, hint) {
    return h('div', { class: 'gc-empty' }, [
      h('div', { class: 'gc-empty-icon', text: '◌' }),
      h('div', { class: 'gc-empty-title', text: title }),
      h('p', { class: 'gc-empty-hint', text: hint }),
    ]);
  }

  function card(headTitle, note) {
    var head = h('div', { class: 'gc-card-head' }, [h('h2', { text: headTitle })]);
    if (note) head.appendChild(h('span', { class: 'gc-note', text: note }));
    var box = h('div', { class: 'gc-card' }, [head]);
    return box;
  }

  function kvList(pairs) {
    var dl = h('dl', { class: 'gc-kv' });
    pairs.forEach(function (p) {
      dl.appendChild(h('dt', { text: p[0] }));
      var dd = h('dd');
      if (typeof p[1] === 'object' && p[1] !== null && p[1].nodeType) dd.appendChild(p[1]);
      else dd.textContent = p[1] === null || p[1] === undefined ? '—' : String(p[1]);
      dl.appendChild(dd);
    });
    return dl;
  }

  // 灰置分区渲染器工厂（占位说明卡 + 里程碑注记——不假装有数据）。
  function grayed(batch, hint) {
    return function (root) {
      root.appendChild(emptyBanner('本分区待' + batch + '点亮', hint));
    };
  }

  // ------------------------------------------------------------------
  // 数据面辅助
  // ------------------------------------------------------------------

  function snapshot() { return window.__NP_STATUS__ || null; }

  function engineOf(st) { return st && st.engine ? st.engine : null; }

  function refreshStatus() {
    return call('status').then(function (r) {
      var st = unwrap(r);
      if (st) window.__NP_STATUS__ = st;
      return st;
    });
  }

  // ws 就绪后自动刷新 status 的通用挂钩（各分区共用）。
  // 页内分区导航（GCUI.navigate 契约）下桥接会话不重放——握手在首载分区早已
  // 完成，侧栏切进来的分区等不到第二个 ws ok 步进。已就绪 = 延后一拍立即补拍
  // （setTimeout 0：保证分区渲染整段跑完再回调，时序与事件路径一致）；未就绪
  // = 照旧等步进（首载 + 断线重连后的再刷新都走这条）。回调异常与 emit 路径
  // 同款吞掉——渲染器异常不拖垮框架。2026-12-08 实录：只挂监听不补拍 → 首载
  // 分区有数据、页内切进来的分区全是空壳（21 处调用点无一幸免），须手动点
  // 刷新才出数据。
  function onWsReady(fn) {
    var safe = function () {
      try { fn(); } catch (e) { /* 渲染器异常不拖垮框架 */ }
    };
    if (bridge.wsReady) setTimeout(safe, 0);
    onBridge(function (m) { if (m.step === 'ws' && m.state === 'ok') safe(); });
  }

  // ------------------------------------------------------------------
  // 分区：首页（目标卡片墙 + 系统健康状态条 + 接入目标入口）
  // ------------------------------------------------------------------

  function renderHome(root) {
    // 目标卡片墙（注册表接线：本机 + 远端目标 + 接入；选定即数据过滤锚）。
    var st = snapshot();
    var targetCard = card('作战目标', '目标注册表——接入 / 选定 / 禁用 / 移除（变更类动作赛后闸拒；数据集内隔离）');
    var wall = h('div', { class: 'gc-target-wall' });
    targetCard.appendChild(wall);
    root.appendChild(targetCard);

    // 每目标统计（入口 / 得分物计数——全量清单客户端聚合，零额外子动作）。
    var homeCounts = {};
    function targetCountOf(tid) {
      return homeCounts[tid] || (homeCounts[tid] = { entries: 0, flags: 0, flags_pending: 0 });
    }
    function loadHomeCounts() {
      return call('entry_list').then(function (r1) {
        var entries = unwrap(r1).items || [];
        return call('flag_list').then(function (r2) {
          var flags = unwrap(r2).flags || [];
          homeCounts = {};
          entries.forEach(function (x) { targetCountOf(x.target_id).entries += 1; });
          flags.forEach(function (f) {
            var c = targetCountOf(f.target_id);
            c.flags += 1;
            if (f.state === 'pending') c.flags_pending += 1;
          });
          paintWall();
        });
      });
    }

    function localCard() {
      var s = snapshot();
      var e = engineOf(s);
      var counts = e && e.issues ? e.issues : {};
      var isCur = e && e.current_target === 'local';
      return h('div', { class: 'gc-target' + (isCur ? ' is-current' : '') }, [
        h('div', { class: 'gc-target-name' }, [
          document.createTextNode('本机'),
          badge(s && s.emergency ? '急停冻结' : '在线', s && s.emergency ? 'danger' : 'ok'),
          isCur ? badge('当前', 'warn') : null,
        ].filter(Boolean)),
        h('div', { class: 'gc-target-sub', text: (s && s.data_dir) || '数据目录未接线' }),
        h('div', { class: 'gc-target-stats' }, [
          badge('待研判 ' + (counts.pending || 0), counts.pending ? 'warn' : ''),
          badge('已研判 ' + (counts.analyzed || 0), 'ok'),
          badge('已加白 ' + (counts.whitelisted || 0), ''),
        ]),
        h('div', { class: 'gc-target-actions' }, [
          h('button', {
            class: 'gc-btn', text: '进入检测研判 →',
            onclick: function () { location.hash = '#/web_detect'; },
          }),
        ]),
      ]);
    }

    function remoteCard(t) {
      var c = targetCountOf(t.target_id);
      var actions = [];
      if (!t.is_current) {
        actions.push(h('button', { class: 'gc-btn', text: '选定', onclick: function () { actTarget('target_select', t.target_id); } }));
      }
      if (t.status === 'active') {
        actions.push(h('button', { class: 'gc-btn', text: '禁用', onclick: function () { actTarget('target_disable', t.target_id); } }));
      } else if (t.status === 'disabled') {
        actions.push(h('button', { class: 'gc-btn', text: '启用', onclick: function () { actTarget('target_enable', t.target_id); } }));
      }
      actions.push(h('button', {
        class: 'gc-btn', text: '移除',
        onclick: function () {
          if (!window.confirm('确认移除目标「' + t.name + '」？移除是终态（软删留档），重新接入走「接入目标」。')) return;
          actTarget('target_remove', t.target_id);
        },
      }));
      return h('div', { class: 'gc-target' + (t.is_current ? ' is-current' : '') }, [
        h('div', { class: 'gc-target-name' }, [
          document.createTextNode(t.name),
          badge(t.status === 'active' ? '在线' : '已禁用', t.status === 'active' ? 'ok' : 'warn'),
          t.is_current ? badge('当前', 'warn') : null,
        ].filter(Boolean)),
        h('div', { class: 'gc-target-sub', text: t.host || '（无 host）' }),
        h('div', { class: 'gc-target-stats' }, [
          badge('入口 ' + c.entries, 'plan'),
          badge('得分物 ' + c.flags, 'plan'),
          c.flags_pending ? badge('待提交 ' + c.flags_pending, 'warn') : null,
        ].filter(Boolean)),
        h('div', { class: 'gc-target-actions' }, actions),
      ]);
    }

    function addCard() {
      return h('div', { class: 'gc-target is-plan' }, [
        h('div', { class: 'gc-target-name' }, [document.createTextNode('＋ 接入目标')]),
        h('div', { class: 'gc-target-sub', text: '远端对手节点（名称 + host）' }),
        h('div', { class: 'gc-target-actions' }, [
          h('button', { class: 'gc-btn is-primary', text: '接入', onclick: openAddTarget }),
        ]),
      ]);
    }

    function openAddTarget() {
      openModal('接入目标', function (body, close) {
        var name = wideInput('对手节点名称');
        var host = wideInput('host（IP / 域名）');
        body.appendChild(formRow('名称', name));
        body.appendChild(formRow('host', host));
        body.appendChild(h('div', { class: 'gc-toolbar' }, [
          h('button', {
            class: 'gc-btn is-primary', text: '接入',
            onclick: function () {
              call('target_add', { name: name.value.trim(), host: host.value.trim() }).then(function (r) {
                unwrap(r);
                close();
                return refreshStatus();
              }).then(function () { paintWall(); paintTopTarget(); }).catch(function (err) { window.alert(err.message); });
            },
          }),
          h('button', { class: 'gc-btn', text: '取消', onclick: close }),
        ]));
      });
    }

    function actTarget(action, tid) {
      call(action, { target_id: tid }).then(function (r) {
        unwrap(r);
        return refreshStatus();
      }).then(function () { paintWall(); paintTopTarget(); }).catch(function (err) { window.alert(err.message); });
    }

    function paintWall() {
      clear(wall);
      wall.appendChild(localCard());
      var e = engineOf(snapshot());
      var roster = e && e.targets && e.targets.targets ? e.targets.targets : [];
      roster.filter(function (x) { return x.target_id !== 'local' && x.status !== 'removed'; })
        .forEach(function (t) { wall.appendChild(remoteCard(t)); });
      wall.appendChild(addCard());
    }
    paintWall();

    // 系统健康状态条（桥接自证收缩至此——总览不再放桥接卡）。
    var healthKv = h('div');
    var healthCard = card('系统健康', '桥接四步 + 引擎观测面');
    healthCard.appendChild(healthKv);
    root.appendChild(healthCard);
    function paintHealth() {
      clear(healthKv);
      var e = engineOf(snapshot());
      healthKv.appendChild(kvList([
        ['票据握手', bridge.ticketed ? badge('已收到', 'ok')
          : badge(bridge.failReason ? '要票失败（已停止自动重试）' : '等待宿主 shell', bridge.failReason ? 'danger' : 'warn')],
        ['凭据兑换', bridge.credential ? badge('已兑换（12h 作用域凭据，掉线重连时自动换票）', 'ok')
          : badge('未兑换', bridge.failReason ? 'danger' : 'warn')],
        ['作用域会话', bridge.wsReady ? badge('已建立', 'ok') : badge('未建立', 'warn')],
        ['会话绑定', bridge.whoami
          ? (bridge.whoami.plugin === PLUGIN
              ? badge('whoami=' + bridge.whoami.plugin, 'ok')
              : badge('绑定异常', 'danger'))
          : badge('自证中', 'warn')],
        ['事件流', bridge.sseReady ? badge('在线（seq=' + bridge.sseLastId + '）', 'ok') : badge('离线', 'warn')],
        ['桥接自愈', bridge.recover !== null
          ? badge('恢复中：' + bridge.recover, 'warn')
          : (bridge.failReason ? badge('已停止自动重试（顶栏可点重试）', 'danger') : badge('正常', 'ok'))],
        ['急停闸', snapshot() && snapshot().emergency ? badge('冻结中', 'danger') : badge('正常', 'ok')],
        ['数据集', e && e.dataset ? badge(e.dataset.state + (e.dataset.match_over ? '（边界过）' : ''), e.dataset.state === 'live' ? 'ok' : 'plan') : '—'],
        ['运行时长', fmtUptime(st ? st.uptime_secs : null)],
        ['LLM 发起', e ? String(e.llm_calls) : '—'],
        ['扫描中', e && e.running ? badge(e.running.scan_id, 'warn') : badge('空闲', 'ok')],
      ]));
    }
    paintHealth();
    onBridge(function () { paintHealth(); });

    // 装配：桥就绪后拉注册表投影 + 每目标统计。
    onWsReady(function () {
      refreshStatus().then(function () { paintWall(); }).catch(function () { /* 快照仍在 */ });
      loadHomeCounts().catch(function () { /* 统计面缺席 = 卡片照常 */ });
    });
  }

  // ------------------------------------------------------------------
  // 分区：总览（扫描统计 + 待研判队列摘要 + 事件流 + 轮次卡）
  // ------------------------------------------------------------------

  function renderOverview(root) {
    // 运行态 + 扫描统计卡（先画服务端内嵌快照，桥接就绪后活体刷新）。
    var statsKv = h('div');
    var statsCard = card('扫描统计', '议题计数 / 结论分布 / 最近扫描 / 缓存命中 / 模型消耗');
    var refreshBtn = h('button', {
      class: 'gc-btn', text: '↻ 活体刷新',
      onclick: function () { refreshBtn.disabled = true; refreshStatus().then(function () { paintStats(); refreshBtn.disabled = false; }).catch(function () { refreshBtn.disabled = false; }); },
    });
    statsCard.querySelector('.gc-card-head').appendChild(refreshBtn);
    statsCard.appendChild(statsKv);
    root.appendChild(statsCard);

    function paintStats() {
      clear(statsKv);
      var st = snapshot();
      var e = engineOf(st);
      if (!e) {
        statsKv.appendChild(emptyBanner('快照缺席', 'np_status 未返回（插件未初始化？）——刷新页面重取。'));
        return;
      }
      var verdicts = e.verdicts || {};
      var verdictStr = ['malicious', 'suspicious', 'benign', 'unknown'].map(function (v) {
        return v + '=' + (verdicts[v] || 0);
      }).join('  ');
      var sources = e.sources || {};
      var judged = (sources.llm || 0) + (sources.cache || 0);
      var hitRate = judged ? Math.round((sources.cache || 0) / judged * 100) + '%' : '—';
      var last = e.last_scan;
      statsKv.appendChild(kvList([
        ['议题计数', (e.issues && e.issues.pending || 0) + ' 待研判 / ' + (e.issues.analyzed || 0) + ' 已研判 / ' + (e.issues.whitelisted || 0) + ' 已加白'],
        ['结论分布', verdictStr],
        ['缓存命中', '缓存条目 ' + (e.cache_entries || 0) + ' · 最新结论命中率 ' + hitRate],
        ['模型消耗', '今日 token ' + (e.usage_today ? (e.usage_today.input_tokens + e.usage_today.output_tokens) : 0) + ' · 调用发起 ' + e.llm_calls + ' 次'],
        ['最近扫描', last ? badge(last.scan_id + ' · ' + last.status, last.status === 'completed' ? 'ok' : (last.status === 'running' ? 'warn' : '')) : '无扫描史'],
        ['急停闸', st.emergency ? badge('冻结中', 'danger') : badge('正常', 'ok')],
      ]));
    }
    paintStats();
    onWsReady(function () { refreshStatus().then(paintStats).catch(function () { /* 快照仍在 */ }); });

    // 待研判队列摘要（桥接就绪后拉真实队列）。
    var queueBox = h('div');
    var queueCard = card('待研判队列', '最新在前 · 前 8 条');
    queueCard.appendChild(queueBox);
    root.appendChild(queueCard);
    function paintQueue(items) {
      clear(queueBox);
      if (!items || !items.length) {
        queueBox.appendChild(h('div', { class: 'gc-none-row', text: '队列为空——发起一次扫描（检测研判页 → 发起扫描）。' }));
        return;
      }
      items.forEach(function (i) {
        queueBox.appendChild(h('div', { class: 'gc-issue-row', onclick: function () { location.hash = '#/web_detect'; } }, [
          badge(i.layer === 'strong' ? '强信号' : '混淆', i.layer === 'strong' ? 'danger' : 'warn'),
          h('span', { class: 'gc-issue-path', text: i.path }),
          h('span', { class: 'gc-issue-rule', text: i.rule_id }),
        ]));
      });
    }
    paintQueue(null);
    onWsReady(function () {
      call('issue_list', { status: 'pending', limit: 8 }).then(function (r) {
        paintQueue(unwrap(r).items);
      }).catch(function () { /* 桥未就绪等——空态诚实 */ });
    });
    // 工具完成事件（零内容体投影）触发队列刷新——直调反馈后队列自动跟上。
    // 只响应他人（agent 会话）驱动的变更——本页直调的自回声不过闸（自激励环）。
    onForeignToolFinished(function () {
      call('issue_list', { status: 'pending', limit: 8 }).then(function (r) {
        paintQueue(unwrap(r).items);
      }).catch(function () { /* ignore */ });
    });

    // 赛后复盘 / 战报导出卡（批次五 C——recap_run 机械统计直出 +
    // dossier_export 自包含目录只读导出；LLM 叙事事后非实时，无模型回落）。
    var recapCard = card('赛后复盘 / 战报导出', 'recap_run 机械统计直出（LLM 叙事后台追加）· dossier_export 七件套只读导出（新目录不覆盖）');
    var recapBtns = h('div');
    recapBtns.appendChild(h('button', {
      class: 'gc-btn', text: '📊 复盘统计',
      onclick: function () {
        openModal('赛后复盘', function (body) {
          body.appendChild(h('div', { class: 'gc-note', text: '统计中…' }));
          call('recap_run', {}).then(function (r) {
            clear(body);
            var v = unwrap(r);
            (v.notes || []).forEach(function (n) {
              body.appendChild(h('div', { class: 'gc-evidence-line' }, [h('span', { class: 'gc-note', text: n })]));
            });
            if (v.narrative) body.appendChild(h('pre', { class: 'gc-evidence-snippet', text: v.narrative }));
            body.appendChild(h('pre', { class: 'gc-evidence-snippet', text: JSON.stringify(v.stats, null, 2) }));
          }).catch(function (err) { clear(body); body.appendChild(h('div', { class: 'gc-note is-err', text: err.message })); });
        });
      },
    }));
    recapBtns.appendChild(h('button', {
      class: 'gc-btn', text: '📦 导出战报',
      onclick: function () {
        openModal('战报导出', function (body) {
          body.appendChild(h('div', { class: 'gc-note', text: '导出中…' }));
          call('dossier_export', {}).then(function (r) {
            clear(body);
            var v = unwrap(r);
            body.appendChild(h('div', { class: 'gc-evidence-line' }, [h('span', { class: 'gc-note', text: '已导出 ' + v.files + ' 个文件 → ' + v.dir })]));
            body.appendChild(h('div', { class: 'gc-evidence-line' }, [h('span', { class: 'gc-note', text: '议题 ' + v.issues_total + '（含研判档 ' + v.with_analysis + '）· 只读复制不动数据面 · 重复导出新目录不覆盖' })]));
          }).catch(function (err) { clear(body); body.appendChild(h('div', { class: 'gc-note is-err', text: err.message })); });
        });
      },
    }));
    recapCard.appendChild(recapBtns);
    root.appendChild(recapCard);

    // 实时事件流卡。
    var feed = h('div', { class: 'gc-feed' }, [h('span', { class: 'gc-none', text: '等待事件…（直调一次工具即可产生 native_tool.finished）' })]);
    var feedCard = card('实时事件流', '每插件独立事件通道（零内容体投影）');
    feedCard.appendChild(feed);
    root.appendChild(feedCard);
    onEvent(function (ev) {
      var none = feed.querySelector('.gc-none');
      if (none) none.remove();
      var meta = '';
      if (ev.payload && ev.type === 'native_tool.finished') {
        meta = ev.payload.tool + ' · ' + ev.payload.duration_ms + 'ms · ' + (ev.payload.outcome || '');
      } else if (ev.payload) {
        meta = JSON.stringify(ev.payload).slice(0, 120);
      }
      var row = h('div', { class: 'gc-row' + (ev.payload && ev.payload.ok === false ? ' is-fail' : '') }, [
        h('span', { class: 'gc-time', text: fmtTs(Date.now()) }),
        h('span', { class: 'gc-etype', text: ev.type }),
        h('span', { class: 'gc-meta', text: meta }),
      ]);
      feed.insertBefore(row, feed.firstChild);
      while (feed.children.length > 50) feed.removeChild(feed.lastChild);
    });

    // 轮次卡（档案轮次投影 + 剩余时间 1s tick——边界到点诚实警示）。
    var roundKv = h('div');
    var roundCard = card('赛制轮次', '档案 round_projection 投影');
    roundCard.appendChild(roundKv);
    root.appendChild(roundCard);
    function paintRound() {
      clear(roundKv);
      var e = engineOf(snapshot());
      var r = e && e.round;
      if (!r) {
        roundKv.appendChild(kvList([['当前档案', '—']]));
        return;
      }
      if (!r.round) {
        roundKv.appendChild(kvList([
          ['当前档案', r.profile_id],
          ['轮次', '档案未声明 round——单轮模式（轮次随档案声明）'],
        ]));
        return;
      }
      // current/next_boundary_ms 是可空投影（未开赛 = null）——null 诚实
      // 标注，别把 null 渲成 epoch 0。
      roundKv.appendChild(kvList([
        ['当前档案', r.profile_id],
        ['当前轮次', r.round.current === null || r.round.current === undefined ? '未开赛' : String(r.round.current)],
        ['下一边界', r.round.next_boundary_ms === null || r.round.next_boundary_ms === undefined ? '未开赛' : fmtTs(r.round.next_boundary_ms)],
        ['轮时长', r.round.duration_secs + 's'],
      ]));
    }
    paintRound();

    // 剩余时间 tick（1s——只重绘专属行；分区卸载自清 interval）。
    var remainLine = h('div', { class: 'gc-note' });
    roundCard.appendChild(remainLine);
    function paintRemain() {
      if (!remainLine.isConnected) { clearInterval(remainTimer); return; }
      var e = engineOf(snapshot());
      var rd = e && e.round && e.round.round;
      var cur = rd ? rd.current : null;
      var nb = rd ? rd.next_boundary_ms : null;
      clear(remainLine);
      if (cur === null || cur === undefined || nb === null || nb === undefined) return;
      var diff = nb - Date.now();
      if (diff <= 0) {
        remainLine.textContent = '⏱ 本轮已到边界——调度闸按赛后边界拒绝新调度';
        remainLine.style.color = 'var(--gc-danger)';
      } else {
        remainLine.textContent = '⏱ 本轮剩余 ' + fmtUptime(Math.floor(diff / 1000)) + '（边界 ' + fmtTs(nb) + '）';
        remainLine.style.color = '';
      }
    }
    var remainTimer = setInterval(paintRemain, 1000);
    paintRemain();
    onWsReady(function () { refreshStatus().then(function () { paintRound(); paintRemain(); }).catch(function () { /* 快照仍在 */ }); });

    // 执行面聚合卡（批次三 E 起步三类一行看全；批次四 E 扩第四臂哨兵现场件）；
    // 批次四 E 补哨兵现场件第四行）。
    var execKv = h('div');
    var execCard = card('执行面', '调度器 / 载荷分发 / 编排实例 / 哨兵现场件四类状态聚合（详情见各子页）');
    var execRefresh = h('button', {
      class: 'gc-btn', text: '↻ 刷新',
      onclick: function () { execRefresh.disabled = true; paintExec().then(function () { execRefresh.disabled = false; }).catch(function () { execRefresh.disabled = false; }); },
    });
    execCard.querySelector('.gc-card-head').appendChild(execRefresh);
    execCard.appendChild(execKv);
    root.appendChild(execCard);
    function paintExec() {
      clear(execKv);
      return Promise.all([
        call('schedule_list').catch(function () { return null; }),
        call('payload_status').catch(function () { return null; }),
        call('pipe_runs').catch(function () { return null; }),
        dcall('asset_list').catch(function () { return null; }),
      ]).then(function (rs) {
        clear(execKv);
        var s = rs[0] && unwrap(rs[0]);
        var p = rs[1] && unwrap(rs[1]);
        var pr = rs[2] && unwrap(rs[2]);
        var schedStr = s
          ? (s.scheduler && s.scheduler.pause ? badge('挂起', 'warn') + ' ' : '') + '启用 ' + (s.enabled || 0) + ' / 共 ' + (s.count || 0) + ' 条'
          : '加载失败';
        var payStr = p
          ? (p.serving ? badge('服务中 :' + p.port, 'ok') + ' blob ' + (p.blobs || 0) + ' 个' : badge('停止', '')) + (p.bind_err ? ' · ⚠ ' + p.bind_err : '')
          : '加载失败';
        var items = pr && pr.items || [];
        var active = items.filter(function (i) { return i.active; }).length;
        var pipeStr = pr ? '活动 ' + active + ' / 累计 ' + (pr.count !== undefined ? pr.count : items.length) + ' 实例' : '加载失败';
        var al = rs[3] && unwrap(rs[3]);
        var alRows = al && al.rows || [];
        var alHealthy = alRows.filter(function (r) { return r.healthy; }).length;
        var assetStr = al
          ? '在册 ' + (al.total || 0) + ' · 健康 ' + alHealthy + (alRows.some(function (r) { return !r.healthy; }) ? '（缺失行 sweep 自动重下发）' : '')
          : '加载失败';
        execKv.appendChild(kvList([
          ['调度器', schedStr],
          ['载荷分发', payStr],
          ['编排实例', pipeStr],
          ['哨兵现场件', assetStr],
        ]));
      });
    }
    paintExec();
    onWsReady(paintExec);
    onForeignToolFinished(function () { paintExec().catch(function () { /* ignore */ }); });
  }

  function safeJson(s) {
    try { return JSON.parse(s); } catch (e) { return null; }
  }

  // ------------------------------------------------------------------
  // 分区：检测研判（P1 活体——议题流 + 扫描控制 + 详情 + 议题操作）
  // ------------------------------------------------------------------

  var LAYER_LABEL = { strong: '强信号', obfuscation: '混淆' };
  var STATUS_LABEL = { pending: '待研判', analyzed: '已研判', whitelisted: '已加白' };
  var STATUS_CLS = { pending: 'warn', analyzed: 'ok', whitelisted: '' };
  var FEEDBACK_LABEL = { false_positive: '误报', whitelist: '加白', miss_judged: '改判' };

  function renderWebDetect(root) {
    // ---- 扫描控制卡 ----
    var scanKv = h('div');
    var scanCard = card('本机扫描', '扫描根 = 档案环境假设；结论落插件数据树');
    var scanBtns = h('div', { class: 'gc-toolbar' });
    scanCard.appendChild(scanBtns);
    scanCard.appendChild(scanKv);
    root.appendChild(scanCard);

    var currentScanId = null;
    var pollTimer = null;

    function paintScan(e) {
      clear(scanBtns);
      clear(scanKv);
      var running = e && e.running;
      if (running) {
        var s = running.stats || {};
        scanBtns.appendChild(h('button', {
          class: 'gc-btn', text: '■ 取消扫描',
          onclick: function () {
            call('scan_cancel', { scan_id: running.scan_id }).then(function (r) {
              return refreshStatus();
            }).then(paintAll).catch(function (err) { alert(err.message); });
          },
        }));
        scanKv.appendChild(kvList([
          ['运行中', badge(running.scan_id, 'warn')],
          ['扫描根', running.root || '—'],
          ['进度', (s.files_scanned || 0) + ' 已扫 / ' + (s.files_seen || 0) + ' 可见 · 新议题 ' + (s.issues_new || 0) + ' · 直出 ' + (s.direct_rule || 0) + ' · 研判 ' + (s.judged || 0) + ' · 待研判 ' + (s.judge_pending || 0)],
        ]));
        if (!pollTimer) {
          pollTimer = setInterval(function () {
            // 分区切走自停：页内导航不重载文档，切走后扫描卡已不在文档里，
            // 不自停 = 扫描期间每 2s 一次空调用跑到扫描结束（切回来是新分区
            // 实例，paintScan 自带新拍）。
            if (!document.body.contains(scanCard)) { clearInterval(pollTimer); pollTimer = null; return; }
            refreshStatus().then(function () {
              var e2 = engineOf(snapshot());
              paintAll(e2);
              if (!e2 || !e2.running) { clearInterval(pollTimer); pollTimer = null; }
            }).catch(function () { /* 断线轮询静默重试 */ });
          }, 2000);
        }
      } else {
        scanBtns.appendChild(h('button', {
          class: 'gc-btn is-primary', text: '▶ 发起扫描',
          onclick: function () {
            scanBtns.querySelector('button').disabled = true;
            call('scan_start', {}).then(function (r) {
              currentScanId = unwrap(r).scan_id;
              return refreshStatus();
            }).then(function () { paintAll(engineOf(snapshot())); })
              .catch(function (err) { alert(err.message); paintAll(engineOf(snapshot())); });
          },
        }));
        var last = e && e.last_scan;
        scanKv.appendChild(kvList([
          ['状态', badge('空闲', 'ok')],
          ['最近扫描', last ? last.scan_id + ' · ' + last.status + ' · ' + fmtTs(last.started_ms) : '无扫描史'],
        ]));
      }
    }

    // ---- 议题流卡（过滤 + 多选 + 批量） ----
    var filter = { status: '', layer: '' };
    var checked = {};   // issue_id -> true
    var listItems = [];
    var listKv = h('div', { class: 'gc-issue-list' });
    var toolbar = h('div', { class: 'gc-toolbar' });
    var bulkBar = h('div', { class: 'gc-toolbar is-bulk' });
    var listCard = card('议题流', '点行看详情 · 勾选做批量');
    listCard.appendChild(toolbar);
    listCard.appendChild(bulkBar);
    listCard.appendChild(listKv);
    root.appendChild(listCard);

    function chip(label, active, onclick) {
      return h('button', {
        class: 'gc-chip' + (active ? ' is-active' : ''), text: label, onclick: function () { onclick(); },
      });
    }

    function paintToolbar() {
      clear(toolbar);
      [['', '全部'], ['pending', '待研判'], ['analyzed', '已研判'], ['whitelisted', '已加白']].forEach(function (p) {
        toolbar.appendChild(chip(p[1], filter.status === p[0], function () { filter.status = p[0]; loadList(); }));
      });
      toolbar.appendChild(h('span', { class: 'gc-tb-sep' }));
      [['', '全层'], ['strong', '强信号'], ['obfuscation', '混淆']].forEach(function (p) {
        toolbar.appendChild(chip(p[1], filter.layer === p[0], function () { filter.layer = p[0]; loadList(); }));
      });
      toolbar.appendChild(h('span', { class: 'gc-tb-sep' }));
      toolbar.appendChild(h('button', { class: 'gc-btn', text: '↻ 刷新', onclick: function () { loadList(); } }));
    }

    function paintBulk() {
      clear(bulkBar);
      var ids = Object.keys(checked);
      if (!ids.length) return;
      bulkBar.appendChild(h('span', { class: 'gc-note', text: '已选 ' + ids.length + ' 条：' }));
      [['false_positive', '标记误报'], ['whitelist', '豁免加白'], ['miss_judged', '漏报改判']].forEach(function (p) {
        bulkBar.appendChild(h('button', {
          class: 'gc-btn', text: p[1],
          onclick: function () {
            bulkBar.querySelectorAll('button').forEach(function (b) { b.disabled = true; });
            call('issue_feedback', { issue_ids: ids, feedback: p[0] }).then(function (r) {
              checked = {};
              return loadList();
            }).catch(function (err) { alert(err.message); loadList(); });
          },
        }));
      });
      bulkBar.appendChild(h('button', { class: 'gc-btn', text: '取消选择', onclick: function () { checked = {}; paintList(); paintBulk(); } }));
    }

    function paintList() {
      clear(listKv);
      if (!listItems.length) {
        listKv.appendChild(h('div', { class: 'gc-none-row', text: '无议题——发起一次扫描后这里长出议题流。' }));
        return;
      }
      listItems.forEach(function (i) {
        var cb = h('input', { type: 'checkbox' });
        cb.checked = !!checked[i.issue_id];
        cb.addEventListener('change', function () {
          if (cb.checked) checked[i.issue_id] = true; else delete checked[i.issue_id];
          paintBulk();
        });
        var row = h('div', { class: 'gc-issue-row' + (checked[i.issue_id] ? ' is-sel' : '') }, [
          cb,
          badge(LAYER_LABEL[i.layer] || i.layer, i.layer === 'strong' ? 'danger' : 'warn'),
          h('span', { class: 'gc-issue-path', text: i.path }),
          h('span', { class: 'gc-issue-rule', text: i.rule_id }),
          badge(STATUS_LABEL[i.status] || i.status, STATUS_CLS[i.status] || ''),
          i.feedback ? badge(FEEDBACK_LABEL[i.feedback] || i.feedback, 'plan') : null,
          h('span', { class: 'gc-issue-time', text: fmtTs(i.updated_ms) }),
        ].filter(Boolean));
        row.addEventListener('click', function (ev) {
          if (ev.target === cb) return; // 勾选不触发详情
          openDetail(i.issue_id);
        });
        listKv.appendChild(row);
      });
    }

    function loadList() {
      paintToolbar();
      var args = { limit: 200 };
      if (filter.status) args.status = filter.status;
      if (filter.layer) args.layer = filter.layer;
      return call('issue_list', args).then(function (r) {
        listItems = unwrap(r).items || [];
        paintList();
      }).catch(function (err) {
        clear(listKv);
        listKv.appendChild(h('div', { class: 'gc-none-row', text: '议题加载失败：' + err.message }));
      });
    }

    // ---- 详情卡（九字段 + meta + 议题操作） ----
    var detailKv = h('div');
    var detailOps = h('div', { class: 'gc-toolbar' });
    var detailCard = card('议题详情', '研判九字段结论 + meta 侧账');
    detailCard.appendChild(detailOps);
    detailCard.appendChild(detailKv);
    root.appendChild(detailCard);

    function openDetail(issueId) {
      clear(detailOps);
      clear(detailKv);
      detailKv.appendChild(h('div', { class: 'gc-none-row', text: '加载中…' }));
      call('issue_get', { issue_id: issueId }).then(function (r) {
        var d = unwrap(r);
        var i = d.issue;
        var a = d.analysis;
        clear(detailKv);
        clear(detailOps);
        // 议题操作三值 + 重研判（已定案的议题操作键诚实失败——后端拒绝）。
        [['false_positive', '标记误报'], ['whitelist', '豁免加白'], ['miss_judged', '漏报改判']].forEach(function (p) {
          detailOps.appendChild(h('button', {
            class: 'gc-btn', text: p[1],
            onclick: function () {
              call('issue_feedback', { issue_id: i.issue_id, feedback: p[0] })
                .then(function () { return openDetail(i.issue_id); })
                .then(loadList)
                .catch(function (err) { alert(err.message); });
            },
          }));
        });
        detailOps.appendChild(h('button', {
          class: 'gc-btn', text: '↻ 重研判',
          onclick: function () {
            detailKv.insertBefore(h('div', { class: 'gc-none-row', text: '重研判中…' }), detailKv.firstChild);
            // rejudge 返回 stats/notes/analysis 投影——详情面直接重拉 issue_get
            // 单源刷新（rejudge 载荷不含 Issue 本体，别拼两源）。
            call('issue_rejudge', { issue_id: i.issue_id })
              .then(function () { return call('issue_get', { issue_id: i.issue_id }); })
              .then(function (r3) {
                var d = unwrap(r3);
                paintDetail(d.issue, d.analysis);
              })
              .then(loadList)
              .catch(function (err) { alert(err.message); loadList(); });
          },
        }));
        paintDetail(i, a);
      }).catch(function (err) {
        clear(detailKv);
        detailKv.appendChild(emptyBanner('详情加载失败', err.message));
      });
    }

    function paintDetail(i, a) {
      clear(detailKv);
      var statusCell = h('span');
      statusCell.appendChild(badge(STATUS_LABEL[i.status] || i.status, STATUS_CLS[i.status] || ''));
      if (i.feedback) statusCell.appendChild(badge(FEEDBACK_LABEL[i.feedback] || i.feedback, 'plan'));
      var pairs = [
        ['议题', i.issue_id + ' · ' + (LAYER_LABEL[i.layer] || i.layer) + ' · 规则 ' + i.rule_id],
        ['路径', i.path],
        ['指纹', i.content_md5 + ' · 命中 ' + i.hit_count + ' 次'],
        ['状态', statusCell],
      ];
      if (!a) {
        pairs.push(['结论', '尚无结论（待研判）——重研判或等下轮扫描']);
      } else {
        var c = a.core || a;
        var m = a.meta || {};
        pairs.push(['结论', badge(c.verdict, c.verdict === 'malicious' ? 'danger' : (c.verdict === 'suspicious' ? 'warn' : 'ok')) + ' 置信 ' + c.confidence]);
        pairs.push(['入口', c.entry]);
        pairs.push(['落点', c.location]);
        pairs.push(['编码层', c.encoding]);
        pairs.push(['理由', c.reason]);
        pairs.push(['建议', c.suggestion]);
        pairs.push(['来源', (m.source || '—') + (m.model ? ' · ' + m.model : '') + ' · token ' + (m.input_tokens || 0) + '+' + (m.output_tokens || 0) + ' · ' + (m.elapsed_ms || 0) + 'ms']);
        var evs = c.evidence || [];
        if (evs.length) {
          pairs.push(['证据', h('div', { class: 'gc-evidence' }, evs.map(function (e) {
            return h('div', { class: 'gc-evidence-line' }, [
              h('span', { class: 'gc-evidence-ln', text: 'L' + e.line }),
              h('code', { class: 'gc-evidence-snippet', text: e.snippet }),
            ]);
          }))]);
        }
        if (m.raw) pairs.push(['原始回包', h('code', { class: 'gc-evidence-snippet', text: String(m.raw).slice(0, 400) })]);
      }
      detailKv.appendChild(kvList(pairs));
    }

    function paintAll(e) { paintScan(e); }

    // 装配：先画快照态，桥就绪后活体。
    paintScan(engineOf(snapshot()));
    paintToolbar();
    paintList();
    onWsReady(function () {
      loadList();
      refreshStatus().then(function () {
        var e = engineOf(snapshot());
        paintAll(e);
        if (e && e.running && !pollTimer) {
          // 页面装载时已有扫描在跑——补挂轮询。
          paintScan(e);
        }
      }).catch(function () { /* ignore */ });
    });
    // 工具完成事件 → 列表与扫描态刷新（反馈/研判/扫描收尾的页面实时性）。
    onForeignToolFinished(function () {
      loadList();
      refreshStatus().then(function () { paintAll(engineOf(snapshot())); }).catch(function () { /* ignore */ });
    });
  }

  // ------------------------------------------------------------------
  // 分区：信息收集（批次 B——结构快照 / 变化基线 / 服务面探测 / 数据面）
  // ------------------------------------------------------------------

  var PROBE_STATUS_LABEL = { open: '开放', closed: '关闭', filtered: '过滤' };
  var PROBE_STATUS_CLS = { open: 'danger', closed: 'ok', filtered: 'warn' };

  // 顶栏当前目标徽标（renderShell 常驻——数据按当前目标过滤的全局锚点提示）。
  var topbarTargetEl = null;
  function paintTopTarget() {
    if (!topbarTargetEl || !topbarTargetEl.isConnected) return;
    clear(topbarTargetEl);
    var e = engineOf(snapshot());
    var t = e && e.targets;
    var cur = t && t.current_target;
    if (!cur) return;
    var roster = (t.targets || []);
    var row = roster.filter(function (x) { return x.target_id === cur; })[0];
    topbarTargetEl.appendChild(badge('目标 ' + (row ? row.name : cur), cur === 'local' ? 'plan' : 'warn'));
  }

  // 可用目标清单（信息收集/攻击行动两分区共用——本机除外 + 不含已移除）。
  function targetsOf() {
    var e = engineOf(snapshot());
    var t = e && e.targets && e.targets.targets ? e.targets.targets : [];
    return t.filter(function (x) { return x.target_id !== 'local' && x.status !== 'removed'; });
  }

  function renderWebRecon(root) {
    // ---- 卡 1：结构快照（发起侦察 + 快照清单 + 详情） ----
    var snapKv = h('div', { class: 'gc-issue-list' });
    var snapDetail = h('div');
    var snapBtns = h('div', { class: 'gc-toolbar' });
    var snapCard = card('结构快照', 'walk 扫描根：文件清单基料 + 指纹识别 + 敏感检查单（读面·不受赛后闸）');
    snapCard.appendChild(snapBtns);
    snapCard.appendChild(snapKv);
    snapCard.appendChild(snapDetail);
    root.appendChild(snapCard);

    var recons = [];

    function paintSnapBtns() {
      clear(snapBtns);
      snapBtns.appendChild(h('button', {
        class: 'gc-btn is-primary', text: '⟲ 发起本机侦察',
        onclick: function () {
          snapBtns.querySelector('button').disabled = true;
          call('recon_run', {}).then(function (r) {
            var s = unwrap(r).snapshot;
            if (s && s.recon_id) openReconDetail(s.recon_id);
            return loadRecons();
          }).catch(function (err) { alert(err.message); })
            .then(function () { paintSnapBtns(); });
        },
      }));
    }

    function paintSnaps() {
      clear(snapKv);
      if (!recons.length) {
        snapKv.appendChild(h('div', { class: 'gc-none-row', text: '无快照——发起一次侦察后这里长出结构清单。' }));
        return;
      }
      recons.slice().reverse().forEach(function (s) {
        snapKv.appendChild(h('div', { class: 'gc-issue-row', 'data-recon': s.recon_id }, [
          h('span', { class: 'gc-issue-rule', text: s.recon_id }),
          h('span', { class: 'gc-issue-path', text: fmtTs(s.created_ms) + ' · ' + s.files_seen + ' 文件 / ' + s.dirs_seen + ' 目录 · 深 ' + s.depth_reached }),
          s.truncated ? badge('截断', 'warn') : null,
          (s.fingerprint || []).length ? badge('指纹 ' + s.fingerprint.length, 'plan') : null,
          (s.sensitive || []).length ? badge('敏感 ' + s.sensitive.length, 'danger') : null,
        ].filter(Boolean)));
      });
      Array.prototype.forEach.call(snapKv.querySelectorAll('[data-recon]'), function (row) {
        row.addEventListener('click', function () { openReconDetail(row.getAttribute('data-recon')); });
      });
    }

    function openReconDetail(reconId) {
      clear(snapDetail);
      snapDetail.appendChild(h('div', { class: 'gc-none-row', text: '加载详情…' }));
      call('recon_get', { recon_id: reconId }).then(function (r) {
        var s = unwrap(r);
        clear(snapDetail);
        var pairs = [
          ['快照', s.recon_id + ' · ' + fmtTs(s.created_ms)],
          ['扫描根', s.root],
          ['树指纹', (s.tree_hash || '—') + '（' + (s.file_lines_count || 0) + ' 行基料）'],
          ['规模', s.files_seen + ' 文件 / ' + s.dirs_seen + ' 目录 / 深 ' + s.depth_reached + (s.truncated ? '（截断——帽触顶诚实停）' : '')],
        ];
        if ((s.fingerprint || []).length) {
          pairs.push(['指纹', h('div', { class: 'gc-evidence' }, s.fingerprint.map(function (f) {
            return h('div', { class: 'gc-evidence-line' }, [
              badge(f.kind, 'plan'),
              h('span', { text: f.name + ' ← ' }),
              h('code', { class: 'gc-evidence-snippet', text: f.evidence }),
            ]);
          }))]);
        }
        if ((s.sensitive || []).length) {
          pairs.push(['敏感', h('div', { class: 'gc-evidence' }, s.sensitive.map(function (x) {
            return h('div', { class: 'gc-evidence-line' }, [
              badge(x.kind === 'flag' ? 'flag' : '凭据', x.kind === 'flag' ? 'danger' : 'warn'),
              h('code', { class: 'gc-evidence-snippet', text: x.path + (x.snippet ? ' · ' + x.snippet : '') }),
              h('span', { class: 'gc-note', text: x.reason }),
            ]);
          }))]);
        }
        (s.notes || []).forEach(function (n) { pairs.push(['注记', n]); });
        snapDetail.appendChild(kvList(pairs));
      }).catch(function (err) {
        clear(snapDetail);
        snapDetail.appendChild(emptyBanner('详情加载失败', err.message));
      });
    }

    function loadRecons() {
      return call('recon_list', {}).then(function (r) {
        recons = unwrap(r).items || [];
        paintSnaps();
        paintDiffBar();
      });
    }

    // ---- 卡 2：变化基线（两快照结构 diff） ----
    var diffBase = null, diffTarget = null;
    var diffKv = h('div');
    var diffBar = h('div', { class: 'gc-toolbar' });
    var diffCard = card('变化基线', '两快照结构 diff：新增 / 移除 / 内容变更（列表截断 100，总数权威）');
    diffCard.appendChild(diffBar);
    diffCard.appendChild(diffKv);
    root.appendChild(diffCard);

    function makeSel(onChange, placeholder) {
      var s = h('select', {
        class: 'gc-select',
        onchange: function () { onChange(s.value); },
      }, [h('option', { value: '', text: placeholder })]);
      recons.forEach(function (snap) {
        s.appendChild(h('option', { value: snap.recon_id, text: snap.recon_id + '（' + fmtTs(snap.created_ms) + '）' }));
      });
      if (recons.length === 1 && !diffBase) s.value = recons[0].recon_id;
      return s;
    }

    function paintDiffBar() {
      clear(diffBar);
      if (recons.length < 2) {
        diffBar.appendChild(h('span', { class: 'gc-note', text: '至少两份快照后可做对照。' }));
        return;
      }
      var baseSel = makeSel(function (v) { diffBase = v; }, '基线快照…');
      var tgtSel = makeSel(function (v) { diffTarget = v; }, '对照快照…');
      if (diffBase) baseSel.value = diffBase;
      if (diffTarget) tgtSel.value = diffTarget;
      diffBar.appendChild(baseSel);
      diffBar.appendChild(h('span', { class: 'gc-note', text: '→' }));
      diffBar.appendChild(tgtSel);
      diffBar.appendChild(h('button', {
        class: 'gc-btn', text: '对照 diff',
        onclick: function () {
          if (!diffBase || !diffTarget) { alert('先选基线与对照快照'); return; }
          if (diffBase === diffTarget) { alert('基线与对照不能是同一份快照'); return; }
          clear(diffKv);
          diffKv.appendChild(h('div', { class: 'gc-none-row', text: '对照中…' }));
          call('recon_diff', { baseline_id: diffBase, recon_id: diffTarget })
            .then(function (r) { paintDiff(unwrap(r)); })
            .catch(function (err) { clear(diffKv); diffKv.appendChild(emptyBanner('对照失败', err.message)); });
        },
      }));
    }

    function paintDiff(d) {
      clear(diffKv);
      var head = [
        ['对照', d.baseline_id + ' → ' + d.recon_id],
        ['结论', d.tree_changed ? badge('结构有变化', 'danger') : badge('无结构变化', 'ok')],
      ];
      diffKv.appendChild(kvList(head));
      var show = function (title, items, total, cls) {
        var pairs = [[title, badge(String(total) + ' 项', total ? cls : 'ok')]];
        if (items.length) {
          pairs.push(['明细', h('div', { class: 'gc-evidence' }, items.map(function (p) {
            return h('div', { class: 'gc-evidence-line' }, [h('code', { class: 'gc-evidence-snippet', text: p })]);
          }))]);
        }
        diffKv.appendChild(kvList(pairs));
      };
      show('新增', d.added || [], d.added_total || 0, 'warn');
      show('移除', d.removed || [], d.removed_total || 0, 'warn');
      show('内容变更', d.changed || [], d.changed_total || 0, 'danger');
    }

    // ---- 卡 3：服务面探测（目标 + 端口 + 基线 diff 重置疑似） ----
    var probeKv = h('div');
    var probeBar = h('div', { class: 'gc-toolbar' });
    var probeCard = card('服务面探测', 'TCP 三态（开放/关闭/过滤）+ banner 尽力抓取；基线 diff 命中报重置疑似');
    probeCard.appendChild(probeBar);
    probeCard.appendChild(probeKv);
    root.appendChild(probeCard);

    var probeTarget = null;

    function paintProbeBar() {
      clear(probeBar);
      var ts = targetsOf();
      if (!ts.length) {
        probeBar.appendChild(h('span', { class: 'gc-note', text: '无可用远端目标——先在「检测研判/设置」target_add 接入。' }));
        return;
      }
      var selEl = h('select', { class: 'gc-select', onchange: function () { probeTarget = selEl.value; } });
      ts.forEach(function (t) {
        selEl.appendChild(h('option', { value: t.target_id, text: t.name + '（' + t.host + '）' }));
      });
      if (!probeTarget || !ts.some(function (t) { return t.target_id === probeTarget; })) {
        var cur = engineOf(snapshot()) && engineOf(snapshot()).current_target;
        probeTarget = ts.some(function (t) { return t.target_id === cur; }) ? cur : ts[0].target_id;
      }
      selEl.value = probeTarget;
      probeBar.appendChild(selEl);
      var portsInput = h('input', { class: 'gc-input', placeholder: '端口（空=缺省族，逗号分隔如 22,80,3306）' });
      probeBar.appendChild(portsInput);
      probeBar.appendChild(h('button', {
        class: 'gc-btn is-primary', text: '▶ 探测',
        onclick: function () {
          var args = { target_id: probeTarget };
          var raw = portsInput.value.trim();
          if (raw) {
            var ports = raw.split(/[,\s]+/).map(function (x) { return parseInt(x, 10); })
              .filter(function (n) { return n > 0 && n < 65536; });
            if (!ports.length) { alert('端口解析失败——给 1-65535 的数字'); return; }
            args.ports = ports;
          }
          clear(probeKv);
          probeKv.appendChild(h('div', { class: 'gc-none-row', text: '探测中（每端口 connect 1.5s 级——耐心）…' }));
          call('probe_run', args).then(function (r) {
            paintProbeReport(unwrap(r));
          }).catch(function (err) {
            clear(probeKv);
            probeKv.appendChild(emptyBanner('探测失败', err.message));
          });
        },
      }));
    }

    function paintProbeReport(rep) {
      clear(probeKv);
      var head = [
        ['目标', rep.target_id + ' · ' + fmtTs(rep.created_ms)],
      ];
      if (rep.reset_suspected) {
        head.push(['重置疑似', badge('命中——端口面/banner 有变化（防重置意识！）', 'danger')]);
      } else if (rep.baseline_created_ms) {
        head.push(['基线对照', badge('无变化', 'ok')]);
      } else {
        head.push(['基线对照', '首测（无基线）']);
      }
      if ((rep.opened || []).length) head.push(['新开端口', rep.opened.join('，')]);
      if ((rep.closed || []).length) head.push(['关闭端口', rep.closed.join('，')]);
      if ((rep.banner_changed || []).length) head.push(['banner 变化', h('div', { class: 'gc-evidence' }, rep.banner_changed.map(function (b) {
        return h('div', { class: 'gc-evidence-line' }, [h('code', { class: 'gc-evidence-snippet', text: b })]);
      }))]);
      probeKv.appendChild(kvList(head));
      if ((rep.rows || []).length) {
        probeKv.appendChild(h('div', { class: 'gc-evidence' }, rep.rows.map(function (row) {
          return h('div', { class: 'gc-evidence-line' }, [
            badge(PROBE_STATUS_LABEL[row.status] || row.status, PROBE_STATUS_CLS[row.status] || ''),
            h('span', { text: row.port + ' ' + row.service + ' · ' + row.latency_ms + 'ms' }),
            row.banner ? h('code', { class: 'gc-evidence-snippet', text: '「' + row.banner + '」' }) : null,
          ].filter(Boolean));
        })));
      }
      if ((rep.notes || []).length) {
        rep.notes.forEach(function (n) { probeKv.appendChild(h('div', { class: 'gc-none-row', text: '注记: ' + n })); });
      }
    }

    function loadProbeLatest() {
      var ts = targetsOf();
      var tid = probeTarget || (ts[0] && ts[0].target_id);
      if (!tid) return Promise.resolve();
      return call('probe_get', { target_id: tid }).then(function (r) {
        var d = unwrap(r);
        if (d.latest) paintProbeReport(d.latest);
        else {
          clear(probeKv);
          probeKv.appendChild(h('div', { class: 'gc-none-row', text: '该目标无探测史——发起一次探测后这里长出报告。' }));
        }
      }).catch(function () { /* 无史/目标缺席——静默空态 */ });
    }

    // ---- 卡 4：侦察数据面（双平台命令表 + 端口族 + 表计数） ----
    var tablesKv = h('div');
    var tablesCard = card('探测参考与端口族', '数据面直读（展示面——引擎不执行命令）；表文件在插件配置目录 recon/ 下可换');
    tablesCard.appendChild(tablesKv);
    root.appendChild(tablesCard);

    function paintTables(t) {
      clear(tablesKv);
      var plat = navigator.platform || '';
      var isWin = /Win/i.test(plat);
      var cmds = t.commands && t.commands.commands ? t.commands.commands : [];
      if (cmds.length) {
        var head = h('div', { class: 'gc-toolbar' });
        var platBtn = h('button', {
          class: 'gc-btn', text: '平台：' + (isWin ? 'Windows' : 'Linux'),
          onclick: function () { isWin = !isWin; paintPlat(); },
        });
        head.appendChild(platBtn);
        head.appendChild(h('span', { class: 'gc-note', text: (t.commands.note || '') + '（占位符 <host>/<port>/<user>）' }));
        tablesKv.appendChild(head);
        var list = h('div', { class: 'gc-evidence' });
        function paintPlat() {
          platBtn.textContent = '平台：' + (isWin ? 'Windows' : 'Linux');
          clear(list);
          cmds.forEach(function (c) {
            list.appendChild(h('div', { class: 'gc-evidence-line' }, [
              badge(c.service, 'plan'),
              h('code', { class: 'gc-evidence-snippet', text: isWin ? c.windows : c.linux }),
            ]));
          });
        }
        paintPlat();
        tablesKv.appendChild(list);
      }
      var fams = t.probe_ports && t.probe_ports.families ? t.probe_ports.families : [];
      if (fams.length) {
        var famList = h('div', { class: 'gc-evidence' });
        fams.forEach(function (f) {
          famList.appendChild(h('div', { class: 'gc-evidence-line' }, [
            badge(f.default ? '缺省族' : '显式', f.default ? 'warn' : ''),
            h('span', { text: f.port + ' ' + f.service + (f.banner ? ' · 抓 banner' : '') }),
          ]));
        });
        tablesKv.appendChild(kvList([['端口族', famList]]));
      }
      var fpCount = t.fingerprints && t.fingerprints.markers ? t.fingerprints.markers.length : 0;
      var scCount = t.sensitive && t.sensitive.checks ? t.sensitive.checks.length : 0;
      tablesKv.appendChild(kvList([
        ['指纹标记', fpCount + ' 条 · 敏感检查 ' + scCount + ' 条'],
      ]));
      (t.notes || []).forEach(function (n) {
        tablesKv.appendChild(h('div', { class: 'gc-none-row', text: n }));
      });
    }

    function loadTables() {
      return call('recon_tables', {}).then(function (r) {
        paintTables(unwrap(r));
      }).catch(function (err) {
        clear(tablesKv);
        tablesKv.appendChild(emptyBanner('数据面加载失败', err.message));
      });
    }

    // 装配：桥就绪后拉三面；工具完成事件刷新清单。
    paintSnapBtns();
    paintSnaps();
    paintDiffBar();
    paintProbeBar();
    onWsReady(function () {
      loadRecons();
      loadProbeLatest();
      loadTables();
    });
    onForeignToolFinished(function () {
      loadRecons();
    });
  }

  // ------------------------------------------------------------------
  // 分区：攻击行动（批次三——资产/动作/编排/调度四子页点亮：入口/后门台账 +
  // 请求编辑器 + 缴获区 / 动作库 + 终端 / 契约库 + 运行实例 / 行动计划 +
  // 调度清单；载荷库/情报两子页灰置占位随批次三装配）
  // ------------------------------------------------------------------

  var ENTRY_PROBE_LABEL = { alive: '存活', dead: '失活', unknown: '未探' };
  var ENTRY_PROBE_CLS = { alive: 'ok', dead: 'danger', unknown: 'warn' };
  var ENTRY_KIND_LABEL = { entry: '入口', backdoor: '后门' };
  var ENTRY_KIND_CLS = { entry: 'plan', backdoor: 'danger' };
  var CAPTURE_STATUS_LABEL = { stored: '在库', confirmed: '已转入口' };
  var CAPTURE_STATUS_CLS = { stored: 'warn', confirmed: 'ok' };
  var HTTP_METHODS = ['GET', 'POST', 'PUT', 'DELETE', 'PATCH', 'HEAD', 'OPTIONS'];

  // 攻击行动子页骨架（六枚全点亮——批次三 A-C 资产/动作/编排/调度，
  // 批次三 D 载荷库/情报；ghost 字段留作钉住历史断言，渲染分支已退役）。
  var WEB_ACTION_TABS = [
    { id: 'assets', title: '资产', ghost: false },
    { id: 'orchestrate', title: '编排', ghost: false },
    { id: 'moves', title: '动作', ghost: false },
    { id: 'schedule', title: '调度', ghost: false },
    { id: 'payloads', title: '载荷库', ghost: false },
    { id: 'intel', title: '情报', ghost: false },
  ];

  // 极简模态（编辑/请求编辑器/入库/转入口共用——单开不叠放；点背景不关，
  // 防表单误触丢失）。
  function openModal(title, buildBody) {
    var backdrop = h('div', { class: 'gc-modal-backdrop' });
    var box = h('div', { class: 'gc-modal' });
    box.appendChild(h('div', { class: 'gc-modal-head' }, [
      h('h3', { text: title }),
      h('button', { class: 'gc-btn', text: '✕ 关闭', onclick: function () { close(); } }),
    ]));
    var body = h('div', { class: 'gc-modal-body' });
    box.appendChild(body);
    backdrop.appendChild(box);
    document.body.appendChild(backdrop);
    function close() { if (backdrop.parentNode) document.body.removeChild(backdrop); }
    buildBody(body, close);
    return close;
  }

  function formRow(labelText, inputEl, note) {
    var row = h('div', { class: 'gc-form-row' }, [
      h('label', { class: 'gc-form-label', text: labelText }),
      inputEl,
    ]);
    if (note) row.appendChild(h('span', { class: 'gc-note', text: note }));
    return row;
  }

  function wideInput(placeholder, value) {
    var i = h('input', { class: 'gc-input is-wide', placeholder: placeholder || '' });
    if (value) i.value = value;
    return i;
  }

  function wideArea(placeholder, value, rows) {
    var t = h('textarea', { class: 'gc-input is-wide gc-area', rows: rows || 3, placeholder: placeholder || '' });
    if (value) t.value = value;
    return t;
  }

  function selectOf(options, value) {
    var s = h('select', { class: 'gc-select' });
    options.forEach(function (o) {
      s.appendChild(h('option', { value: o, text: o }));
    });
    if (value) s.value = value;
    return s;
  }

  // 「Key: Value」行 ⇄ 头对象（编辑面——无冒号/空行跳过，键空白修剪）。
  function parseHeaderLines(text) {
    var out = {};
    String(text || '').split('\n').forEach(function (line) {
      var i = line.indexOf(':');
      if (i <= 0) return;
      var k = line.slice(0, i).trim();
      var v = line.slice(i + 1).trim();
      if (k) out[k] = v;
    });
    return out;
  }

  function headerLines(obj) {
    return Object.keys(obj || {}).map(function (k) { return k + ': ' + obj[k]; }).join('\n');
  }

  // 页面入库走 UTF-8 文本编码（二进制缴获请走 agent 工具直传 base64）。
  function b64OfText(s) {
    return btoa(unescape(encodeURIComponent(s)));
  }

  // 执行通道声明字段组（新建/编辑入口共用）。enabled=是否勾选、exec=已有
  // 声明（编辑回填）；read() 返回声明对象或 null（未勾选）——提交时
  // entry_add 带 exec 对象 / entry_update 按三态带对象或 null。
  function execDeclFields(enabled, exec) {
    var chk = h('input', { type: 'checkbox' });
    chk.checked = !!enabled;
    var box = h('div');
    var param = wideInput('cmd', (exec && exec.param) || 'cmd');
    var place = selectOf(['query', 'body', 'header'], (exec && exec.place) || 'query');
    var encode = selectOf(['raw', 'base64'], (exec && exec.encode) || 'raw');
    var outP = wideInput('OUT·（可空）', (exec && exec.out_prefix) || '');
    var outS = wideInput('·END（可空）', (exec && exec.out_suffix) || '');
    function paint() {
      clear(box);
      if (!chk.checked) {
        box.appendChild(h('div', { class: 'gc-note', text: '未声明执行通道——该入口不能发命令（act_run 的 exec 步 / 终端不可用）。' }));
        return;
      }
      box.appendChild(formRow('参数名', param, '命令值落位的参数名'));
      box.appendChild(formRow('落位', place, 'query=URL 追加 / body=整替请求体 / header=注入头'));
      box.appendChild(formRow('编码', encode, 'raw 原样 / base64'));
      box.appendChild(formRow('输出起标', outP, '成对声明——响应按 双marker 切取命令输出；缺席=全 body'));
      box.appendChild(formRow('输出止标', outS));
    }
    chk.onchange = paint;
    paint();
    function read() {
      if (!chk.checked) return null;
      var decl = { param: param.value.trim(), place: place.value, encode: encode.value };
      var p = outP.value.trim(), s = outS.value.trim();
      if (p || s) { decl.out_prefix = p; decl.out_suffix = s; }
      return decl;
    }
    return { chk: chk, box: box, read: read };
  }

  // 'k=v; k2=v2' → {k:v,…}（终端会话连续性——本端持态回传；空文本=null
  // 不带 cookies 参数）。
  function parseCookieText(text) {
    var out = {};
    String(text || '').split(';').forEach(function (pair) {
      var i = pair.indexOf('=');
      if (i <= 0) return;
      var k = pair.slice(0, i).trim();
      var v = pair.slice(i + 1).trim();
      if (k) out[k] = v;
    });
    return Object.keys(out).length ? out : null;
  }

  // 'Key=Value' 行 → {Key:Value,…}（act_run 调用方变量；空文本=null）。
  function parseVarsText(text) {
    var out = {};
    String(text || '').split('\n').forEach(function (line) {
      var i = line.indexOf('=');
      if (i <= 0) return;
      var k = line.slice(0, i).trim();
      var v = line.slice(i + 1).trim();
      if (k) out[k] = v;
    });
    return Object.keys(out).length ? out : null;
  }

  // 目标选择器（本机 + 远端；缺省当前目标）。
  function targetSelect(current) {
    var s = h('select', { class: 'gc-select' });
    var e = engineOf(snapshot());
    var cur = e && e.current_target;
    var opts = [{ id: cur || 'local', name: '本机' }].concat(targetsOf());
    opts.forEach(function (t) {
      s.appendChild(h('option', { value: t.target_id, text: t.name + '（' + (t.host || 'local') + '）' }));
    });
    if (current && opts.some(function (t) { return t.target_id === current; })) s.value = current;
    return s;
  }

  function renderWebAction(root) {
    // ---- 子页签骨架（资产点亮） ----
    var tabBar = h('div', { class: 'gc-tabs' });
    var pane = h('div');
    root.appendChild(tabBar);
    root.appendChild(pane);
    var curTab = 'assets';

    function paintTabs() {
      clear(tabBar);
      WEB_ACTION_TABS.forEach(function (t) {
        tabBar.appendChild(h('button', {
          class: 'gc-tab' + (t.id === curTab ? ' is-active' : ''),
          text: t.title,
          onclick: function () { curTab = t.id; paintTabs(); paintPane(); },
        }));
      });
    }

    function paintPane() {
      clear(pane);
      var t = WEB_ACTION_TABS.filter(function (x) { return x.id === curTab; })[0];
      if (!t) return;
      if (t.id === 'moves') { paintMoves(pane); return; }
      if (t.id === 'orchestrate') { paintOrchestrate(pane); return; }
      if (t.id === 'schedule') { paintSchedule(pane); return; }
      if (t.id === 'payloads') { paintPayloads(pane); return; }
      if (t.id === 'intel') { paintIntel(pane); return; }
      paintAssets(pane);
    }

    // ================= 动作子页（批次三 A——动作即数据文件） =================
    var ACT_CATEGORY_LABEL = {
      strike: '首轮打击', recon: '侦察', privilege: '提权',
      credential: '凭据', custom: '自定义',
    };
    var ACT_RISK_CLS = { low: 'ok', medium: 'warn', high: 'danger', critical: 'danger' };

    function paintMoves(host) {
      var actList = h('div', { class: 'gc-issue-list' });
      var actBar = h('div', { class: 'gc-toolbar' });
      var errBanner = h('div');
      var actCard = card('动作库', '动作即数据文件（config/actions/*.json）——手编即生效；坏包不炸清单也不静默（errors 诚实列）。运行经宿主安全闸（审批/审计/急停）后放行。');
      actCard.appendChild(actBar);
      actCard.appendChild(errBanner);
      actCard.appendChild(actList);
      host.appendChild(actCard);

      var runList = h('div', { class: 'gc-issue-list' });
      var runCard = card('运行史', 'act_run 落档（新在前）——expect 判定 / on_fail 语义 / 急停中止点都在记录里。');
      runCard.appendChild(runList);
      host.appendChild(runCard);

      // ================= 后门工作区（批次三 E——落点评估 + 模板部署 + 探活） =================
      var bdCard = card('后门工作区', 'bd_site_eval 机械评估落点（webroot/可写/临时分类——参考位非已验证可写，路径按现场核对）；bd_deploy 渲染语言模板（{pass} 门）base64 经执行通道写入 + 探活回读校验；语言包在插件配置目录 language/<lang>/bd.tmpl。');
      var bdBar = h('div', { class: 'gc-toolbar' });
      var bdLangBar = h('div', { class: 'gc-note' });
      var bdCandList = h('div', { class: 'gc-issue-list' });
      bdCard.appendChild(bdBar);
      bdCard.appendChild(bdLangBar);
      bdCard.appendChild(bdCandList);
      var bdDepBox = h('div');
      bdCard.appendChild(bdDepBox);
      host.appendChild(bdCard);

      var bdLangs = [];

      function paintBdBar() {
        clear(bdBar);
        bdBar.appendChild(h('button', { class: 'gc-btn', text: '↻ 刷新', onclick: loadBd }));
        bdBar.appendChild(h('button', {
          class: 'gc-btn', text: '◎ 落点评估',
          onclick: function () {
            bdCandList.appendChild(h('div', { class: 'gc-none-row', text: '评估中…' }));
            call('bd_site_eval').then(function (r) { paintBdCands(unwrap(r)); }).catch(function (err) {
              clear(bdCandList);
              bdCandList.appendChild(emptyBanner('落点评估失败', err.message));
            });
          },
        }));
      }

      function paintBdLangs() {
        clear(bdLangBar);
        if (!bdLangs.length) {
          bdLangBar.textContent = '语言包：未部署（配置目录 language/<lang>/bd.tmpl 缺席——种子包 language/ 拷入即生效）。';
          return;
        }
        bdLangBar.textContent = '语言包：';
        bdLangs.forEach(function (l) {
          bdLangBar.appendChild(h('span', { class: 'gc-note', text: ' ' }));
          bdLangBar.appendChild(badge(l.lang + ' · 模板 ' + l.template_chars + ' 字', l.has_template ? 'plan' : ''));
        });
      }

      function paintBdCands(v) {
        clear(bdCandList);
        bdCandList.appendChild(h('div', { class: 'gc-note', text: '快照 ' + (v.recon_id || '—') + ' · 目录 ' + (v.dirs_seen || 0) + ' 个' }));
        (v.notes || []).forEach(function (n) {
          bdCandList.appendChild(h('div', { class: 'gc-note', text: n }));
        });
        var cands = v.items || [];
        if (!cands.length) {
          bdCandList.appendChild(h('div', { class: 'gc-none-row', text: '无候选——先跑结构侦察（检测研判页发起扫描）再评估。' }));
          return;
        }
        bdCandList.appendChild(h('div', { class: 'gc-note', text: '候选列出 ' + (v.listed || cands.length) + ' / 共 ' + (v.total || cands.length) + '（分类分排序）' }));
        cands.forEach(function (c) {
          bdCandList.appendChild(h('div', { class: 'gc-issue-row', 'data-bdpath': c.path }, [
            badge('分 ' + c.score, 'warn'),
            h('span', { class: 'gc-issue-path', text: c.path }),
            h('span', { class: 'gc-issue-rule', text: (c.classes || []).join('/') + ' · ' + (c.why || '') }),
            h('button', { class: 'gc-btn', text: '用此落点', onclick: function (ev) { ev.stopPropagation(); depPath.value = c.path; } }),
          ]));
        });
      }

      // 部署表单（入口=执行通道入口；目标→入口级联与运行动作同构）。
      var bdT = targetSelect(null);
      var bdEntrySel = h('select', { class: 'gc-select' });
      var depLang = h('select', { class: 'gc-select' });
      var depPath = wideInput('落点绝对路径（≤256 字符；从落点评估候选「用此落点」带填）', '');
      var depPass = wideInput('口令（4-64 字符）', '');
      var depShell = h('select', { class: 'gc-select' });
      ['sh', 'cmd'].forEach(function (s) { depShell.appendChild(h('option', { value: s, text: s })); });
      var depTimeout = wideInput('秒（1-60，缺省 15）', '');
      var depResult = h('div');
      bdDepBox.appendChild(formRow('执行入口', bdEntrySel, 'bd_deploy 经该入口执行通道写入+探活——选已探活的后门/入口（entry_add kind=backdoor）'));
      bdDepBox.appendChild(formRow('语言', depLang));
      bdDepBox.appendChild(formRow('落点路径', depPath));
      bdDepBox.appendChild(formRow('口令', depPass));
      bdDepBox.appendChild(formRow('壳', depShell, '写入与探活命令按壳派生（sh=base64 管道 / cmd=PowerShell 字节读写）'));
      bdDepBox.appendChild(formRow('超时', depTimeout));
      bdDepBox.appendChild(h('button', {
        class: 'gc-btn is-primary', text: '⇩ 部署后门',
        onclick: function () {
          if (!bdEntrySel.value) { alert('先选执行入口'); return; }
          if (!depLang.value) { alert('先选语言包'); return; }
          var args = { entry_id: bdEntrySel.value, lang: depLang.value, path: depPath.value.trim(), pass: depPass.value };
          if (args.path.indexOf("'") >= 0) { alert('路径含单引号——换路径'); return; }
          if (!args.path) { alert('先填落点路径'); return; }
          if (depShell.value) args.shell = depShell.value;
          if (depTimeout.value.trim()) args.timeout_secs = parseInt(depTimeout.value, 10);
          clear(depResult);
          depResult.appendChild(h('div', { class: 'gc-none-row', text: '部署中（写入+探活）…' }));
          call('bd_deploy', args).then(function (r) {
            var v = unwrap(r);
            clear(depResult);
            depResult.appendChild(h('div', { class: 'gc-evidence' }, [
              h('div', { class: 'gc-evidence-line' }, [
                v.probe_ok ? badge('探活通过', 'ok') : badge('探活未过', 'danger'),
                h('span', { class: 'gc-note', text: v.lang + ' → ' + v.path + ' · ' + v.rendered_chars + ' 字 · 写入 ' + v.write_code }),
              ]),
              v.probe_output ? h('div', { class: 'gc-evidence-line' }, [h('code', { class: 'gc-evidence-snippet', text: '探活回读: ' + v.probe_output })]) : null,
            ].filter(Boolean)));
            (v.notes || []).forEach(function (n) {
              depResult.appendChild(h('div', { class: 'gc-note', text: n }));
            });
          }).catch(function (err) {
            clear(depResult);
            depResult.appendChild(emptyBanner('部署失败', err.message));
          });
        },
      }));
      bdDepBox.appendChild(depResult);

      function loadBd() {
        paintBdBar();
        return call('lang_list').then(function (r) {
          bdLangs = unwrap(r).items || [];
          paintBdLangs();
          clear(depLang);
          bdLangs.forEach(function (l) {
            depLang.appendChild(h('option', { value: l.lang, text: l.lang + (l.has_template ? '' : '（模板缺席）') }));
          });
        }).catch(function (err) {
          clear(bdLangBar);
          bdLangBar.textContent = '语言包清单加载失败：' + err.message;
        });
      }

      function loadBdEntries() {
        call('entry_list', { target_id: bdT.value }).then(function (r) {
          var items = unwrap(r).items || [];
          clear(bdEntrySel);
          bdEntrySel.appendChild(h('option', { value: '', text: '— 选择执行入口 —' }));
          items.filter(function (e) { return e.has_exec; }).forEach(function (e) {
            bdEntrySel.appendChild(h('option', { value: e.entry_id, text: e.title + '（' + e.entry_id + '）' }));
          });
        }).catch(function () { /* 入口清单失败保持空选——部署时引擎诚实拒 */ });
      }
      bdT.onchange = loadBdEntries;
      loadBdEntries();
      loadBd();

      var actions = [], runs = [];

      function paintActBar() {
        clear(actBar);
        actBar.appendChild(h('button', { class: 'gc-btn', text: '↻ 刷新', onclick: load }));
      }

      function paintActions() {
        clear(actList);
        if (!actions.length) {
          actList.appendChild(h('div', { class: 'gc-none-row', text: '无动作——种子包未部署到 config/actions/（部署后即生效，无需重启）。' }));
          return;
        }
        actions.forEach(function (a) {
          actList.appendChild(h('div', { class: 'gc-issue-row', 'data-act': a.action_id }, [
            badge(ACT_CATEGORY_LABEL[a.category] || a.category, 'plan'),
            h('span', { class: 'gc-issue-path', text: a.title }),
            h('span', { class: 'gc-issue-rule', text: a.action_id + ' · ' + (a.steps_count || 0) + ' 步' }),
            badge('风险 ' + a.risk, ACT_RISK_CLS[a.risk] || ''),
          ]));
        });
        Array.prototype.forEach.call(actList.querySelectorAll('[data-act]'), function (row) {
          row.addEventListener('click', function () { openActRun(row.getAttribute('data-act')); });
        });
      }

      function paintRuns() {
        clear(runList);
        if (!runs.length) {
          runList.appendChild(h('div', { class: 'gc-none-row', text: '暂无运行记录。' }));
          return;
        }
        runs.forEach(function (r) {
          runList.appendChild(h('div', { class: 'gc-issue-row', 'data-run': r.run_id }, [
            r.ok ? badge('成功', 'ok') : badge('失败', 'danger'),
            h('span', { class: 'gc-issue-path', text: r.action_title }),
            h('span', { class: 'gc-issue-rule', text: r.run_id + ' · ' + (r.steps_count || 0) + ' 步' }),
            h('span', { class: 'gc-note', text: fmtTs(r.finished_ms) }),
          ]));
        });
        Array.prototype.forEach.call(runList.querySelectorAll('[data-run]'), function (row) {
          row.addEventListener('click', function () { openRunDetail(row.getAttribute('data-run')); });
        });
      }

      // 运行动作（表单模态——按步骤构成出参数面）。
      function openActRun(actionId) {
        call('act_get', { action_id: actionId }).then(function (r) {
          var a = unwrap(r);
          openModal('运行动作（' + a.title + '）', function (body) {
            var stepsPreview = (a.steps || []).map(function (s) {
              return s.step_id + '（' + s.kind + '，on_fail=' + s.on_fail + '）';
            }).join(' → ');
            body.appendChild(h('div', { class: 'gc-none-row', text: '步骤: ' + stepsPreview }));
            if (a.note) body.appendChild(h('div', { class: 'gc-note', text: a.note }));
            var tSel = targetSelect(null);
            body.appendChild(formRow('目标', tSel));
            var hasExecStep = (a.steps || []).some(function (s) { return s.kind === 'exec'; });
            var entrySel = null;
            if (hasExecStep) {
              entrySel = h('select', { class: 'gc-select' });
              body.appendChild(formRow('入口', entrySel, 'exec 步必填——仅列已声明执行通道的入口'));
              function loadEntryOptions() {
                call('entry_list', { target_id: tSel.value }).then(function (r2) {
                  var items = unwrap(r2).items || [];
                  clear(entrySel);
                  entrySel.appendChild(h('option', { value: '', text: '— 选择入口 —' }));
                  items.filter(function (e) { return e.has_exec; }).forEach(function (e) {
                    entrySel.appendChild(h('option', { value: e.entry_id, text: e.title + '（' + e.entry_id + '）' }));
                  });
                }).catch(function () { /* 入口清单失败保持空选——运行时引擎诚实拒 */ });
              }
              tSel.onchange = loadEntryOptions;
              loadEntryOptions();
            }
            var needCmd = (a.steps || []).some(function (s) {
              return s.kind === 'exec' && (!s.args || !s.args.cmd || String(s.args.cmd).indexOf('{cmd}') >= 0);
            });
            var cmd = wideInput('要执行的命令（{cmd} 占位符动作必填）', '');
            if (needCmd) body.appendChild(formRow('命令', cmd));
            var timeout = wideInput('秒（1-60，缺省 15）', '');
            body.appendChild(formRow('超时', timeout));
            var varsArea = wideArea('Key=Value（每行一个，可空）', '', 2);
            body.appendChild(formRow('变量', varsArea, '调用方变量（如 user/pass）——锚点解析值后盖'));
            var result = h('div');
            body.appendChild(h('button', {
              class: 'gc-btn is-primary', text: '▶ 运行',
              onclick: function () {
                var args = { action_id: actionId, target_id: tSel.value };
                if (hasExecStep && entrySel && entrySel.value) args.entry_id = entrySel.value;
                if (needCmd && cmd.value.trim()) args.cmd = cmd.value.trim();
                if (timeout.value.trim()) args.timeout_secs = parseInt(timeout.value, 10);
                var vars = parseVarsText(varsArea.value);
                if (vars) args.vars = vars;
                clear(result);
                result.appendChild(h('div', { class: 'gc-none-row', text: '运行中…' }));
                call('act_run', args).then(function (r3) {
                  var v = unwrap(r3);
                  clear(result);
                  result.appendChild(h('div', { class: 'gc-inline' }, [
                    v.ok ? badge('成功', 'ok') : badge('失败', 'danger'),
                    h('span', { class: 'gc-note', text: '运行 ' + v.run_id }),
                  ]));
                  (v.steps || []).forEach(function (s) {
                    var bits = [
                      (s.ok && s.expect_ok) ? badge('✓', 'ok') : badge('✕', 'danger'),
                      h('span', { class: 'gc-issue-path', text: s.step_id + '（' + s.title + '）' }),
                    ];
                    if (s.code !== null && s.code !== undefined) bits.push(h('span', { class: 'gc-note', text: 'HTTP ' + s.code }));
                    if (s.latency_ms !== null && s.latency_ms !== undefined) bits.push(h('span', { class: 'gc-note', text: s.latency_ms + 'ms' }));
                    result.appendChild(h('div', { class: 'gc-evidence' }, [
                      h('div', { class: 'gc-evidence-line' }, bits),
                      s.output ? h('div', { class: 'gc-evidence-line' }, [h('code', { class: 'gc-evidence-snippet', text: s.output + (s.output_truncated ? '…（截断）' : '') })]) : null,
                      s.error ? h('div', { class: 'gc-evidence-line' }, [h('span', { class: 'gc-note', text: s.error })]) : null,
                    ].filter(Boolean)));
                  });
                  (v.notes || []).forEach(function (n) {
                    result.appendChild(h('div', { class: 'gc-note', text: n }));
                  });
                  load();
                }).catch(function (err) {
                  clear(result);
                  result.appendChild(emptyBanner('运行失败', err.message));
                });
              },
            }));
            body.appendChild(result);
          });
        }).catch(function (err) { alert(err.message); });
      }

      // 运行史详情（act_run_get——全步骤记录）。
      function openRunDetail(runId) {
        call('act_run_get', { run_id: runId }).then(function (r) {
          var v = unwrap(r);
          openModal('运行 ' + v.run_id, function (body) {
            var pairs = [
              ['动作', (v.action_title || '') + '（' + v.action_id + ' · ' + v.category + ' · 风险 ' + v.risk + '）'],
              ['结果', v.ok ? '成功' : '失败'],
              ['时间', fmtTs(v.started_ms) + ' → ' + fmtTs(v.finished_ms)],
              ['入口', v.entry_id || '—'],
              ['目标', v.target_id || '—'],
            ];
            body.appendChild(kvList(pairs));
            (v.steps || []).forEach(function (s) {
              var bits = [
                (s.ok && s.expect_ok) ? badge('✓', 'ok') : badge('✕', 'danger'),
                h('span', { class: 'gc-issue-path', text: s.step_id + '（' + s.title + ' · ' + s.kind + '）' }),
              ];
              if (s.code !== null && s.code !== undefined) bits.push(h('span', { class: 'gc-note', text: 'HTTP ' + s.code }));
              body.appendChild(h('div', { class: 'gc-evidence' }, [
                h('div', { class: 'gc-evidence-line' }, bits),
                s.output ? h('div', { class: 'gc-evidence-line' }, [h('code', { class: 'gc-evidence-snippet', text: s.output + (s.output_truncated ? '…（截断）' : '') })]) : null,
                s.error ? h('div', { class: 'gc-evidence-line' }, [h('span', { class: 'gc-note', text: s.error })]) : null,
              ].filter(Boolean)));
            });
            (v.notes || []).forEach(function (n) {
              body.appendChild(h('div', { class: 'gc-note', text: n }));
            });
          });
        }).catch(function (err) { alert(err.message); });
      }

      function load() {
        paintActBar();
        return call('act_list').then(function (r) {
          var v = unwrap(r);
          actions = v.items || [];
          clear(errBanner);
          (v.errors || []).forEach(function (e) {
            errBanner.appendChild(h('div', { class: 'gc-note', text: '⚠ 坏动作包 ' + e.file + '：' + e.error }));
          });
          paintActions();
        }).catch(function (err) {
          clear(actList);
          actList.appendChild(emptyBanner('动作清单加载失败', err.message));
        }).then(loadRuns);
      }

      function loadRuns() {
        return call('act_runs').then(function (r) {
          runs = unwrap(r).items || [];
          paintRuns();
        }).catch(function (err) {
          clear(runList);
          runList.appendChild(emptyBanner('运行史加载失败', err.message));
        });
      }

      load();
    }

    // ================= 编排子页（批次三 B——契约即数据文件 + 扇出实例） =================
    var PIPE_STATUS_BADGE = {
      running: ['执行中', 'warn'],
      done: ['完成', 'ok'],
      failed: ['失败', 'danger'],
      cancelled: ['取消', ''],
    };

    function paintOrchestrate(host) {
      var pipeList = h('div', { class: 'gc-issue-list' });
      var pipeBar = h('div', { class: 'gc-toolbar' });
      var errBanner = h('div');
      var pipeCard = card('契约库', '契约即数据文件（config/pipes/*.json）——保存即校验非法拒存；手编文件 pipe_list 装载同口径，坏包不炸清单（errors 诚实列）。扇出 = 契约 × 目标清单，每目标一个运行实例；harvest 未接线步型 pipe_run 前置诚实拒（批次 E 接线；script 已接线批次 D）。');
      pipeCard.appendChild(pipeBar);
      pipeCard.appendChild(errBanner);
      pipeCard.appendChild(pipeList);
      host.appendChild(pipeCard);

      var runList = h('div', { class: 'gc-issue-list' });
      var runCard = card('运行实例', 'pipe_run 落档写透（每步一存——运行中可读进度）；取消旗标步进间生效；estop/赛后闸步进间检查。');
      runCard.appendChild(runList);
      host.appendChild(runCard);

      var pipes = [], runs = [];

      function paintPipeBar() {
        clear(pipeBar);
        pipeBar.appendChild(h('button', { class: 'gc-btn', text: '↻ 刷新', onclick: load }));
        pipeBar.appendChild(h('button', { class: 'gc-btn', text: '＋ 新契约（JSON 编辑器）', onclick: function () { openPipeEditor(null); } }));
      }

      function paintPipes() {
        clear(pipeList);
        if (!pipes.length) {
          pipeList.appendChild(h('div', { class: 'gc-none-row', text: '无契约——种子包未部署到 config/pipes/ 或经 JSON 编辑器新建。' }));
          return;
        }
        pipes.forEach(function (p) {
          pipeList.appendChild(h('div', { class: 'gc-issue-row', 'data-pipe': p.pipe_id }, [
            h('span', { class: 'gc-issue-path', text: p.title }),
            h('span', { class: 'gc-issue-rule', text: p.pipe_id + ' · ' + (p.steps_count || 0) + ' 步' }),
            badge('风险 ' + p.risk, ACT_RISK_CLS[p.risk] || ''),
            h('span', { class: 'gc-note', text: (p.vars || []).length ? 'vars: ' + p.vars.join('/') : '' }),
          ]));
        });
        Array.prototype.forEach.call(pipeList.querySelectorAll('[data-pipe]'), function (row) {
          row.addEventListener('click', function () { openPipeRunModal(row.getAttribute('data-pipe')); });
        });
      }

      function paintRuns() {
        clear(runList);
        if (!runs.length) {
          runList.appendChild(h('div', { class: 'gc-none-row', text: '暂无运行实例。' }));
          return;
        }
        runs.forEach(function (r) {
          var sb = PIPE_STATUS_BADGE[r.status] || [r.status, ''];
          var row = h('div', { class: 'gc-issue-row', 'data-prun': r.run_id }, [
            badge(sb[0], sb[1]),
            h('span', { class: 'gc-issue-path', text: r.pipe_title }),
            h('span', { class: 'gc-issue-rule', text: r.run_id + ' · ' + (r.steps_done || 0) + '/' + (r.steps_total || 0) + ' 步' }),
            h('span', { class: 'gc-note', text: (r.target_id || '—') + ' · ' + fmtTs(r.finished_ms || r.started_ms) }),
          ]);
          if (r.active) {
            var cancelBtn = h('button', { class: 'gc-btn is-danger', text: '✕ 取消' });
            cancelBtn.addEventListener('click', function (ev) {
              ev.stopPropagation();
              call('pipe_cancel', { run_id: r.run_id }).then(function () { loadRuns(); })
                .catch(function (err) { alert(err.message); });
            });
            row.appendChild(cancelBtn);
          }
          runList.appendChild(row);
        });
        Array.prototype.forEach.call(runList.querySelectorAll('[data-prun]'), function (row) {
          row.addEventListener('click', function () { openPipeRunDetail(row.getAttribute('data-prun')); });
        });
      }

      // 发起扇出（表单模态——目标清单一行一个）。
      function openPipeRunModal(pipeId) {
        call('pipe_get', { pipe_id: pipeId }).then(function (r) {
          var p = unwrap(r);
          openModal('发起流水线（' + p.title + '）', function (body) {
            var stepsPreview = (p.steps || []).map(function (s) {
              return s.step_id + '（' + s.kind + '，on_fail=' + s.on_fail + (s.degrade && s.degrade.length ? '，降级 ' + s.degrade.join('/') : '') + '）';
            }).join(' → ');
            body.appendChild(h('div', { class: 'gc-none-row', text: '步骤: ' + stepsPreview }));
            if (p.note) body.appendChild(h('div', { class: 'gc-note', text: p.note }));
            var hasTakeover = (p.steps || []).some(function (s) { return s.degrade && s.degrade.indexOf('ai:takeover') >= 0; });
            if (hasTakeover) body.appendChild(h('div', { class: 'gc-note', text: '本契约含 ai:takeover 代班臂（契约确认 ' + (p.takeover_ack ? '✓ 已带' : '✕ 缺失——该臂会停步告警') + '）：运行期当场批 = 发起时勾选「允许 AI 代班」，缺省不批则代班臂停步告警永不静默接管。' }));
            var targets = wideArea('目标 id，一行一个（扇出 = 契约 × 目标，≤16）', '', 4);
            body.appendChild(formRow('目标清单', targets));
            var hasExec = (p.steps || []).some(function (s) { return s.kind === 'exec'; });
            var entryIn = wideInput('entry_id（全目标共用）', '');
            if (hasExec) {
              body.appendChild(formRow('入口', entryIn, '契约含 exec 步——入口必须已声明执行通道；每目标不同入口请走 agent 工具 pipe_run 带 entry_ids 平行表'));
            }
            var needCmd = (p.steps || []).some(function (s) {
              return s.kind === 'exec' && (!s.args || !s.args.cmd || s.args.cmd.indexOf('{cmd}') >= 0);
            });
            var cmdIn = wideInput('id / cat /flag*', '');
            if (needCmd) {
              body.appendChild(formRow('命令', cmdIn, '{cmd} 占位符的命令值'));
            }
            var timeoutIn = wideInput('秒（1-60，缺省 15）', '');
            body.appendChild(formRow('超时', timeoutIn));
            var takeChk = null;
            if (hasTakeover) {
              takeChk = h('input', { type: 'checkbox' });
              body.appendChild(formRow('允许 AI 代班', takeChk, '缺省不勾 = 代班臂未过审批闸停步告警永不静默接管；勾选 = 操作员当场批（契约另须带 takeover_ack 确认标记，两闸独立）'));
            }
            var varsArea = wideArea('collect_url=…（每行一个，可空）', '', 3);
            body.appendChild(formRow('调用方变量', varsArea, '契约声明 vars（如 {collect_url}）——target/entry_id/flag_dir/round/cmd 锚点解析值后盖'));
            var result = h('div');
            body.appendChild(result);
            body.appendChild(h('div', { class: 'gc-toolbar' }, [
              h('button', {
                class: 'gc-btn is-primary',
                text: '▶ 发起扇出',
                onclick: function () {
                  var tids = String(targets.value || '').split('\n').map(function (s) { return s.trim(); }).filter(Boolean);
                  if (!tids.length) { alert('目标清单空——至少一行目标 id'); return; }
                  var args = { pipe_id: pipeId, target_ids: tids };
                  if (hasExec && entryIn.value.trim()) args.entry_id = entryIn.value.trim();
                  if (needCmd && cmdIn.value.trim()) args.cmd = cmdIn.value.trim();
                  var to = parseInt(timeoutIn.value, 10);
                  if (!isNaN(to) && to > 0) args.timeout_secs = to;
                  var vs = parseVarsText(varsArea.value);
                  if (vs) args.vars = vs;
                  if (takeChk && takeChk.checked) args.allow_takeover = true;
                  call('pipe_run', args).then(function (rr) {
                    var v = unwrap(rr);
                    clear(result);
                    (v.runs || []).forEach(function (x) {
                      result.appendChild(h('div', { class: 'gc-evidence' }, [
                        h('div', { class: 'gc-evidence-line' }, [
                          badge('已派发', 'ok'),
                          h('span', { class: 'gc-note', text: x.run_id + ' → ' + x.target_id + (x.entry_id ? ' · ' + x.entry_id : '') }),
                        ]),
                      ]));
                    });
                    if (v.spawn_failed && v.spawn_failed.length) {
                      result.appendChild(h('div', { class: 'gc-note', text: '⚠ 线程启动失败: ' + v.spawn_failed.join('、') }));
                    }
                    load();
                  }).catch(function (err) {
                    clear(result);
                    result.appendChild(h('div', { class: 'gc-note is-err', text: '✕ ' + err.message }));
                  });
                },
              }),
            ]));
          });
        }).catch(function (err) { alert(err.message); });
      }

      // JSON 编辑器（新建/编辑共用——保存即校验非法拒存）。
      function openPipeEditor(existing) {
        var fill = existing ? JSON.stringify(existing, null, 2) : JSON.stringify({
          schema_version: 1, pipe_id: '', title: '', risk: 'medium', note: '',
          vars: [], steps: [
            { step_id: 's1', title: '', kind: 'request', args: { url: 'http://…' }, expect: { output_contains: [] }, on_fail: 'abort' },
          ],
        }, null, 2);
        openModal(existing ? '编辑契约（' + existing.pipe_id + '）' : '新建契约', function (body) {
          body.appendChild(h('div', { class: 'gc-note', text: '契约 JSON 全量编辑——保存即校验（schema/步型/降级链 v2/占位符拼写），非法拒存不落盘。args 里小写 {ident} 按占位符解析；expect 断言与 ${var} 豁免。降级链逐臂声明（≤4 臂）：retry:N（重试 N 次 1..=10，至多一条）→ entry:alt（仅 exec 步，切备用入口）→ ai:takeover（恒链尾——AI 代班默认禁止，须契约带 takeover_ack=true 且运行期另有审批两闸：当场批 / 挂靠已批计划预授权；代班执行只标记待修永不静默）。' }));
          var area = h('textarea', { class: 'gc-input is-wide gc-area', rows: 18 });
          area.value = fill;
          area.spellcheck = false;
          body.appendChild(area);
          var result = h('div');
          body.appendChild(result);
          body.appendChild(h('div', { class: 'gc-toolbar' }, [
            h('button', {
              class: 'gc-btn is-primary',
              text: '💾 保存（校验非法拒存）',
              onclick: function () {
                var obj;
                try { obj = JSON.parse(area.value); } catch (e) { clear(result); result.appendChild(h('div', { class: 'gc-note is-err', text: '✕ JSON 解析失败: ' + e.message })); return; }
                call('pipe_save', { pipe: obj }).then(function (rr) {
                  var v = unwrap(rr);
                  clear(result);
                  result.appendChild(h('div', { class: 'gc-note', text: '✓ 已保存 ' + v.pipe.pipe_id + '（' + v.pipe.steps_count + ' 步）' }));
                  load();
                }).catch(function (err) {
                  clear(result);
                  result.appendChild(h('div', { class: 'gc-note is-err', text: '✕ 校验拒存: ' + err.message }));
                });
              },
            }),
          ]));
        });
      }

      function openPipeRunDetail(runId) {
        call('pipe_run_get', { run_id: runId }).then(function (r) {
          var v = unwrap(r);
          openModal('实例 ' + v.run_id, function (body) {
            var sb = PIPE_STATUS_BADGE[v.status] || [v.status, ''];
            var pairs = [
              ['流水线', (v.pipe_title || '') + '（' + v.pipe_id + ' · 风险 ' + v.risk + '）'],
              ['状态', (v.active ? '执行中（活动实例）' : sb[0]) + (v.ok ? ' · 成功' : ' · 未完成')],
              ['进度', (v.steps || []).length + '/' + (v.steps_total || 0) + ' 步'],
              ['时间', fmtTs(v.started_ms) + ' → ' + fmtTs(v.finished_ms)],
              ['入口', v.entry_id || '—'],
              ['目标', v.target_id || '—'],
            ];
            body.appendChild(kvList(pairs));
            (v.steps || []).forEach(function (s) {
              var bits = [
                (s.ok && s.expect_ok) ? badge('✓', 'ok') : badge('✕', 'danger'),
                h('span', { class: 'gc-issue-path', text: s.step_id + '（' + s.title + ' · ' + s.kind + '）' }),
              ];
              if (s.code !== null && s.code !== undefined) bits.push(h('span', { class: 'gc-note', text: 'HTTP ' + s.code }));
              if (s.attempts > 1) bits.push(h('span', { class: 'gc-note', text: '降级尝试 ×' + s.attempts }));
              if (s.taken_over) bits.push(h('span', { class: 'gc-note is-err', text: '⚠ AI 代班·待修' }));
              body.appendChild(h('div', { class: 'gc-evidence' }, [
                h('div', { class: 'gc-evidence-line' }, bits),
                s.output ? h('div', { class: 'gc-evidence-line' }, [h('code', { class: 'gc-evidence-snippet', text: s.output + (s.output_truncated ? '…（截断）' : '') })]) : null,
                s.error ? h('div', { class: 'gc-evidence-line' }, [h('span', { class: 'gc-note', text: s.error })]) : null,
              ].filter(Boolean)));
            });
            (v.notes || []).forEach(function (n) {
              body.appendChild(h('div', { class: 'gc-note', text: n }));
            });
            // 诊断巡检（批次五 B）：终态未成功实例可一键出诊断档（机械
            // 首坏步先行 + AI 臂根因/提案；提案永不自动应用——只读展示）。
            if (!v.active && !v.ok && (v.status === 'failed' || v.status === 'cancelled')) {
              body.appendChild(h('div', { class: 'gc-toolbar' }, [
                h('button', {
                  class: 'gc-btn',
                  text: '🔬 诊断巡检',
                  onclick: function () { runPipeDiag(v.run_id, body); },
                }),
              ]));
            }
          });
        }).catch(function (err) { alert(err.message); });
      }

      // 诊断巡检执行 + 记录渲染（diag_run 返回完整诊断档——机械症状 +
      // AI 结论含 proposal_pipe 草稿；红线注记恒在：提案需人工 pipe_save）。
      function runPipeDiag(runId, body) {
        call('diag_run', { run_id: runId }).then(function (r) {
          var d = unwrap(r);
          body.appendChild(h('div', { class: 'gc-issue-path', text: '诊断档 ' + d.diag_id + '（首坏步 ' + d.first_bad_step + '）' }));
          (d.symptoms || []).forEach(function (x) {
            body.appendChild(h('div', { class: 'gc-evidence-line' }, [h('span', { class: 'gc-note is-err', text: '⚙ ' + x })]));
          });
          var ai = d.ai;
          if (ai) {
            body.appendChild(h('div', { class: 'gc-evidence-line' }, [
              h('span', { class: 'gc-note', text: '根因假设：' + (ai.root_cause || '—') + (ai.model ? '（模型 ' + ai.model + '）' : '') }),
            ]));
            body.appendChild(h('div', { class: 'gc-evidence-line' }, [
              h('span', { class: 'gc-note', text: '提案类别：' + (ai.proposal_kind === 'code' ? '代码级——转开发' : '数据级（pipe_save 修订草稿，人工评审后手动执行——永不自动应用）') }),
            ]));
            if (ai.advice) body.appendChild(h('div', { class: 'gc-evidence-line' }, [h('span', { class: 'gc-note', text: '建议：' + ai.advice })]));
            if (ai.proposal_pipe && ai.proposal_kind === 'data') {
              body.appendChild(h('pre', { class: 'gc-evidence-snippet', text: JSON.stringify(ai.proposal_pipe, null, 2) }));
            }
          } else {
            body.appendChild(h('div', { class: 'gc-evidence-line' }, [h('span', { class: 'gc-note', text: 'AI 臂缺席——机械结论直出（无模型回落）' })]));
          }
          (d.notes || []).forEach(function (n) {
            body.appendChild(h('div', { class: 'gc-evidence-line' }, [h('span', { class: 'gc-note', text: n })]));
          });
        }).catch(function (err) { alert(err.message); });
      }

      function load() {
        paintPipeBar();
        return call('pipe_list').then(function (r) {
          var v = unwrap(r);
          pipes = v.items || [];
          clear(errBanner);
          (v.errors || []).forEach(function (e) {
            errBanner.appendChild(h('div', { class: 'gc-note', text: '⚠ 坏契约包 ' + e.file + '：' + e.error }));
          });
          paintPipes();
        }).catch(function (err) {
          clear(pipeList);
          pipeList.appendChild(emptyBanner('契约清单加载失败', err.message));
        }).then(loadRuns);
      }

      function loadRuns() {
        return call('pipe_runs').then(function (r) {
          runs = unwrap(r).items || [];
          paintRuns();
        }).catch(function (err) {
          clear(runList);
          runList.appendChild(emptyBanner('运行实例加载失败', err.message));
        });
      }

      load();
    }

    // ================= 调度子页（批次三 C——行动计划批准闸 + 三触发型调度器） =================
    var PLAN_STATUS_BADGE = {
      proposed: ['待批', 'warn'],
      approved: ['已批', 'ok'],
      revoked: ['已撤', 'danger'],
      invalid: ['失效', 'danger'],
    };
    var SCHED_KIND_LABEL = {
      round_anchored: '轮次锚定',
      interval: '固定间隔',
      event_reset: '事件触发',
    };

    function paintSchedule(host) {
      var stateBar = h('div', { class: 'gc-toolbar' });
      host.appendChild(stateBar);

      var planList = h('div', { class: 'gc-issue-list' });
      var planBar = h('div', { class: 'gc-toolbar' });
      var planCard = card('行动计划（免审自动化凭证）', '计划即数据文件（config/plans.json）——提案恒待批；批准即对 cover 清单内的调度放行免逐发审批；修订 = 新建计划重新批准（覆盖面交集的旧批自动撤，superseded_by 留痕）；批准 operator 署名必填、撤销 reason 必填。');
      planCard.appendChild(planBar);
      planCard.appendChild(planList);
      host.appendChild(planCard);

      var schedList = h('div', { class: 'gc-issue-list' });
      var schedBar = h('div', { class: 'gc-toolbar' });
      var schedCard = card('调度清单', '调度即数据文件（config/schedules.json，手编热重载）——启用必须挂 approved 计划，无批拒臂；错过轮次不补发只留痕；固定间隔 30s 下限防风暴、装载即重臂；手动立即发车 = 操作员意志即授权，不占轮次记账。');
      schedCard.appendChild(schedBar);
      schedCard.appendChild(schedList);
      host.appendChild(schedCard);

      var plans = [], scheds = [], schedState = null;

      function paintPlanBar() {
        clear(planBar);
        planBar.appendChild(h('button', { class: 'gc-btn', text: '↻ 刷新', onclick: load }));
        planBar.appendChild(h('button', { class: 'gc-btn', text: '＋ 新计划提案（JSON 编辑器）', onclick: function () { openPlanEditor(); } }));
      }

      function paintSchedBar() {
        clear(schedBar);
        schedBar.appendChild(h('button', { class: 'gc-btn', text: '＋ 新调度草稿（JSON 编辑器）', onclick: function () { openSchedEditor(); } }));
      }

      // 调度器状态条（暂停原因投影 + 时钟依赖注记——轮次锚定/固定间隔全靠本机时钟）。
      function paintState() {
        clear(stateBar);
        var bits = [];
        if (schedState) {
          var paused = !!schedState.pause;
          bits.push(badge(paused ? '⏸ 调度暂停' : '▶ 调度器运行', paused ? 'warn' : 'ok'));
          bits.push(h('span', { class: 'gc-note', text: 'tick ' + schedState.tick_ms + 'ms · 启用 ' + schedState.enabled + '/' + schedState.count }));
          if (paused) bits.push(h('span', { class: 'gc-note', text: schedState.pause }));
        }
        bits.push(h('span', { class: 'gc-note', text: '轮次锚定与固定间隔依赖本机时钟——开赛前 NTP 对时；错过轮次只留痕不补发。' }));
        stateBar.appendChild(h('div', { class: 'gc-inline' }, bits));
      }

      function paintPlans() {
        clear(planList);
        if (!plans.length) {
          planList.appendChild(h('div', { class: 'gc-none-row', text: '无计划——先提案（JSON 编辑器）再批准；无批调度不放行。' }));
          return;
        }
        plans.forEach(function (p) {
          var sb = PLAN_STATUS_BADGE[p.status] || [p.status, ''];
          var trace = '';
          if (p.approved) trace = '批 · ' + (p.approved.operator || '—');
          else if (p.revoked) trace = '撤 · ' + (p.revoked.reason || '');
          planList.appendChild(h('div', { class: 'gc-issue-row', 'data-plan': p.plan_id }, [
            badge(sb[0], sb[1]),
            h('span', { class: 'gc-issue-path', text: p.title }),
            h('span', { class: 'gc-issue-rule', text: p.plan_id + ' · cover ' + (p.cover || []).length + ' 项' }),
            h('span', { class: 'gc-note', text: trace }),
          ]));
        });
        Array.prototype.forEach.call(planList.querySelectorAll('[data-plan]'), function (row) {
          row.addEventListener('click', function () { openPlanDetail(row.getAttribute('data-plan')); });
        });
      }

      function paintScheds() {
        clear(schedList);
        paintState();
        if (!scheds.length) {
          schedList.appendChild(h('div', { class: 'gc-none-row', text: '无调度——JSON 编辑器新建草稿（保存即校验；启用走启用臂计划批准闸）。' }));
          return;
        }
        scheds.forEach(function (s) {
          var last = '从未发车';
          var lastErr = false;
          if (s.last_result) {
            lastErr = !s.last_result.ok;
            last = lastErr
              ? '上次发车 ✕ ' + (s.last_result.error || '')
              : '上次发车 ✓ ' + (s.last_result.count || 0) + ' 实例';
          }
          if (s.last_fired_ms) last += ' · ' + fmtTs(s.last_fired_ms);
          var row = h('div', { class: 'gc-issue-row', 'data-sched': s.sched_id }, [
            badge(s.enabled ? '启用' : '草稿', s.enabled ? 'ok' : 'plan'),
            h('span', { class: 'gc-issue-path', text: s.title }),
            h('span', { class: 'gc-issue-rule', text: s.sched_id + ' · ' + (SCHED_KIND_LABEL[s.kind] || s.kind) + ' · ' + s.pipe_id + ' · ' + s.targets + ' 目标' }),
            h('span', { class: 'gc-note', text: '挂靠 ' + s.plan_id }),
            h('span', { class: 'gc-note' + (lastErr ? ' is-err' : ''), text: last }),
          ]);
          if (s.enabled) {
            var disBtn = h('button', { class: 'gc-btn', text: '⏸ 禁用' });
            disBtn.addEventListener('click', function (ev) {
              ev.stopPropagation();
              call('schedule_disable', { sched_id: s.sched_id }).then(load).catch(schedFail);
            });
            row.appendChild(disBtn);
          }
          schedList.appendChild(row);
        });
        Array.prototype.forEach.call(schedList.querySelectorAll('[data-sched]'), function (row) {
          row.addEventListener('click', function () { openSchedDetail(row.getAttribute('data-sched')); });
        });
      }

      // 动作臂失败面（失败原文 alert 不吞 + 重载——启用被计划闸拒时原因即
      // 闸臂文案）。
      function schedFail(err) {
        alert(err.message);
        load();
      }

      // 调度详情（全量记录经 schedule_get——列表投影是行级，目标清单/偏移/
      // 命令/变量在详情核对；启停/手动发车/移除/编辑——模态单开不叠放）。
      function openSchedDetail(schedId) {
        var s = scheds.filter(function (x) { return x.sched_id === schedId; })[0];
        if (!s) return;
        call('schedule_get', { sched_id: schedId }).then(function (r) {
          var full = unwrap(r);
          openModal('调度 ' + schedId, function (body, close) {
            var pairs = [
              ['标题', full.title],
              ['触发型', (SCHED_KIND_LABEL[full.kind] || full.kind) + (full.enabled ? ' · 启用中' : ' · 草稿（未启用）')],
              ['挂靠计划', full.plan_id],
              ['契约', full.pipe_id],
              ['目标', (full.target_ids || []).join('、')],
              ['入口', full.entry_id || '—（契约含 exec 步时须有全目标共用入口）'],
            ];
            if ((full.entry_ids || []).length) pairs.push(['入口平行表', full.entry_ids.join('、')]);
            if (full.cmd) pairs.push(['命令', full.cmd]);
            if (full.timeout_secs) pairs.push(['超时', full.timeout_secs + 's']);
            var vkeys = Object.keys(full.vars || {});
            if (vkeys.length) pairs.push(['变量', vkeys.map(function (k) { return k + '=' + full.vars[k]; }).join('；')]);
            if (full.kind === 'round_anchored') pairs.push(['轮内偏移', (full.round_offset_secs || 0) + 's（落维护窗口推迟到窗口尾）']);
            if (full.kind === 'interval') pairs.push(['间隔', full.interval_secs + 's']);
            if (full.kind === 'event_reset') pairs.push(['冷却', full.cooldown_secs + 's']);
            if (full.last_fired_ms) pairs.push(['上次发车点', fmtTs(full.last_fired_ms)]);
            if (full.last_round_fired !== null && full.last_round_fired !== undefined) pairs.push(['发车点所属轮次', 'R' + full.last_round_fired]);
            body.appendChild(kvList(pairs));
            if (full.last_result) {
              body.appendChild(h('div', { class: 'gc-evidence' }, [
                h('div', { class: 'gc-evidence-line' }, [
                  full.last_result.ok ? badge('✓ 发车成功', 'ok') : badge('✕ 发车失败', 'danger'),
                  h('span', { class: 'gc-note', text: full.last_result.ok ? ((full.last_result.count || 0) + ' 个运行实例已派发') : (full.last_result.error || '') }),
                ]),
              ]));
            }
            body.appendChild(h('div', { class: 'gc-toolbar' }, [
              full.enabled
                ? h('button', { class: 'gc-btn', text: '⏸ 禁用', onclick: function () { close(); call('schedule_disable', { sched_id: schedId }).then(load).catch(schedFail); } })
                : h('button', { class: 'gc-btn is-primary', text: '▶ 启用（过计划批准闸）', onclick: function () { close(); call('schedule_enable', { sched_id: schedId }).then(load).catch(schedFail); } }),
              h('button', { class: 'gc-btn', text: '▶ 立即发车（手动）', onclick: function () { close(); schedRunNow(full); } }),
              h('button', {
                class: 'gc-btn', text: '✏ 编辑（JSON）',
                onclick: function () {
                  if (full.enabled) { alert('启用中的调度不可改——先禁用（运行态改写会撕裂发车记账）'); return; }
                  close();
                  openSchedEditor(full);
                },
              }),
              h('button', {
                class: 'gc-btn is-danger', text: '🗑 移除草稿',
                onclick: function () {
                  if (full.enabled) { alert('启用中的调度不可移除——先禁用'); return; }
                  if (!confirm('移除调度 ' + schedId + '？')) return;
                  close();
                  call('schedule_remove', { sched_id: schedId }).then(load).catch(schedFail);
                },
              }),
            ]));
            body.appendChild(h('div', { class: 'gc-note', text: '发车点一次性消费、成败同记：被计划闸拒也占本次发车点（原因进上次发车结果 + 事件留痕），不逐秒重试。手动立即发车不走计划闸（操作员意志即授权）且不占发车记账——实例进度见「编排」运行实例。' }));
          });
        }).catch(function (err) {
          alert('调度详情读取失败: ' + err.message);
          load();
        });
      }

      // 手动立即发车（结果面同扇出——run_id 逐条列出）。
      function schedRunNow(s) {
        call('schedule_run_now', { sched_id: s.sched_id }).then(function (r) {
          var v = unwrap(r);
          openModal('手动发车（' + s.sched_id + '）', function (body) {
            (v.runs || []).forEach(function (x) {
              body.appendChild(h('div', { class: 'gc-evidence' }, [
                h('div', { class: 'gc-evidence-line' }, [
                  badge('已派发', 'ok'),
                  h('span', { class: 'gc-note', text: x.run_id + ' → ' + x.target_id + (x.entry_id ? ' · ' + x.entry_id : '') }),
                ]),
              ]));
            });
            if (v.spawn_failed && v.spawn_failed.length) {
              body.appendChild(h('div', { class: 'gc-note', text: '⚠ 线程启动失败: ' + v.spawn_failed.join('、') }));
            }
            body.appendChild(h('div', { class: 'gc-note', text: '手动发车不占发车记账（轮次标记不动）——自动发车的「同轮不双发」不受手动影响。' }));
          });
          load();
        }).catch(function (err) { alert(err.message); });
      }

      // 计划详情（凭证态 + 批准/撤销入口——模态单开不叠放，先关再开）。
      function openPlanDetail(planId) {
        var p = plans.filter(function (x) { return x.plan_id === planId; })[0];
        if (!p) return;
        openModal('计划 ' + p.plan_id, function (body, close) {
          var sb = PLAN_STATUS_BADGE[p.status] || [p.status, ''];
          body.appendChild(h('div', { class: 'gc-inline' }, [
            badge(sb[0], sb[1]),
            h('span', { class: 'gc-issue-path', text: p.title }),
          ]));
          var revokeTrace = '—';
          if (p.revoked) {
            revokeTrace = (p.revoked.reason || '') + (p.revoked.superseded_by ? '（接管计划 ' + p.revoked.superseded_by + '）' : '') + ' · ' + fmtTs(p.revoked.at_ms);
          }
          body.appendChild(kvList([
            ['计划号', p.plan_id],
            ['覆盖调度', (p.cover || []).join('、') || '—'],
            ['建档', fmtTs(p.created_ms)],
            ['批准留痕', p.approved ? ((p.approved.operator || '—') + ' · ' + fmtTs(p.approved.at_ms)) : '—'],
            ['撤销/失效留痕', revokeTrace],
          ]));
          if (p.note) body.appendChild(h('div', { class: 'gc-note', text: p.note }));
          var bar = h('div', { class: 'gc-toolbar' });
          if (p.status === 'proposed') {
            bar.appendChild(h('button', {
              class: 'gc-btn is-primary', text: '✓ 批准（operator 署名）',
              onclick: function () { close(); openApproveModal(p); },
            }));
          }
          if (p.status === 'proposed' || p.status === 'approved') {
            bar.appendChild(h('button', {
              class: 'gc-btn is-danger', text: '✕ 撤销（reason 必填）',
              onclick: function () { close(); openRevokeModal(p); },
            }));
          }
          body.appendChild(bar);
          if (p.status === 'invalid') {
            body.appendChild(h('div', { class: 'gc-note', text: '失效是终态（赛后归档整体失效）——新赛季重新提案并批准；启用中的调度已同步禁用。' }));
          }
          if (p.status === 'revoked') {
            body.appendChild(h('div', { class: 'gc-note', text: '已撤是终态——修订走新计划（新 plan_id）重新批准。挂靠本计划的启用中调度在每个发车点被计划闸拒一次（原因进上次发车结果 + 事件留痕）——请同步禁用或改挂新计划。' }));
          }
          if (p.status === 'approved') {
            body.appendChild(h('div', { class: 'gc-note', text: '已批计划是免审凭证——挂靠它的调度发车不再逐发过审（工具调用路径的宿主审批/审计/estop 照过）；不放心先撤销。' }));
          }
        });
      }

      // 批准（operator 署名必填——免审凭证可追责）。
      function openApproveModal(p) {
        openModal('批准计划 ' + p.plan_id, function (body, close) {
          body.appendChild(h('div', { class: 'gc-note', text: '批准即对 cover 清单内的调度放行免逐发审批（启用时验在场）；覆盖面交集的旧 approved 计划自动撤销（superseded_by 留痕）。' }));
          var opIn = wideInput('操作员署名（必填留痕）', '');
          body.appendChild(formRow('operator', opIn));
          var result = h('div');
          body.appendChild(result);
          body.appendChild(h('div', { class: 'gc-toolbar' }, [
            h('button', {
              class: 'gc-btn is-primary',
              text: '✓ 确认批准',
              onclick: function () {
                var op = opIn.value.trim();
                if (!op) { alert('operator 必填——批准留痕署名'); return; }
                call('plan_approve', { plan_id: p.plan_id, operator: op }).then(function (r) {
                  var v = unwrap(r);
                  close();
                  var sup = v.superseded || [];
                  if (sup.length) alert('已批准；覆盖面交集的旧批自动撤销：' + sup.join('、'));
                  load();
                }).catch(function (err) {
                  clear(result);
                  result.appendChild(h('div', { class: 'gc-note is-err', text: '✕ ' + err.message }));
                });
              },
            }),
          ]));
        });
      }

      // 撤销（reason 必填——免审凭证废止可追溯）。
      function openRevokeModal(p) {
        openModal('撤销计划 ' + p.plan_id, function (body, close) {
          body.appendChild(h('div', { class: 'gc-note', text: '撤销是终态——挂靠本计划的启用中调度从下个发车点起被计划闸拒（不自动禁用，原因进上次发车结果）。修订请走新计划。' }));
          var rsIn = wideInput('撤销理由（必填留痕）', '');
          body.appendChild(formRow('reason', rsIn));
          var result = h('div');
          body.appendChild(result);
          body.appendChild(h('div', { class: 'gc-toolbar' }, [
            h('button', {
              class: 'gc-btn is-danger',
              text: '✕ 确认撤销',
              onclick: function () {
                var reason = rsIn.value.trim();
                if (!reason) { alert('reason 必填——撤销留痕'); return; }
                call('plan_revoke', { plan_id: p.plan_id, reason: reason }).then(function () {
                  close();
                  load();
                }).catch(function (err) {
                  clear(result);
                  result.appendChild(h('div', { class: 'gc-note is-err', text: '✕ ' + err.message }));
                });
              },
            }),
          ]));
        });
      }

      // 计划 JSON 编辑器（提案——引擎钉死 status/approved，恒 proposed）。
      function openPlanEditor() {
        openModal('新计划提案（JSON 编辑器）', function (body) {
          body.appendChild(h('div', { class: 'gc-note', text: '计划 JSON 全量编辑——保存即校验非法拒存。plan_id 留空自动生成；status/approved 等凭证字段由引擎钉死（提案恒待批）。修订 = 换新 plan_id 重新批准，不可原地改写已批凭证。' }));
          var area = h('textarea', { class: 'gc-input is-wide gc-area', rows: 10 });
          area.value = JSON.stringify({ plan_id: '', title: '', note: '', cover: ['sched-id'] }, null, 2);
          area.spellcheck = false;
          body.appendChild(area);
          var result = h('div');
          body.appendChild(result);
          body.appendChild(h('div', { class: 'gc-toolbar' }, [
            h('button', {
              class: 'gc-btn is-primary',
              text: '💾 提案保存（校验非法拒存）',
              onclick: function () {
                var obj;
                try { obj = JSON.parse(area.value); } catch (e) { clear(result); result.appendChild(h('div', { class: 'gc-note is-err', text: '✕ JSON 解析失败: ' + e.message })); return; }
                call('plan_save', { plan: obj }).then(function (rr) {
                  var v = unwrap(rr);
                  clear(result);
                  result.appendChild(h('div', { class: 'gc-note', text: '✓ 已提案 ' + (v.plan ? v.plan.plan_id : '') + '（待批）——在计划清单点行批准' }));
                  load();
                }).catch(function (err) {
                  clear(result);
                  result.appendChild(h('div', { class: 'gc-note is-err', text: '✕ 校验拒存: ' + err.message }));
                });
              },
            }),
          ]));
        });
      }

      // 调度 JSON 编辑器（新建草稿 / 既有调度编辑——同 sched_id 重存保存即
      // 校验；启用中的须先禁用；重存保留发车记账）。prefill = schedule_get
      // 全量记录（编辑回填——只挑业务字段，enabled 与运行态 last_* 由引擎
      // 管理：enabled 省略恒草稿，last_* 盘上为准）。
      function openSchedEditor(prefill) {
        openModal(prefill ? '调度编辑（' + prefill.sched_id + '）' : '调度草稿（JSON 编辑器）', function (body) {
          body.appendChild(h('div', { class: 'gc-note', text: '调度 JSON 全量编辑——保存即校验非法拒存（kind 词表 / interval 30s-24h / offset 与 cooldown ≤24h / target_ids 1..=16）。enabled 省略恒 false（草稿）——启用走启用臂计划批准闸。编辑既有调度 = 同 sched_id 重存全量 JSON（先禁用；发车记账保留）。' }));
          var area = h('textarea', { class: 'gc-input is-wide gc-area', rows: 16 });
          area.value = JSON.stringify(prefill ? {
            sched_id: prefill.sched_id,
            title: prefill.title,
            kind: prefill.kind,
            plan_id: prefill.plan_id,
            pipe_id: prefill.pipe_id,
            target_ids: prefill.target_ids || [],
            entry_ids: prefill.entry_ids || [],
            entry_id: prefill.entry_id || undefined,
            cmd: prefill.cmd || undefined,
            timeout_secs: prefill.timeout_secs || undefined,
            vars: prefill.vars || {},
            round_offset_secs: prefill.kind === 'round_anchored' ? (prefill.round_offset_secs || 0) : undefined,
            interval_secs: prefill.kind === 'interval' ? (prefill.interval_secs || 600) : undefined,
            cooldown_secs: prefill.kind === 'event_reset' ? (prefill.cooldown_secs || 0) : undefined,
          } : {
            sched_id: 's-' + Date.now().toString(36),
            title: '',
            kind: 'round_anchored',
            plan_id: '',
            pipe_id: '',
            target_ids: [],
            round_offset_secs: 300,
          }, null, 2);
          area.spellcheck = false;
          body.appendChild(area);
          var result = h('div');
          body.appendChild(result);
          body.appendChild(h('div', { class: 'gc-toolbar' }, [
            h('button', {
              class: 'gc-btn is-primary',
              text: '💾 保存草稿（校验非法拒存）',
              onclick: function () {
                var obj;
                try { obj = JSON.parse(area.value); } catch (e) { clear(result); result.appendChild(h('div', { class: 'gc-note is-err', text: '✕ JSON 解析失败: ' + e.message })); return; }
                call('schedule_save', { schedule: obj }).then(function (rr) {
                  var v = unwrap(rr);
                  clear(result);
                  result.appendChild(h('div', { class: 'gc-note', text: '✓ 已保存草稿 ' + (v.schedule ? v.schedule.sched_id : '') + '——在调度清单启用（过计划批准闸）' }));
                  load();
                }).catch(function (err) {
                  clear(result);
                  result.appendChild(h('div', { class: 'gc-note is-err', text: '✕ 校验拒存: ' + err.message }));
                });
              },
            }),
          ]));
        });
      }

      function load() {
        paintPlanBar();
        paintSchedBar();
        return call('plan_list').then(function (r) {
          plans = unwrap(r).items || [];
          paintPlans();
        }).catch(function (err) {
          clear(planList);
          planList.appendChild(emptyBanner('计划清单加载失败', err.message));
        }).then(loadScheds);
      }

      function loadScheds() {
        return call('schedule_list').then(function (r) {
          var v = unwrap(r);
          var sch = v.scheduler || {};
          scheds = v.items || [];
          schedState = { pause: sch.pause || '', tick_ms: sch.tick_ms, enabled: v.enabled, count: v.count };
          paintScheds();
        }).catch(function (err) {
          clear(schedList);
          schedList.appendChild(emptyBanner('调度清单加载失败', err.message));
        });
      }

      load();
    }

    // ================= 载荷库子页（批次三 D——内容寻址库 + knocker 分发 + 本地脚本缝） =================
    function paintPayloads(host) {
      var stateBar = h('div', { class: 'gc-toolbar' });
      host.appendChild(stateBar);

      var plList = h('div', { class: 'gc-issue-list' });
      var plBar = h('div', { class: 'gc-toolbar' });
      var plCard = card('载荷清单', '载荷即数据文件（data/payloads/：manifest.json + 内容寻址 blobs）——入库即算 sha256，同 id 幂等覆盖，同内容多 id 共享 blob（引用计数回收）。script_run 与契约 script 步把成员临时落盘跑解释器：{payload_path} 注入实际路径，args 空白切分（无引号语义）。');
      plCard.appendChild(plBar);
      plCard.appendChild(plList);
      host.appendChild(plCard);

      var payloads = [], svc = null;

      function paintState() {
        clear(stateBar);
        var bits = [];
        if (svc) {
          var stx = svc.serving ? ['▶ 分发在监听 · 口 ' + svc.port, 'ok']
            : (svc.enabled ? ['⏸ 已登记待接管', 'warn'] : ['■ 分发未启用', 'plan']);
          bits.push(badge(stx[0], stx[1]));
          if (svc.enabled) {
            bits.push(h('span', { class: 'gc-note', text: '在册 ' + svc.blobs + ' · 敲门窗口 ' + svc.knock_window_secs + 's' }));
            if (svc.windows && svc.windows.length) {
              bits.push(h('span', { class: 'gc-note', text: '开窗 ' + svc.windows.map(function (w) { return w.ip + '（' + w.expires_in_secs + 's）'; }).join('、') }));
            }
            if (svc.bind_err) bits.push(h('span', { class: 'gc-note is-err', text: '⚠ ' + svc.bind_err }));
          }
        }
        bits.push(h('span', { class: 'gc-note', text: '拉取 = 先敲门（/k/<knock_token> 开窗）再带 token 拉（/p/<sha256>?t=<token>）；窗口过期需重敲门；急停即时解绑（状态保留，release 恢复）；重启自动接管上次启停态。' }));
        stateBar.appendChild(h('div', { class: 'gc-inline' }, bits));
      }

      function paintPlBar() {
        clear(plBar);
        plBar.appendChild(h('button', { class: 'gc-btn', text: '↻ 刷新', onclick: load }));
        plBar.appendChild(h('button', {
          class: 'gc-btn',
          text: svc && svc.enabled ? '⏸ 停止分发' : '▶ 启用分发',
          onclick: function () {
            var req = { enabled: !(svc && svc.enabled) };
            if (!(svc && svc.enabled)) req.port = (svc && svc.configured_port) || 0;
            call('payload_serve', req).then(load).catch(plFail);
          },
        }));
        plBar.appendChild(h('button', { class: 'gc-btn', text: '＋ 新载荷（JSON 编辑器）', onclick: function () { openPayloadEditor(); } }));
      }

      function paintList() {
        clear(plList);
        paintState();
        if (!payloads.length) {
          plList.appendChild(h('div', { class: 'gc-none-row', text: '无载荷——JSON 编辑器入库（base64 内容 ≤1MB，入库即内容寻址）。' }));
          return;
        }
        payloads.forEach(function (p) {
          plList.appendChild(h('div', { class: 'gc-issue-row', 'data-pid': p.payload_id }, [
            badge('载荷', 'plan'),
            h('span', { class: 'gc-issue-path', text: p.payload_id }),
            h('span', { class: 'gc-issue-rule', text: (p.sha256 || '').slice(0, 16) + ' · ' + (p.size || 0) + ' B' }),
            badge('形态 ' + (p.obf || 'none'), p.obf === 'xor' ? 'warn' : 'plan'),
            h('span', { class: 'gc-note', text: p.note || '' }),
            h('span', { class: 'gc-note', text: fmtTs(p.added_ms) }),
          ]));
        });
        Array.prototype.forEach.call(plList.querySelectorAll('[data-pid]'), function (row) {
          row.addEventListener('click', function () { openPayloadDetail(row.getAttribute('data-pid')); });
        });
      }

      function plFail(err) {
        alert(err.message);
        load();
      }

      // 载荷详情：元数据 + 本地脚本跑通 + 移除（引用计数语义在按钮注记）。
      function openPayloadDetail(pid) {
        var p = payloads.filter(function (x) { return x.payload_id === pid; })[0];
        if (!p) return;
        openModal('载荷 ' + pid, function (body, close) {
          body.appendChild(kvList([
            ['载荷号', p.payload_id],
            ['sha256', p.sha256],
            ['体积', (p.size || 0) + ' B'],
            ['形态', (p.obf || 'none') + (p.obf === 'none' ? '' : '（拉取链发混淆字节——消费端按形态解码）')],
            ['入库', fmtTs(p.added_ms)],
          ]));
          if (p.note) body.appendChild(h('div', { class: 'gc-note', text: p.note }));
          body.appendChild(h('div', {
            class: 'gc-note',
            text: svc && svc.serving
              ? '拉取链 /p/' + p.sha256 + '?t=<token>（先敲门 /k/<knock_token> 开窗）'
              : '分发未启用——先在工具栏启用分发再拉取。',
          }));
          body.appendChild(h('div', { class: 'gc-toolbar' }, [
            h('button', { class: 'gc-btn is-primary', text: '▶ 本地脚本跑通', onclick: function () { close(); openScriptRun(p); } }),
            h('button', {
              class: 'gc-btn is-danger', text: '🗑 移除',
              onclick: function () {
                if (!confirm('移除载荷 ' + pid + '？（同内容多 id 共享 blob 时只摘条不删盘）')) return;
                close();
                call('payload_remove', { payload_id: pid }).then(load).catch(plFail);
              },
            }),
          ]));
        });
      }

      // script_run 表单模态（解释器/参数/后缀/超时——退出码与输出就地回显）。
      function openScriptRun(p) {
        openModal('本地脚本跑通（' + p.payload_id + '）', function (body) {
          body.appendChild(h('div', { class: 'gc-note', text: '成员临时落盘 → 解释器执行（{payload_path} 注入实际路径；args 空白切分；契约 script 步共用本执行臂）。风险档 CRITICAL——宿主安全闸/审批照过。' }));
          var interpIn = wideInput('解释器（cmd / python / sh …）', 'cmd');
          body.appendChild(formRow('interp', interpIn));
          var argsIn = wideInput('参数（可用 {payload_path} 占位符）', '/c {payload_path}');
          body.appendChild(formRow('args', argsIn));
          var extIn = wideInput('临时文件后缀（bat / ps1 / py …缺省 bin）', 'bat');
          body.appendChild(formRow('ext', extIn));
          var toIn = wideInput('超时秒（缺省 30）', '');
          body.appendChild(formRow('timeout_secs', toIn));
          var result = h('div');
          body.appendChild(result);
          body.appendChild(h('div', { class: 'gc-toolbar' }, [
            h('button', {
              class: 'gc-btn is-primary', text: '▶ 执行',
              onclick: function () {
                var req = { payload_id: p.payload_id, interp: interpIn.value };
                if (argsIn.value.trim()) req.args = argsIn.value;
                if (extIn.value.trim()) req.ext = extIn.value.trim();
                var to = parseInt(toIn.value, 10);
                if (to > 0) req.timeout_secs = to;
                call('script_run', req).then(function (rr) {
                  var v = unwrap(rr);
                  clear(result);
                  result.appendChild(h('div', { class: 'gc-evidence' }, [
                    h('div', { class: 'gc-evidence-line' }, [
                      v.code === 0 ? badge('✓ 退出码 0', 'ok') : badge('✕ 退出码 ' + v.code, 'danger'),
                      h('span', { class: 'gc-note', text: v.latency_ms + 'ms' + (v.output_truncated ? ' · 输出已截断' : '') }),
                    ]),
                  ]));
                  if (v.output) result.appendChild(h('div', { class: 'gc-evidence', text: v.output }));
                }).catch(function (err) {
                  clear(result);
                  result.appendChild(h('div', { class: 'gc-note is-err', text: '✕ ' + err.message }));
                });
              },
            }),
          ]));
        });
      }

      // 载荷 JSON 编辑器（入库——payload_id + content_b64 + note；同 id 幂等覆盖）。
      function openPayloadEditor() {
        openModal('新载荷（JSON 编辑器）', function (body) {
          body.appendChild(h('div', { class: 'gc-note', text: '载荷入库 JSON——payload_id + content_b64（内容 base64，≤1MB）+ note 可选 + obf 形态（none|b64|xor，缺省 none；xor 需 obf_key 16-64 字符——流量形态掩护非加密，入库即混淆：blob 与 sha256 均为混淆后字节）。同 id 重存 = 幂等覆盖。' }));
          var area = h('textarea', { class: 'gc-input is-wide gc-area', rows: 10 });
          area.value = JSON.stringify({ payload_id: 'poc-' + Date.now().toString(36), content_b64: '', note: '', obf: 'none', obf_key: '' }, null, 2);
          area.spellcheck = false;
          body.appendChild(area);
          var result = h('div');
          body.appendChild(result);
          body.appendChild(h('div', { class: 'gc-toolbar' }, [
            h('button', {
              class: 'gc-btn is-primary', text: '💾 入库',
              onclick: function () {
                var obj;
                try { obj = JSON.parse(area.value); } catch (e) { clear(result); result.appendChild(h('div', { class: 'gc-note is-err', text: '✕ JSON 解析失败: ' + e.message })); return; }
                call('payload_add', obj).then(function (rr) {
                  var v = unwrap(rr);
                  clear(result);
                  result.appendChild(h('div', { class: 'gc-note', text: '✓ 已入库 ' + v.payload_id + ' · sha ' + (v.sha256 || '').slice(0, 16) + (v.replaced ? '（覆盖）' : '') }));
                  load();
                }).catch(function (err) {
                  clear(result);
                  result.appendChild(h('div', { class: 'gc-note is-err', text: '✕ 拒收: ' + err.message }));
                });
              },
            }),
          ]));
        });
      }

      function load() {
        paintPlBar();
        return call('payload_list').then(function (r) {
          payloads = unwrap(r).items || [];
          paintList();
        }).catch(function (err) {
          clear(plList);
          plList.appendChild(emptyBanner('载荷清单加载失败', err.message));
        }).then(loadState);
      }

      function loadState() {
        return call('payload_status').then(function (r) {
          svc = unwrap(r);
          paintState();
        }).catch(function () { svc = null; paintState(); });
      }

      load();
    }

    // ================= 情报子页（批次三 D——指纹匹配知识库） =================
    function paintIntel(host) {
      var matchBar = h('div', { class: 'gc-toolbar' });
      var matchList = h('div', { class: 'gc-issue-list' });
      var matchCard = card('指纹匹配', '把侦察/探测产出的指纹集（web 指纹、组件指纹、CVE 号…）拿来匹配打法条目——指纹双向子串（输入含指纹或指纹含输入都算命中），候选按命中数降序，同分保持入库序。');
      matchCard.appendChild(matchBar);
      matchCard.appendChild(matchList);
      host.appendChild(matchCard);

      var itList = h('div', { class: 'gc-issue-list' });
      var itBar = h('div', { class: 'gc-toolbar' });
      var srList = h('div', { class: 'gc-issue-list' });
      var itCard = card('情报清单', '情报即数据文件（config/intel.json，手编热重载；坏条目不炸库——装载诚实拒并指明条目需人工修复）——title/cve/fingerprints/poc_ref/note；fingerprints 1..=16 条是匹配键，缺键条目不可命中。');
      itCard.appendChild(itBar);
      itCard.appendChild(srList);
      itCard.appendChild(itList);
      host.appendChild(itCard);

      var items = [];

      function paintItBar() {
        clear(itBar);
        var sq = wideInput('关键词检索（大小写不敏感子串扫 title/cve/note/poc_ref/指纹）', '');
        sq.style.flex = '1';
        itBar.appendChild(sq);
        itBar.appendChild(h('button', {
          class: 'gc-btn', text: '🔍 检索',
          onclick: function () {
            var q = sq.value.trim();
            if (!q) { alert('先填检索关键词'); return; }
            call('intel_search', { query: q }).then(function (r) {
              var v = unwrap(r);
              clear(srList);
              if (!v.count) {
                srList.appendChild(h('div', { class: 'gc-none-row', text: '无命中——换个关键词试试（子串扫 title/cve/note/poc_ref/指纹）。' }));
                return;
              }
              srList.appendChild(h('div', { class: 'gc-note', text: '命中 ' + v.count + ' 条：' }));
              (v.items || []).forEach(function (e) {
                srList.appendChild(h('div', { class: 'gc-issue-row', 'data-sid': e.intel_id }, [
                  badge('命中', 'ok'),
                  h('span', { class: 'gc-issue-path', text: e.title }),
                  h('span', { class: 'gc-issue-rule', text: e.intel_id }),
                ]));
              });
              Array.prototype.forEach.call(srList.querySelectorAll('[data-sid]'), function (row) {
                row.addEventListener('click', function () { openIntelDetail(row.getAttribute('data-sid')); });
              });
            }).catch(function (err) { alert(err.message); });
          },
        }));
        itBar.appendChild(h('button', { class: 'gc-btn', text: '↻ 刷新', onclick: function () { clear(srList); load(); } }));
        itBar.appendChild(h('button', { class: 'gc-btn', text: '＋ 新情报（JSON 编辑器）', onclick: function () { openIntelEditor(); } }));
      }

      function paintMatchBar() {
        clear(matchBar);
        var in1 = wideInput('指纹集（逗号/空格分隔，如 thinkphp,cve-2022-46169）', '');
        in1.style.flex = '1';
        matchBar.appendChild(in1);
        matchBar.appendChild(h('button', {
          class: 'gc-btn is-primary', text: '🎯 匹配',
          onclick: function () {
            var fps = in1.value.split(/[\s,;，；]+/).filter(Boolean);
            if (!fps.length) { alert('先填至少一枚指纹'); return; }
            call('intel_match', { fingerprints: fps }).then(function (r) {
              paintMatchResult(unwrap(r));
            }).catch(function (err) { alert(err.message); });
          },
        }));
      }

      function paintMatchResult(v) {
        clear(matchList);
        if (!v.count) {
          matchList.appendChild(h('div', { class: 'gc-none-row', text: '无命中候选——指纹没进库或没对上。' }));
          return;
        }
        (v.items || []).forEach(function (m) {
          matchList.appendChild(h('div', { class: 'gc-issue-row' }, [
            badge('命中 ' + m.hits, 'ok'),
            h('span', { class: 'gc-issue-path', text: m.entry.title }),
            h('span', { class: 'gc-issue-rule', text: (m.matched || []).join('、') }),
            h('span', { class: 'gc-note', text: m.entry.intel_id }),
          ]));
        });
      }

      function paintList() {
        clear(itList);
        if (!items.length) {
          itList.appendChild(h('div', { class: 'gc-none-row', text: '情报库空——JSON 编辑器入库（title + fingerprints 必填；fingerprints 是匹配键）。' }));
          return;
        }
        items.forEach(function (e) {
          itList.appendChild(h('div', { class: 'gc-issue-row', 'data-iid': e.intel_id }, [
            badge('情报', 'plan'),
            h('span', { class: 'gc-issue-path', text: e.title }),
            h('span', { class: 'gc-issue-rule', text: e.intel_id + (e.cve ? ' · ' + e.cve : '') }),
            h('span', { class: 'gc-note', text: (e.fingerprints || []).length + ' 指纹' }),
          ]));
        });
        Array.prototype.forEach.call(itList.querySelectorAll('[data-iid]'), function (row) {
          row.addEventListener('click', function () { openIntelDetail(row.getAttribute('data-iid')); });
        });
      }

      // 情报详情：全字段 + 指纹清单 + 移除。
      function openIntelDetail(iid) {
        var e = items.filter(function (x) { return x.intel_id === iid; })[0];
        if (!e) return;
        openModal('情报 ' + iid, function (body, close) {
          body.appendChild(kvList([
            ['情报号', e.intel_id],
            ['标题', e.title],
            ['CVE', e.cve || '—'],
            ['POC', e.poc_ref || '—'],
            ['入库', fmtTs(e.added_ms)],
          ]));
          if ((e.fingerprints || []).length) {
            body.appendChild(h('div', { class: 'gc-evidence', text: e.fingerprints.join('、') }));
          }
          if (e.note) body.appendChild(h('div', { class: 'gc-note', text: e.note }));
          body.appendChild(h('div', { class: 'gc-toolbar' }, [
            h('button', {
              class: 'gc-btn is-danger', text: '🗑 移除',
              onclick: function () {
                if (!confirm('移除情报 ' + iid + '？')) return;
                close();
                call('intel_remove', { intel_id: iid }).then(load).catch(function (err) { alert(err.message); load(); });
              },
            }),
          ]));
        });
      }

      // 情报 JSON 编辑器（同 id 幂等覆盖——修订即重存；保存即校验）。
      function openIntelEditor() {
        openModal('新情报（JSON 编辑器）', function (body) {
          body.appendChild(h('div', { class: 'gc-note', text: '情报条目 JSON——intel_id/title/fingerprints 必填（fingerprints 1..=16 条是匹配键），cve/poc_ref/note 可选。同 id 重存 = 幂等覆盖（首登时间保留）；保存即校验非法拒存。' }));
          var area = h('textarea', { class: 'gc-input is-wide gc-area', rows: 12 });
          area.value = JSON.stringify({
            intel_id: 'i-' + Date.now().toString(36),
            title: '', cve: '', fingerprints: [], poc_ref: '', note: '',
          }, null, 2);
          area.spellcheck = false;
          body.appendChild(area);
          var result = h('div');
          body.appendChild(result);
          body.appendChild(h('div', { class: 'gc-toolbar' }, [
            h('button', {
              class: 'gc-btn is-primary', text: '💾 入库',
              onclick: function () {
                var obj;
                try { obj = JSON.parse(area.value); } catch (e2) { clear(result); result.appendChild(h('div', { class: 'gc-note is-err', text: '✕ JSON 解析失败: ' + e2.message })); return; }
                call('intel_add', { entry: obj }).then(function (rr) {
                  var v = unwrap(rr);
                  clear(result);
                  result.appendChild(h('div', { class: 'gc-note', text: '✓ 已入库 ' + v.entry.intel_id + (v.replaced ? '（覆盖）' : '') }));
                  load();
                }).catch(function (err) {
                  clear(result);
                  result.appendChild(h('div', { class: 'gc-note is-err', text: '✕ 拒收: ' + err.message }));
                });
              },
            }),
          ]));
        });
      }

      function load() {
        paintItBar();
        paintMatchBar();
        return call('intel_list').then(function (r) {
          items = unwrap(r).items || [];
          paintList();
        }).catch(function (err) {
          clear(itList);
          itList.appendChild(emptyBanner('情报清单加载失败', err.message));
        });
      }

      load();
    }

    // ================= 资产子页 =================
    function paintAssets(host) {
      var entList = h('div', { class: 'gc-issue-list' });
      var entDetail = h('div');
      var entBar = h('div', { class: 'gc-toolbar' });
      var entCard = card('入口与后门台账', '探活绑定指纹（url+方法+体）——绑定场编辑即失效；探活/重发是主动网络行为（急停期拒绝）');
      entCard.appendChild(entBar);
      entCard.appendChild(entList);
      entCard.appendChild(entDetail);
      host.appendChild(entCard);

      var capList = h('div', { class: 'gc-issue-list' });
      var capBar = h('div', { class: 'gc-toolbar' });
      var capCard = card('缴获区', '证据入库（base64 语料旁车）→ 确认转入口（一缴获一入口）');
      capCard.appendChild(capBar);
      capCard.appendChild(capList);
      host.appendChild(capCard);

      var selTarget = null, selKind = '';
      var entries = [], captures = [];

      function paintEntBar() {
        clear(entBar);
        var ts = targetSelect(selTarget);
        ts.onchange = function () { selTarget = ts.value || null; loadEntries(); };
        if (selTarget) ts.value = selTarget; else selTarget = ts.value;
        entBar.appendChild(ts);
        var kindSel = h('select', { class: 'gc-select', onchange: function () { selKind = kindSel.value; loadEntries(); } }, [
          h('option', { value: '', text: '全部形态' }),
          h('option', { value: 'entry', text: '入口' }),
          h('option', { value: 'backdoor', text: '后门' }),
        ]);
        kindSel.value = selKind;
        entBar.appendChild(kindSel);
        entBar.appendChild(h('button', {
          class: 'gc-btn', text: '↻ 刷新',
          onclick: function () { loadEntries(); loadCaptures(); },
        }));
        entBar.appendChild(h('button', {
          class: 'gc-btn is-primary', text: '＋ 新建入口',
          onclick: function () { openEntryAdd(); },
        }));
      }

      function paintEntries() {
        clear(entList);
        if (!entries.length) {
          entList.appendChild(h('div', { class: 'gc-none-row', text: '该目标无入口——新建入口或从缴获区确认转入。' }));
          return;
        }
        entries.forEach(function (en) {
          entList.appendChild(h('div', { class: 'gc-issue-row', 'data-entry': en.entry_id }, [
            badge(ENTRY_KIND_LABEL[en.kind] || en.kind, ENTRY_KIND_CLS[en.kind] || ''),
            h('span', { class: 'gc-issue-path', text: en.title }),
            h('span', { class: 'gc-issue-rule', text: en.method + ' ' + en.url }),
            badge(ENTRY_PROBE_LABEL[en.probe && en.probe.status] || '未探', ENTRY_PROBE_CLS[en.probe && en.probe.status] || ''),
            en.claimed ? badge('已认领', 'plan') : null,
            en.origin === 'capture' ? badge('缴获转', 'plan') : null,
          ].filter(Boolean)));
        });
        Array.prototype.forEach.call(entList.querySelectorAll('[data-entry]'), function (row) {
          row.addEventListener('click', function () { openEntryDetail(row.getAttribute('data-entry')); });
        });
      }

      function openEntryDetail(entryId) {
        clear(entDetail);
        entDetail.appendChild(h('div', { class: 'gc-none-row', text: '加载详情…' }));
        call('entry_get', { entry_id: entryId }).then(function (r) {
          var en = unwrap(r);
          clear(entDetail);
          var pairs = [
            ['入口', en.entry_id + ' · ' + fmtTs(en.created_ms)],
            ['形态', (ENTRY_KIND_LABEL[en.kind] || en.kind) + ' · ' + (en.claimed ? '已认领' : '未认领') + ' · 来源 ' + en.origin + (en.origin_ref ? '（' + en.origin_ref + '）' : '')],
            ['地址', h('code', { class: 'gc-evidence-snippet', text: en.method + ' ' + en.url })],
            ['探活', paintProbeCell(en)],
            ['指纹', en.probe_fp],
          ];
          var hk = Object.keys(en.headers || {});
          if (hk.length) {
            pairs.push(['请求头', h('div', { class: 'gc-evidence' }, hk.map(function (k) {
              return h('div', { class: 'gc-evidence-line' }, [
                h('code', { class: 'gc-evidence-snippet', text: k + ': ' + en.headers[k] }),
              ]);
            }))]);
          }
          if (en.body_template) pairs.push(['请求体模板', h('code', { class: 'gc-evidence-snippet', text: en.body_template })]);
          if (en.trigger_template) pairs.push(['触发模板', h('code', { class: 'gc-evidence-snippet', text: en.trigger_template })]);
          if (en.exec) {
            pairs.push(['执行通道', en.exec.place + ' 落位 · 参数 ' + en.exec.param + ' · ' + en.exec.encode + (en.exec.out_prefix ? ' · marker 切取' : ' · 全 body')]);
          }
          (en.notes || []).forEach(function (n, i) {
            pairs.push(['注记 ' + (i + 1), n]);
          });
          entDetail.appendChild(kvList(pairs));
          // 操作条（探活/编辑/请求编辑器/注记认领/删除）。
          var acts = h('div', { class: 'gc-toolbar' });
          acts.appendChild(h('button', {
            class: 'gc-btn is-primary', text: '▶ 探活',
            onclick: function () {
              call('entry_probe', { entry_id: entryId }).then(function (r) {
                var v = unwrap(r);
                if (v.invalidated) { alert(v.note || '探活结果作废'); }
                openEntryDetail(entryId);
              }).catch(function (err) { alert(err.message); });
            },
          }));
          acts.appendChild(h('button', {
            class: 'gc-btn', text: '✎ 编辑',
            onclick: function () { openEntryEdit(entryId); },
          }));
          acts.appendChild(h('button', {
            class: 'gc-btn', text: '➤ 请求编辑器',
            onclick: function () { openEntryEditor(en); },
          }));
          if (en.exec) {
            acts.appendChild(h('button', {
              class: 'gc-btn', text: '⌨ 终端',
              onclick: function () { openTerminal(en); },
            }));
          }
          acts.appendChild(h('button', {
            class: 'gc-btn', text: '✏ 注记/认领',
            onclick: function () { openEntryNote(en); },
          }));
          acts.appendChild(h('button', {
            class: 'gc-btn', text: '🗑 删除',
            onclick: function () {
              if (!confirm('删除入口 ' + en.title + '（' + en.entry_id + '）？硬删不可恢复。')) return;
              call('entry_delete', { entry_id: entryId }).then(function () {
                clear(entDetail);
                loadEntries();
              }).catch(function (err) { alert(err.message); });
            },
          }));
          entDetail.appendChild(acts);
        }).catch(function (err) {
          clear(entDetail);
          entDetail.appendChild(emptyBanner('详情加载失败', err.message));
        });
      }

      function paintProbeCell(en) {
        var p = en.probe || {};
        var bits = [badge(ENTRY_PROBE_LABEL[p.status] || '未探', ENTRY_PROBE_CLS[p.status] || '')];
        if (p.http_code !== null && p.http_code !== undefined) bits.push(document.createTextNode('HTTP ' + p.http_code));
        if (p.latency_ms !== null && p.latency_ms !== undefined) bits.push(document.createTextNode(' · ' + p.latency_ms + 'ms'));
        if (p.at_ms) bits.push(document.createTextNode(' · ' + fmtTs(p.at_ms)));
        if (p.error) bits.push(h('span', { class: 'gc-note', text: ' · ' + p.error }));
        var wrap = h('span', { class: 'gc-inline' });
        bits.forEach(function (b) { wrap.appendChild(b); });
        return wrap;
      }

      // 新建入口（表单模态；执行通道声明可选）。
      function openEntryAdd() {
        openModal('新建入口（origin=manual）', function (body, close) {
          var tSel = targetSelect(selTarget);
          var kindSel = selectOf(['entry', 'backdoor'], 'entry');
          var title = wideInput('标题（≤128 字符）');
          var url = wideInput('http(s)://…（≤512 字符）');
          var method = selectOf(HTTP_METHODS, 'GET');
          var headers = wideArea('Key: Value（每行一个，可空）', '', 3);
          var bodyT = wideArea('请求体模板（可空）', '', 3);
          var trig = wideArea('触发模板（可空）', '', 2);
          var execF = execDeclFields(false, null);
          body.appendChild(formRow('目标', tSel));
          body.appendChild(formRow('形态', kindSel));
          body.appendChild(formRow('标题', title));
          body.appendChild(formRow('URL', url));
          body.appendChild(formRow('方法', method));
          body.appendChild(formRow('请求头', headers));
          body.appendChild(formRow('体模板', bodyT));
          body.appendChild(formRow('触发模板', trig));
          body.appendChild(formRow('执行通道', execF.chk, '声明后可发命令（act_run exec 步 / 终端）'));
          body.appendChild(execF.box);
          body.appendChild(h('button', {
            class: 'gc-btn is-primary', text: '建立',
            onclick: function () {
              var args = {
                target_id: tSel.value, kind: kindSel.value,
                title: title.value.trim(), url: url.value.trim(),
                method: method.value,
                headers: parseHeaderLines(headers.value),
                body: bodyT.value, trigger_template: trig.value,
              };
              var decl = execF.read();
              if (decl) args.exec = decl;
              if (!args.title || !args.url) { alert('标题与 URL 必填'); return; }
              call('entry_add', args).then(function () { close(); loadEntries(); })
                .catch(function (err) { alert(err.message); });
            },
          }));
        });
      }

      // 编辑入口（绑定场变更提示——探活结论作废；执行通道三态：勾选=声明
      // / 不勾选=null 清除）。
      function openEntryEdit(entryId) {
        call('entry_get', { entry_id: entryId }).then(function (r) {
          var en = unwrap(r);
          openModal('编辑入口（' + en.entry_id + '）', function (body, close) {
            var title = wideInput('', en.title);
            var url = wideInput('', en.url);
            var method = selectOf(HTTP_METHODS, en.method);
            var headers = wideArea('', headerLines(en.headers), 3);
            var bodyT = wideArea('', en.body_template, 3);
            var trig = wideArea('', en.trigger_template, 2);
            var execF = execDeclFields(!!en.exec, en.exec);
            body.appendChild(h('div', { class: 'gc-none-row', text: '绑定场（URL/方法/体模板）任一变更 → 探活指纹重算，探活态重置未探——旧探活结论对新材料不再作数。' }));
            body.appendChild(formRow('标题', title));
            body.appendChild(formRow('URL', url));
            body.appendChild(formRow('方法', method));
            body.appendChild(formRow('请求头', headers));
            body.appendChild(formRow('体模板', bodyT));
            body.appendChild(formRow('触发模板', trig));
            body.appendChild(formRow('执行通道', execF.chk, '取消勾选=清除声明（保存生效）'));
            body.appendChild(execF.box);
            body.appendChild(h('button', {
              class: 'gc-btn is-primary', text: '保存',
              onclick: function () {
                call('entry_update', {
                  entry_id: entryId,
                  title: title.value.trim(),
                  url: url.value.trim(),
                  method: method.value,
                  headers: parseHeaderLines(headers.value),
                  body: bodyT.value,
                  trigger_template: trig.value,
                  exec: execF.read(),
                }).then(function () { close(); openEntryDetail(entryId); loadEntries(); })
                  .catch(function (err) { alert(err.message); });
              },
            }));
          });
        }).catch(function (err) { alert(err.message); });
      }

      // 请求编辑器（临时编排面——重发不落盘不改探活态）。
      function openEntryEditor(en) {
        openModal('请求编辑器（' + en.title + '）', function (body) {
          var method = selectOf(HTTP_METHODS, en.method);
          var url = wideInput('', en.url);
          var headers = wideArea('', headerLines(en.headers), 3);
          var bodyT = wideArea('', en.body_template, 3);
          var result = h('div');
          body.appendChild(h('div', { class: 'gc-none-row', text: '编辑器改哪段发哪段（缺省从入口预填）；结果是临时编排——不写台账、不改探活态。' }));
          body.appendChild(formRow('方法', method));
          body.appendChild(formRow('URL', url));
          body.appendChild(formRow('请求头', headers));
          body.appendChild(formRow('请求体', bodyT));
          body.appendChild(h('button', {
            class: 'gc-btn is-primary', text: '➤ 发送',
            onclick: function () {
              clear(result);
              result.appendChild(h('div', { class: 'gc-none-row', text: '发送中…' }));
              call('entry_send', {
                entry_id: en.entry_id,
                method: method.value,
                url: url.value.trim(),
                headers: parseHeaderLines(headers.value),
                body: bodyT.value,
              }).then(function (r) {
                var v = unwrap(r);
                clear(result);
                var pairs = [['响应', 'HTTP ' + v.code + ' · ' + v.latency_ms + 'ms']];
                (v.headers || []).forEach(function (hd) {
                  pairs.push([hd[0], hd[1]]);
                });
                pairs.push(['体预览', h('code', { class: 'gc-evidence-snippet', text: v.body + (v.body_truncated ? '…（截断）' : '') })]);
                result.appendChild(kvList(pairs));
              }).catch(function (err) {
                clear(result);
                result.appendChild(emptyBanner('发送失败', err.message));
              });
            },
          }));
          body.appendChild(result);
        });
      }

      // 注记 / 认领。
      function openEntryNote(en) {
        openModal('注记 / 认领（' + en.title + '）', function (body, close) {
          var note = wideArea('留一条现场便签（≤200 字符）', '', 3);
          var claim = h('input', { type: 'checkbox' });
          claim.checked = !!en.claimed;
          body.appendChild(formRow('注记', note));
          body.appendChild(formRow('认领', claim, '认领单向——认领后不回退，接手者重申即可'));
          body.appendChild(h('button', {
            class: 'gc-btn is-primary', text: '提交',
            onclick: function () {
              call('entry_note', { entry_id: en.entry_id, note: note.value.trim(), claim: claim.checked })
                .then(function () { close(); openEntryDetail(en.entry_id); loadEntries(); })
                .catch(function (err) { alert(err.message); });
            },
          }));
        });
      }

      // 目标交互终端（entry_exec 逐发循环——底层即单发执行臂；会话连续性
      // 由本端持态回传 cookie，引擎无会话状态；急停期发送被诚实拒绝）。
      function openTerminal(en) {
        openModal('终端（' + en.title + ' · ' + en.entry_id + '）', function (body) {
          var scroll = h('div', { class: 'gc-term-scroll' });
          var cookie = wideInput('k=v; k2=v2（可空）', '');
          var cmdIn = h('input', { class: 'gc-input is-wide', placeholder: '命令（Enter 发送）' });
          function appendLine(text, cls) {
            scroll.appendChild(h('div', { class: 'gc-term-line' + (cls ? ' ' + cls : ''), text: String(text) }));
            scroll.scrollTop = scroll.scrollHeight;
          }
          function send() {
            var c = cmdIn.value.trim();
            if (!c) return;
            cmdIn.value = '';
            appendLine('$ ' + c, 'is-cmd');
            var args = { entry_id: en.entry_id, cmd: c };
            var ck = parseCookieText(cookie.value);
            if (ck) args.cookies = ck;
            call('entry_exec', args).then(function (r) {
              var v = unwrap(r);
              appendLine('HTTP ' + v.code + ' · ' + v.latency_ms + 'ms', 'is-meta');
              appendLine(v.output || '(空输出)' + (v.output_truncated ? '…（截断）' : ''), '');
              if (v.note) appendLine('注记: ' + v.note, 'is-meta');
            }).catch(function (err) {
              appendLine('失败: ' + err.message, 'is-err');
            });
          }
          cmdIn.addEventListener('keydown', function (ev) {
            if (ev.key === 'Enter') { ev.preventDefault(); send(); }
          });
          body.appendChild(scroll);
          body.appendChild(formRow('Cookie', cookie, '会话连续性——本端持态回传（引擎无会话状态）'));
          var bar = h('div', { class: 'gc-toolbar' });
          bar.appendChild(cmdIn);
          bar.appendChild(h('button', { class: 'gc-btn is-primary', text: '发送', onclick: send }));
          body.appendChild(bar);
          appendLine('终端已接入 ' + en.entry_id + '（执行通道 ' + (en.exec && en.exec.place || '?') + ' 落位 · ' + (en.exec && en.exec.encode || '?') + ' 编码）——急停期发送会被拒绝。', 'is-meta');
          cmdIn.focus();
        });
      }

      function loadEntries() {
        var args = {};
        if (selTarget) args.target_id = selTarget;
        if (selKind) args.kind = selKind;
        return call('entry_list', args).then(function (r) {
          entries = unwrap(r).items || [];
          paintEntries();
        }).catch(function (err) {
          clear(entList);
          entList.appendChild(emptyBanner('入口清单加载失败', err.message));
        });
      }

      // ---- 缴获区 ----
      function paintCapBar() {
        clear(capBar);
        capBar.appendChild(h('button', {
          class: 'gc-btn is-primary', text: '＋ 缴获入库',
          onclick: function () { openCaptureAdd(); },
        }));
        capBar.appendChild(h('button', {
          class: 'gc-btn', text: '↻ 刷新',
          onclick: function () { loadCaptures(); },
        }));
      }

      function paintCaptures() {
        clear(capList);
        if (!captures.length) {
          capList.appendChild(h('div', { class: 'gc-none-row', text: '缴获区为空——从检测研判/侦察取证后入库，或 agent 工具 capture_add 直传。' }));
          return;
        }
        captures.forEach(function (c) {
          var row = h('div', { class: 'gc-issue-row' }, [
            badge(CAPTURE_STATUS_LABEL[c.status] || c.status, CAPTURE_STATUS_CLS[c.status] || ''),
            badge(c.kind, 'plan'),
            h('span', { class: 'gc-issue-path', text: c.name }),
            h('span', { class: 'gc-issue-rule', text: (c.note || '') + (c.confirmed_entry_id ? ' → ' + c.confirmed_entry_id : '') }),
            h('button', {
              class: 'gc-btn', text: '⚔ 利用候选',
              onclick: function (ev) { ev.stopPropagation(); openCaptureLeverage(c); },
            }),
            c.status === 'stored' ? h('button', {
              class: 'gc-btn', text: '转入口',
              onclick: function (ev) { ev.stopPropagation(); openCaptureConfirm(c); },
            }) : null,
          ].filter(Boolean));
          capList.appendChild(row);
        });
      }

      // 缴获利用候选（capture_leverage——LLM 臂 lane=small / 机械兜底；
      // 候选只给引用，一键落入口 = 对已确认入口 entry_update 触发模板）。
      function openCaptureLeverage(c) {
        openModal('利用候选（' + c.name + '）', function (body) {
          var url = wideInput('站点基址（可空——注入候选提示词帮助生成可直达的请求）', '');
          var result = h('div');
          body.appendChild(formRow('基址', url));
          body.appendChild(h('button', {
            class: 'gc-btn is-primary', text: '⚔ 生成候选',
            onclick: function () {
              clear(result);
              result.appendChild(h('div', { class: 'gc-none-row', text: '生成中（LLM 臂，未接线自动机械兜底）…' }));
              call('capture_leverage', { capture_id: c.capture_id, url: url.value.trim() || undefined }).then(function (r) {
                var v = unwrap(r);
                var cand = v.candidate || {};
                clear(result);
                result.appendChild(h('div', { class: 'gc-evidence' }, [
                  h('div', { class: 'gc-evidence-line' }, [
                    badge(v.source === 'llm' ? 'LLM 臂' : '机械兜底', v.source === 'llm' ? 'ok' : 'warn'),
                    h('span', { class: 'gc-note', text: (cand.method || '?') + ' ' + (cand.title || '') }),
                  ]),
                  cand.url ? h('div', { class: 'gc-evidence-line' }, [h('code', { class: 'gc-evidence-snippet', text: 'URL: ' + cand.url })]) : null,
                  cand.body_template ? h('div', { class: 'gc-evidence-line' }, [h('code', { class: 'gc-evidence-snippet', text: '体: ' + cand.body_template })]) : null,
                  cand.trigger_template ? h('div', { class: 'gc-evidence-line' }, [h('code', { class: 'gc-evidence-snippet', text: '触发: ' + cand.trigger_template })]) : null,
                  cand.reason ? h('div', { class: 'gc-evidence-line' }, [h('span', { class: 'gc-note', text: cand.reason })]) : null,
                ].filter(Boolean)));
                (v.notes || []).forEach(function (n) {
                  result.appendChild(h('div', { class: 'gc-note', text: n }));
                });
                // 一键落入口：已确认（有入口）→ entry_update 触发模板；未确认
                // = 诚实注记（先转入口再落，候选可复制）。
                if (c.confirmed_entry_id && cand.trigger_template) {
                  result.appendChild(h('button', {
                    class: 'gc-btn is-primary', text: '⇩ 落入口（' + c.confirmed_entry_id + '）',
                    onclick: function () {
                      call('entry_update', {
                        entry_id: c.confirmed_entry_id,
                        trigger_template: cand.trigger_template,
                      }).then(function () {
                        clear(result);
                        result.appendChild(h('div', { class: 'gc-note', text: '✓ 触发模板已写入入口 ' + c.confirmed_entry_id + '（绑定场变更 → 探活态重置，记得重探）。' }));
                        // 写后显式刷新（自回声闸：本页直调不再触发事件驱动刷新）。
                        loadEntries().catch(function () { /* ignore */ });
                      }).catch(function (err) { alert(err.message); });
                    },
                  }));
                } else {
                  result.appendChild(h('div', { class: 'gc-note', text: c.confirmed_entry_id
                    ? '候选缺触发模板——落入口不可用，可手动复制各字段。'
                    : '缴获未确认转入口——先「转入口」再一键落地（候选字段可手动复制）。' }));
                }
              }).catch(function (err) {
                clear(result);
                result.appendChild(emptyBanner('候选生成失败', err.message));
              });
            },
          }));
          body.appendChild(result);
        });
      }

      // 缴获入库（页面走 UTF-8 文本编码；二进制走 agent 工具直传 base64）。
      function openCaptureAdd() {
        openModal('缴获入库', function (body, close) {
          var tSel = targetSelect(selTarget);
          var kindSel = selectOf(['file', 'response', 'terminal'], 'file');
          var name = wideInput('缴获名（自动 sanitize，≤64 字符）');
          var content = wideArea('缴获内容（明文粘贴，入库时 UTF-8→base64）', '', 6);
          var note = wideInput('注记（可空）');
          body.appendChild(formRow('目标', tSel));
          body.appendChild(formRow('形态', kindSel));
          body.appendChild(formRow('名称', name));
          body.appendChild(formRow('内容', content));
          body.appendChild(formRow('注记', note));
          body.appendChild(h('div', { class: 'gc-none-row', text: '本页入库按 UTF-8 文本编码（≤256KB）；二进制文件请走 agent 工具 capture_add 直传 base64。' }));
          body.appendChild(h('button', {
            class: 'gc-btn is-primary', text: '入库',
            onclick: function () {
              if (!name.value.trim() || !content.value) { alert('名称与内容必填'); return; }
              call('capture_add', {
                target_id: tSel.value,
                kind: kindSel.value,
                name: name.value.trim(),
                content_b64: b64OfText(content.value),
                note: note.value.trim(),
                source: 'manual',
              }).then(function () { close(); loadCaptures(); })
                .catch(function (err) { alert(err.message); });
            },
          }));
        });
      }

      // 确认转入口（一缴获一入口——URL 必填）。
      function openCaptureConfirm(c) {
        openModal('缴获转入口（' + c.name + '）', function (body, close) {
          var kindSel = selectOf(['entry', 'backdoor'], 'entry');
          var title = wideInput('缺省 = 缴获名', '');
          var url = wideInput('http(s)://…（必填）');
          var method = selectOf(HTTP_METHODS, 'GET');
          var headers = wideArea('Key: Value（每行一个，可空）', '', 3);
          var bodyT = wideArea('请求体模板（可空）', '', 3);
          var trig = wideArea('触发模板（可空）', '', 2);
          body.appendChild(formRow('形态', kindSel));
          body.appendChild(formRow('标题', title));
          body.appendChild(formRow('URL', url));
          body.appendChild(formRow('方法', method));
          body.appendChild(formRow('请求头', headers));
          body.appendChild(formRow('体模板', bodyT));
          body.appendChild(formRow('触发模板', trig));
          body.appendChild(h('button', {
            class: 'gc-btn is-primary', text: '确认转入口',
            onclick: function () {
              if (!url.value.trim()) { alert('URL 必填——缴获是证据，入口是行动句柄'); return; }
              call('capture_confirm', {
                capture_id: c.capture_id,
                kind: kindSel.value,
                title: title.value.trim() || undefined,
                url: url.value.trim(),
                method: method.value,
                headers: parseHeaderLines(headers.value),
                body: bodyT.value,
                trigger_template: trig.value,
              }).then(function () { close(); loadCaptures(); loadEntries(); })
                .catch(function (err) { alert(err.message); });
            },
          }));
        });
      }

      function loadCaptures() {
        var args = {};
        if (selTarget) args.target_id = selTarget;
        return call('capture_list', args).then(function (r) {
          captures = unwrap(r).items || [];
          paintCaptures();
        }).catch(function (err) {
          clear(capList);
          capList.appendChild(emptyBanner('缴获清单加载失败', err.message));
        });
      }

      // 装配：先画骨架，桥就绪后拉两面；工具完成事件刷新。
      paintEntBar();
      paintEntries();
      paintCapBar();
      paintCaptures();
      onWsReady(function () {
        loadEntries();
        loadCaptures();
      });
      onForeignToolFinished(function () {
        loadEntries();
        loadCaptures();
      });
    }

    paintTabs();
    paintPane();
  }

  // ------------------------------------------------------------------
  // 分区：得分物（批次二四卡——提交通道 / 收割 / 台账 / 批量提交）
  // ------------------------------------------------------------------

  // 状态徽标映射（pending/submitted/accepted/rejected/failed 五段）。
  var FLAG_STATE_CLS = {
    pending: 'plan',
    submitted: 'ok',
    accepted: 'ok',
    rejected: 'danger',
    failed: 'danger',
  };

  function flagStateBadge(state) {
    return badge(state, FLAG_STATE_CLS[state] || 'plan');
  }

  function renderWebFlag(root) {
    // ---- 卡 1：提交通道（配置表单 + 保存即试提交自检结果行） ----
    // 通用 HTTP 模板面（计分平台零集成——模板自配）：url / body 至少
    // 一处带 {flag} 占位符；vault 别名在场时提交先取回原文注入。
    var chUrl = wideInput('提交地址（url 或 body 至少一处带 {flag} 占位符）');
    var chMethod = selectOf(['POST', 'GET'], 'POST');
    var chHeaders = wideArea('每行一条「Key: Value」', '', 2);
    var chBody = wideArea('请求体模板（可带 {flag} 占位符；GET 留空）', '', 2);
    var chVault = wideInput('vault 凭据别名（可选——提交前取回原文注入）');
    var chTimeout = wideInput('超时秒数（0/留空 = 默认）');
    var chSelfcheck = h('input', { type: 'checkbox' });
    var chKv = h('div');
    var chNote = h('div', { class: 'gc-note' });

    var chCard = card('提交通道', '通用 HTTP 模板面——计分平台零集成（模板自配）');
    chCard.appendChild(chKv);
    chCard.appendChild(formRow('URL', chUrl));
    chCard.appendChild(formRow('方法', chMethod));
    chCard.appendChild(formRow('请求头', chHeaders));
    chCard.appendChild(formRow('请求体', chBody));
    chCard.appendChild(formRow('凭据别名', chVault));
    chCard.appendChild(formRow('超时秒数', chTimeout));
    chCard.appendChild(formRow('保存即试提交', chSelfcheck, '保存成功后顺手发一单金丝雀自检'));
    chCard.appendChild(h('div', { class: 'gc-toolbar' }, [
      h('button', { class: 'gc-btn is-primary', text: '💾 保存通道', onclick: function () { saveChannel(); } }),
      h('button', { class: 'gc-btn', text: '📮 试提交自检', onclick: function () { testChannel(); } }),
    ]));
    chCard.appendChild(chNote);
    root.appendChild(chCard);

    function noteLine(ok, text) {
      clear(chNote);
      chNote.textContent = (ok ? '✓ ' : '✗ ') + text;
      chNote.style.color = ok ? 'var(--gc-ok)' : 'var(--gc-danger)';
    }

    function paintChannel(ch) {
      clear(chKv);
      if (!ch || !ch.configured) {
        chKv.appendChild(kvList([['状态', '未配置——下方表单填写后保存']]));
        return;
      }
      var pairs = [
        ['状态', '已配置'],
        ['URL', ch.url || '—'],
        ['方法', ch.method || '—'],
        ['超时', ch.effective_timeout_secs === undefined || ch.effective_timeout_secs === null ? '—' : ch.effective_timeout_secs + 's'],
      ];
      if (ch.selfcheck_ok !== undefined && ch.selfcheck_ok !== null) {
        pairs.push(['自检结论', ch.selfcheck_ok ? '通过' : '未过（' + (ch.selfcheck_note || '—') + '）']);
      }
      chKv.appendChild(kvList(pairs));
    }

    function fillChannelForm(ch) {
      chUrl.value = (ch && ch.url) || '';
      chMethod.value = (ch && ch.method || 'POST').toUpperCase() === 'GET' ? 'GET' : 'POST';
      chHeaders.value = headerLines((ch && ch.headers) || {});
      chBody.value = (ch && ch.body) || '';
      chVault.value = (ch && ch.vault_alias) || '';
      chTimeout.value = ch && ch.timeout_secs ? String(ch.timeout_secs) : '';
      chSelfcheck.checked = false;
    }

    function loadChannel() {
      return call('channel_get').then(function (r) {
        var ch = unwrap(r).channel;
        paintChannel(ch);
        fillChannelForm(ch);
      });
    }

    function saveChannel() {
      noteLine(true, '保存中…');
      call('channel_set', {
        url: chUrl.value.trim(),
        method: chMethod.value,
        headers: parseHeaderLines(chHeaders.value),
        body: chBody.value,
        vault_alias: chVault.value.trim(),
        timeout_secs: parseInt(chTimeout.value, 10) || 0,
        selfcheck_submit: chSelfcheck.checked,
      }).then(function (r) {
        var v = unwrap(r);
        paintChannel(v.channel);
        if (v.selfcheck_blocked) {
          noteLine(false, '已保存；自检被拦：' + v.selfcheck_blocked);
          return;
        }
        if (v.selfcheck) {
          var rep = v.selfcheck;
          noteLine(rep.ok, '已保存；自检 ' + (rep.ok ? '通过' : '失败') + '（HTTP ' + rep.http_code + ' · ' + rep.latency_ms + 'ms）' + (rep.note ? ' · ' + rep.note : ''));
          return;
        }
        noteLine(true, '已保存（未勾选试提交——可点「试提交自检」验通道）');
      }).catch(function (err) { noteLine(false, err.message); });
    }

    function testChannel() {
      noteLine(true, '自检中…（金丝雀 GOUCHEN_SELFCHECK_* 真发一单——不碰台账）');
      call('channel_test').then(function (r) {
        var v = unwrap(r);
        var rep = v.report || {};
        noteLine(rep.ok, '自检 ' + (rep.ok ? '通过' : '失败') + '（HTTP ' + rep.http_code + ' · ' + rep.latency_ms + 'ms）' + (rep.note ? ' · ' + rep.note : ''));
        paintChannel(v.channel);
      }).catch(function (err) { noteLine(false, err.message); });
    }

    // ---- 卡 2：得分物收割（录入表单——登记即入台账 pending） ----
    var flTargetBox = h('div');
    var flContent = wideInput('得分物内容（≤256 字符；同目标同内容去重）');
    var flRound = wideInput('轮次标记（可选，自由注记）');
    var flNote = h('div', { class: 'gc-note' });
    var flCard = card('得分物收割', '登记入台账（pending）——提交走下方批量面');
    flCard.appendChild(formRow('目标', flTargetBox));
    flCard.appendChild(formRow('内容', flContent));
    flCard.appendChild(formRow('轮次', flRound));
    flCard.appendChild(h('div', { class: 'gc-toolbar' }, [
      h('button', {
        class: 'gc-btn is-primary',
        text: '＋ 登记得分物',
        onclick: function () {
          clear(flNote);
          flNote.textContent = '登记中…';
          call('flag_add', {
            target_id: flTargetBox.firstChild.value,
            content: flContent.value,
            round: flRound.value.trim() || undefined,
          }).then(function (r) {
            var f = unwrap(r).flag;
            clear(flNote);
            flNote.textContent = '✓ 已登记 ' + f.flag_id + '（' + f.state + '）';
            flNote.style.color = 'var(--gc-ok)';
            flContent.value = '';
            loadLedger();
          }).catch(function (err) {
            clear(flNote);
            flNote.textContent = '✗ ' + err.message;
            flNote.style.color = 'var(--gc-danger)';
          });
        },
      }),
    ]));
    flCard.appendChild(flNote);
    root.appendChild(flCard);

    function paintFlagTargets() {
      clear(flTargetBox);
      flTargetBox.appendChild(targetSelect(null));
    }
    paintFlagTargets();

    // ---- 卡 3：台账视图（全量得分物：状态 / 尝试 / 错误 / 时间） ----
    var lastFailed = [];
    var ledBar = h('div', { class: 'gc-toolbar' });
    var ledBox = h('div');
    var ledCard = card('台账视图', '全量得分物——内容短串无脱敏面；裁定（accepted/rejected）归平台人工回填');
    ledBar.appendChild(h('button', { class: 'gc-btn', text: '↻ 刷新', onclick: function () { loadLedger(); } }));
    ledCard.appendChild(ledBar);
    ledCard.appendChild(ledBox);
    root.appendChild(ledCard);

    function loadLedger() {
      return call('flag_list').then(function (r) {
        var v = unwrap(r);
        paintLedger(v.flags || [], v.counts || {});
      });
    }

    function paintLedger(flags, counts) {
      clear(ledBox);
      lastFailed = [];
      if (!flags.length) {
        ledBox.appendChild(emptyBanner('台账为空', '从上方收割表单登记，或把检测研判敏感面捡到的 flag 在此入册。'));
        paintSubmitBar(null);
        return;
      }
      var cntBar = h('div', { class: 'gc-toolbar' });
      Object.keys(counts).forEach(function (k) {
        cntBar.appendChild(flagStateBadge(k + ' × ' + counts[k]));
      });
      ledBox.appendChild(cntBar);
      flags.forEach(function (f) {
        if (f.state === 'failed') lastFailed.push(f.flag_id);
        ledBox.appendChild(h('div', { class: 'gc-evidence-line' }, [
          h('code', { class: 'gc-evidence-snippet', text: f.flag_id }),
          flagStateBadge(f.state),
          h('span', { text: f.content }),
          f.attempts ? badge('试 ' + f.attempts, f.state === 'failed' ? 'danger' : 'warn') : null,
          h('span', { class: 'gc-note', text: (f.round ? '轮 ' + f.round + ' · ' : '') + fmtTs(f.updated_ms) }),
        ].filter(Boolean)));
        if (f.last_error) {
          ledBox.appendChild(h('div', { class: 'gc-note', text: '　↳ ' + f.last_error }));
        }
      });
      paintSubmitBar(counts);
    }

    // ---- 卡 4：批量提交（pending 一键 + 失败告警行；失败项显式重提） ----
    var subBar = h('div', { class: 'gc-toolbar' });
    var subBox = h('div');
    var subCard = card('批量提交', '缺省 = 当前目标全部 pending 一键；failed 重提走显式 flag_ids');
    subCard.appendChild(subBar);
    subCard.appendChild(subBox);
    root.appendChild(subCard);

    function paintSubmitBar(counts) {
      clear(subBar);
      var n = counts && counts.pending || 0;
      subBar.appendChild(h('button', {
        class: 'gc-btn is-primary',
        text: '▶ 提交全部 pending（' + n + '）',
        onclick: function () { submitBatch(null); },
      }));
      if (lastFailed.length) {
        subBar.appendChild(h('button', {
          class: 'gc-btn',
          text: '↻ 重提失败项（' + lastFailed.length + '）',
          onclick: function () { submitBatch(lastFailed.slice()); },
        }));
      }
    }

    function submitBatch(ids) {
      clear(subBox);
      subBox.appendChild(h('div', { class: 'gc-none-row', text: ids
        ? '重提 ' + ids.length + ' 条失败项…（串行逐条）'
        : '提交中…（串行逐条；急停半途置位返回已完成部分）' }));
      call('flag_submit', ids ? { flag_ids: ids } : {}).then(function (r) {
        var v = unwrap(r);
        clear(subBox);
        subBox.appendChild(h('div', { class: 'gc-toolbar' }, [
          badge('提交 ' + (v.submitted || 0), 'ok'),
          v.failed ? badge('失败 ' + v.failed, 'danger') : null,
          v.parked ? badge('停车 ' + v.parked, 'warn') : null,
        ].filter(Boolean)));
        if (v.note) subBox.appendChild(h('div', { class: 'gc-note', text: v.note }));
        var fails = (v.items || []).filter(function (x) { return x.state === 'failed'; });
        if (fails.length) {
          subBox.appendChild(h('div', { class: 'gc-evidence-line' }, [
            badge('失败告警', 'danger'),
            h('span', { class: 'gc-note', text: '以下条目未拿到平台响应——错误详情见台账，通道通了后可重提' }),
          ]));
          fails.forEach(function (x) {
            subBox.appendChild(h('div', { class: 'gc-evidence-line' }, [
              h('code', { class: 'gc-evidence-snippet', text: x.flag_id }),
              flagStateBadge(x.state),
              h('span', { class: 'gc-note', text: '累计尝试 ' + x.attempts + ' 次' }),
            ]));
          });
        } else if ((v.submitted || 0) > 0) {
          subBox.appendChild(h('div', { class: 'gc-none-row', text: '✓ 本批全部拿到平台响应——裁定归平台（accepted/rejected 人工回填台账）' }));
        }
        loadLedger();
      }).catch(function (err) {
        clear(subBox);
        subBox.appendChild(emptyBanner('提交失败', err.message));
        loadLedger();
      });
    }

    // ---- 装配：先画骨架，桥就绪后拉数据；工具完成事件刷台账。 ----
    paintChannel(null);
    paintSubmitBar(null);
    onWsReady(function () {
      refreshStatus().then(function () { paintFlagTargets(); }).catch(function () { /* 目标面缺席 = 本机缺省 */ });
      loadChannel().catch(function () { /* 通道卡已有未配置投影 */ });
      loadLedger().catch(function () { /* ignore */ });
    });
    onForeignToolFinished(function () {
      loadLedger().catch(function () { /* ignore */ });
    });
  }

  // ------------------------------------------------------------------
  // 分区：回连（反弹 shell 指挥面——得分物只是打榜方式之一，靶站无
  // flag 时交付面是回连执行件。监听 / 在册会话 / 渲染投放三卡）
  // ------------------------------------------------------------------

  function renderWebCs(root) {
    // ---- 卡 1：回连监听（欲态真相源 + 在位投影） ----
    var lsPort = wideInput('监听口（留空 = 现配置口；0 拒绝）');
    var lsKv = h('div');
    var lsNote = h('div', { class: 'gc-note' });
    var lsCard = card('回连监听', '反弹执行件接受面——GC1 <token> <identity> 握手；token 失配静默拒（诊断留 reject_last）');
    lsCard.appendChild(lsKv);
    lsCard.appendChild(formRow('监听口', lsPort));
    lsCard.appendChild(h('div', { class: 'gc-toolbar' }, [
      h('button', { class: 'gc-btn is-primary', text: '▶ 启用监听', onclick: function () { doListen(true); } }),
      h('button', { class: 'gc-btn', text: '■ 停止监听', onclick: function () { doListen(false); } }),
      h('button', { class: 'gc-btn', text: '↻ 刷新状态', onclick: function () { loadStatus().catch(function () {}); } }),
    ]));
    lsCard.appendChild(lsNote);
    root.appendChild(lsCard);

    function noteLine(ok, text) {
      clear(lsNote);
      lsNote.textContent = (ok ? '✓ ' : '✗ ') + text;
      lsNote.style.color = ok ? 'var(--gc-ok)' : 'var(--gc-danger)';
    }

    function paintStatus(v) {
      clear(lsKv);
      if (!v) { lsKv.appendChild(kvList([['状态', '—']])); return; }
      var pairs = [
        ['状态', v.enabled ? (v.serving ? '监听中 :' + v.port : '欲启用未在位' + (v.bind_err ? '（' + v.bind_err + '）' : '')) : '已停登'],
        ['握手协议', v.protocol || '—'],
        ['token', v.token || '—'],
        ['累计受理 / 拒绝', (v.accepted_total || 0) + ' / ' + (v.rejected_total || 0)],
      ];
      if (v.reject_last) pairs.push(['最近拒绝', v.reject_last]);
      if (v.state_err) pairs.push(['状态读取', v.state_err]);
      if (v.callback_host_hint) pairs.push(['回连地址提示', v.callback_host_hint]);
      lsKv.appendChild(kvList(pairs));
    }

    function loadStatus() {
      return call('cs_status').then(function (r) { paintStatus(unwrap(r)); });
    }

    function doListen(enable) {
      var args = { enabled: enable };
      var p = parseInt(lsPort.value, 10);
      if (!isNaN(p) && p > 0) args.port = p;
      noteLine(true, enable ? '启用中…' : '停登中…');
      call('cs_listen', args).then(function (r) {
        var v = unwrap(r);
        if (enable && v.serving) {
          noteLine(true, '监听在位 :' + v.actual_port + '（token ' + v.token + '）——执行件回连即入册');
        } else if (enable) {
          noteLine(false, '欲启用未在位' + (v.bind_err ? '：' + v.bind_err : '——下个周期重试'));
        } else {
          noteLine(true, '已停登（解绑；重启后欲态不自动恢复）');
        }
        loadStatus().catch(function () {});
      }).catch(function (err) { noteLine(false, err.message); });
    }

    // ---- 卡 2：在册会话（表 + 等新回连 + 逐行执行/断开） ----
    var seBox = h('div');
    var seNote = h('div', { class: 'gc-note' });
    var seCard = card('在册会话', '断链自动出册（清扫周期可见）；命令在飞标「忙」');
    seCard.appendChild(h('div', { class: 'gc-toolbar' }, [
      h('button', { class: 'gc-btn is-primary', text: '⏳ 等新回连', onclick: waitModal }),
      h('button', { class: 'gc-btn', text: '↻ 刷新会话', onclick: function () { loadSessions().catch(function () {}); } }),
    ]));
    seCard.appendChild(seNote);
    seCard.appendChild(seBox);
    root.appendChild(seCard);

    function paintSessions(v) {
      clear(seBox);
      sessionCount = (v.sessions || []).length;
      // 动作回执（已断开 …）暂存数秒：紧随动作的表重绘不把它冲掉——
      // 此前回执写入后下一次重绘（几十毫秒后）即被计数行覆盖，用户从没见到过。
      var held = seHold && Date.now() < seHold.until ? seHold : null;
      seNote.textContent = held ? held.text : '在册 ' + (v.count || 0) + ' / 帽 ' + (v.sessions_cap || 16);
      seNote.style.color = held ? held.color : '';
      var tbl = h('table', { class: 'gc-table' });
      tbl.appendChild(h('thead', {}, [h('tr', {}, [
        h('th', { text: '会话' }), h('th', { text: '对端' }), h('th', { text: '身份' }),
        h('th', { text: '在册' }), h('th', { text: '空闲' }), h('th', { text: '命令' }),
        h('th', { text: '操作' }),
      ])]));
      var tbody = h('tbody');
      (v.sessions || []).forEach(function (s) {
        tbody.appendChild(h('tr', {}, [
          h('td', { text: s.cs_id }),
          h('td', { text: s.peer }),
          h('td', { text: s.identity || '—' }),
          h('td', { text: s.age_secs + 's' }),
          h('td', { text: s.idle_secs + 's' }),
          h('td', {}, [s.busy ? badge('忙', 'warn') : badge(String(s.cmds || 0), 'ok')]),
          h('td', {}, [
            h('button', { class: 'gc-btn', text: '⌨ 执行', onclick: function () { execModal(s); } }),
            h('button', { class: 'gc-btn', text: '✂ 断开', onclick: function () { killOne(s); } }),
          ]),
        ]));
      });
      tbl.appendChild(tbody);
      seBox.appendChild(tbl);
      if (!(v.sessions || []).length) {
        tbl.style.display = 'none'; // 空表不剩一条光表头——空态横幅说话
        seBox.appendChild(emptyBanner('暂无在册会话', '投放执行件后它回连即入册（或点「等新回连」阻塞等）。'));
      }
      syncKeepAlive();
    }

    // 会话表保活跟拍：页面事件通道只回「工具完成」——执行件回连由握手
    // 线程异步入册、对端自断由服务端清扫周期出册，两者都不经事件到页面；
    // 不跟拍会话表就停在旧样子（死会话一直「在册」、在册/空闲列不走字）。
    // 空表零轮询；有在册会话才每 5s 一拍；弹窗开着（会话执行中）不重绘
    // ——关窗后各动作自刷；分区切走（卡片已不在文档里）自停。
    var sessionCount = 0;
    var seHold = null;
    var keepAlive = null;
    function stopKeepAlive() {
      if (keepAlive !== null) {
        clearInterval(keepAlive);
        keepAlive = null;
      }
    }
    function syncKeepAlive() {
      if (sessionCount > 0 && keepAlive === null) {
        keepAlive = setInterval(function () {
          if (!document.body.contains(seCard)) {
            stopKeepAlive();
            return;
          }
          if (document.querySelector('.gc-modal-backdrop')) return;
          loadSessions().catch(function () { /* 断线轮询静默重试 */ });
          loadStatus().catch(function () { /* 同上 */ });
        }, 5000);
      } else if (sessionCount === 0) {
        stopKeepAlive();
      }
    }

    // 投放返回后的入册跟拍：触发确认体（GCOK）先于握手线程入册，投放返回
    // 那一刻会话表多半还没有这一行（2026-12-08 真浏览器实录：页面投放成功、
    // 账本已记 cs.connected，表却停在「暂无在册会话」直到手点刷新）。数秒
    // 内连拍四拍（监听态同拍——token 失配等拒连现场在「最近拒绝」）；
    // 仍无新行不替 cs_wait 下结论（注记如实指路）。
    var settleTimer = null;
    function settleSessions(waits) {
      if (settleTimer) clearTimeout(settleTimer);
      if (!waits.length) return;
      settleTimer = setTimeout(function () {
        settleTimer = null;
        if (!document.body.contains(seCard)) return;
        loadStatus().catch(function () { /* ignore */ });
        loadSessions().catch(function () { /* ignore */ }).then(function () {
          settleSessions(waits.slice(1));
        });
      }, waits[0]);
    }

    function loadSessions() {
      return call('cs_list').then(function (r) { paintSessions(unwrap(r)); });
    }

    function killOne(s) {
      call('cs_kill', { session_id: s.cs_id }).then(function (r) {
        var v = unwrap(r);
        seHold = {
          text: '✓ 已断开 ' + ((v.session && v.session.cs_id) || s.cs_id),
          color: 'var(--gc-ok)',
          until: Date.now() + 6000,
        };
        seNote.textContent = seHold.text;
        seNote.style.color = seHold.color;
        loadSessions().catch(function () {});
      }).catch(function (err) {
        seNote.textContent = '✗ ' + err.message;
        seNote.style.color = 'var(--gc-danger)';
      });
    }

    function execModal(s) {
      openModal('会话执行 · ' + s.cs_id + '（' + (s.identity || '') + '）', function (body) {
        var cmdIn = wideInput('命令（单发一行；512 字符帽）');
        var outBox = h('pre', { class: 'gc-input', style: 'white-space:pre-wrap;max-height:320px;overflow:auto;min-height:60px' });
        body.appendChild(formRow('命令', cmdIn));
        body.appendChild(h('div', { class: 'gc-toolbar' }, [
          h('button', { class: 'gc-btn is-primary', text: '▶ 执行', onclick: run }),
        ]));
        body.appendChild(outBox);
        function run() {
          var cmd = cmdIn.value.trim();
          if (!cmd) { outBox.textContent = '✗ 命令为空'; return; }
          outBox.textContent = '…执行中（会话内串行）';
          call('cs_exec', { session_id: s.cs_id, cmd: cmd }).then(function (r) {
            var v = unwrap(r);
            outBox.textContent = 'exit ' + v.exit + (v.truncated ? '（输出截断）' : '') + '\n' + (v.output || '（无输出）');
            loadSessions().catch(function () {});
          }).catch(function (err) { outBox.textContent = '✗ ' + err.message; });
        }
      });
    }

    function waitModal() {
      openModal('等新回连', function (body) {
        var hostIn = wideInput('期望对端 IP（可选——多目标同时回连时点名）');
        var toIn = wideInput('秒（1-10；页面链路 15s 硬帽）', '8');
        var note = h('div', { class: 'gc-note' });
        body.appendChild(formRow('期望对端', hostIn));
        body.appendChild(formRow('超时', toIn));
        body.appendChild(h('div', { class: 'gc-toolbar' }, [
          h('button', { class: 'gc-btn is-primary', text: '⏳ 开始等', onclick: wait }),
        ]));
        body.appendChild(note);
        function wait() {
          var to = parseInt(toIn.value, 10);
          if (isNaN(to) || to < 1) to = 8;
          if (to > 10) to = 10;
          note.textContent = '等待中（至多 ' + to + 's）…';
          var args = { timeout_secs: to };
          var host = hostIn.value.trim();
          if (host) args.expect_host = host;
          call('cs_wait', args).then(function (r) {
            var v = unwrap(r);
            if (v.matched) {
              var s = v.session || {};
              note.textContent = '✓ 新会话入册 ' + (s.cs_id || '') + '（' + (s.identity || '') + ' @ ' + (s.peer_ip || '') + '）——等了 ' + (v.waited_ms || 0) + 'ms';
              note.style.color = 'var(--gc-ok)';
              loadSessions().catch(function () {});
            } else {
              var l = v.listener || {};
              note.textContent = '✗ ' + (v.note || '窗内无新会话入册')
                + '（监听 ' + (l.serving ? ':' + l.port : '未在位')
                + (l.reject_last ? '；最近拒绝 ' + l.reject_last : '')
                + (l.bind_err ? '；bind ' + l.bind_err : '')
                + (l.state_err ? '；状态 ' + l.state_err : '') + '）';
              note.style.color = 'var(--gc-danger)';
            }
          }).catch(function (err) {
            note.textContent = '✗ ' + err.message;
            note.style.color = 'var(--gc-danger)';
          });
        }
      });
    }

    // ---- 卡 3：执行件渲染与投放（cs_render 预览 / cs_launch 两臂） ----
    var rjLang = selectOf(['php', 'jsp', 'asp', 'aspx', 'python', 'node', 'bash', 'powershell'], 'php');
    var rjHost = wideInput('回连地址（留空 = 当前目标路由出口提示）');
    var rjPort = wideInput('回连口（留空 = 监听在位口）');
    var rjToken = wideInput('token（留空 = 监听 token）');
    var rjMode = selectOf(['仅渲染', 'http-drop（上传面投送+触发）', 'exec-drop（命令执行面写入+拉起）'], '仅渲染');
    var rjUrl = wideInput('上传面 URL（http-drop 必填；POST multipart）');
    var rjField = wideInput('上传字段名（缺省 f）');
    var rjFile = wideInput('落盘文件名（缺省 gc_<md5_8>.<ext>）');
    var rjTrigger = wideInput('触发地址（缺省 = 按上传回显拼）');
    var rjEntry = wideInput('入口 id（exec-drop 必填——entry_send 已验形态）');
    var rjPath = wideInput('落盘绝对路径（exec-drop 必填；不含引号）');
    var rjShell = selectOf(['sh', 'cmd'], 'sh');
    var rjHttpBox = h('div');
    var rjExecBox = h('div');
    var rjKv = h('div');
    var rjNote = h('div', { class: 'gc-note' });
    var rjCard = card('执行件渲染与投放', 'flag 只是打榜方式之一——靶站无得分物时交付面是回连执行件；投放三触发电平：显式 > 回显 > 派生');
    rjCard.appendChild(formRow('语言', rjLang));
    rjCard.appendChild(formRow('回连地址', rjHost));
    rjCard.appendChild(formRow('回连口', rjPort));
    rjCard.appendChild(formRow('token', rjToken));
    rjCard.appendChild(formRow('形态', rjMode));
    rjHttpBox.appendChild(formRow('上传面 URL', rjUrl));
    rjHttpBox.appendChild(formRow('上传字段', rjField));
    rjHttpBox.appendChild(formRow('落盘文件名', rjFile));
    rjHttpBox.appendChild(formRow('触发地址', rjTrigger));
    rjCard.appendChild(rjHttpBox);
    rjExecBox.appendChild(formRow('入口 id', rjEntry));
    rjExecBox.appendChild(formRow('落盘路径', rjPath));
    rjExecBox.appendChild(formRow('拉起壳', rjShell));
    rjCard.appendChild(rjExecBox);
    rjCard.appendChild(h('div', { class: 'gc-toolbar' }, [
      h('button', { class: 'gc-btn', text: '👁 渲染预览', onclick: doRender }),
      h('button', { class: 'gc-btn is-primary', text: '🚀 投放', onclick: doLaunch }),
    ]));
    rjCard.appendChild(rjKv);
    rjCard.appendChild(rjNote);
    root.appendChild(rjCard);

    function syncMode() {
      var m = rjMode.value;
      rjHttpBox.style.display = m.indexOf('http-drop') === 0 ? '' : 'none';
      rjExecBox.style.display = m.indexOf('exec-drop') === 0 ? '' : 'none';
    }
    rjMode.onchange = syncMode;
    syncMode();

    function commonArgs() {
      var args = { lang: rjLang.value };
      if (rjHost.value.trim()) args.callback_host = rjHost.value.trim();
      var p = parseInt(rjPort.value, 10);
      if (!isNaN(p) && p > 0) args.callback_port = p;
      if (rjToken.value.trim()) args.token = rjToken.value.trim();
      return args;
    }

    function doRender() {
      rjNote.textContent = '渲染中…';
      rjNote.style.color = '';
      call('cs_render', commonArgs()).then(function (r) {
        var v = unwrap(r);
        openModal('执行件预览 · ' + rjLang.value + (v.ext || '') + '（' + (v.modes || []).join('/') + ' · ' + (v.stager_chars || 0) + ' 字符）', function (body) {
          var ta = wideArea('', v.stager || '', 18);
          ta.readOnly = true;
          body.appendChild(ta);
          body.appendChild(h('div', { class: 'gc-note', text: (v.note || '') + ' ——文本自取投送（复制/上传面/落盘均可）' }));
        });
        rjNote.textContent = '';
      }).catch(function (err) {
        rjNote.textContent = '✗ ' + err.message;
        rjNote.style.color = 'var(--gc-danger)';
      });
    }

    function paintLaunch(v) {
      clear(rjKv);
      var pairs = [
        ['形态', v.mode || '—'],
        ['回连', v.callback || '—'],
        ['执行件', (v.stager_chars || 0) + ' 字符'],
      ];
      if (v.upload) pairs.push(['上传', (v.upload.code || '—') + ' · ' + (v.upload.url || '') + ' → ' + (v.upload.filename || '')]);
      var tr = v.trigger || {};
      if (tr.url) {
        var trig = (tr.source || '—') + ' · ' + tr.url;
        if (tr.result && tr.result.stager_ack) trig += ' · ✓回连确认';
        else if (tr.result && tr.result.skipped) trig += ' · 未触发';
        pairs.push(['触发', trig]);
      }
      if (v.interp_ok !== undefined) pairs.push(['解释器', v.interp_ok ? '✓' : '✗']);
      if (v.probe_ok !== undefined) pairs.push(['写后验证', v.probe_ok ? '✓' : '✗']);
      if (v.write_code !== undefined) pairs.push(['写入回码', String(v.write_code)]);
      if (v.next) pairs.push(['下一步', v.next]);
      if (v.notes && v.notes.length) pairs.push(['注记', v.notes.join('；')]);
      rjKv.appendChild(kvList(pairs));
    }

    // 投放注记按引擎回执分档如实转述——不替 cs_wait 下结论：
    //   触发面回了执行件确认体（GCOK）/ exec-drop 已拉起 → 已触发；
    //   触发请求传输失败 / 响应非确认体 → 如实转述引擎注记（可能没执行）；
    //   上传面回码 ≥400 → 未触发。除未触发外都跟拍会话表（回连入册是异步的）。
    function launchOutcome(v) {
      var trig = (v.trigger && v.trigger.result) || {};
      var notes = (v.notes && v.notes[0]) || '看上方回执';
      if (v.launch) {
        return {
          fired: true, kind: 'ok',
          text: '✓ 已拉起（拉起回码 ' + (v.launch.code === null || v.launch.code === undefined ? '—' : v.launch.code)
            + '）——拉起 ≠ 回连成功；数秒内自动跟拍会话表，以表里出现新行为准（一直没出现看上方注记、或点「等新回连」）',
        };
      }
      if (trig.skipped) {
        return { fired: false, kind: 'err', text: '✗ ' + notes };
      }
      if (trig.error || !trig.stager_ack) {
        return { fired: true, kind: 'warn', text: '⚠ ' + notes + '；会话表仍自动跟拍数秒，以表里出现新行为准' };
      }
      return {
        fired: true, kind: 'ok',
        text: '✓ 投放完成——上传面回 ' + ((v.upload && v.upload.code) || '—')
          + '、触发面已回执行件确认体；回连入册是异步的，数秒内自动跟拍会话表，以表里出现新行为准（一直没出现点「等新回连」）',
      };
    }

    function doLaunch() {
      var args = commonArgs();
      var m = rjMode.value;
      if (m.indexOf('http-drop') === 0) {
        args.url = rjUrl.value.trim();
        if (rjField.value.trim()) args.field = rjField.value.trim();
        if (rjFile.value.trim()) args.filename = rjFile.value.trim();
        if (rjTrigger.value.trim()) args.trigger_url = rjTrigger.value.trim();
      } else if (m.indexOf('exec-drop') === 0) {
        args.entry_id = rjEntry.value.trim();
        args.path = rjPath.value.trim();
        args.shell = rjShell.value;
      }
      rjNote.textContent = '投放中…';
      rjNote.style.color = '';
      call('cs_launch', args).then(function (r) {
        var v = unwrap(r);
        paintLaunch(v);
        var oc = launchOutcome(v);
        rjNote.textContent = oc.text;
        rjNote.style.color = oc.kind === 'ok' ? 'var(--gc-ok)' : oc.kind === 'warn' ? 'var(--gc-warn)' : 'var(--gc-danger)';
        if (oc.fired) settleSessions([400, 800, 1600, 3200]);
        loadStatus().catch(function () {});
        loadSessions().catch(function () {});
      }).catch(function (err) {
        rjNote.textContent = '✗ ' + err.message;
        rjNote.style.color = 'var(--gc-danger)';
      });
    }

    // ---- 装配：桥就绪后拉监听态 + 会话表；工具完成事件刷会话。 ----
    paintStatus(null);
    paintSessions({ count: 0 });
    onWsReady(function () {
      loadStatus().catch(function () {});
      loadSessions().catch(function () {});
    });
    onForeignToolFinished(function () {
      loadSessions().catch(function () {});
    });
  }

  // ------------------------------------------------------------------
  // 分区：文件监控（防守翼批次四 A——基线 / 手动扫 / 自动巡逻 / 变化史）
  // ------------------------------------------------------------------

  function renderDefenseMonitor(root) {
    // ---- 卡 1：基线（状态投影 + 采集表单） ----
    var blRoot = wideInput('监控根绝对路径（留空 = 档案扫描根）');
    var blNote = h('div', { class: 'gc-note' });
    var blKv = h('div');
    var blCard = card('监控基线', '走树 sha256 快照——完整性对比的唯一锚（同根重采覆盖）');
    blCard.appendChild(blKv);
    blCard.appendChild(formRow('监控根', blRoot));
    blCard.appendChild(h('div', { class: 'gc-toolbar' }, [
      h('button', { class: 'gc-btn is-primary', text: '📸 采集基线', onclick: doBaseline }),
    ]));
    blCard.appendChild(blNote);
    root.appendChild(blCard);

    // ---- 卡 2：手动扫（diff 结果三态 + 语料计数） ----
    var scNote = h('div', { class: 'gc-note' });
    var scOut = h('div');
    var scCard = card('手动扫描', '当前树 vs 基线三态对比（增/改/删）——规则命中落防守语料议题');
    scCard.appendChild(h('div', { class: 'gc-toolbar' }, [
      h('button', { class: 'gc-btn is-primary', text: '🔍 立即扫描', onclick: doScan }),
      h('button', { class: 'gc-btn', text: '↻ 刷新状态', onclick: loadStatus }),
    ]));
    scCard.appendChild(scNote);
    scCard.appendChild(scOut);
    root.appendChild(scCard);

    // ---- 卡 3：自动巡逻（启停 + 间隔） ----
    var wtEnabled = h('input', { type: 'checkbox' });
    var wtInterval = wideInput('间隔秒（30..=3600，留空 = 沿用现有）');
    var wtNote = h('div', { class: 'gc-note' });
    var wtKv = h('div');
    var wtCard = card('自动巡逻', 'watch.json 欲态真相源——线程常驻轮询，重启恢复；estop 冻结周期');
    wtCard.appendChild(wtKv);
    wtCard.appendChild(formRow('启用', wtEnabled, '周期性执行手动扫同款对比（quiet：零变化不发事件）'));
    wtCard.appendChild(formRow('间隔秒', wtInterval));
    wtCard.appendChild(h('div', { class: 'gc-toolbar' }, [
      h('button', { class: 'gc-btn is-primary', text: '💾 应用巡逻', onclick: doWatch }),
    ]));
    wtCard.appendChild(wtNote);
    root.appendChild(wtCard);

    // ---- 卡 4：变化史（分页表） ----
    var chBox = h('div');
    var chPage = 0;
    var chCard = card('变化史', 'rotated+current 时序拼接（新在后）——翻页查看');
    chCard.appendChild(chBox);
    chCard.appendChild(h('div', { class: 'gc-toolbar' }, [
      h('button', { class: 'gc-btn', text: '← 上一页', onclick: function () { if (chPage > 0) { chPage -= 1; loadChanges(); } } }),
      h('button', { class: 'gc-btn', text: '下一页 →', onclick: function () { chPage += 1; loadChanges(); } }),
      h('button', { class: 'gc-btn', text: '↻ 刷新', onclick: function () { loadChanges(); } }),
    ]));
    root.appendChild(chCard);

    function noteLine(el, ok, text) {
      clear(el);
      el.textContent = (ok ? '✓ ' : '✗ ') + text;
      el.style.color = ok ? 'var(--gc-ok)' : 'var(--gc-danger)';
    }

    function paintBaseline(b) {
      clear(blKv);
      if (!b) {
        blKv.appendChild(kvList([['状态', '基线缺席——下方采集后才有篡改对比语义']]));
        return;
      }
      blKv.appendChild(kvList([
        ['监控根', b.root],
        ['采集时刻', fmtTs(b.taken_ms)],
        ['条目数', b.entries],
        ['越哈希帽（partial）', b.partial],
        ['采集跳过', b.skipped],
      ]));
    }

    function paintWatch(w) {
      clear(wtKv);
      if (!w) {
        wtKv.appendChild(kvList([['状态', '未配置——默认停用']]));
        wtEnabled.checked = false;
        wtInterval.value = '';
        return;
      }
      wtKv.appendChild(kvList([
        ['欲态', w.enabled ? '巡逻中' : '停用'],
        ['间隔', w.interval_secs + 's'],
        ['更新时刻', fmtTs(w.updated_ms)],
      ]));
      wtEnabled.checked = !!w.enabled;
      wtInterval.value = String(w.interval_secs || '');
    }

    function paintChanges(v) {
      clear(chBox);
      var tbl = h('table', { class: 'gc-table' });
      var thead = h('thead', {}, [h('tr', {}, [
        h('th', { text: '时刻' }), h('th', { text: '形态' }),
        h('th', { text: '条目' }), h('th', { text: '大小' }),
      ])]);
      var tbody = h('tbody');
      (v.items || []).forEach(function (it) {
        var kind = it.kind || '?';
        var kindBadge = kind === 'added' ? badge('新增', 'ok')
          : kind === 'modified' ? badge('改动', 'warn')
          : badge('删除', 'danger');
        tbody.appendChild(h('tr', {}, [
          h('td', { text: fmtTs(it.ts_ms) }),
          h('td', {}, [kindBadge]),
          h('td', { text: it.rel || '—' }),
          h('td', { text: it.size ? String(it.size) : '—' }),
        ]));
      });
      tbl.appendChild(thead);
      tbl.appendChild(tbody);
      chBox.appendChild(h('div', { class: 'gc-note', text: '共 ' + (v.total || 0) + ' 条（坏行 ' + (v.bad_lines || 0) + '）——本页 ' + (v.items || []).length + ' 条（页 ' + (chPage + 1) + '，每页 50）' }));
      chBox.appendChild(tbl);
      if (!(v.items || []).length) {
        chBox.appendChild(emptyBanner('暂无变化', '基线之后监控树没有检出改动（或尚未采集基线）。'));
      }
    }

    function paintScan(v) {
      clear(scOut);
      var c = v.counts || {};
      var corpus = v.corpus || {};
      var sum = h('div', { class: 'gc-note', text: '扫描 ' + (v.run_id || '—') + ' · 根 ' + (v.root || '—') + '：新增 ' + (c.added || 0) + ' / 改动 ' + (c.modified || 0) + ' / 删除 ' + (c.removed || 0) + ' · 语料议题 新' + (corpus.issues_new || 0) + ' 更' + (corpus.issues_updated || 0) + '（规则 ' + (corpus.rules || 0) + ' 条）' });
      scOut.appendChild(sum);
      var rows = [];
      (v.added || []).forEach(function (e) { rows.push(['added', e]); });
      (v.modified || []).forEach(function (e) { rows.push(['modified', e]); });
      (v.removed || []).forEach(function (rel) { rows.push(['removed', { rel: rel }]); });
      if (!rows.length) { return; }
      var tbl = h('table', { class: 'gc-table' });
      var tbody = h('tbody');
      rows.forEach(function (r) {
        var kindBadge = r[0] === 'added' ? badge('新增', 'ok')
          : r[0] === 'modified' ? badge('改动', 'warn')
          : badge('删除', 'danger');
        tbody.appendChild(h('tr', {}, [
          h('td', {}, [kindBadge]),
          h('td', { text: r[1].rel || '—' }),
          h('td', { text: r[1].size ? String(r[1].size) : '—' }),
        ]));
      });
      tbl.appendChild(h('thead', {}, [h('tr', {}, [
        h('th', { text: '形态' }), h('th', { text: '条目' }), h('th', { text: '大小' }),
      ])]));
      tbl.appendChild(tbody);
      scOut.appendChild(tbl);
    }

    function loadStatus() {
      return dcall('mon_status').then(function (r) {
        var v = unwrap(r);
        paintBaseline(v.baseline || null);
        paintWatch(v.watch || null);
        return v;
      });
    }

    function loadChanges() {
      return dcall('mon_changes', { limit: 50, offset: chPage * 50 }).then(function (r) {
        paintChanges(unwrap(r));
      });
    }

    function doBaseline() {
      noteLine(blNote, true, '采集中…');
      var args = {};
      var rv = blRoot.value.trim();
      if (rv) args.root = rv;
      dcall('mon_baseline', args).then(function (r) {
        var v = unwrap(r);
        noteLine(blNote, true, '基线已落盘：' + v.entries + ' 条目（partial ' + v.partial + '，跳过 ' + (v.skipped || []).length + '）');
        loadStatus().catch(function () { /* ignore */ });
      }).catch(function (err) { noteLine(blNote, false, err.message); });
    }

    function doScan() {
      noteLine(scNote, true, '扫描中…');
      var args = {};
      var rv = blRoot.value.trim();
      if (rv) args.root = rv;
      dcall('mon_scan', args).then(function (r) {
        var v = unwrap(r);
        noteLine(scNote, true, '扫描完成（' + (v.run_id || '—') + '）');
        paintScan(v);
        loadChanges().catch(function () { /* ignore */ });
      }).catch(function (err) { noteLine(scNote, false, err.message); });
    }

    function doWatch() {
      noteLine(wtNote, true, '应用中…');
      var args = { enabled: wtEnabled.checked };
      var iv = parseInt(wtInterval.value, 10);
      if (iv) args.interval_secs = iv;
      dcall('mon_watch', args).then(function (r) {
        var v = unwrap(r);
        noteLine(wtNote, true, v.note || '已应用');
        paintWatch(v.watch);
      }).catch(function (err) { noteLine(wtNote, false, err.message); });
    }

    // ---- 装配：先画骨架，桥就绪后拉数据。 ----
    onWsReady(function () {
      loadStatus().catch(function () { /* 基线缺席投影 */ });
      loadChanges().catch(function () { /* ignore */ });
    });
    onForeignToolFinished(function () {
      loadStatus().catch(function () { /* ignore */ });
    });
  }

  // ------------------------------------------------------------------
  // 分区：备份恢复（防守翼批次四 A——落库 / 清单 / 恢复 / 轮转策略）
  // ------------------------------------------------------------------

  function renderDefenseBackup(root) {
    // ---- 卡 1：备份落库 ----
    var tkPaths = wideArea('条目相对路径（每行一条；留空 = 基线全量）');
    var tkNote = h('div', { class: 'gc-note' });
    var tkCard = card('备份落库', '版本化备份（版本 = 备份时刻毫秒）——缺省按基线全量');
    tkCard.appendChild(formRow('条目清单', tkPaths));
    tkCard.appendChild(h('div', { class: 'gc-toolbar' }, [
      h('button', { class: 'gc-btn is-primary', text: '💾 立即备份', onclick: doTake }),
    ]));
    tkCard.appendChild(tkNote);
    root.appendChild(tkCard);

    // ---- 卡 2：清单 + 恢复 ----
    var lsBox = h('div');
    var lsCard = card('备份清单与恢复', '条目哈希落位；恢复按版本写回监控树（缺省最新）');
    lsCard.appendChild(lsBox);
    root.appendChild(lsCard);

    // ---- 卡 3：轮转策略 ----
    var plKeep = wideInput('每条目保留版本数（1..=50）');
    var plNote = h('div', { class: 'gc-note' });
    var plCard = card('轮转策略', '对后续备份生效（存量版本不回溯收缩）');
    plCard.appendChild(formRow('保留版本', plKeep));
    plCard.appendChild(h('div', { class: 'gc-toolbar' }, [
      h('button', { class: 'gc-btn is-primary', text: '💾 保存策略', onclick: doPolicy }),
    ]));
    plCard.appendChild(plNote);
    root.appendChild(plCard);

    function noteLine(el, ok, text) {
      clear(el);
      el.textContent = (ok ? '✓ ' : '✗ ') + text;
      el.style.color = ok ? 'var(--gc-ok)' : 'var(--gc-danger)';
    }

    function paintList(v) {
      clear(lsBox);
      var p = v.policy || {};
      plKeep.value = p.keep ? String(p.keep) : '';
      if (!(v.items || []).length) {
        lsBox.appendChild(emptyBanner('备份库为空', '先在文件监控分区采集基线，再执行备份落库。'));
        return;
      }
      var tbl = h('table', { class: 'gc-table' });
      var tbody = h('tbody');
      (v.items || []).forEach(function (it) {
        var latest = it.latest || {};
        var sel = h('input', { type: 'checkbox' });
        sel.setAttribute('data-rel', it.rel);
        tbody.appendChild(h('tr', {}, [
          h('td', {}, [sel]),
          h('td', { text: it.rel }),
          h('td', { text: String((it.versions || []).length) + ' 版' }),
          h('td', { text: latest.v ? fmtTs(latest.v) : '—' }),
          h('td', { text: latest.size ? String(latest.size) : '—' }),
        ]));
      });
      tbl.appendChild(h('thead', {}, [h('tr', {}, [
        h('th', { text: '选' }), h('th', { text: '条目' }),
        h('th', { text: '版本数' }), h('th', { text: '最新版本' }), h('th', { text: '大小' }),
      ])]));
      tbl.appendChild(tbody);
      lsBox.appendChild(h('div', { class: 'gc-note', text: '共 ' + (v.total || 0) + ' 条目（损坏 ' + (v.corrupt_entries || 0) + '）——保留策略 ' + (p.keep || '—') + ' 版' }));
      lsBox.appendChild(tbl);
      var selNote = h('div', { class: 'gc-note', text: '恢复版本毫秒（留空 = 最新）：' });
      var verIn = wideInput('留空 = 最新');
      verIn.style.maxWidth = '220px';
      lsBox.appendChild(h('div', { class: 'gc-toolbar' }, [
        selNote, verIn,
        h('button', {
          class: 'gc-btn is-primary', text: '⟲ 恢复勾选条目',
          onclick: function () {
            var rels = [];
            lsBox.querySelectorAll('input[type=checkbox][data-rel]:checked').forEach(function (c) {
              rels.push(c.getAttribute('data-rel'));
            });
            if (!rels.length) { noteLine(plNote, false, '先勾选要恢复的条目'); return; }
            var args = { paths: rels };
            var ver = parseInt(verIn.value, 10);
            if (ver) args.version = ver;
            noteLine(plNote, true, '恢复中…');
            dcall('bk_restore', args).then(function (r) {
              var v2 = unwrap(r);
              noteLine(plNote, true, '恢复 ' + v2.restored_count + ' 条（跳过 ' + (v2.skipped || []).length + '）');
            }).catch(function (err) { noteLine(plNote, false, err.message); });
          },
        }),
      ]));
    }

    function loadList() {
      return dcall('bk_list').then(function (r) {
        paintList(unwrap(r));
      });
    }

    function doTake() {
      noteLine(tkNote, true, '备份中…');
      var args = {};
      var lines = String(tkPaths.value || '').split('\n').map(function (s) { return s.trim(); }).filter(Boolean);
      if (lines.length) args.paths = lines;
      dcall('bk_take', args).then(function (r) {
        var v = unwrap(r);
        noteLine(tkNote, true, '备份 ' + v.taken_count + ' 条（跳过 ' + (v.skipped || []).length + '，轮转 ' + (v.rotated || 0) + '）');
        loadList().catch(function () { /* ignore */ });
      }).catch(function (err) { noteLine(tkNote, false, err.message); });
    }

    function doPolicy() {
      noteLine(plNote, true, '保存中…');
      var k = parseInt(plKeep.value, 10);
      var args = k ? { keep: k } : {};
      dcall('bk_policy', args).then(function (r) {
        var v = unwrap(r);
        noteLine(plNote, true, (v.policy && v.policy.keep ? '保留 ' + v.policy.keep + ' 版 · ' : '') + (v.note || '已保存'));
      }).catch(function (err) { noteLine(plNote, false, err.message); });
    }

    // ---- 装配。 ----
    onWsReady(function () {
      loadList().catch(function () { /* 空库投影 */ });
    });
    onForeignToolFinished(function () {
      loadList().catch(function () { /* ignore */ });
    });
  }

  // ------------------------------------------------------------------
  // 分区：流量与日志（防守翼批次四 B——日志监听 / tap 转发 / 双行史）
  // ------------------------------------------------------------------

  function renderDefenseTraffic(root) {
    // ---- 卡 1：日志监听（tail 路径表 + 启停） ----
    var lgPaths = wideArea('tail 绝对路径（每行一条；启用必填）');
    var lgEnabled = h('input', { type: 'checkbox' });
    var lgNote = h('div', { class: 'gc-note' });
    var lgKv = h('div');
    var lgCard = card('日志监听', 'tail-only 多路径收割——首见从当前末尾起步（历史不回放），半行不消费到换行齐，轮转从新末尾续起');
    lgCard.appendChild(lgKv);
    lgCard.appendChild(formRow('tail 路径表', lgPaths));
    lgCard.appendChild(formRow('启用', lgEnabled, '启用时路径表留空 = 沿用现有欲态；停用清偏移'));
    lgCard.appendChild(h('div', { class: 'gc-toolbar' }, [
      h('button', { class: 'gc-btn is-primary', text: '💾 应用日志监听', onclick: doLogListen }),
      h('button', { class: 'gc-btn', text: '↻ 刷新状态', onclick: loadListen }),
    ]));
    lgCard.appendChild(lgNote);
    root.appendChild(lgCard);

    // ---- 卡 2：日志收割行（分页表） ----
    var leBox = h('div');
    var lePage = 0;
    var leCard = card('日志收割行', '完整行落史（规则命中带规则/层标记）——分页查看');
    leCard.appendChild(leBox);
    leCard.appendChild(h('div', { class: 'gc-toolbar' }, [
      h('button', { class: 'gc-btn', text: '← 上一页', onclick: function () { if (lePage > 0) { lePage -= 1; loadLogEvents(); } } }),
      h('button', { class: 'gc-btn', text: '下一页 →', onclick: function () { lePage += 1; loadLogEvents(); } }),
      h('button', { class: 'gc-btn', text: '↻ 刷新', onclick: function () { loadLogEvents(); } }),
    ]));
    root.appendChild(leCard);

    // ---- 卡 3：流量 tap（bind/port/upstream + 启停） ----
    var tpBind = wideInput('绑定地址（留空 = 127.0.0.1；对外可见显式给 0.0.0.0）');
    var tpPort = wideInput('监听端口（0 = 临时端口）');
    var tpUp = wideInput('转发目标 host:port');
    var tpEnabled = h('input', { type: 'checkbox' });
    var tpNote = h('div', { class: 'gc-note' });
    var tpKv = h('div');
    var tpCard = card('流量 tap', '本机 TCP 转发（listen → forward upstream，非内核抓包——镜像口不做）；estop 停听');
    tpCard.appendChild(tpKv);
    tpCard.appendChild(formRow('绑定地址', tpBind));
    tpCard.appendChild(formRow('监听端口', tpPort));
    tpCard.appendChild(formRow('转发目标', tpUp));
    tpCard.appendChild(formRow('启用', tpEnabled, '启用时端口/目标留空 = 沿用现有欲态'));
    tpCard.appendChild(h('div', { class: 'gc-toolbar' }, [
      h('button', { class: 'gc-btn is-primary', text: '💾 应用 tap', onclick: doTapListen }),
    ]));
    tpCard.appendChild(tpNote);
    root.appendChild(tpCard);

    // ---- 卡 4：流量摘要行（分页表） ----
    var teBox = h('div');
    var tePage = 0;
    var teCard = card('流量摘要行', '上行首部摘要旁路记录（请求行 + Host）——分页查看');
    teCard.appendChild(teBox);
    teCard.appendChild(h('div', { class: 'gc-toolbar' }, [
      h('button', { class: 'gc-btn', text: '← 上一页', onclick: function () { if (tePage > 0) { tePage -= 1; loadTapEvents(); } } }),
      h('button', { class: 'gc-btn', text: '下一页 →', onclick: function () { tePage += 1; loadTapEvents(); } }),
      h('button', { class: 'gc-btn', text: '↻ 刷新', onclick: function () { loadTapEvents(); } }),
    ]));
    root.appendChild(teCard);

    function noteLine(el, ok, text) {
      clear(el);
      el.textContent = (ok ? '✓ ' : '✗ ') + text;
      el.style.color = ok ? 'var(--gc-ok)' : 'var(--gc-danger)';
    }

    function paintListen(v) {
      var lt = v.logtail || {};
      var lp = lt.state || null;
      clear(lgKv);
      lgKv.appendChild(kvList([
        ['欲态', lp && lp.enabled ? '监听中（' + (lp.paths || []).length + ' 路径）' : '停用'],
        ['收割行累计', lt.rows != null ? lt.rows : '—'],
        ['更新时刻', lp && lp.updated_ms ? fmtTs(lp.updated_ms) : '—'],
      ]));
      if (lp && (lp.paths || []).length) lgPaths.value = (lp.paths || []).join('\n');
      lgEnabled.checked = !!(lp && lp.enabled);

      var t = v.tap || {};
      var ts2 = t.state || null;
      clear(tpKv);
      tpKv.appendChild(kvList([
        ['欲态', ts2 && ts2.enabled ? (t.bound ? '监听中 ' + t.bound : '待绑（下周期重试）') : '停用'],
        ['连接累计', t.connections != null ? t.connections : '—'],
        ['摘要累计', t.digests != null ? t.digests : '—'],
        ['更新时刻', ts2 && ts2.updated_ms ? fmtTs(ts2.updated_ms) : '—'],
      ]));
      if (ts2) {
        tpBind.value = ts2.bind || '';
        tpPort.value = ts2.listen_port != null ? String(ts2.listen_port) : '';
        tpUp.value = ts2.upstream || '';
      }
      tpEnabled.checked = !!(ts2 && ts2.enabled);
      if (v.estop) noteLine(tpNote, false, '急停冻结中——监听已摘除，release 后自动重绑');
    }

    function paintLogEvents(v) {
      clear(leBox);
      var tbl = h('table', { class: 'gc-table' });
      var tbody = h('tbody');
      (v.items || []).forEach(function (it) {
        var ruleCell = it.rule_id
          ? badge(it.rule_id + ' · ' + (it.layer || '?'), it.layer === 'strong' ? 'danger' : 'warn')
          : document.createTextNode('—');
        tbody.appendChild(h('tr', {}, [
          h('td', { text: fmtTs(it.ts_ms) }),
          h('td', { text: it.path || '—' }),
          h('td', { text: it.line || '' }),
          h('td', {}, [ruleCell]),
        ]));
      });
      tbl.appendChild(h('thead', {}, [h('tr', {}, [
        h('th', { text: '时刻' }), h('th', { text: '路径' }),
        h('th', { text: '行' }), h('th', { text: '规则' }),
      ])]));
      tbl.appendChild(tbody);
      leBox.appendChild(h('div', { class: 'gc-note', text: '共 ' + (v.total || 0) + ' 行（坏行 ' + (v.bad_lines || 0) + '）——本页 ' + (v.items || []).length + ' 行（页 ' + (lePage + 1) + '，每页 50）' }));
      leBox.appendChild(tbl);
      if (!(v.items || []).length) {
        leBox.appendChild(emptyBanner('暂无收割行', '启用日志监听并给 tail 路径后，新写入的完整行落这里。'));
      }
    }

    function paintTapEvents(v) {
      clear(teBox);
      var tbl = h('table', { class: 'gc-table' });
      var tbody = h('tbody');
      (v.items || []).forEach(function (it) {
        var ruleCell = it.rule_id
          ? badge(it.rule_id + ' · ' + (it.layer || '?'), it.layer === 'strong' ? 'danger' : 'warn')
          : document.createTextNode('—');
        tbody.appendChild(h('tr', {}, [
          h('td', { text: fmtTs(it.ts_ms) }),
          h('td', { text: it.peer || '—' }),
          h('td', { text: (it.method || '?') + ' ' + (it.target || '?') }),
          h('td', { text: it.host || '—' }),
          h('td', {}, [ruleCell]),
        ]));
      });
      tbl.appendChild(h('thead', {}, [h('tr', {}, [
        h('th', { text: '时刻' }), h('th', { text: '来源' }),
        h('th', { text: '请求' }), h('th', { text: 'Host' }), h('th', { text: '规则' }),
      ])]));
      tbl.appendChild(tbody);
      teBox.appendChild(h('div', { class: 'gc-note', text: '共 ' + (v.total || 0) + ' 行（坏行 ' + (v.bad_lines || 0) + '）——本页 ' + (v.items || []).length + ' 行（页 ' + (tePage + 1) + '，每页 50）——tap 非内核抓包' }));
      teBox.appendChild(tbl);
      if (!(v.items || []).length) {
        teBox.appendChild(emptyBanner('暂无摘要行', '启用 tap 并有连接经此转发后，上行请求头摘要落这里。'));
      }
    }

    function loadListen() {
      return dcall('listen_status').then(function (r) {
        paintListen(unwrap(r));
      });
    }

    function loadLogEvents() {
      return dcall('log_events', { limit: 50, offset: lePage * 50 }).then(function (r) {
        paintLogEvents(unwrap(r));
      });
    }

    function loadTapEvents() {
      return dcall('tap_events', { limit: 50, offset: tePage * 50 }).then(function (r) {
        paintTapEvents(unwrap(r));
      });
    }

    function doLogListen() {
      noteLine(lgNote, true, '应用中…');
      var args = { enabled: lgEnabled.checked };
      var lines = String(lgPaths.value || '').split('\n').map(function (s) { return s.trim(); }).filter(Boolean);
      if (lines.length) args.paths = lines;
      dcall('log_listen', args).then(function (r) {
        var v = unwrap(r);
        noteLine(lgNote, true, v.note || '已应用');
        loadListen().catch(function () { /* ignore */ });
      }).catch(function (err) { noteLine(lgNote, false, err.message); });
    }

    function doTapListen() {
      noteLine(tpNote, true, '应用中…');
      var args = { enabled: tpEnabled.checked };
      var bv = tpBind.value.trim();
      var pv = parseInt(tpPort.value, 10);
      var uv = tpUp.value.trim();
      if (bv) args.bind = bv;
      if (!isNaN(pv)) args.listen_port = pv;
      if (uv) args.upstream = uv;
      dcall('tap_listen', args).then(function (r) {
        var v = unwrap(r);
        noteLine(tpNote, true, v.note || '已应用');
        loadListen().catch(function () { /* ignore */ });
      }).catch(function (err) { noteLine(tpNote, false, err.message); });
    }

    // ---- 装配：桥就绪后拉数据。 ----
    onWsReady(function () {
      loadListen().catch(function () { /* 欲态缺席投影 */ });
      loadLogEvents().catch(function () { /* ignore */ });
      loadTapEvents().catch(function () { /* ignore */ });
    });
    onForeignToolFinished(function () {
      loadListen().catch(function () { /* ignore */ });
    });
  }

  // ------------------------------------------------------------------
  // 分区：防守研判视图（批次 C——外流告警 + 来源聚合 + 待处理清单 + 跨面升格注记）
  // ------------------------------------------------------------------

  function renderDefenseJudge(root) {
    // ---- 卡 1：得分物外流告警（形态可配 + 启停 + 补扫） ----
    var xfPattern = wideInput('形态正则（留空 = 沿用现有或缺省通用 flag 形）');
    var xfEnabled = h('input', { type: 'checkbox' });
    var xfNote = h('div', { class: 'gc-note' });
    var xfKv = h('div');
    var xfCard = card('得分物外流告警', '日志/流量两臂过形态正则（缺省通用 flag 形）——同内容窗口去重；补扫只看行史');
    xfCard.appendChild(xfKv);
    xfCard.appendChild(formRow('形态正则', xfPattern));
    xfCard.appendChild(formRow('启用', xfEnabled));
    xfCard.appendChild(h('div', { class: 'gc-toolbar' }, [
      h('button', { class: 'gc-btn is-primary', text: '💾 应用外流告警', onclick: doExfilWatch }),
      h('button', { class: 'gc-btn', text: '⟳ 全量补扫', onclick: doExfilScan }),
    ]));
    xfCard.appendChild(xfNote);
    root.appendChild(xfCard);

    // ---- 卡 2：来源聚合（by_source / by_status / by_layer） ----
    var djKv = h('div');
    var djSrcBox = h('div');
    var djCard = card('来源聚合', 'face=defense 议题按来源/状态/层级聚合——面板与汇报单点');
    djCard.appendChild(djKv);
    djCard.appendChild(djSrcBox);
    root.appendChild(djCard);

    // ---- 卡 3：待处理防守议题（确认/否决 → 跨面升格注记随反馈回传） ----
    var djListBox = h('div');
    var djListNote = h('div', { class: 'gc-note' });
    var djListCard = card('待处理防守议题', '确认（whitelist/miss_judged）自动关联同指纹攻击面议题并落升格台账；否决（false_positive）不升格');
    djListBox.appendChild(djListNote);
    djListCard.appendChild(djListBox);
    root.appendChild(djListCard);

    var checkedIds = {};

    function noteLine(el, ok, text) {
      clear(el);
      el.textContent = (ok ? '✓ ' : '✗ ') + text;
      el.style.color = ok ? 'var(--gc-ok)' : 'var(--gc-danger)';
    }

    function paintSummary(v) {
      var xf = v.exfil || {};
      var xs = xf.state || null;
      clear(xfKv);
      xfKv.appendChild(kvList([
        ['欲态', xs && xs.enabled ? '告警中（同内容窗口去重）' : '停用'],
        ['形态', xs && xs.pattern ? xs.pattern : '缺省通用 flag 形'],
        ['命中累计', xf.hits != null ? xf.hits : '—'],
        ['台账行', xf.ledger_rows != null ? xf.ledger_rows : '—'],
      ]));
      if (xs && xs.pattern) xfPattern.value = xs.pattern;
      xfEnabled.checked = !!(xs && xs.enabled);
      if (v.estop) noteLine(xfNote, false, '急停冻结中——外流臂静默跳过，release 后自动恢复');

      clear(djKv);
      var srcParts = [];
      Object.keys(v.by_source || {}).forEach(function (k) {
        var e = v.by_source[k] || {};
        srcParts.push(k + ' ' + (e.total || 0) + '（待 ' + (e.pending || 0) + '）');
      });
      var statusParts = [];
      Object.keys(v.by_status || {}).forEach(function (k) {
        statusParts.push(k + ' ' + v.by_status[k]);
      });
      var layerParts = [];
      Object.keys(v.by_layer || {}).forEach(function (k) {
        layerParts.push(k + ' ' + v.by_layer[k]);
      });
      djKv.appendChild(kvList([
        ['防守议题合计', v.total != null ? v.total : '—'],
        ['按来源', srcParts.length ? srcParts.join('；') : '—'],
        ['按状态', statusParts.length ? statusParts.join('；') : '—'],
        ['按层', layerParts.length ? layerParts.join('；') : '—'],
        ['升格台账', v.promote_ledger_rows != null ? v.promote_ledger_rows + ' 行' : '—'],
      ]));

      clear(djListBox);
      checkedIds = {};
      var tbl = h('table', { class: 'gc-table' });
      var tbody = h('tbody');
      (v.pending || []).forEach(function (it) {
        var cb = h('input', { type: 'checkbox' });
        cb.checked = !!checkedIds[it.issue_id];
        cb.onchange = function () { checkedIds[it.issue_id] = cb.checked; };
        tbody.appendChild(h('tr', {}, [
          h('td', {}, [cb]),
          h('td', { text: it.issue_id || '—' }),
          h('td', { text: it.source || '—' }),
          h('td', { text: (it.layer || '?') + ' · ' + (it.rule_id || '—') }),
          h('td', { text: it.path || '—' }),
          h('td', { text: '×' + (it.hit_count != null ? it.hit_count : '?') }),
          h('td', { text: fmtTs(it.updated_ms) }),
        ]));
      });
      tbl.appendChild(h('thead', {}, [h('tr', {}, [
        h('th', { text: '✓' }), h('th', { text: '议题' }), h('th', { text: '来源' }),
        h('th', { text: '层 · 规则' }), h('th', { text: '路径' }),
        h('th', { text: '命中' }), h('th', { text: '更新' }),
      ])]));
      tbl.appendChild(tbody);
      djListBox.appendChild(tbl);
      if (!(v.pending || []).length) {
        djListBox.appendChild(emptyBanner('暂无待处理防守议题', '监控/日志/流量/外流臂命中后议题落这里待研判。'));
      }
      djListBox.appendChild(h('div', { class: 'gc-toolbar' }, [
        h('button', { class: 'gc-btn', text: '✓ 确认（防守权判）', onclick: function () { doFeedback('whitelist'); } }),
        h('button', { class: 'gc-btn', text: '⚑ 确认（机械复判）', onclick: function () { doFeedback('miss_judged'); } }),
        h('button', { class: 'gc-btn', text: '✗ 否决（误报）', onclick: function () { doFeedback('false_positive'); } }),
      ]));
    }

    function doFeedback(kind) {
      var ids = Object.keys(checkedIds).filter(function (k) { return checkedIds[k]; });
      if (!ids.length) {
        noteLine(djListNote, false, '先勾选至少一条议题');
        return;
      }
      noteLine(djListNote, true, '反馈提交中（' + ids.length + ' 条）…');
      // issue_feedback 在动作工具面（攻击/研判主工具）——call 非防御面 dcall。
      call('issue_feedback', { issue_ids: ids, feedback: kind })
        .then(function (r) {
          var items = unwrap(r);
          var promoted = (Array.isArray(items) ? items : []).filter(function (x) { return x && x.promoted; }).length;
          noteLine(djListNote, true, '反馈已落（' + ids.length + ' 条）——升格 ' + promoted + ' 条（同指纹攻击面议题已关联）');
          loadSummary().catch(function () { /* ignore */ });
        })
        .catch(function (err) { noteLine(djListNote, false, err.message); });
    }

    function doExfilWatch() {
      noteLine(xfNote, true, '应用中…');
      var args = { enabled: xfEnabled.checked };
      var pv = xfPattern.value.trim();
      if (pv) args.pattern = pv;
      dcall('exfil_watch', args).then(function (r) {
        var v = unwrap(r);
        noteLine(xfNote, true, v.note || '已应用');
        loadSummary().catch(function () { /* ignore */ });
      }).catch(function (err) { noteLine(xfNote, false, err.message); });
    }

    function doExfilScan() {
      noteLine(xfNote, true, '补扫中…');
      dcall('exfil_scan', {}).then(function (r) {
        var v = unwrap(r);
        noteLine(xfNote, true, '补扫完成：扫 ' + (v.scanned || 0) + ' 行，新命中 ' + (v.hits || 0) + '，窗口内去重 ' + (v.deduped || 0));
        loadSummary().catch(function () { /* ignore */ });
      }).catch(function (err) { noteLine(xfNote, false, err.message); });
    }

    function loadSummary() {
      return dcall('dj_summary', {}).then(function (r) {
        paintSummary(unwrap(r));
      });
    }

    // ---- 装配：桥就绪后拉数据。 ----
    onWsReady(function () {
      loadSummary().catch(function () { /* 欲态缺席投影 */ });
    });
    onForeignToolFinished(function () {
      loadSummary().catch(function () { /* ignore */ });
    });
  }

  // ------------------------------------------------------------------
  // 分区：处置（防守翼批次四 D——挂起/恢复/复现重推 + 挂起清单）
  // ------------------------------------------------------------------

  function renderDefenseHandle(root) {
    // ---- 卡 1：议题挂起 / 恢复（维护模式） ----
    var spPaths = wideArea('条目相对路径（每行一条；监控根相对）');
    var spTtl = wideInput('到期自动恢复秒（留空或 0 = 仅手动恢复）');
    var spNote = h('div', { class: 'gc-note' });
    var spCard = card('议题挂起 / 恢复', '维护模式：目标改名隔离（.gch_suspended 后缀）——ttl_secs>0 到期由调度自动改回，原路径被占诚实拒不覆盖');
    spCard.appendChild(formRow('条目清单', spPaths));
    spCard.appendChild(formRow('到期恢复', spTtl));
    spCard.appendChild(h('div', { class: 'gc-toolbar' }, [
      h('button', { class: 'gc-btn is-primary', text: '⏸ 挂起勾选条目', onclick: doSuspend }),
      h('button', { class: 'gc-btn', text: '▶ 手动恢复条目', onclick: doResume }),
    ]));
    spCard.appendChild(spNote);
    root.appendChild(spCard);

    // ---- 卡 2：挂起清单 ----
    var lsBox = h('div');
    var lsCard = card('挂起清单', '持久化跨重启；到期行调度 sweep 自动恢复（estop 冻结）');
    lsCard.appendChild(lsBox);
    root.appendChild(lsCard);

    // ---- 卡 3：复现重推（按备份版本写回） ----
    var rpPaths = wideArea('条目相对路径（每行一条）');
    var rpNote = h('div', { class: 'gc-note' });
    var rpCard = card('复现重推', '按备份版本写回工作区（委托备份恢复单一路径——缺省最新版本）');
    rpCard.appendChild(formRow('条目清单', rpPaths));
    rpCard.appendChild(h('div', { class: 'gc-toolbar' }, [
      h('button', { class: 'gc-btn is-primary', text: '⟲ 复现重推', onclick: doRepush }),
    ]));
    rpCard.appendChild(rpNote);
    root.appendChild(rpCard);

    function noteLine(el, ok, text) {
      clear(el);
      el.textContent = (ok ? '✓ ' : '✗ ') + text;
      el.style.color = ok ? 'var(--gc-ok)' : 'var(--gc-danger)';
    }

    function pathsOf(area) {
      return String(area.value || '').split('\n').map(function (s) { return s.trim(); }).filter(Boolean);
    }

    function paintList(v) {
      clear(lsBox);
      if (!(v.rows || []).length) {
        lsBox.appendChild(emptyBanner('挂起清单为空', '处置挂起后条目落这里；到期行由调度自动改回。'));
        return;
      }
      var tbl = h('table', { class: 'gc-table' });
      var tbody = h('tbody');
      (v.rows || []).forEach(function (r) {
        var due = r.resume_at_ms > 0;
        tbody.appendChild(h('tr', {}, [
          h('td', { text: r.rel }),
          h('td', { text: fmtTs(r.suspended_ms) }),
          h('td', { text: due ? fmtTs(r.resume_at_ms) : '仅手动' }),
        ]));
      });
      tbl.appendChild(h('thead', {}, [h('tr', {}, [
        h('th', { text: '条目' }), h('th', { text: '挂起时刻' }), h('th', { text: '到期恢复' }),
      ])]));
      tbl.appendChild(tbody);
      lsBox.appendChild(h('div', { class: 'gc-note', text: '共 ' + (v.ledger_rows || 0) + ' 行（到期待恢复 ' + (v.due || 0) + '）' + (v.estop ? '——急停冻结中，sweep 暂停' : '') }));
      lsBox.appendChild(tbl);
    }

    function loadList() {
      return dcall('disp_list', {}).then(function (r) {
        paintList(unwrap(r));
      });
    }

    function doSuspend() {
      var rels = pathsOf(spPaths);
      if (!rels.length) { noteLine(spNote, false, '先填至少一条条目路径'); return; }
      var args = { paths: rels };
      var ttl = parseInt(spTtl.value, 10);
      if (ttl > 0) args.ttl_secs = ttl;
      noteLine(spNote, true, '挂起中…');
      dcall('disp_suspend', args).then(function (r) {
        var v = unwrap(r);
        noteLine(spNote, true, '挂起 ' + (v.suspended || []).length + ' 条（跳过 ' + (v.skipped || []).length + '）——' + (v.note || ''));
        loadList().catch(function () { /* ignore */ });
      }).catch(function (err) { noteLine(spNote, false, err.message); });
    }

    function doResume() {
      var rels = pathsOf(spPaths);
      if (!rels.length) { noteLine(spNote, false, '先填至少一条条目路径'); return; }
      noteLine(spNote, true, '恢复中…');
      dcall('disp_resume', { paths: rels }).then(function (r) {
        var v = unwrap(r);
        noteLine(spNote, true, '恢复 ' + (v.resumed || []).length + ' 条（跳过 ' + (v.skipped || []).length + '）');
        loadList().catch(function () { /* ignore */ });
      }).catch(function (err) { noteLine(spNote, false, err.message); });
    }

    function doRepush() {
      var rels = pathsOf(rpPaths);
      if (!rels.length) { noteLine(rpNote, false, '先填至少一条条目路径'); return; }
      noteLine(rpNote, true, '重推中…');
      dcall('disp_repush', { paths: rels }).then(function (r) {
        var v = unwrap(r);
        noteLine(rpNote, true, '重推 ' + (v.restored_count || 0) + ' 条（跳过 ' + (v.skipped || []).length + '）——按备份版本写回');
      }).catch(function (err) { noteLine(rpNote, false, err.message); });
    }

    // ---- 装配。 ----
    onWsReady(function () {
      loadList().catch(function () { /* 空库投影 */ });
    });
    onForeignToolFinished(function () {
      loadList().catch(function () { /* ignore */ });
    });
  }

  // ------------------------------------------------------------------
  // 分区：加固（防守翼批次四 D——只读审计 / 权限臂 / 防火墙建议 / 体检）
  // ------------------------------------------------------------------

  function renderDefenseHarden(root) {
    // ---- 卡 1：源码级危险面只读审计 ----
    var auNote = h('div', { class: 'gc-note' });
    var auBox = h('div');
    var auCard = card('危险面只读审计', '走树 + 防守规则 + 敏感配置/密钥文件名在场盘点——报告不落任何改动');
    auCard.appendChild(h('div', { class: 'gc-toolbar' }, [
      h('button', { class: 'gc-btn is-primary', text: '🔍 跑只读审计', onclick: doAudit }),
    ]));
    auCard.appendChild(auNote);
    auCard.appendChild(auBox);
    root.appendChild(auCard);

    // ---- 卡 2：webroot 权限执行臂 ----
    var pmPaths = wideArea('条目相对路径（每行一条；监控根相对）');
    var pmDry = h('input', { type: 'checkbox' });
    pmDry.checked = true;
    var pmNote = h('div', { class: 'gc-note' });
    var pmCard = card('权限执行臂', 'Unix chmod 0o600——默认 dry-run 只出计划，显式去掉 dry-run 才动盘；Windows 形态诚实降级只读报告');
    pmCard.appendChild(formRow('目标清单', pmPaths));
    pmCard.appendChild(formRow('dry-run', pmDry));
    pmCard.appendChild(h('div', { class: 'gc-toolbar' }, [
      h('button', { class: 'gc-btn is-primary', text: '🔑 执行权限收紧', onclick: doPerms }),
    ]));
    pmCard.appendChild(pmNote);
    root.appendChild(pmCard);

    // ---- 卡 3：防火墙端口策略建议 ----
    var fwPorts = wideArea('拟封锁目标端口（每行一个）');
    var fwAllow = wideArea('操作员可达端口白名单（每行一个；留空拒绝生成——防自锁）');
    var fwNote = h('div', { class: 'gc-note' });
    var fwBox = h('div');
    var fwCard = card('防火墙策略建议', 'advisory-only：生成 iptables/firewalld/netsh 命令文本供操作员人工落地——插件面不执行系统调用；gateway 自身监听端口不可探测，白名单请覆盖操作员可达端口');
    fwCard.appendChild(formRow('拟封锁端口', fwPorts));
    fwCard.appendChild(formRow('白名单端口', fwAllow));
    fwCard.appendChild(h('div', { class: 'gc-toolbar' }, [
      h('button', { class: 'gc-btn is-primary', text: '🛡 生成收紧建议', onclick: doFirewall }),
    ]));
    fwCard.appendChild(fwNote);
    fwCard.appendChild(fwBox);
    root.appendChild(fwCard);

    // ---- 卡 4：防守姿态只读体检 ----
    var ckNote = h('div', { class: 'gc-note' });
    var ckBox = h('div');
    var ckCard = card('防守姿态体检', '基线/备份/巡逻/规则/外流/tap/挂起清单/急停八项核对——不落任何改动');
    ckCard.appendChild(h('div', { class: 'gc-toolbar' }, [
      h('button', { class: 'gc-btn is-primary', text: '🩺 跑体检', onclick: doCheck }),
    ]));
    ckCard.appendChild(ckNote);
    ckCard.appendChild(ckBox);
    root.appendChild(ckCard);

    function noteLine(el, ok, text) {
      clear(el);
      el.textContent = (ok ? '✓ ' : '✗ ') + text;
      el.style.color = ok ? 'var(--gc-ok)' : 'var(--gc-danger)';
    }

    function linesOf(area) {
      return String(area.value || '').split('\n').map(function (s) { return s.trim(); }).filter(Boolean);
    }

    function portsOf(area, label) {
      var lines = linesOf(area);
      var out = [];
      for (var i = 0; i < lines.length; i++) {
        var n = parseInt(lines[i], 10);
        if (!(n >= 0 && n <= 65535)) {
          noteLine(fwNote, false, label + ' 含非法端口（须 0..=65535）: ' + lines[i]);
          return null;
        }
        out.push(n);
      }
      return out;
    }

    function paintAudit(v) {
      clear(auBox);
      var tbl = h('table', { class: 'gc-table' });
      var tbody = h('tbody');
      (v.findings || []).forEach(function (f) {
        tbody.appendChild(h('tr', {}, [
          h('td', { text: f.rel }),
          h('td', { text: (f.layer || '?') + ' · ' + (f.rule_id || '—') }),
        ]));
      });
      tbl.appendChild(h('thead', {}, [h('tr', {}, [h('th', { text: '条目' }), h('th', { text: '层 · 规则' })])]));
      tbl.appendChild(tbody);
      auBox.appendChild(h('div', { class: 'gc-note', text: '文件 ' + (v.files || 0) + ' · 读内容 ' + (v.scanned || 0) + ' · 规则命中 ' + (v.findings || []).length + (v.findings_capped ? '（越帽截断）' : '') }));
      if ((v.findings || []).length) auBox.appendChild(tbl);
      var sens = v.sensitive || [];
      if (sens.length) {
        auBox.appendChild(h('div', { class: 'gc-note', text: '敏感配置/密钥在场 ' + sens.length + ' 项' + (v.sensitive_capped ? '（越帽截断）' : '') }));
        var sTbl = h('table', { class: 'gc-table' });
        var sBody = h('tbody');
        sens.forEach(function (s) {
          sBody.appendChild(h('tr', {}, [
            h('td', { text: s.rel }),
            h('td', { text: s.kind || '—' }),
            h('td', { text: s.size != null ? String(s.size) : '—' }),
          ]));
        });
        sTbl.appendChild(h('thead', {}, [h('tr', {}, [h('th', { text: '条目' }), h('th', { text: '类别' }), h('th', { text: '大小' })])]));
        sTbl.appendChild(sBody);
        auBox.appendChild(sTbl);
      }
      if (!(v.findings || []).length && !(sens || []).length) {
        auBox.appendChild(emptyBanner('审计干净', '规则零命中且敏感配置文件名零在场。'));
      }
    }

    function paintCheck(v) {
      clear(ckBox);
      var tbl = h('table', { class: 'gc-table' });
      var tbody = h('tbody');
      (v.items || []).forEach(function (it) {
        tbody.appendChild(h('tr', {}, [
          h('td', { text: it.ok ? '✓' : '✗', style: it.ok ? 'color:var(--gc-ok)' : 'color:var(--gc-danger)' }),
          h('td', { text: it.item || '—' }),
          h('td', { text: it.detail || '—' }),
        ]));
      });
      tbl.appendChild(h('thead', {}, [h('tr', {}, [h('th', { text: '态' }), h('th', { text: '项' }), h('th', { text: '详情' })])]));
      tbl.appendChild(tbody);
      ckBox.appendChild(h('div', { class: 'gc-note', text: '通过 ' + (v.passed || 0) + '/' + (v.total || 0) }));
      ckBox.appendChild(tbl);
    }

    function doAudit() {
      noteLine(auNote, true, '审计中…');
      dcall('hd_audit', {}).then(function (r) {
        paintAudit(unwrap(r));
        noteLine(auNote, true, '审计完成（只读——未落任何改动）');
      }).catch(function (err) { noteLine(auNote, false, err.message); });
    }

    function doPerms() {
      var rels = linesOf(pmPaths);
      if (!rels.length) { noteLine(pmNote, false, '先填至少一条目标路径'); return; }
      noteLine(pmNote, true, pmDry.checked ? 'dry-run 计划中…' : '执行收紧中…');
      dcall('hd_perms', { paths: rels, dry_run: pmDry.checked }).then(function (r) {
        var v = unwrap(r);
        noteLine(pmNote, true, (v.dry_run ? 'dry-run 计划 ' : '已收紧 ') + (v.planned || []).length + ' 条 / 应用 ' + (v.applied || []).length + ' 条（跳过 ' + (v.skipped || []).length + '）');
      }).catch(function (err) { noteLine(pmNote, false, err.message); });
    }

    function doFirewall() {
      var ports = portsOf(fwPorts, '拟封锁端口');
      if (ports === null) return;
      var allow = portsOf(fwAllow, '白名单端口');
      if (allow === null) return;
      noteLine(fwNote, true, '生成建议中…');
      var args = { ports: ports };
      if (allow.length) args.allow_ports = allow;
      dcall('hd_firewall', args).then(function (r) {
        var v = unwrap(r);
        clear(fwBox);
        var s = v.suggestions || {};
        var lines = [];
        if (s.linux_iptables) lines.push('iptables: ' + s.linux_iptables);
        if (s.linux_firewalld) lines.push('firewalld: ' + s.linux_firewalld);
        if (s.windows_netsh) lines.push('netsh: ' + s.windows_netsh);
        if (lines.length) {
          lines.forEach(function (t) {
            fwBox.appendChild(h('div', { class: 'gc-note', text: t }));
          });
        }
        noteLine(fwNote, true, (v.note || '建议已生成') + (v.block_ports && v.block_ports.length ? '——封锁 ' + v.block_ports.join(',') : ''));
      }).catch(function (err) { noteLine(fwNote, false, err.message); });
    }

    function doCheck() {
      noteLine(ckNote, true, '体检中…');
      dcall('hd_check', {}).then(function (r) {
        paintCheck(unwrap(r));
        noteLine(ckNote, true, '体检完成（只读——未落任何改动）');
      }).catch(function (err) { noteLine(ckNote, false, err.message); });
    }
  }

  // ------------------------------------------------------------------
  // 分区：现场件（防守翼批次四 E——哨兵下发 / 台账自愈 / 卸载）
  // ------------------------------------------------------------------

  function renderDefenseAsset(root) {
    // ---- 卡 1：哨兵下发（渲染 + 本机直写 + 读回字节比对探活） ----
    var asLang = wideInput('php / asp / aspx / jsp / python / node');
    var asPath = wideInput('落点路径（可选；绝对路径或监控根相对——留空按侦察快照自动探测 webroot）');
    var asName = wideInput('基名（可选；缺省 gouchen_sentinel）');
    var asNote = h('div', { class: 'gc-note' });
    var asCard = card('哨兵下发', 'gd.tmpl 渲染（规则表 + 事件档位嵌入）→ 本机直写 + 读回字节比对探活；在册同落点 = 按台账升级覆盖，外来文件不覆盖');
    asCard.appendChild(formRow('语言', asLang));
    asCard.appendChild(formRow('落点', asPath));
    asCard.appendChild(formRow('基名', asName));
    asCard.appendChild(h('div', { class: 'gc-toolbar' }, [
      h('button', { class: 'gc-btn is-primary', text: '🛰 下发哨兵', onclick: doPush }),
    ]));
    asCard.appendChild(asNote);
    root.appendChild(asCard);

    // ---- 卡 2：哨兵台账（在册即自愈对象——文件缺失 sweep 自动重下发） ----
    var ltNote = h('div', { class: 'gc-note' });
    var ltBox = h('div');
    var ltCard = card('哨兵台账', '在册行 = 自愈对象——被重置/被清的哨兵由调度 sweep 按台账重下发（挂起位隔离不动；手动下线走行尾卸载）');
    ltCard.appendChild(h('div', { class: 'gc-toolbar' }, [
      h('button', { class: 'gc-btn', text: '↻ 刷新', onclick: function () { paintList().catch(function () { /* ignore */ }); } }),
    ]));
    ltCard.appendChild(ltNote);
    ltCard.appendChild(ltBox);
    root.appendChild(ltCard);

    function noteLine(el, ok, text) {
      clear(el);
      el.textContent = (ok ? '✓ ' : '✗ ') + text;
      el.style.color = ok ? 'var(--gc-ok)' : 'var(--gc-danger)';
    }

    function linesOf(area) {
      return String(area.value || '').split('\n').map(function (s) { return s.trim(); }).filter(Boolean);
    }

    function paintList() {
      return dcall('asset_list', {}).then(function (r) {
        var v = unwrap(r);
        clear(ltBox);
        var rows = v.rows || [];
        var healthy = rows.filter(function (x) { return x.healthy; }).length;
        ltNote.textContent = '在册 ' + (v.total || 0) + ' · 健康 ' + healthy + (v.estop ? ' · ' + badge('急停冻结', 'warn') : '') + '——缺失行由调度 sweep 自动重下发';
        if (!rows.length) {
          ltBox.appendChild(emptyBanner('台账空', '先下发哨兵——语言六件 php/asp/aspx/jsp/python/node（go 缝预留）；落点留空按侦察快照自动探测 webroot。'));
          return;
        }
        var tbl = h('table', { class: 'gc-table' });
        var tbody = h('tbody');
        rows.forEach(function (row) {
          tbody.appendChild(h('tr', {}, [
            h('td', { text: row.path }),
            h('td', { text: row.lang }),
            h('td', { text: row.mode === 'block' ? '⛔ block' : '记录', style: row.mode === 'block' ? 'color:var(--gc-danger)' : '' }),
            h('td', { text: (row.rules_count || 0) + ' 条 · v' + (row.rules_version || 1) }),
            h('td', { text: row.healthy ? '✓ 在场' : '✗ 缺失（sweep 重下发中）', style: row.healthy ? 'color:var(--gc-ok)' : 'color:var(--gc-danger)' }),
            h('td', { text: String(row.events_lines != null ? row.events_lines : '—') }),
            h('td', {}, [h('button', { class: 'gc-btn', text: '卸载', onclick: function () { doRemove(row.path); } })]),
          ]));
        });
        tbl.appendChild(h('thead', {}, [h('tr', {}, [
          h('th', { text: '落点' }), h('th', { text: '语言' }), h('th', { text: '策略' }),
          h('th', { text: '规则表' }), h('th', { text: '健康' }), h('th', { text: '事件行' }), h('th', { text: '操作' }),
        ])]));
        tbl.appendChild(tbody);
        ltBox.appendChild(tbl);
      });
    }

    function doPush() {
      var lang = String(asLang.value || '').trim();
      if (!lang) { noteLine(asNote, false, '先填语言（php / asp / aspx / jsp / python / node）'); return; }
      var args = { lang: lang };
      var path = String(asPath.value || '').trim();
      if (path) args.path = path;
      var name = String(asName.value || '').trim();
      if (name) args.name = name;
      noteLine(asNote, true, '下发中…');
      dcall('asset_push', args).then(function (r) {
        var v = unwrap(r);
        noteLine(asNote, true, (v.action === 'upgrade' ? '升级覆盖' : '下发完成') + '：' + v.path + '（' + v.bytes + 'B，读回探活一致；事件档 ' + v.events_path + '）');
        paintList().catch(function () { /* ignore */ });
      }).catch(function (err) { noteLine(asNote, false, err.message); });
    }

    function doRemove(path) {
      noteLine(ltNote, true, '卸载中…');
      dcall('asset_remove', { paths: [path] }).then(function (r) {
        var v = unwrap(r);
        var first = (v.removed || [])[0] || {};
        noteLine(ltNote, true, '已卸载（摘行即免自愈）——事件档保留取证，人工清理：' + (first.events_retained || path));
        paintList().catch(function () { /* ignore */ });
      }).catch(function (err) { noteLine(ltNote, false, err.message); });
    }

    onWsReady(function () { paintList().catch(function () { /* ignore */ }); });
    onForeignToolFinished(function () { paintList().catch(function () { /* ignore */ }); });
  }

  // ------------------------------------------------------------------
  // 分区：hook（防守翼批次四 E——拦截规则表下发 / 拦截事件视图）
  // ------------------------------------------------------------------

  function renderDefenseHook(root) {
    // ---- 卡 1：拦截规则表下发（path/param needle + record/block 两档） ----
    var hkPaths = wideArea('哨兵路径（每行一条；绝对或监控根相对——仅在册哨兵可更新）');
    var hkMode = h('select', {}, [
      h('option', { value: '', text: '维持现档' }),
      h('option', { value: 'record', text: 'record——只记录' }),
      h('option', { value: 'block', text: 'block——命中 403' }),
    ]);
    var hkRules = wideArea('拦截规则（每行一条 kind:needle——kind ∈ path|param；留空 = 维持现表）');
    var hkClear = h('input', { type: 'checkbox' });
    var hkNote = h('div', { class: 'gc-note' });
    var hkCard = card('拦截规则表', '下发即按台账重渲染哨兵写回（D7）；策略两档 record / block；勾选清空 = 显式清空规则表（哨兵只记录不拦）');
    hkCard.appendChild(formRow('哨兵路径', hkPaths));
    hkCard.appendChild(formRow('策略档', hkMode));
    hkCard.appendChild(formRow('规则表', hkRules));
    hkCard.appendChild(formRow('清空规则表', hkClear));
    hkCard.appendChild(h('div', { class: 'gc-toolbar' }, [
      h('button', { class: 'gc-btn is-primary', text: '⛓ 下发规则表', onclick: doHookSet }),
    ]));
    hkCard.appendChild(hkNote);
    root.appendChild(hkCard);

    // ---- 卡 2：拦截事件视图（哨兵运行时落盘 JSONL 回看） ----
    var evPaths = wideArea('哨兵路径（每行一条；留空 = 全部台账行）');
    var evLimit = wideInput('回看条数（默认 50，帽 500）');
    var evNote = h('div', { class: 'gc-note' });
    var evBox = h('div');
    var evCard = card('拦截事件视图', '哨兵同目录 <文件名>.events.jsonl 直读（新在前回看最近窗）；进语料走 log_listen 挂事件档路径');
    evCard.appendChild(formRow('哨兵路径', evPaths));
    evCard.appendChild(formRow('回看条数', evLimit));
    evCard.appendChild(h('div', { class: 'gc-toolbar' }, [
      h('button', { class: 'gc-btn is-primary', text: '⚡ 拉取拦截事件', onclick: doEvents }),
    ]));
    evCard.appendChild(evNote);
    evCard.appendChild(evBox);
    root.appendChild(evCard);

    function noteLine(el, ok, text) {
      clear(el);
      el.textContent = (ok ? '✓ ' : '✗ ') + text;
      el.style.color = ok ? 'var(--gc-ok)' : 'var(--gc-danger)';
    }

    function linesOf(area) {
      return String(area.value || '').split('\n').map(function (s) { return s.trim(); }).filter(Boolean);
    }

    function doHookSet() {
      var paths = linesOf(hkPaths);
      if (!paths.length) { noteLine(hkNote, false, '先填至少一条哨兵路径'); return; }
      var args = { paths: paths };
      if (hkMode.value) args.mode = hkMode.value;
      if (hkClear.checked) {
        args.rules = [];
      } else {
        var rules = linesOf(hkRules);
        if (rules.length) args.rules = rules;
      }
      if (!args.mode && args.rules === undefined) {
        noteLine(hkNote, false, '无可更新内容——选策略档、填规则，或勾选清空规则表');
        return;
      }
      noteLine(hkNote, true, '下发中…');
      dcall('hook_set', args).then(function (r) {
        var v = unwrap(r);
        var hooked = v.hooked || [];
        var skipped = v.skipped || [];
        var skipTxt = skipped.length
          ? '；跳过：' + skipped.map(function (s) { return s.path + '（' + s.reason + '）'; }).join('；')
          : '';
        noteLine(hkNote, true, '已更新 ' + hooked.length + '（版本随发 +1）' + skipTxt);
      }).catch(function (err) { noteLine(hkNote, false, err.message); });
    }

    function doEvents() {
      var args = {};
      var paths = linesOf(evPaths);
      if (paths.length) args.paths = paths;
      var lim = parseInt(evLimit.value, 10);
      if (lim > 0) args.limit = lim;
      noteLine(evNote, true, '拉取中…');
      dcall('hook_events', args).then(function (r) {
        var v = unwrap(r);
        clear(evBox);
        var broken = (v.sources || []).reduce(function (a, s) { return a + (s.broken || 0); }, 0);
        evNote.textContent = '事件总量 ' + (v.total || 0) + ' · 回看 ' + (v.returned || 0) + (broken ? ' · 坏行 ' + broken : '');
        var items = v.items || [];
        if (!items.length) {
          evBox.appendChild(emptyBanner('零拦截事件', '哨兵运行时尚未落事件——访问触发后回看；事件档路径见现场件台账。'));
          return;
        }
        var tbl = h('table', { class: 'gc-table' });
        var tbody = h('tbody');
        items.forEach(function (it) {
          tbody.appendChild(h('tr', {}, [
            h('td', { text: it.ts_ms ? fmtTs(it.ts_ms) : '—' }),
            h('td', { text: it.asset_id || '—' }),
            h('td', { text: it.ip || '—' }),
            h('td', { text: it.method || '—' }),
            h('td', { text: it.path || '—' }),
            h('td', { text: it.rule_hit || '—' }),
            h('td', { text: it.action === 'block' ? '⛔ 403' : '记录', style: it.action === 'block' ? 'color:var(--gc-danger)' : '' }),
          ]));
        });
        tbl.appendChild(h('thead', {}, [h('tr', {}, [
          h('th', { text: '时间' }), h('th', { text: '资产' }), h('th', { text: '来源' }),
          h('th', { text: '方法' }), h('th', { text: '路径' }), h('th', { text: '命中' }), h('th', { text: '动作' }),
        ])]));
        tbl.appendChild(tbody);
        evBox.appendChild(tbl);
      }).catch(function (err) { noteLine(evNote, false, err.message); });
    }
  }

  // ------------------------------------------------------------------
  // 分区：设置
  // ------------------------------------------------------------------

  function renderSettings(root) {
    var st = snapshot();
    var loadCard = card('装载与名册', '纯插件轨（目录扫描自动发现）');
    loadCard.appendChild(kvList([
      ['注册名', PLUGIN],
      ['装载形态', '纯轨——库文件落 exe 旁 plugins/ 目录即候选，宿主零专属代码'],
      ['开关纪律', 'config.plugin.native.json 键 ' + PLUGIN + '；签名锚定缺省（发行形态签过名落盘即启用，开发形态需显式置 true）'],
      ['ABI 版本', st ? 'v' + st.abi_version : '—'],
      ['装载阶段', st ? (st.phase || '—') : '—'],
      ['自读配置', st ? ((st.config_dir || '—') + '（' + (st.own_config_bytes || 0) + ' B；0 = 缺席走默认档）') : '—'],
      ['数据目录', st ? (st.data_dir || '未接线') : '—'],
    ]));
    root.appendChild(loadCard);

    // 赛制档案查看（status.engine.round 投影——档案本体在自有配置目录，
    // 此处只读展示；编辑走文件管理 + 批次二档案管理面）。
    var roundKv = h('div');
    var roundCard = card('赛制档案', 'round_projection 投影（赛季边界编辑走下方数据集管理卡）');
    roundCard.appendChild(roundKv);
    root.appendChild(roundCard);
    function paintRound() {
      clear(roundKv);
      var e = engineOf(snapshot());
      var r = e && e.round;
      if (!r) {
        roundKv.appendChild(kvList([['当前档案', '—']]));
        return;
      }
      if (!r.round) {
        roundKv.appendChild(kvList([
          ['当前档案', r.profile_id],
          ['轮次', '未声明 round——单轮模式'],
        ]));
        return;
      }
      roundKv.appendChild(kvList([
        ['当前档案', r.profile_id],
        ['当前轮次', r.round.current === null || r.round.current === undefined ? '未开赛' : String(r.round.current)],
        ['下一边界', r.round.next_boundary_ms === null || r.round.next_boundary_ms === undefined ? '未开赛' : fmtTs(r.round.next_boundary_ms)],
        ['轮时长', r.round.duration_secs + 's'],
      ]));
    }
    paintRound();
    onWsReady(function () { refreshStatus().then(paintRound).catch(function () { /* ignore */ }); });

    // 研判模型通道（批次 C 已接线——观测面投影）。
    var modelKv = h('div');
    var modelCard = card('研判模型通道', '宿主 vtable llm_complete 槽');
    modelCard.appendChild(modelKv);
    root.appendChild(modelCard);
    function paintModel() {
      clear(modelKv);
      var e = engineOf(snapshot());
      var u = e && e.usage_today;
      modelKv.appendChild(kvList([
        ['接线形态', '插件不自持密钥——通道配置在宿主侧模型管理'],
        ['调用发起', e ? e.llm_calls + ' 次（进程生命周期累计）' : '—'],
        ['今日消耗', u ? (u.input_tokens + u.output_tokens) + ' token · ' + u.llm_calls + ' 次计费' : '—'],
      ]));
    }
    paintModel();
    onWsReady(function () { refreshStatus().then(paintModel).catch(function () { /* ignore */ }); });

    // 规则管理入口说明（规则本体在自有配置目录 rules/ 四源——机械反馈
    // 增量落 rules/attack/web.feedback.json）。
    var rulesCard = card('检测规则', '四源合并：common → attack/web → 档案 → 反馈增量');
    rulesCard.appendChild(kvList([
      ['规则目录', (st && st.config_dir ? st.config_dir : '<自有配置目录>') + '/rules/'],
      ['反馈增量', '检测研判页的误报/加白/改判操作机械写 rules/attack/web.feedback.json——勿手编'],
      ['管理面', '规则文件手编即生效（下轮扫描重合并）；档案专属规则 = rules/<profile_id>.json'],
    ]));
    root.appendChild(rulesCard);

    // 使用说明（一页自述——全链路与安全语义）。
    root.appendChild(card('使用说明', '全链路与安全语义一页自述')).
      appendChild(kvList([
        ['全链路', '接入目标 → 本机侦察 → 服务面探测 → 入口研判 → 攻击行动 → 缴获/收割 → 提交计分'],
        ['得分物链', '检测研判敏感面与得分物页登记 → 台账 → 批量提交（通用 HTTP 模板面）→ 平台裁定（accepted/rejected 人工回填）'],
        ['调度闸', '赛后（archive / 结束边界过）调度类动作全关——读面照常；重新开赛走数据集管理卡'],
        ['急停', '宿主急停冻结扫描/探活/提交——半途批量返回已完成部分，release 后重发'],
        ['安全边界', '全部工具直调走宿主框架后端全闸（作用域闸/信任阶梯/安全 8 层/审批/审计/estop）'],
      ]));

    // 数据集管理（赛季生命周期——init/archive 危险度低、clear 危险动作
    // 双重确认；归档区清场不可恢复）。
    var dsKv = h('div');
    var dsBar = h('div', { class: 'gc-toolbar' });
    var dsCard = card('数据集管理', '赛季生命周期——init 开赛 / archive 赛后 / clear 归档区清场（不可恢复）');
    dsCard.appendChild(dsKv);
    dsCard.appendChild(dsBar);
    root.appendChild(dsCard);

    function fmtLocal(ms) {
      var t = new Date(ms);
      var p = function (n) { return (n < 10 ? '0' : '') + n; };
      return t.getFullYear() + '-' + p(t.getMonth() + 1) + '-' + p(t.getDate()) + ' ' + p(t.getHours()) + ':' + p(t.getMinutes());
    }

    function paintDataset() {
      call('dataset_status').then(function (r) {
        var d = unwrap(r);
        clear(dsKv);
        dsKv.appendChild(kvList([
          ['状态', d.state + (d.match_over ? '（结束边界已过——调度闸按赛后拒绝）' : '')],
          ['赛季', d.season_label || '（未命名）'],
          ['结束边界', d.match_end_ms ? fmtLocal(d.match_end_ms) : '（未设）'],
          ['保留代数', String(d.keep_archives)],
          ['动作史', (d.history || []).length + ' 条'],
        ]));
        paintDatasetBar(d);
      }).catch(function (err) {
        clear(dsKv);
        dsKv.appendChild(emptyBanner('数据集状态读取失败', err.message));
      });
    }

    function paintDatasetBar(d) {
      clear(dsBar);
      dsBar.appendChild(h('button', {
        class: 'gc-btn is-primary',
        text: '🆕 开赛初始化',
        onclick: function () { openDatasetInit(); },
      }));
      if (d && d.state === 'live') {
        dsBar.appendChild(h('button', {
          class: 'gc-btn',
          text: '🏁 赛后归档',
          onclick: function () {
            if (!window.confirm('确认赛后归档？调度闸自此全关（读面照常）。')) return;
            call('dataset_archive').then(function (r) { unwrap(r); paintDataset(); }).catch(function (err) { window.alert(err.message); });
          },
        }));
      }
      dsBar.appendChild(h('button', {
        class: 'gc-btn',
        text: '🧹 归档区清场',
        onclick: function () {
          var keep = window.prompt('保留最近几代归档？（数字；0 = 全清；取消请留空点「取消」）', '3');
          if (keep === null) return;
          var n = parseInt(keep, 10);
          if (isNaN(n) || n < 0) { window.alert('保留代数必须是非负整数'); return; }
          if (!window.confirm(n === 0
            ? '确认全清归档区？所有历史赛季数据不可恢复。'
            : '确认清场？将删除最旧 ' + (n === 0 ? '全部' : '若干') + ' 代，仅保留最近 ' + n + ' 代。')) return;
          call('dataset_clear', { keep: n }).then(function (r) {
            var v = unwrap(r);
            window.alert('已删 ' + v.removed + ' 代，保留 ' + v.kept + ' 代' + ((v.errors || []).length ? '；' + v.errors.length + ' 条删除失败详见宿主日志' : ''));
            paintDataset();
          }).catch(function (err) { window.alert(err.message); });
        },
      }));
    }

    function openDatasetInit() {
      openModal('开赛初始化', function (body, close) {
        var label = wideInput('赛季标签（可选，≤64 字符）');
        var endStr = wideInput('YYYY-MM-DD HH:mm');
        body.appendChild(formRow('标签', label));
        body.appendChild(formRow('结束边界', endStr, '可选——过了该时刻调度闸按赛后拒绝'));
        body.appendChild(h('div', { class: 'gc-toolbar' }, [
          h('button', {
            class: 'gc-btn is-primary',
            text: '初始化（旧树归档 → 重建空树 → 重新种子）',
            onclick: function () {
              var args = {};
              if (label.value.trim()) args.label = label.value.trim();
              if (endStr.value.trim()) {
                var t = new Date(endStr.value.trim());
                if (isNaN(t.getTime()) || t.getTime() <= 0) { window.alert('边界时间解析失败——格式 YYYY-MM-DD HH:mm'); return; }
                args.end_ms = t.getTime();
              }
              call('dataset_init', args).then(function (r) {
                unwrap(r);
                close();
                paintDataset();
              }).catch(function (err) { window.alert(err.message); });
            },
          }),
          h('button', { class: 'gc-btn', text: '取消', onclick: close }),
        ]));
      });
    }
    paintDataset();

    // 规则试跑（草案试跑不落议题——调优回路）。
    var rtArea = wideArea('规则集 JSON 草案（留空 = 跑当前合并集）', '', 4);
    var rtSample = wideArea('样本：粘一段可疑文本 / 文件内容，看哪些规则命中', '', 4);
    var rtBox = h('div');
    var rtCard = card('规则试跑', '草案试跑不落议题——命中报告即调优回路');
    rtCard.appendChild(formRow('规则草案', rtArea));
    rtCard.appendChild(formRow('样本', rtSample));
    rtCard.appendChild(h('div', { class: 'gc-toolbar' }, [
      h('button', {
        class: 'gc-btn is-primary',
        text: '▶ 试跑',
        onclick: function () {
          clear(rtBox);
          rtBox.appendChild(h('div', { class: 'gc-none-row', text: '试跑中…' }));
          var args = { sample: rtSample.value };
          if (rtArea.value.trim()) args.rules_json = rtArea.value;
          call('rule_test', args).then(function (r) {
            var v = unwrap(r);
            clear(rtBox);
            rtBox.appendChild(h('div', { class: 'gc-toolbar' }, [
              badge('规则 ' + v.total_rules, 'plan'),
              badge('命中 ' + v.hit_count, v.hit_count ? 'warn' : 'ok'),
              badge('样本 md5 ' + String(v.sample_md5 || '').slice(0, 8), 'plan'),
              badge(v.source === 'draft' ? '草案' : '当前合并集', 'plan'),
            ].filter(Boolean)));
            (v.hits || []).forEach(function (hit) {
              rtBox.appendChild(h('div', { class: 'gc-evidence-line' }, [
                h('code', { class: 'gc-evidence-snippet', text: hit.rule_id }),
                badge(hit.layer, 'plan'),
                h('span', { text: hit.suggestion }),
                h('code', { class: 'gc-evidence-snippet', text: 'L' + hit.evidence.line + ': ' + hit.evidence.snippet }),
              ]));
            });
            if (!(v.hits || []).length) {
              rtBox.appendChild(h('div', { class: 'gc-none-row', text: '零命中——规则没抓到这段样本。' }));
            }
          }).catch(function (err) {
            clear(rtBox);
            rtBox.appendChild(emptyBanner('试跑失败', err.message));
          });
        },
      }),
    ]));
    rtCard.appendChild(rtBox);
    root.appendChild(rtCard);

    // 规则调优统计（按规则聚合——议题库账面；手动拉取不自动刷）。
    var rsKv = h('div');
    var rsCard = card('规则调优统计', '按规则聚合命中 / 误报 / 加白——议题库账面');
    rsCard.appendChild(h('div', { class: 'gc-toolbar' }, [
      h('button', { class: 'gc-btn', text: '↻ 拉统计', onclick: function () { paintRuleStats(); } }),
    ]));
    rsCard.appendChild(rsKv);
    root.appendChild(rsCard);
    function paintRuleStats() {
      clear(rsKv);
      rsKv.appendChild(h('div', { class: 'gc-none-row', text: '统计中…' }));
      call('rule_stats').then(function (r) {
        var v = unwrap(r);
        clear(rsKv);
        var rows = v.rules || [];
        if (!rows.length) {
          rsKv.appendChild(h('div', { class: 'gc-none-row', text: '账面空——议题库还没有可聚合的记录。' }));
          return;
        }
        rows.forEach(function (w) {
          rsKv.appendChild(h('div', { class: 'gc-evidence-line' }, [
            h('code', { class: 'gc-evidence-snippet', text: w.rule_id }),
            badge(w.layer, 'plan'),
            badge('议题 ' + w.issues, 'plan'),
            badge('命中 ' + w.hits_total, w.hits_total ? 'warn' : 'plan'),
            badge('误报 ' + w.false_positive, w.false_positive ? 'danger' : 'plan'),
            badge('加白 ' + w.whitelisted, 'plan'),
          ]));
        });
      }).catch(function (err) {
        clear(rsKv);
        rsKv.appendChild(emptyBanner('统计读取失败', err.message));
      });
    }

    // AI 代班开关占位（默认禁止——批次五裁决面）。
    root.appendChild(card('AI 代班', '批次五')).
      appendChild(emptyBanner('AI 代班未开放（批次五）', '默认禁止。裁决面随批次五装配：届时此处提供代班开关与授权边界配置。'));

    var uiCard = card('页面形态', 'GCUI 框架自述');
    uiCard.appendChild(kvList([
      ['资源形态', '单 DLL 零外部文件——本页全部资源编译期内嵌，经 np_ui_resource 按名取用'],
      ['分区路由', '宿主画导航（清单驱动）+ iframe 按分区拉起（hash 路由）；页面内技术完全插件自治'],
      ['安全边界', '工具直调走宿主框架后端全闸（作用域闸/信任阶梯/安全 8 层/审批/审计/estop）——页面不自持权限'],
    ]));
    root.appendChild(uiCard);
  }

  // ------------------------------------------------------------------
  // 分区：行动记录（关键事件账本史册视图——attack/events.jsonl 落盘回查）
  // ------------------------------------------------------------------

  // 一行事件的摘要文案（类型感知；未知类型回落 JSON 预览——零内容体事件
  // 账本是历史权威面，摘要让人一行看懂「当时做了什么」）。
  function recordSummary(ev) {
    var p = ev.payload || {};
    switch (ev.type) {
      case 'cs.server':
      case 'payload.server':
        if (p.action === 'on') return '开启监听 :' + p.port;
        if (p.action === 'off') return '停止监听';
        return JSON.stringify(p).slice(0, 160);
      case 'cs.launched':
        return '投放执行件 ' + (p.filename || '?') + '（' + (p.lang || '?') + '/' + (p.mode || '?') + '）· 触发 ' + (p.trigger_url || '-') + ' · 回连 ' + (p.callback || '-');
      case 'cs.connected':
        return '回连上线 ' + (p.identity || '?') + ' ← ' + (p.peer || '?');
      case 'cs.exec':
        return '$ ' + (p.cmd || '?') + '  →  exit ' + p.exit + ' · ' + p.duration_ms + 'ms · 输出 ' + (p.output_bytes || 0) + 'B';
      case 'cs.closed':
        return '会话断开（' + (p.reason || '?') + (p.detail ? '：' + p.detail : '') + '）· 会话内执行 ' + (p.cmds || 0) + ' 条';
      case 'flag.submitted':
        return '提交 ' + (p.flag_id || '?') + ' → HTTP ' + p.http_code + (p.resp_truncated ? '（回执截断）' : '');
      case 'flag.submit_failed':
        return '提交失败 ' + (p.flag_id || '?') + '（' + (p.reason || '?') + '）';
      case 'payload.knock':
        return '载荷敲门 ← ' + (p.peer || '?');
      case 'payload.pulled':
        return '载荷拉取 ← ' + (p.peer || '?') + '（' + (p.sha16 || '') + ' · ' + (p.size || 0) + 'B）';
      case 'recap_run':
        return '复盘统计' + (p.narrative ? '（含 LLM 叙事）' : '（机械直出）');
      case 'dossier_export':
        return '战报导出 → ' + (p.dir || '?') + '（' + (p.files || 0) + ' 文件）';
      default:
        return JSON.stringify(p).slice(0, 160);
    }
  }

  // 行失败态（类型 + 载荷合判——一眼扫出哪一步没成）。
  function recordIsFail(ev) {
    var p = ev.payload || {};
    if (/failed$/.test(ev.type)) return true;
    if (ev.type === 'cs.exec') return p.exit !== 0;
    if (ev.type === 'flag.submitted') return p.http_code !== 200;
    if (ev.type === 'cs.closed') return p.reason === 'transport';
    return false;
  }

  // 记录详情：带正文的类型先出人读正文（cs.exec 输出 / 提交回执），再附
  // 原始 JSON。输出随行入账（CS_EXEC_OUTPUT_CAP）之前落盘的 cs.exec 账本
  // 只留了字节数——如实注记，不伪造正文。返回单个容器（行点击整块开合）。
  function recordDetail(ev) {
    var p = ev.payload || {};
    var box = h('div', { class: 'gc-record-detail', style: 'display:none' });
    var label = '';
    var body = null;
    if (ev.type === 'cs.exec') {
      label = '输出';
      if (typeof p.output === 'string') body = p.output;
    } else if (ev.type === 'flag.submitted' || ev.type === 'flag.submit_failed') {
      label = '回执';
      if (typeof p.resp_body === 'string') body = p.resp_body;
    }
    if (label) {
      if (body !== null) {
        box.appendChild(h('div', {
          class: 'gc-record-detail-label',
          text: label + ' · ' + body.length + ' 字符' + (p.truncated ? '（随行入账已截帽）' : ''),
        }));
        box.appendChild(h('pre', { class: 'gc-record-output', text: body === '' ? '（空）' : body }));
      } else {
        box.appendChild(h('div', {
          class: 'gc-record-detail-label',
          text: label + '：这条记录落盘于「输出随行入账」之前，账本只留了字节数（' + (p.output_bytes || 0) + ' B），没有正文',
        }));
      }
    }
    box.appendChild(h('div', { class: 'gc-record-detail-label', text: '原始 JSON' }));
    box.appendChild(h('pre', { class: 'gc-record-json', text: JSON.stringify(p, null, 2) }));
    return box;
  }

  function renderWebRecords(root) {
    var filterEl = h('input', { class: 'gc-input is-wide', placeholder: '类型前缀过滤（如 cs.exec / flag. / payload.）——留空 = 全部' });
    var sumText = h('span', { text: '' });
    // 读详情期间来了新动态：不重拉打断阅读，改徽标催手动查询。
    var nudge = badge('有新动态——点「查询」刷新', 'warn');
    nudge.style.display = 'none';
    var sumLine = h('div', { class: 'gc-records-sum' }, [sumText, nudge]);
    var listBox = h('div', { class: 'gc-record-list' });
    var oldestSeq = null; // 当前已载最旧 seq——「加载更早」游标（账本分页）
    var deepLoaded = false; // 已翻过页——自动重拉会让位（收回读者翻出的页）
    var ledgerTotal = null; // 上次探测/重拉时账本总条数（不过滤）——增量探测基线

    var ledgerCard = card('关键事件账本', '行动史册落盘回查（attack/events.jsonl · 轮转留一代 events.1.jsonl）——投放 / 回连 / 会话内执行 / 提交回执 / 载荷分发全事件，新的在上；总览「实时事件流」只做实时，历史在这里；点击行看正文与原始 JSON');
    var bar = h('div', { class: 'gc-toolbar' });
    var refreshBtn = h('button', { class: 'gc-btn', text: '↻ 查询', onclick: function () { reload(); } });
    bar.appendChild(filterEl);
    bar.appendChild(refreshBtn);
    var moreBtn = h('button', { class: 'gc-btn', text: '↑ 加载更早', onclick: function () { loadOlder(); } });
    bar.appendChild(moreBtn);
    ledgerCard.appendChild(bar);
    ledgerCard.appendChild(sumLine);
    ledgerCard.appendChild(listBox);
    root.appendChild(ledgerCard);

    function q(extra) {
      var a = extra || {};
      var t = filterEl.value.trim();
      if (t) a.type = t;
      return a;
    }

    function paint(v, append) {
      var items = v.items || [];
      if (!append) clear(listBox);
      sumText.textContent = '命中 ' + (v.total_matched || 0) + ' 条 · 本页 ' + items.length + ' 条' + (v.has_more ? ' · 还有更早——点「加载更早」' : '');
      moreBtn.style.display = v.has_more ? '' : 'none';
      if (!items.length && !append) {
        listBox.appendChild(emptyBanner('账本为空', '还没有落盘的行动记录——发起投放 / 提交 / 会话执行后回来刷新（或直接问 agent 干活）。'));
        return;
      }
      items.forEach(function (ev) {
        var detail = recordDetail(ev);
        var summary = recordSummary(ev);
        var row = h('div', {
          class: 'gc-evidence-line gc-record-row' + (recordIsFail(ev) ? ' is-fail' : ''),
          title: summary,
          onclick: function () { detail.style.display = detail.style.display === 'none' ? '' : 'none'; },
        }, [
          badge('#' + ev.seq, 'plan'),
          h('span', { class: 'gc-time', text: fmtTs(ev.ts_ms) }),
          h('code', { class: 'gc-etype', text: ev.type }),
          ev.target_id ? h('span', { class: 'gc-chip', text: ev.target_id }) : null,
          h('span', { class: 'gc-meta', text: summary }),
        ].filter(Boolean));
        listBox.appendChild(row);
        listBox.appendChild(detail);
      });
      if (append) {
        sumText.textContent += '（已载到 #' + oldestSeq + '）';
      }
    }

    function trackOldest(v) {
      var items = v.items || [];
      if (items.length) {
        var min = items[0].seq;
        items.forEach(function (e) { if (e.seq < min) min = e.seq; });
        oldestSeq = oldestSeq === null ? min : Math.min(oldestSeq, min);
      }
    }

    function hasOpenDetail() {
      var ds = listBox.querySelectorAll('.gc-record-detail');
      for (var i = 0; i < ds.length; i++) if (ds[i].style.display !== 'none') return true;
      return false;
    }

    function reload() {
      oldestSeq = null;
      deepLoaded = false;
      nudge.style.display = 'none';
      clear(listBox);
      listBox.appendChild(h('div', { class: 'gc-none-row', text: '查询中…' }));
      return call('event_list', q({ limit: 100 })).then(function (r) {
        var v = unwrap(r);
        trackOldest(v);
        paint(v, false);
        // 不带过滤时本页即全量——总数顺手当探测基线（带过滤时总数是
        // 命中数，基线留给探测自己建）。
        if (!filterEl.value.trim()) ledgerTotal = v.total_matched || 0;
        trailAfterReload();
      }).catch(function (err) {
        clear(listBox);
        listBox.appendChild(emptyBanner('账本读取失败', err.message));
      });
    }

    function loadOlder() {
      if (oldestSeq === null) return;
      moreBtn.disabled = true;
      call('event_list', q({ limit: 100, before_seq: oldestSeq })).then(function (r) {
        var v = unwrap(r);
        trackOldest(v);
        paint(v, true);
        // 翻过页 = 读者在看史册深处——自动重拉会把翻出来的页收回，改催手动。
        deepLoaded = deepLoaded || !!(v.items && v.items.length);
      }).catch(function () { /* 游标失效等——保持现状 */ }).then(function () { moreBtn.disabled = false; });
    }

    // ---- 装配：桥就绪后拉一次；新动态到页三条来路共用一道闸（阅读让位）：
    // 他人（agent 会话等非 ui-native 来源）驱动工具完成 / 尾随探测 / 常驻
    // 探测。自回声闸纪律：本页自己的 event_list 回声由 onForeignToolFinished
    // 滤掉，不构成「调用→事件→再调用」环；探测是定时器驱动（不在事件
    // 监听里发起调用）。读详情或已翻页时不重拉（阅读不被打断），改徽标
    // 催手动查询；否则去抖 400ms 重拉。 ----
    // 单飞：ws ok 步进每次会话重连都会重放（断线自愈 = onWsReady 再回调一
    // 次）——不设闸 = 每重连一次多挂一个 5s 拍，探测流量随重连次数倍增。
    var tick = null;
    onWsReady(function () {
      reload().catch(function () { /* ignore */ });
      if (tick === null) {
        tick = setInterval(function () {
          if (!document.body.contains(ledgerCard)) {
            clearInterval(tick); // 分区已切走——自停（切回来是新分区实例，自带新拍）
            tick = null;
            return;
          }
          pollGrowth();
        }, 5000);
      }
    });
    var pendingReload = null;
    function onGrowth() {
      if (hasOpenDetail() || deepLoaded) {
        nudge.style.display = '';
        return;
      }
      if (pendingReload) return;
      pendingReload = setTimeout(function () {
        pendingReload = null;
        reload().catch(function () { /* ignore */ });
      }, 400);
    }
    onForeignToolFinished(onGrowth);

    // 账本增量探测（event_list 整读——账本文件帽 2000 行，一拍零成本感）：
    //   ① 重拉后尾随两拍——工具返回之后才落盘的后续记录靠 finished 事件
    //      触发的重拉捞不到（cs_launch 返回 → 握手线程异步入册 →
    //      cs.connected 晚到 ~0.2-1s；2026-12-08 账本实录 29→30 相隔 227ms）；
    //   ② 常驻 5s 一拍——不经工具调用的落盘（周期巡逻计划 / 载荷敲门 /
    //      会话断链清扫）没有事件可听，只能探。
    // 只比总条数（不过滤）；没长 = 不动页面。
    var trailTimer = null;
    function pollGrowth() {
      return call('event_list', { limit: 1 }).then(function (r) {
        var total = (unwrap(r) || {}).total_matched || 0;
        var grew = ledgerTotal !== null && total > ledgerTotal;
        ledgerTotal = total;
        if (grew) onGrowth();
      }).catch(function () { /* 探测失败静默——下拍再看 */ });
    }
    function trailAfterReload() {
      var waits = [1500, 2500];
      if (trailTimer) clearTimeout(trailTimer);
      function beat() {
        var ms = waits.shift();
        if (ms === undefined) {
          trailTimer = null;
          return;
        }
        trailTimer = setTimeout(function () {
          if (!document.body.contains(ledgerCard)) {
            trailTimer = null;
            return;
          }
          pollGrowth();
          beat();
        }, ms);
      }
      beat();
    }
  }

  // ------------------------------------------------------------------
  // 订阅辅助 + 引导
  // ------------------------------------------------------------------

  // 分区渲染期间（sectionScope 旗在位）注册落分区注册表——renderSection
  // 每次切换清空；壳级注册（renderShell 装配段 / 分区渲染外的任何时点）
  // 落常驻注册表，随文档一生。
  function onBridge(fn) { (sectionScope ? listeners.sbridge : listeners.bridge).push(fn); }
  function onEvent(fn) { (sectionScope ? listeners.sevent : listeners.event).push(fn); }

  // ---- 自回声闸（P0 回归锁的单一真相源）----
  // native_tool.finished 是「零内容体」投影：本页经 call()/dcall() 直调的
  // 每次工具调用完成后，宿主也会广播一条 finished（session_key =
  // ui-native:<plugin>）。若分区监听对它再发起 call() 刷新，就形成
  // 「调用→事件→再调用」的自激励环——事件驱动刷新必须只响应**他人**
  // （agent 会话等非 ui-native 来源）驱动的变更；本页自身的写操作按既有
  // 惯例「完成后显式刷新」。2026-12-08 实录：13 个分区监听无自回声过滤，
  // 打开任一分区即把 ui-native 串行通道打满（每秒 ~26 次调用指数增长，
  // 网关日志 20 分钟 2GB）。isEchoEvent / onForeignToolFinished 是唯一
  // 合法订阅面——禁止直接 onEvent 监听 finished 后发起调用（ui_tests 钉）。
  function isEchoEvent(ev) {
    var p = ev && ev.payload;
    return !!(p && typeof p.session_key === 'string' && p.session_key.indexOf('ui-native:') === 0);
  }
  function onForeignToolFinished(fn) {
    onEvent(function (ev) {
      if (ev.type !== 'native_tool.finished' || isEchoEvent(ev)) return;
      fn(ev);
    });
  }

  function parseSection() {
    var raw = (location.hash || '').replace(/^#\/?/, '');
    return SECTIONS[raw] ? raw : 'home';
  }

  function boot() {
    applyTheme();
    renderShell(parseSection());
    // 回到前台：终止态自动开新一轮（预算重置——人回来看 = 该再试）；非终止
    // 态立即补一拍心跳 + 事件流静默检查——睡眠唤醒 / 切网后的半开连接不等
    // 下一个心跳周期（后台页签定时器被浏览器限频，心跳拍可能迟到分钟级）。
    document.addEventListener('visibilitychange', function () {
      if (document.hidden) return;
      if (bridge.failReason) { startHandshake(true); return; }
      hbLast = 0;
      heartbeatTick();
    });
    startHandshake(true);
  }

  // 页内分区导航契约（宿主壳探测：GCUI.navigate 在场且返回 true = 页内
  // 接管本次分区切换——hash 变更驱动 renderSection 就地换体，桥接会话
  // 不重放；返回 false / 不在场 = 宿主回落整页重载，旧插件页不受影响）。
  function navigate(sectionId) {
    if (!SECTIONS[sectionId]) return false;
    if (parseSection() === sectionId) return true;
    location.hash = '/' + sectionId;
    return true;
  }

  // 框架对外面（分区渲染器演进 / 后续里程碑页面复用桥接层）。
  window.GCUI = {
    call: call,
    request: request,
    onBridge: onBridge,
    onEvent: onEvent,
    navigate: navigate,
    bridge: bridge,
  };

  boot();
})();
