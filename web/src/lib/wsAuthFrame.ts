// S26 WS 首帧 auth 帧构造（单一真相源）。
//
// wire 协议服务端真相源 = nemesis_utils::ws_first_auth（crates/nemesis-utils）：
// 连接建立后客户端必须先发一条文本帧 `{"type":"auth",...}`，服务端校验通过
// 回 `{"type":"auth_ok"}` 后业务会话才开始。所有 WS 面（主 /ws、/ws/pty、
// /ws/vm-display、WebSocketChannel）共用该协议，前端所有连接点统一从这里
// 构造 auth 帧——禁止再手搓 JSON.stringify({ type: 'auth', ... })。
//
// 形态：
// - dashboard：`{"type":"auth","token":"..."}`；token 空/缺省 = 引导态裸帧
//   `{"type":"auth"}`（与 `{"type":"auth","token":""}` 服务端语义等价，
//   裸帧是协议文档记载的引导态形态）。
// - workflow-chat（standalone 页）：`{"type":"auth","workflow_chat":"<index>",
//   "pwd":"..."}`（仅主 /ws 消费）。

export function buildAuthFrame(
  token?: string | null,
  extraAuth?: Record<string, string>,
): string {
  const body: Record<string, string> = { type: 'auth' }
  if (extraAuth && extraAuth.workflow_chat !== undefined) {
    body.workflow_chat = extraAuth.workflow_chat
    body.pwd = extraAuth.pwd ?? ''
  } else if (token) {
    body.token = token
  }
  return JSON.stringify(body)
}
