"""Tests for the NemesisBot Python SDK.

The end-to-end test is marked `requires_binary` and SKIPS unless a real
nemesisbot binary is locatable (PATH or NEMESISBOT_BIN env) — CI does not
install Python, so this suite never runs under cargo.
"""

import json
import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from nemesisbot.client import (  # noqa: E402
    DEFAULT_WEB_PORT,
    NemesisBot,
    NemesisBotError,
    _find_binary,
    _read_ws_endpoint,
)


def _binary_available() -> bool:
    """与实跑解析同源（BUG-20261203-040）：直接问 `_find_binary`——此前
    本函数自己认 NEMESISBOT_BIN env、`_find_binary` 不认，skip 条件与执行
    条件不同源，env 在场时 e2e 不 skip 却必红。"""
    try:
        _find_binary()
        return True
    except NemesisBotError:
        return False


def test_find_binary_explicit_missing_raises():
    with pytest.raises(NemesisBotError):
        _find_binary("/nonexistent/path/nemesisbot")


def test_workspace_created(tmp_path):
    ws = tmp_path / "sub" / "ws"
    bot = NemesisBot(workspace=str(ws))
    assert (ws).exists()


def test_read_ws_endpoint_from_config(tmp_path):
    """Port+token come from <ws>/.nemesisbot/config.json; gateway.json
    post-bind port wins when present; gateway.port drives the health probe
    (per-workspace, not the 18790 machine default)."""
    ws = tmp_path
    cfg_dir = ws / ".nemesisbot"
    cfg_dir.mkdir()
    (cfg_dir / "config.json").write_text(
        json.dumps(
            {
                "channels": {"web": {"port": 51234, "auth_token": "tok123"}},
                "gateway": {"port": 51999},
            }
        ),
        encoding="utf-8",
    )
    port, token, health = _read_ws_endpoint(ws, DEFAULT_WEB_PORT)
    assert port == 51234
    assert token == "tok123"
    assert health == 51999
    # post-bind state overrides the configured web port (health stays put)
    state_dir = cfg_dir / "workspace" / "state"
    state_dir.mkdir(parents=True)
    (state_dir / "gateway.json").write_text(
        json.dumps({"pid": 1, "web_port": 51240}), encoding="utf-8"
    )
    port, token, health = _read_ws_endpoint(ws, DEFAULT_WEB_PORT)
    assert port == 51240
    assert token == "tok123"
    assert health == 51999


def test_read_ws_endpoint_defaults_when_missing(tmp_path):
    port, token, health = _read_ws_endpoint(tmp_path, DEFAULT_WEB_PORT)
    assert port == DEFAULT_WEB_PORT
    assert token == ""
    assert health == 18790


def test_turn_missing_binary_raises_before_start(tmp_path):
    """turn() validates the binary up front — no gateway spawn attempt."""
    bot = NemesisBot(workspace=str(tmp_path), binary="/nonexistent/nemesisbot")
    with pytest.raises(NemesisBotError):
        bot.turn("hello")
    assert bot._proc is None  # nothing started, nothing to clean up


