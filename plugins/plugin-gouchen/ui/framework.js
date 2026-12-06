/* ============================================================
 * 勾陈上宫天皇大帝系统 · UI 框架运行时（GCUI）
 *
 * 框架职责（宿主 PluginUiShell 只画导航 + 拉 iframe，页面内一切归本框架）：
 *   1. 桥接引导：npui-ready 握手 → npui-ticket → 一次性票据兑换作用域
 *      凭据 → WS 作用域会话（plugins.native 直调）+ 每插件 SSE 事件流；
 *      四步全程亮灯自证（顶栏状态灯），失败诚实标红不假装成功。
 *   2. 分区路由：location.hash `#/<分区id>` → 渲染器（宿主每次分区切换
 *      重载 iframe，页面间无共享运行时——职责边界的一部分）。
 *      P1 批次 D 版面：home/overview 独立 + WEB 方向组四枚（web_detect
 *      活体）+ 防守独立组八项（灰置占位）+ settings。灰置分区渲染占位
 *      说明卡带里程碑注记（宿主 shell 零 diff，不在导航上做灰）。
 *   3. 主题解析：?theme= 查询参数（宿主下发）> prefers-color-scheme 兜底。
 *   4. 微型 DOM 工具 + 分区渲染器注册表（SECTIONS——新增分区 = 加渲染器
 *      + manifest 声明，框架机制不动）。
 *
 * 工具直调数据面：plugins.native.call {plugin, tool:'action', args}（单工具
 * action 纪律——子动作并入 args.action；作用域会话只可绑定自身插件；操作
 * 安全闸全在宿主框架后端——审批/审计/estop 不经页面）。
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
    phase: 'boot',        // boot → handshake → exchanged → ws → sse
    credential: null,
    ws: null,
    wsReady: false,
    sseReady: false,
    sseLastId: 0,
    eventCount: 0,
    whoami: null,         // 作用域自证结果 {plugin, scope}
    failReason: null,
  };

  var listeners = { bridge: [], event: [] };
  function emit(kind, payload) {
    listeners[kind].forEach(function (fn) {
      try { fn(payload); } catch (e) { /* 渲染器异常不拖垮框架 */ }
    });
  }

  function step(name, state) {
    // state: wait | ok | fail
    bridge.phase = name;
    emit('bridge', { step: name, state: state });
  }

  // 第 1 步：向宿主 shell 要票据（iframe 发起——防票据早于页面就绪丢失）。
  function handshake() {
    var tries = 0;
    var timer = setInterval(function () {
      parent.postMessage({ type: 'npui-ready', plugin: PLUGIN }, location.origin);
      if (++tries > 120) { clearInterval(timer); step('handshake', 'fail'); }
    }, 500);
    window.addEventListener('message', function (ev) {
      // 只认宿主 shell（父窗口）且同源：同源兄弟 iframe（别的插件页）持
      // frames[] 引用也能往本窗口 postMessage——伪造票据轻则让本页拿去兑换
      // 被拒（票据与插件绑定，换不出凭据）、重则握手被打断。
      if (ev.source !== parent || ev.origin !== location.origin) return;
      var d = ev.data || {};
      if (d.type !== 'npui-ticket') return;
      clearInterval(timer);
      exchange(d.ticket);
    });
  }

  // 第 2 步：一次性票据兑换作用域凭据（60s TTL 票据，兑换后即作废）。
  function exchange(ticket) {
    fetch('/api/plugins/' + PLUGIN + '/ui/exchange', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ ticket: ticket }),
    }).then(function (r) {
      if (!r.ok) throw new Error('HTTP ' + r.status);
      return r.json();
    }).then(function (j) {
      bridge.credential = j.credential;
      step('exchanged', 'ok');
      wsConnect(j.credential);
      sseConnect(j.credential);
    }).catch(function (e) {
      bridge.failReason = '票据兑换失败: ' + (e && e.message || e);
      step('exchanged', 'fail');
    });
  }

  // 第 3 步：作用域 WS 会话（首帧 auth；请求-响应 reqId 关联）。
  var pending = {};
  var reqSeq = 0;

  function wsConnect(cred) {
    var proto = location.protocol === 'https:' ? 'wss' : 'ws';
    var ws = new WebSocket(proto + '://' + location.host + '/ws');
    bridge.ws = ws;
    ws.onopen = function () {
      ws.send(JSON.stringify({ type: 'auth', token: cred }));
    };
    ws.onmessage = function (ev) {
      var m = {};
      try { m = JSON.parse(ev.data); } catch (e) { return; }
      if (m.type === 'auth_err') {
        bridge.failReason = 'WS 认证被拒';
        step('ws', 'fail');
        return;
      }
      if (m.type === 'auth_ok') {
        bridge.wsReady = true;
        step('ws', 'ok');
        // 作用域自证：whoami 回读绑定插件（fail-closed 闸的活体确认）。
        request('plugins.ui', 'whoami', {}).then(function (d) {
          bridge.whoami = d;
          emit('bridge', { step: 'whoami', state: 'ok' });
        }).catch(function () { /* 自证失败不阻断主链 */ });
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
    ws.onclose = function () {
      if (bridge.wsReady) {
        bridge.wsReady = false;
        emit('bridge', { step: 'ws', state: 'fail', reason: '连接断开' });
        // 断线重连（凭据 12h TTL 内有效；指数退避封顶 10s）。
        setTimeout(function () { wsConnect(cred); }, 3000);
      }
    };
  }

  function request(module, cmd, data) {
    return new Promise(function (resolve, reject) {
      if (!bridge.wsReady) { reject(new Error('作用域会话未就绪')); return; }
      var reqId = 'gc-' + (++reqSeq) + '-' + Date.now();
      pending[reqId] = { resolve: resolve, reject: reject };
      bridge.ws.send(JSON.stringify({
        type: 'request', module: module, cmd: cmd,
        reqId: reqId, data: data || {},
      }));
      setTimeout(function () {
        if (pending[reqId]) {
          delete pending[reqId];
          reject(new Error('请求超时: ' + module + '.' + cmd));
        }
      }, 15000);
    });
  }

  // 直调本插件工具（宿主框架后端全闸生效：作用域闸/信任阶梯/安全 8 层/审批）。
  // **单工具 action 纪律（2026-12-06 拍板）**：插件只导出一个工具（裸名
  // action，宿主注册 gouchen_action），本函数首参是**子动作名**——统一
  // 并入 args.action 后经单一工具分发（call('status') = {action:'status'}）。
  // P1 八子动作：status/scan_start/scan_status/scan_cancel/issue_list/
  // issue_get/issue_feedback/issue_rejudge。
  function call(action, args) {
    var a = args || {};
    var merged = {};
    Object.keys(a).forEach(function (k) { merged[k] = a[k]; });
    merged.action = action;
    return request('plugins.native', 'call', { plugin: PLUGIN, tool: 'action', args: merged });
  }

  // 工具结果信封解包：NpToolResult {is_error, content}——content 是子动作
  // 的 JSON 载荷；is_error 时抛错（错误文本在 content）。
  function unwrap(r) {
    var payload = r && typeof r.content === 'string' ? safeJson(r.content) : r;
    if (r && r.is_error) throw new Error(payload && payload.message || r.content || '工具执行失败');
    return payload;
  }

  // 第 4 步：每插件 SSE 事件流（fetch 流读取——EventSource 设不了自定义头；
  // Last-Event-ID 断点续传由本端手工回传）。
  function sseConnect(cred) {
    fetch('/api/plugins/' + PLUGIN + '/events/stream', {
      headers: { 'x-auth-token': cred, 'last-event-id': String(bridge.sseLastId || 0) },
    }).then(function (r) {
      if (!r.ok) throw new Error('HTTP ' + r.status);
      var reader = r.body.getReader();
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
        reader.read().then(function (chunk) {
          if (chunk.done) {
            bridge.sseReady = false;
            emit('bridge', { step: 'sse', state: 'fail', reason: '事件流关闭' });
            return;
          }
          if (!bridge.sseReady) {
            bridge.sseReady = true;
            step('sse', 'ok');
          }
          buf += decoder.decode(chunk.value, { stream: true });
          var lines = buf.split('\n');
          buf = lines.pop();
          lines.forEach(function (l) { handleLine(l.replace(/\r$/, '')); });
          pump();
        }).catch(function () {
          bridge.sseReady = false;
          emit('bridge', { step: 'sse', state: 'fail', reason: '事件流读取失败' });
        });
      }
      pump();
    }).catch(function (e) {
      bridge.sseReady = false;
      bridge.failReason = '事件流连接失败: ' + (e && e.message || e);
      step('sse', 'fail');
    });
  }

  // ------------------------------------------------------------------
  // 分区渲染器注册表（15 分区 = manifest sections 同序同键——ui_tests 钉）
  // ------------------------------------------------------------------

  var SECTIONS = {
    home:            { title: '首页', render: renderHome },
    overview:        { title: '总览', render: renderOverview },
    web_recon:       { title: '信息收集', render: renderWebRecon },
    web_detect:      { title: '检测研判', render: renderWebDetect },
    web_action:      { title: '攻击行动', render: renderWebAction },
    web_flag:        { title: '得分物', render: renderWebFlag },
    defense_monitor: { title: '文件监控', render: grayed('批次四', '防守翼文件监控随批次四装配：完整性基线与篡改告警在此呈现。') },
    defense_traffic: { title: '流量与日志', render: grayed('批次四', '防守翼流量与日志分析随批次四装配。') },
    defense_handle:  { title: '处置', render: grayed('批次四', '防守处置编排随批次四装配：处置动作全部经宿主安全闸。') },
    defense_harden:  { title: '加固', render: grayed('批次四', '防守加固建议与落地核查随批次四装配。') },
    defense_backup:  { title: '备份恢复', render: grayed('批次四', '备份与恢复随批次四装配。') },
    defense_asset:   { title: '现场件', render: grayed('批次四', '防守翼现场件（远端采集守护）随批次四装配。') },
    defense_hook:    { title: 'hook', render: grayed('批次四', '防守 hook 通道随批次四装配。') },
    defense_judge:   { title: '防守研判视图', render: grayed('批次四', '防守翼研判视图随批次四装配（复用研判九字段结论面）。') },
    settings:        { title: '设置', render: renderSettings },
  };

  // ------------------------------------------------------------------
  // 骨架（顶栏 + 分区体）
  // ------------------------------------------------------------------

  var bodyEl = null;

  function renderShell(sectionId) {
    var root = document.getElementById('gc-root');
    clear(root);
    var sec = SECTIONS[sectionId];
    var bridgeBar = h('div', { class: 'gc-bridge' });
    var topTarget = h('span', { class: 'gc-topbar-target' });
    topbarTargetEl = topTarget;
    bodyEl = h('div', { class: 'gc-body' });
    root.appendChild(h('div', { class: 'gc-shell' }, [
      h('div', { class: 'gc-topbar' }, [
        h('span', { class: 'gc-title', text: TITLE + ' · ' + (sec ? sec.title : sectionId) }),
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
    // renderShell 每次页面装载只跑一次，监听者不重挂不泄漏。
    onBridge(function () { paintBridge(bridgeBar); paintTopTarget(); });
    onWsReady(function () { refreshStatus().then(paintTopTarget).catch(function () { /* ignore */ }); });
    if (sec) sec.render(bodyEl);
    else bodyEl.appendChild(emptyBanner('未知分区', '清单里没有这个分区：' + sectionId));
  }

  function paintBridge(bar) {
    clear(bar);
    var steps = [
      ['票据', bridge.phase !== 'boot' && bridge.phase !== 'handshake' ? 'ok' : 'wait'],
      ['兑换', bridge.credential ? 'ok' : (bridge.phase === 'exchanged' && bridge.failReason ? 'fail' : 'wait')],
      ['会话', bridge.wsReady ? 'ok' : (bridge.failReason && bridge.failReason.indexOf('WS') === 0 ? 'fail' : 'wait')],
      ['事件流', bridge.sseReady ? 'ok' : 'wait'],
    ];
    steps.forEach(function (s) {
      bar.appendChild(h('span', { class: 'gc-step', 'data-state': s[1], title: s[0] }, [
        h('span', { class: 'gc-dot ' + s[1] }),
        document.createTextNode(s[0]),
      ]));
    });
    if (bridge.failReason) {
      bar.appendChild(h('span', { class: 'gc-step', 'data-state': 'fail', text: bridge.failReason }));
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
  function onWsReady(fn) {
    onBridge(function (m) { if (m.step === 'ws' && m.state === 'ok') fn(); });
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
        ['票据握手', bridge.credential ? badge('已收到', 'ok') : badge('等待宿主 shell', 'warn')],
        ['凭据兑换', bridge.credential ? badge('已兑换（12h 作用域凭据）', 'ok') : badge('未兑换', 'warn')],
        ['作用域会话', bridge.wsReady ? badge('已建立', 'ok') : badge('未建立', 'warn')],
        ['会话绑定', bridge.whoami
          ? (bridge.whoami.plugin === PLUGIN
              ? badge('whoami=' + bridge.whoami.plugin, 'ok')
              : badge('绑定异常', 'danger'))
          : badge('自证中', 'warn')],
        ['事件流', bridge.sseReady ? badge('在线（seq=' + bridge.sseLastId + '）', 'ok') : badge('离线', 'warn')],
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
    onEvent(function (ev) {
      if (ev.type === 'native_tool.finished') {
        call('issue_list', { status: 'pending', limit: 8 }).then(function (r) {
          paintQueue(unwrap(r).items);
        }).catch(function () { /* ignore */ });
      }
    });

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
    onEvent(function (ev) {
      if (ev.type !== 'native_tool.finished') return;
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
    onEvent(function (ev) {
      if (ev.type !== 'native_tool.finished') return;
      loadRecons();
    });
  }

  // ------------------------------------------------------------------
  // 分区：攻击行动（批次 C——资产子页点亮：入口/后门台账 + 请求编辑器 +
  // 缴获区；其余五子页灰置占位随批次三装配）
  // ------------------------------------------------------------------

  var ENTRY_PROBE_LABEL = { alive: '存活', dead: '失活', unknown: '未探' };
  var ENTRY_PROBE_CLS = { alive: 'ok', dead: 'danger', unknown: 'warn' };
  var ENTRY_KIND_LABEL = { entry: '入口', backdoor: '后门' };
  var ENTRY_KIND_CLS = { entry: 'plan', backdoor: 'danger' };
  var CAPTURE_STATUS_LABEL = { stored: '在库', confirmed: '已转入口' };
  var CAPTURE_STATUS_CLS = { stored: 'warn', confirmed: 'ok' };
  var HTTP_METHODS = ['GET', 'POST', 'PUT', 'DELETE', 'PATCH', 'HEAD', 'OPTIONS'];

  // 攻击行动子页骨架（六枚——资产点亮，编排/动作/调度/载荷库/情报批次三）。
  var WEB_ACTION_TABS = [
    { id: 'assets', title: '资产', ghost: false },
    { id: 'orchestrate', title: '编排', ghost: true },
    { id: 'moves', title: '动作', ghost: true },
    { id: 'schedule', title: '调度', ghost: true },
    { id: 'payloads', title: '载荷库', ghost: true },
    { id: 'intel', title: '情报', ghost: true },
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
          class: 'gc-tab' + (t.id === curTab ? ' is-active' : '') + (t.ghost ? ' is-ghost' : ''),
          text: t.title,
          onclick: function () { curTab = t.id; paintTabs(); paintPane(); },
        }));
      });
    }

    function paintPane() {
      clear(pane);
      var t = WEB_ACTION_TABS.filter(function (x) { return x.id === curTab; })[0];
      if (!t) return;
      if (t.ghost) {
        pane.appendChild(emptyBanner(
          '「' + t.title + '」子页待批次三点亮',
          '动作编排 / 调度 / 载荷库 / 情报随批次三装配；全部动作经宿主安全闸（审批/审计/estop）后放行。'
        ));
        return;
      }
      paintAssets(pane);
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

      // 新建入口（表单模态）。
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
          body.appendChild(formRow('目标', tSel));
          body.appendChild(formRow('形态', kindSel));
          body.appendChild(formRow('标题', title));
          body.appendChild(formRow('URL', url));
          body.appendChild(formRow('方法', method));
          body.appendChild(formRow('请求头', headers));
          body.appendChild(formRow('体模板', bodyT));
          body.appendChild(formRow('触发模板', trig));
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
              if (!args.title || !args.url) { alert('标题与 URL 必填'); return; }
              call('entry_add', args).then(function () { close(); loadEntries(); })
                .catch(function (err) { alert(err.message); });
            },
          }));
        });
      }

      // 编辑入口（绑定场变更提示——探活结论作废）。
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
            body.appendChild(h('div', { class: 'gc-none-row', text: '绑定场（URL/方法/体模板）任一变更 → 探活指纹重算，探活态重置未探——旧探活结论对新材料不再作数。' }));
            body.appendChild(formRow('标题', title));
            body.appendChild(formRow('URL', url));
            body.appendChild(formRow('方法', method));
            body.appendChild(formRow('请求头', headers));
            body.appendChild(formRow('体模板', bodyT));
            body.appendChild(formRow('触发模板', trig));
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
            c.status === 'stored' ? h('button', {
              class: 'gc-btn', text: '转入口',
              onclick: function (ev) { ev.stopPropagation(); openCaptureConfirm(c); },
            }) : null,
          ].filter(Boolean));
          capList.appendChild(row);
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
      onEvent(function (ev) {
        if (ev.type !== 'native_tool.finished') return;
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
    onEvent(function (ev) {
      if (ev.type !== 'native_tool.finished') return;
      loadLedger().catch(function () { /* ignore */ });
    });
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
  // 订阅辅助 + 引导
  // ------------------------------------------------------------------

  function onBridge(fn) { listeners.bridge.push(fn); }
  function onEvent(fn) { listeners.event.push(fn); }

  function parseSection() {
    var raw = (location.hash || '').replace(/^#\/?/, '');
    return SECTIONS[raw] ? raw : 'home';
  }

  function boot() {
    applyTheme();
    renderShell(parseSection());
    handshake();
  }

  // 框架对外面（分区渲染器演进 / 后续里程碑页面复用桥接层）。
  window.GCUI = {
    call: call,
    request: request,
    onBridge: onBridge,
    onEvent: onEvent,
    bridge: bridge,
  };

  boot();
})();
