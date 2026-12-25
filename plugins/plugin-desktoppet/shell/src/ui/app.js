/* 桌宠面板逻辑（原生 JS，无构建步骤）。
 *
 * 握手契约照夹具（npui-ready → npui-ticket → /ui/exchange → 作用域凭据 → WS）；
 * 工具直调走 plugins.native.call（裸名 query/act/launch/quit/auto_start），
 * 状态轮询走 plugins.native.status（约 2 秒）。
 * 分区切换经宿主导航（window.GCUI.navigate，页内接管零重载）。
 */
(function () {
  'use strict';

  var PLUGIN = 'plugin_desktoppet';
  var POLL_MS = 2000;
  var SECTIONS = ['status', 'look', 'behavior', 'actions'];

  /* 12 内置皮肤（pet SCHEMES 顺序）；索引 ≥12 = 用户肤色包 */
  var SCHEME_NAMES = ['史蒂夫', '小美', '阿蓝', '墨墨', '像素猫', '机器人',
    'Nemesis', '霓霓', '薇拉', '擎天', '夜刀', '僵小宝'];
  var COLOR_PARTS = ['skin', 'hair', 'shirt', 'pants', 'shoes', 'eye'];
  var COLOR_LABELS = { skin: '皮肤', hair: '头发', shirt: '上衣', pants: '裤子', shoes: '鞋子', eye: '眼睛' };
  var SWITCH_KEYS = ['auto_roam', 'autonomy', 'gravity', 'follow', 'sound',
    'click_through', 'always_on_top', 'long_hair', 'dress'];

  /* ---------- 主题（?theme= 强制，缺省跟随系统） ---------- */
  try {
    var forced = new URLSearchParams(location.search).get('theme');
    if (forced === 'light' || forced === 'dark') {
      document.documentElement.setAttribute('data-theme', forced);
    }
  } catch (e) { /* 旧浏览器无 URLSearchParams：跟随系统 */ }

  /* ---------- 分区切换（宿主 GCUI.navigate 契约） ---------- */
  function sectionFromHash() {
    var m = (location.hash || '').replace(/^#\//, '');
    return SECTIONS.indexOf(m) >= 0 ? m : 'status';
  }
  function showSection(id) {
    var panes = document.querySelectorAll('.pane');
    for (var i = 0; i < panes.length; i++) {
      panes[i].classList.toggle('hidden',
        panes[i].getAttribute('data-pane') !== id);
    }
  }
  window.GCUI = {
    navigate: function (id) {
      if (SECTIONS.indexOf(id) < 0) return false;
      if (id !== sectionFromHash()) location.hash = '#/' + id;
      showSection(id);
      return true;
    }
  };
  window.addEventListener('hashchange', function () { showSection(sectionFromHash()); });
  showSection(sectionFromHash());

  /* ---------- 小工具 ---------- */
  function $(id) { return document.getElementById(id); }
  function setText(id, text) { var el = $(id); if (el) el.textContent = text; }
  function focused(el) { return el && document.activeElement === el; }

  function schemeName(i) {
    i = Number(i) || 0;
    return i < SCHEME_NAMES.length ? SCHEME_NAMES[i] : '皮肤包 #' + i;
  }
  function fmtBool(b) { return b === true ? '开' : b === false ? '关' : '—'; }
  function fmtPos(p) {
    if (p == null) return '—';
    if (typeof p === 'object') {
      var x = p.x != null ? p.x : p[0];
      var y = p.y != null ? p.y : p[1];
      if (x != null && y != null) return Math.round(x) + ', ' + Math.round(y);
    }
    return String(p);
  }

  /* ---------- 动作日志 ---------- */
  function logLine(text) {
    var el = $('act-out');
    if (!el) return;
    if (el.textContent === '（尚无动作）') el.textContent = '';
    var ts = new Date().toTimeString().slice(0, 8);
    el.textContent = '[' + ts + '] ' + text + '\n' + el.textContent;
    while (el.textContent.split('\n').length > 60) {
      el.textContent = el.textContent.slice(0, el.textContent.lastIndexOf('\n'));
    }
  }
  function summarize(r) {
    if (r == null) return '完成';
    if (typeof r === 'string') return r;
    if (r.ok === false) return '被拒：' + (r.toast || r.error || JSON.stringify(r));
    if (r.accepted != null) return r.accepted ? '已受理' : JSON.stringify(r);
    return '完成';
  }

  /* ---------- 握手（照夹具：ready → ticket → exchange → WS） ---------- */
  var ws = null;
  var authed = false;
  var seqNo = 0;
  var pending = {};
  var handshakeTimer = null;
  var handshakeTries = 0;

  function stopHandshake() {
    if (handshakeTimer) { clearInterval(handshakeTimer); handshakeTimer = null; }
  }
  function startHandshake() {
    stopHandshake();
    handshakeTries = 0;
    handshakeTimer = setInterval(function () {
      parent.postMessage({ type: 'npui-ready', plugin: PLUGIN }, '*');
      handshakeTries += 1;
      if (handshakeTries > 120) stopHandshake();
    }, 500);
  }
  window.addEventListener('message', function (ev) {
    var d = ev.data || {};
    if (d.type !== 'npui-ticket') return;
    stopHandshake();
    exchange(d.ticket);
  });

  function exchange(ticket) {
    fetch('/api/plugins/' + PLUGIN + '/ui/exchange', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ ticket: ticket })
    }).then(function (r) {
      if (!r.ok) throw new Error('HTTP ' + r.status);
      return r.json();
    }).then(function (j) { connect(j.credential); })
      .catch(function (e) { setConn(false, '票据兑换失败：' + e.message); });
  }

  function connect(cred) {
    var proto = location.protocol === 'https:' ? 'wss' : 'ws';
    var sock = new WebSocket(proto + '://' + location.host + '/ws');
    ws = sock;
    sock.onopen = function () {
      sock.send(JSON.stringify({ type: 'auth', token: cred }));
    };
    sock.onmessage = function (ev) {
      var m = {};
      try { m = JSON.parse(ev.data); } catch (e) { return; }
      if (m.type === 'auth_err') { setConn(false, 'WS 认证被拒'); return; }
      if (m.type === 'auth_ok') {
        authed = true;
        setConn(true, '');
        onReady();
        return;
      }
      if (m.reqId && pending[m.reqId]) {
        var entry = pending[m.reqId];
        delete pending[m.reqId];
        if (m.error) entry.reject(new Error(m.error));
        else entry.resolve(m.data);
      }
    };
    sock.onclose = function () {
      authed = false;
      ws = null;
      setConn(false, '连接已断开，正在重连…');
      /* 一次性票据已作废——重走 ready 握手拿新票 */
      startHandshake();
    };
    sock.onerror = function () { try { sock.close(); } catch (e) { /* 已关 */ } };
  }

  function call(module, cmd, data) {
    return new Promise(function (resolve, reject) {
      if (!authed || !ws || ws.readyState !== 1) {
        reject(new Error('面板未连接（等待握手）'));
        return;
      }
      var id = 'dp-' + (++seqNo);
      pending[id] = { resolve: resolve, reject: reject };
      ws.send(JSON.stringify({
        type: 'request', module: module, cmd: cmd, reqId: id,
        data: data || {}
      }));
      setTimeout(function () {
        if (pending[id]) { delete pending[id]; reject(new Error('请求超时')); }
      }, 10000);
    });
  }

  /* 工具结果信封拆包：{is_error, content} → 载荷；is_error 走 WS error
   * 通道时根本到不了这里（双层防御）。 */
  function unwrapTool(res) {
    if (res == null) throw new Error('空结果');
    if (typeof res !== 'object') return res;
    if (res.is_error) throw new Error(res.content || '工具报错');
    if (typeof res.content !== 'string') return res;
    try { return JSON.parse(res.content); } catch (e) { return res.content; }
  }

  function nativeCall(tool, args) {
    return call('plugins.native', 'call', { plugin: PLUGIN, tool: tool, args: args || {} })
      .then(unwrapTool);
  }
  function petQuery(query, key) {
    var args = { query: query };
    if (key != null) args.key = key;
    return nativeCall('query', args).then(function (r) {
      /* query 回执 = {ok, phase, state:{...}}——消费方要的是 state 层 */
      return (r && typeof r === 'object' && r.state && typeof r.state === 'object')
        ? r.state : r;
    });
  }
  function petAct(action, extra) {
    var args = extra ? Object.assign({}, extra) : {};
    args.action = action;
    return nativeCall('act', args);
  }

  /* ---------- 连接状态 + 横幅 ---------- */
  function setConn(ok, msg) {
    $('conn-dot').className = 'dot ' + (ok ? 'dot-ok' : 'dot-bad');
    setText('conn-text', ok ? '已连接' : (msg || '未连接'));
    if (ok) setBanner('');
    else if (msg) setBanner(msg);
  }
  function setBanner(text) {
    var el = $('banner');
    if (!text) { el.classList.add('hidden'); el.textContent = ''; return; }
    el.textContent = text;
    el.classList.remove('hidden');
  }

  /* ---------- 桌宠在场闸（fieldset 整卡禁用） ---------- */
  function setPetPresence(present) {
    document.querySelectorAll('fieldset.pet-dependent').forEach(function (el) {
      el.disabled = !present;
    });
    $('quit').disabled = !present;
    $('pet-error').classList.toggle('hidden', present);
  }

  /* ---------- 状态轮询 ---------- */
  var pollTimer = null;
  var petPresent = false;

  function onReady() {
    poll();
    if (pollTimer) clearInterval(pollTimer);
    pollTimer = setInterval(poll, POLL_MS);
  }

  function poll() {
    call('plugins.native', 'status', { plugin: PLUGIN }).then(function (d) {
      if (!d || d.loaded === false) {
        setBanner(d && d.hint ? d.hint : '插件未装载');
        setPetPresence(false);
        renderSupervisor(null);
        return;
      }
      setBanner('');
      /* status 回执顶层是元数据（loaded/abi/tools），监督器快照嵌在
         plugin_status 下（宿主 status 探针的契约形态，插件页同款） */
      renderSupervisor(d.plugin_status || null);
      pollPet();
    }).catch(function (e) {
      setBanner('状态查询失败：' + e.message);
    });
  }

  function pollPet() {
    petQuery('state').then(function (s) {
      $('pet-error').classList.add('hidden');
      applyState(s);
      if (!petPresent) { petPresent = true; setPetPresence(true); }
    }).catch(function (e) {
      if (petPresent) { petPresent = false; setPetPresence(false); }
      setText('pet-error', '桌宠不在场或无响应：' + e.message);
    });
  }

  /* ---------- 监督器快照渲染 ---------- */
  var pendingAutoStart = false;  /* 刚提交未回读核对的自动拉起开关 */

  function renderSupervisor(s) {
    if (!s) {
      ['sup-phase', 'sup-pid', 'sup-version', 'sup-port', 'sup-managed',
        'sup-relaunches', 'sup-failed'].forEach(function (id) { setText(id, '—'); });
      setText('sup-last-error', '—');
      $('sup-last-error').classList.add('hidden');
      $('sup-frozen').classList.add('hidden');
      var list = $('recent');
      list.innerHTML = '';
      return;
    }
    setText('sup-phase', s.phase_label || s.phase || '—');
    setText('sup-pid', s.pid != null ? 'PID ' + s.pid : '不在运行');
    setText('sup-version', s.pet_version || '—');
    setText('sup-port', s.port != null ? String(s.port) : '—');
    setText('sup-managed',
      s.managed === true ? '托管（随网关启停）' :
      s.managed === false ? '独立运行' : '—');
    setText('sup-relaunches', String(s.relaunches != null ? s.relaunches : 0));
    setText('sup-failed', String(s.failed_attempts != null ? s.failed_attempts : 0));
    /* 「随网关启动自动拉起」开关（跳过聚焦中 / 刚提交未回读的）——插件级
       状态，不依赖桌宠在场 */
    var asw = $('sw-auto_start');
    if (asw && !focused(asw) && !pendingAutoStart
        && typeof s.auto_start === 'boolean') {
      asw.checked = s.auto_start;
    }
    var le = $('sup-last-error');
    if (s.last_error) {
      le.textContent = s.last_error;
      le.classList.remove('hidden');
    } else {
      le.textContent = '—';
      le.classList.add('hidden');
    }
    $('sup-frozen').classList.toggle('hidden', !s.frozen);
    var list = $('recent');
    list.innerHTML = '';
    var items = s.recent || [];
    if (!items.length) {
      var empty = document.createElement('li');
      empty.textContent = '（暂无事件）';
      list.appendChild(empty);
      return;
    }
    items.forEach(function (r) {
      var li = document.createElement('li');
      var age = r.age_secs != null ? '（' + r.age_secs + ' 秒前）' : '';
      li.textContent = (r.text || '') + ' ' + age;
      list.appendChild(li);
    });
  }

  /* ---------- 桌宠状态回填 ---------- */
  var dirtyColors = false;
  var pendingKeys = {};  /* 刚提交未回读核对的开关——轮询先不覆盖 */

  function applyState(s) {
    if (!s || typeof s !== 'object') return;
    setText('pet-status', s.status || '—');
    setText('pet-current', s.current || '—');
    setText('pet-scheme', schemeName(s.scheme));
    setText('pet-pos', fmtPos(s.pos));
    var h = s.hotkey || {};
    setText('pet-hotkey', h.ok === true
      ? (h.now || h.want || '—')
      : (h.want ? '注册失败（期望 ' + h.want + '）' : '—'));
    setText('pet-click-through', fmtBool(s.click_through));
    setText('pet-top', fmtBool(s.always_on_top));
    $('pet-click-through').classList.toggle('bad-text',
      s.click_through === true && h.ok !== true);

    /* 开关（跳过聚焦中 / 刚提交未回读的） */
    SWITCH_KEYS.forEach(function (k) {
      var el = $('sw-' + k);
      if (!el || focused(el) || pendingKeys[k]) return;
      if (typeof s[k] === 'boolean') el.checked = s[k];
    });

    /* 滑杆（跳过拖动中） */
    if (!focused($('scale'))) {
      if (typeof s.scale === 'number') {
        $('scale').value = s.scale;
        setText('scale-val', s.scale.toFixed(2));
      }
    }
    if (!focused($('anim-speed'))) {
      if (typeof s.anim_speed === 'number') {
        $('anim-speed').value = s.anim_speed;
        setText('anim-val', s.anim_speed.toFixed(2));
      }
    }

    /* 皮肤下拉（跳过选择中；自定义包数量按 scheme 动态扩） */
    var sel = $('scheme');
    if (!focused(sel) && s.scheme != null) {
      var wantMax = Math.max(SCHEME_NAMES.length, Number(s.scheme) + 1);
      while (sel.options.length < wantMax) {
        var opt = document.createElement('option');
        opt.value = String(sel.options.length);
        opt.textContent = schemeName(sel.options.length);
        sel.appendChild(opt);
      }
      while (sel.options.length > wantMax) {
        sel.remove(sel.options.length - 1);
      }
      sel.value = String(Number(s.scheme));
    }

    /* 配色（跳过编辑中） */
    var colors = s.colors;
    if (!dirtyColors && colors && typeof colors === 'object') {
      COLOR_PARTS.forEach(function (part) {
        var v = colors[part];
        if (typeof v === 'string' && /^#[0-9a-fA-F]{6}$/.test(v)) {
          var input = $('color-' + part);
          if (input && !focused(input)) input.value = v;
        }
      });
    }

    /* 漫游范围（跳过编辑中） */
    var ra = s.roam_area;
    var raIds = ['ra-x', 'ra-y', 'ra-w', 'ra-h'];
    if (Array.isArray(ra) && ra.length === 4) {
      raIds.forEach(function (id, i) {
        var el = $(id);
        if (!focused(el)) el.value = String(ra[i]);
      });
    } else if (ra == null) {
      raIds.forEach(function (id) {
        var el = $(id);
        if (!focused(el)) el.value = '';
      });
    }
  }

  /* ---------- 交互接线 ---------- */
  function bindSwitch(k) {
    var el = $('sw-' + k);
    if (!el) return;
    el.addEventListener('change', function () {
      var want = el.checked;
      pendingKeys[k] = true;
      petAct('config_set', { key: k, value: want }).then(function () {
        logLine(k + (want ? ' 已开启' : ' 已关闭'));
        /* 被拒的 config_set 仍回 ok（只发 toast）——回读核对真实值 */
        setTimeout(function () {
          delete pendingKeys[k];
          pollPet();
        }, 700);
      }).catch(function (e) {
        delete pendingKeys[k];
        logLine(k + ' 设置失败：' + e.message);
        setTimeout(pollPet, 300);
      });
    });
  }
  SWITCH_KEYS.forEach(bindSwitch);

  function bindRange(id, labelId, key) {
    var el = $(id);
    el.addEventListener('input', function () {
      $(labelId).textContent = Number(el.value).toFixed(2);
    });
    el.addEventListener('change', function () {
      var v = Number(el.value);
      petAct('config_set', { key: key, value: v }).then(function () {
        logLine(key + ' = ' + v.toFixed(2));
      }).catch(function (e) {
        logLine(key + ' 设置失败：' + e.message);
      });
    });
  }
  bindRange('scale', 'scale-val', 'scale');
  bindRange('anim-speed', 'anim-val', 'anim_speed');

  $('scheme').addEventListener('change', function () {
    var idx = Number($('scheme').value);
    petAct('config_set', { key: 'scheme', value: idx }).then(function () {
      logLine('已切换皮肤：' + schemeName(idx) + '（配色与外观细节已随皮肤重置）');
      setTimeout(pollPet, 500);
    }).catch(function (e) {
      logLine('换肤失败：' + e.message);
      setTimeout(pollPet, 300);
    });
  });

  $('apply-colors').addEventListener('click', function () {
    var parts = COLOR_PARTS.slice();
    (function applyNext(i) {
      if (i >= parts.length) {
        dirtyColors = false;
        logLine('配色已应用');
        pollPet();
        return;
      }
      var part = parts[i];
      var hex = $('color-' + part).value;
      petAct('config_set', { key: 'color.' + part, value: hex }).then(function () {
        applyNext(i + 1);
      }).catch(function (e) {
        logLine('配色 ' + COLOR_LABELS[part] + ' 失败：' + e.message);
        applyNext(i + 1);
      });
    })(0);
  });
  $('reset-colors').addEventListener('click', function () {
    dirtyColors = false;
    pollPet();
  });

  $('apply-roam').addEventListener('click', function () {
    var ids = ['ra-x', 'ra-y', 'ra-w', 'ra-h'];
    var rect = [];
    for (var i = 0; i < ids.length; i++) {
      var v = Number($(ids[i]).value);
      if (!isFinite(v)) {
        logLine('漫游范围：x / y / 宽 / 高 都要填数字');
        return;
      }
      rect.push(v);
    }
    petAct('config_set', { key: 'roam_area', value: rect }).then(function () {
      logLine('漫游范围：' + rect.join(', '));
      setTimeout(pollPet, 500);
    }).catch(function (e) {
      logLine('漫游范围设置失败：' + e.message);
    });
  });
  $('clear-roam').addEventListener('click', function () {
    petAct('config_set', { key: 'roam_area', value: null }).then(function () {
      logLine('漫游范围已清除（全部屏幕）');
      setTimeout(pollPet, 500);
    }).catch(function (e) {
      logLine('漫游范围清除失败：' + e.message);
    });
  });

  $('apply-hotkey').addEventListener('click', function () {
    var v = $('console-hotkey').value.trim();
    if (!v) { logLine('热键：先填一个键位（如 Ctrl+Alt+P）'); return; }
    petAct('config_set', { key: 'console_hotkey', value: v }).then(function () {
      /* 被拒仍 ok:true（只发 toast）——回读核对注册结果 */
      return petQuery('state');
    }).then(function (s) {
      var h = (s && s.hotkey) || {};
      var hint = h.ok === true
        ? ('已生效：' + (h.now || v))
        : ('注册失败，当前生效：' + (h.now || '不可用'));
      setText('hotkey-hint', hint);
      logLine('热键：' + hint);
    }).catch(function (e) {
      logLine('热键设置失败：' + e.message);
    });
  });

  function sendSay() {
    var t = $('say-text').value.trim();
    if (!t) return;
    petAct('say', { text: t }).then(function (r) {
      logLine('说话：' + summarize(r));
    }).catch(function (e) {
      logLine('说话失败：' + e.message);
    });
    $('say-text').value = '';
  }
  $('say-send').addEventListener('click', sendSay);
  $('say-text').addEventListener('keydown', function (ev) {
    if (ev.key === 'Enter') sendSay();
  });

  document.querySelectorAll('[data-act]').forEach(function (btn) {
    btn.addEventListener('click', function () {
      var name = btn.getAttribute('data-act');
      petAct(name, {}).then(function (r) {
        logLine(btn.textContent + '：' + summarize(r));
      }).catch(function (e) {
        logLine(btn.textContent + ' 失败：' + e.message);
      });
    });
  });
  document.querySelectorAll('[data-pose]').forEach(function (btn) {
    btn.addEventListener('click', function () {
      var name = btn.getAttribute('data-pose');
      petAct('pose', { name: name }).then(function (r) {
        logLine(btn.textContent + '：' + summarize(r));
      }).catch(function (e) {
        logLine(btn.textContent + ' 失败：' + e.message);
      });
    });
  });
  document.querySelectorAll('[data-emote]').forEach(function (btn) {
    btn.addEventListener('click', function () {
      var kind = btn.getAttribute('data-emote');
      petAct('emote', { kind: kind }).then(function (r) {
        logLine(btn.textContent + '：' + summarize(r));
      }).catch(function (e) {
        logLine(btn.textContent + ' 失败：' + e.message);
      });
    });
  });

  $('launch').addEventListener('click', function () {
    nativeCall('launch', {}).then(function (r) {
      logLine('唤出桌宠：' + summarize(r));
      setTimeout(poll, 1500);
    }).catch(function (e) {
      logLine('唤出失败：' + e.message);
    });
  });
  $('quit').addEventListener('click', function () {
    nativeCall('quit', {}).then(function (r) {
      logLine('关闭桌宠：' + summarize(r));
      setTimeout(poll, 1500);
    }).catch(function (e) {
      logLine('关闭失败：' + e.message);
    });
  });

  /* 「随网关启动自动拉起」：壳面工具 auto_start（写壳配置不走桌宠——
   * 监督器停着也能切）。改动立即保存，下次网关启动生效。 */
  var autoStartEl = $('sw-auto_start');
  autoStartEl.addEventListener('change', function () {
    var want = autoStartEl.checked;
    pendingAutoStart = true;
    nativeCall('auto_start', { enabled: want }).then(function (r) {
      logLine('随网关启动自动拉起：' + (want ? '已开启' : '已关闭')
        + (r && typeof r.note === 'string' ? '——' + r.note : ''));
      setTimeout(function () { pendingAutoStart = false; poll(); }, 700);
    }).catch(function (e) {
      pendingAutoStart = false;
      logLine('自动拉起设置失败：' + e.message);
      setTimeout(poll, 300);
    });
  });

  /* ---------- 配色输入格子（运行时构建） ---------- */
  COLOR_PARTS.forEach(function (part) {
    var wrap = document.createElement('label');
    wrap.className = 'color-cell';
    var input = document.createElement('input');
    input.type = 'color';
    input.id = 'color-' + part;
    var cap = document.createElement('span');
    cap.textContent = COLOR_LABELS[part];
    wrap.appendChild(input);
    wrap.appendChild(cap);
    $('color-grid').appendChild(wrap);
    input.addEventListener('input', function () { dirtyColors = true; });
  });

  /* ---------- 启动握手 ---------- */
  startHandshake();
})();