def test_send_timeout_is_turn_wide_not_per_frame(tmp_path, monkeypatch):
    """BUG-20261129-041: send() 的 timeout 必须是「等到助手回复」的整轮上限。

    gateway 会向 /ws 连接推 tool_event / chat_dirty 等 push 帧（M1a 事件
    基建向全部活房间扇出）。逐帧重置计时（旧实现 asyncio.wait_for 每
    recv 一次都给满 timeout）会让长任务（每帧间隔 < timeout、总时长
    > timeout）永远等不到超时，违背 send/turn docstring 三处
    "blocks until the assistant receive frame or the timeout" 的契约。

    红证形态：fake ws 持续每 50ms 吐一个 push 帧、永不吐 assistant
    receive，timeout=0.5s。修复前内层循环逐帧重置 → 卡死直到外层 3s
    护栏以 asyncio.TimeoutError 爆掉（≠ NemesisBotError → 测试失败）；
    修复后整轮 deadline 到点抛 NemesisBotError → 被捕获。
    """
    import asyncio
    import types

    class _FakeWs:
        def __init__(self):
            self._authed = False

        async def send(self, raw):
            pass

        async def recv(self):
            # S26 首帧认证握手（BUG-20261203-040）：client 发 auth 帧后的
            # 第一帧必须是 auth_ok——此前 fake 缺握手应答，auth 循环把 push
            # 帧当「抢跑帧」跳过直到 10s auth 超时 > 外层 3s 护栏，回归锁
            # 自身恒红（pytest.fail 误报 BUG-041 回归）。auth 后进入 push
            # 帧泵（BUG-041 红证形态不变：恒有帧、永无 assistant receive）。
            await asyncio.sleep(0.05)
            if not self._authed:
                self._authed = True
                return json.dumps({"type": "auth_ok"})
            return json.dumps({"type": "push", "cmd": "tool_event", "data": {}})

        async def close(self):
            pass

        async def __aenter__(self):
            return self

        async def __aexit__(self, *exc):
            return False

    def _fake_connect(uri, open_timeout=None, **kw):
        return _FakeWs()

    import nemesisbot.client as client_mod

    monkeypatch.setattr(
        client_mod, "websockets", types.SimpleNamespace(connect=_fake_connect)
    )

    bot = NemesisBot(workspace=str(tmp_path))
    outer = asyncio.TimeoutError  # 修复前的失败形态（护栏爆掉 ≠ 预期异常）

    async def _run():
        # 外层护栏：旧实现会卡死在内层循环，3s 后爆 asyncio.TimeoutError；
        # 新实现内层 0.5s 整轮 deadline 先抛 NemesisBotError。
        return await asyncio.wait_for(bot._send_async("hello", 0.5), timeout=3.0)

    try:
        with pytest.raises(NemesisBotError):
            asyncio.run(_run())
    except outer as e:  # noqa: F841 — 旧实现形态：内层永不超时
        pytest.fail(
            "BUG-20261129-041: send() timeout 被逐帧重置，3s 护栏超时爆掉"
            "（asyncio.TimeoutError ≠ NemesisBotError）——长任务永不超时"
        )


@pytest.mark.skipif(not _binary_available(), reason="requires nemesisbot binary")
def test_end_to_end_send(tmp_path):
    """Real run: spawn gateway in a temp workspace, one turn, stop.

    Workspace is self-bootstrapped by the gateway（空目录 onboard-on-start，
    BUG-20261203-040 实机实证）. With no model configured the gateway
    replies with an error text as the assistant frame — the assertions
    still verify the full SDK↔gateway chain (config resolve, spawn,
    health, WS auth handshake, send, reply frame, taskkill stop).
    Model-backed semantics live in the TestAIServer-driven suites
    (test-harness family), not here.
    """
    import time

    bot = NemesisBot(workspace=str(tmp_path))
    bot.start()
    try:
        reply = bot.send("Reply with exactly: OK", timeout=120)
        assert isinstance(reply, str)
        assert len(reply) > 0
    finally:
        bot.stop()
    # Process tree gone (Windows taskkill /T).
    time.sleep(0.5)
    assert bot._proc is None


@pytest.mark.skipif(not _binary_available(), reason="requires nemesisbot binary")
def test_end_to_end_turn_owns_lifecycle(tmp_path):
    """Real run through the 3-line entry point: turn() starts the gateway
    when not running and stops it afterwards (self-bootstrapped workspace,
    same no-model semantics as test_end_to_end_send — see BUG-20261203-040)."""
    import time

    bot = NemesisBot(workspace=str(tmp_path))
    reply = bot.turn("Reply with exactly: OK", timeout=120)
    assert isinstance(reply, str)
    assert len(reply) > 0
    # turn() owned the gateway → it must have stopped it again.
    assert bot._proc is None
