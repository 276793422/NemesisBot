"""NemesisBot subprocess client (H6 / U17, minimal version).

Protocol (verified against nemesis-web sources — no explicit "done" frame
exists; the Vue frontend treats an assistant `chat/receive` frame as turn
completion, with a watchdog resync as backstop):
  - send:    {"type":"message","module":"chat","cmd":"send",
              "data":{"content":"..."}}
  - receive: {"type":"message","module":"chat","cmd":"receive",
              "data":{"role":"assistant","content":"..."}}
  - error:   {"type":"system","module":"error","cmd":"notify",
              "data":{"content":"..."}}

Endpoint (fixed 2026-08-22 review round 5): the chat protocol lives on the
WEB SERVER's /ws route (nemesis-web server.rs + websocket_handler.rs), not
on the standalone WebSocketChannel (port 49001, which speaks a different
{type, content} protocol). The web /ws port and auth token are read from
the workspace config; the real bound port (when config asks for 0/dynamic
or the bind differs) comes from <workspace>/state/gateway.json which the
gateway rewrites after bind.

Known limitations (minimal version, per goal):
  - single conversation (no session_id switching)
  - no media
  - send() blocks until the assistant receive frame or the timeout
"""

from __future__ import annotations

import asyncio
import json
import os
import shutil
import signal
import subprocess
import time
import uuid
from pathlib import Path
from typing import Optional

import websockets


class NemesisBotError(RuntimeError):
    """Raised on lifecycle or protocol errors."""


DEFAULT_WEB_PORT = 49000
DEFAULT_TIMEOUT = 300.0
DEFAULT_HEALTH_PORT = 18790


def _read_ws_endpoint(workspace: Path, fallback_port: int) -> tuple[int, str, int]:
    """Resolve the web-server /ws endpoint + health port for a `--local`
    workspace.

    Reads <workspace>/.nemesisbot/config.json for channels.web.port,
    auth_token and gateway.port (the health server's port — per-workspace,
    NOT a machine constant: other gateways may already own the default
    18790), then prefers the gateway's post-bind report in
    <workspace>/.nemesisbot/workspace/state/gateway.json (real bound web
    port) when present and reachable-looking.

    Returns (web_port, auth_token, health_port).
    """
    port = fallback_port
    token = ""
    health_port = DEFAULT_HEALTH_PORT
    cfg_path = workspace / ".nemesisbot" / "config.json"
    try:
        with open(cfg_path, encoding="utf-8") as f:
            cfg = json.load(f)
        web = (cfg.get("channels") or {}).get("web") or {}
        port = int(web.get("port") or fallback_port)
        token = str(web.get("auth_token") or "")
        gateway = cfg.get("gateway") or {}
        health_port = int(gateway.get("port") or DEFAULT_HEALTH_PORT)
    except (OSError, ValueError):
        pass  # not onboarded yet / unparsable — fall back to defaults
    state_path = workspace / ".nemesisbot" / "workspace" / "state" / "gateway.json"
    try:
        with open(state_path, encoding="utf-8") as f:
            state = json.load(f)
        real = int(state.get("web_port") or 0)
        if real > 0:
            port = real
    except (OSError, ValueError):
        pass
    return port, token, health_port


def _find_binary(explicit: Optional[str] = None) -> str:
    """Locate nemesisbot(.exe): explicit path first, then NEMESISBOT_BIN
    env, then PATH.

    BUG-20261203-040：NEMESISBOT_BIN env 解析与测试套件 `_binary_available`
    同源化——此前 skipif 认 env、本函数不认，env 在场时 e2e 测试不 skip
    却在实跑解析时必红（skip 条件与执行条件不同源）。env 设了但路径不
    存在 = 诚实报错（env 是显式意志，不静默回落 PATH）。
    """
    if explicit:
        p = Path(explicit)
        if not p.exists():
            raise NemesisBotError(f"binary not found: {explicit}")
        return str(p)
    env = os.environ.get("NEMESISBOT_BIN")
    if env:
        p = Path(env)
        if not p.exists():
            raise NemesisBotError(f"NEMESISBOT_BIN set but binary not found: {env}")
        return str(p)
    name = "nemesisbot.exe" if os.name == "nt" else "nemesisbot"
    found = shutil.which(name)
    if not found:
        raise NemesisBotError(
            f"{name} not found on PATH — pass binary=... to NemesisBot()"
        )
    return found


class NemesisBot:
    """Own a `nemesisbot --local gateway` subprocess and chat with it.

    Context-manager recommended::

        with NemesisBot(workspace="./bot") as bot:
            print(bot.send("hello"))

    The subprocess is spawned WITHOUT a new window (creationflags on
    Windows per the project's background-process discipline) and its whole
    process tree is terminated on stop().
    """

    def __init__(
        self,
        workspace: str,
        binary: Optional[str] = None,
        ws_port: Optional[int] = None,
        startup_timeout: float = 60.0,
    ):
        self.workspace = Path(workspace).resolve()
        self.workspace.mkdir(parents=True, exist_ok=True)
        self._binary_arg = binary
        self.binary: Optional[str] = None  # resolved at start()
        self._ws_port_override = ws_port
        self.ws_port = ws_port or DEFAULT_WEB_PORT  # re-resolved at start()
        self.auth_token: str = ""
        self.startup_timeout = startup_timeout
        self._proc: Optional[subprocess.Popen] = None
        # Health port for THIS workspace (per-config gateway.port). Resolved
        # at start(); NOT a machine constant — another gateway may already
        # own the default 18790, which would false-positive the probe.
        self._health_port = DEFAULT_HEALTH_PORT

    # -- lifecycle ---------------------------------------------------------

    def start(self) -> None:
        """Spawn the gateway and wait for its health endpoint."""
        if self._proc is not None:
            raise NemesisBotError("already started")
        self.binary = _find_binary(self._binary_arg)
        creationflags = 0
        if os.name == "nt":
            # CREATE_NO_WINDOW: never open a console window (project rule).
            creationflags = subprocess.CREATE_NO_WINDOW  # type: ignore[attr-defined]
        log_path = self.workspace / "sdk_gateway.log"
        log_f = open(log_path, "ab")
        try:
            self._proc = subprocess.Popen(
                [self.binary, "--local", "gateway"],
                cwd=str(self.workspace),
                stdout=log_f,
                stderr=log_f,
                creationflags=creationflags,
            )
        finally:
            log_f.close()
        # Read the workspace config BEFORE the health probe: the health
        # port is per-workspace (config gateway.port), and probing the
        # default would happily succeed against some OTHER machine-local
        # gateway. gateway.json's real bound web port is re-read after the
        # gateway is up.
        if self._ws_port_override is None:
            self.ws_port, self.auth_token, self._health_port = _read_ws_endpoint(
                self.workspace, DEFAULT_WEB_PORT
            )
        else:
            _, self.auth_token, self._health_port = _read_ws_endpoint(
                self.workspace, self.ws_port
            )
            self.ws_port = self._ws_port_override
        self._wait_healthy()
        # Re-resolve once healthy: gateway.json (post-bind real web port)
        # only exists once the gateway is up.
        if self._ws_port_override is None:
            self.ws_port, self.auth_token, self._health_port = _read_ws_endpoint(
                self.workspace, DEFAULT_WEB_PORT
            )

    def _wait_healthy(self) -> None:
        import urllib.request

        deadline = time.monotonic() + self.startup_timeout
        url = f"http://127.0.0.1:{self._health_port}/health"
        last_err: Optional[Exception] = None
        while time.monotonic() < deadline:
            if self._proc and self._proc.poll() is not None:
                raise NemesisBotError(
                    f"gateway exited early (code {self._proc.returncode}); "
                    f"see {self.workspace / 'sdk_gateway.log'}"
                )
            try:
                with urllib.request.urlopen(url, timeout=2) as resp:
                    if resp.status == 200:
                        return
            except Exception as e:  # noqa: BLE001 — probe loop
                last_err = e
            time.sleep(0.5)
        raise NemesisBotError(
            f"gateway not healthy within {self.startup_timeout}s: {last_err}"
        )

    def stop(self) -> None:
        """Terminate the subprocess tree."""
        # WS 连接由 send() 的局部 `async with websockets.connect` 管理（每轮
        # 开关），实例上无可关连接——BUG-20261203-040 顺手清理恒假分支
        # （旧 self._ws 从未被赋值，close 分支永不可达）。
        if self._proc is None:
            return
        if os.name == "nt":
            # Kill the tree (gateway spawns children).
            subprocess.run(
                ["taskkill", "/PID", str(self._proc.pid), "/T", "/F"],
                capture_output=True,
                creationflags=subprocess.CREATE_NO_WINDOW,
            )
        else:
            self._proc.send_signal(signal.SIGTERM)
            try:
                self._proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self._proc.kill()
        self._proc = None

    def __enter__(self) -> "NemesisBot":
        self.start()
        return self

    def __exit__(self, *exc) -> None:
        self.stop()

    def turn(self, prompt: str, timeout: float = DEFAULT_TIMEOUT) -> str:
        """One-shot synchronous turn (U17): the 3-line entry point.

        Starts the gateway if this instance doesn't already own a running
        one, sends one prompt, blocks for the assistant's reply frame
        (same completion semantics + timeout watchdog as :meth:`send`),
        and stops the gateway again only if this call started it. When the
        instance was already started (context manager / explicit
        :meth:`start`), the gateway stays up for further turns::

            bot = NemesisBot(workspace="./mybot")
            print(bot.turn("List the files in this directory."))
        """
        owned = self._proc is None
        if owned:
            self.start()
        try:
            return self.send(prompt, timeout)
        finally:
            if owned:
                self.stop()

    # -- chat ----------------------------------------------------------------

    def send(self, prompt: str, timeout: float = DEFAULT_TIMEOUT) -> str:
        """Send one turn; block for the assistant's reply frame.

        Completion detection mirrors the Vue frontend: an assistant
        `chat/receive` frame completes the turn (the protocol has no
        explicit done frame). `system/error` frames raise.
        """
        return asyncio.run(self._send_async(prompt, timeout))

    async def _send_async(self, prompt: str, timeout: float) -> str:
        # S26 首帧认证：URL 恒净（query token 载体已退役），连接后先发
        # auth 帧，等服务端 auth_ok 才发业务帧（auth_err / 断开 / 超时均
        # 报错）。空 token 发裸 {"type":"auth"}（引导态形态）。
        uri = f"ws://127.0.0.1:{self.ws_port}/ws"
        # 无锚拒绝守卫配套（2026-12-04 legacy 大桶根修）：服务端已拒绝不带
        # session_id 的 chat.send——每实例一个稳定 sid（docstring「single
        # conversation」语义保留：同实例多轮对话共享同一会话）。
        if not getattr(self, "_chat_session_id", None):
            self._chat_session_id = f"sdk-{os.getpid()}-{uuid.uuid4().hex[:8]}"
        async with websockets.connect(uri, open_timeout=10) as ws:
            auth_frame: dict = {"type": "auth"}
            if self.auth_token:
                auth_frame["token"] = self.auth_token
            await ws.send(json.dumps(auth_frame))
            auth_deadline = asyncio.get_running_loop().time() + 10.0
            while True:
                remaining = auth_deadline - asyncio.get_running_loop().time()
                if remaining <= 0:
                    raise NemesisBotError("auth handshake timed out after 10s")
                try:
                    raw = await asyncio.wait_for(ws.recv(), timeout=remaining)
                except asyncio.TimeoutError:
                    raise NemesisBotError("auth handshake timed out after 10s") from None
                frame = json.loads(raw)
                if frame.get("type") == "auth_ok":
                    break
                if frame.get("type") == "auth_err":
                    raise NemesisBotError("authentication rejected")
                # 认证窗口抢跑的其它帧：跳过
            send_frame = {
                "type": "message",
                "module": "chat",
                "cmd": "send",
                "data": {"content": prompt, "session_id": self._chat_session_id},
            }
            await ws.send(json.dumps(send_frame))
            # BUG-20261129-041：timeout 是「等到助手回复」的整轮上限，不是
            # 单帧不活跃窗口。gateway 会向 /ws 连接推 tool_event / chat_dirty
            # 等 push 帧（M1a 事件基建向全部活房间扇出）——逐帧重置计时会让
            # 长任务（每帧间隔 < timeout、总时长 > timeout）永远等不到超时。
            # 整轮 deadline：每帧只等剩余时间，到点诚实超时。
            deadline = asyncio.get_running_loop().time() + timeout
            while True:
                remaining = deadline - asyncio.get_running_loop().time()
                if remaining <= 0:
                    raise NemesisBotError(
                        f"no assistant reply within {timeout}s"
                    )
                try:
                    raw = await asyncio.wait_for(ws.recv(), timeout=remaining)
                except asyncio.TimeoutError:
                    raise NemesisBotError(
                        f"no assistant reply within {timeout}s"
                    ) from None
                frame = json.loads(raw)
                if (
                    frame.get("type") == "message"
                    and frame.get("module") == "chat"
                    and frame.get("cmd") == "receive"
                ):
                    data = frame.get("data") or {}
                    if data.get("role") == "assistant":
                        return data.get("content") or ""
                if (
                    frame.get("type") == "system"
                    and frame.get("module") == "error"
                ):
                    data = frame.get("data") or {}
                    raise NemesisBotError(
                        data.get("content") or "server error frame"
                    )
