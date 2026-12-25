# 桌宠示例人设（persona 四件套）

`desktoppet/` 是桌宠专属 loop 的示例人设「小柚」：`IDENTITY.md` / `SOUL.md` /
`USER.md` / `AGENT.md` 四件齐全（`PERSONA_REQUIRED_FILES` 口径）。把整个目录
拷到 gateway 进程可达的位置（如 `<workspace>/personas/desktoppet/`），再把
`channels.desktoppet.persona_dir` 设为该目录的路径，即启用 L1 专属 loop
（目录缺失或缺件 = 诚实降级主 loop 口吻）。部署者可按自己的偏好改写这四个文件。

## 为什么不放在 `nemesisbot/workspace/personas/` 下

那个目录是**内置人格超市的公共目录源**，每个子目录都必须是完整超市人格
（`raw.md` 创作真相源 + 转换管线生成的 `PERSONA.json` / `IDENTITY.md` /
`SOUL.md` / `AGENT.md` / `TOOLS.md`；漂移锁
`builtin_persona_files_match_conversion_pipeline` 守此口径）：

- 本目录是手写的 ContextBuilder 身份装配根（四件套），不是转换管线的产物，
  放进去必红漂移锁；
- 已发布客户端经 live 臂直接陈列该 GitHub 目录下的全部子目录——多出一个非
  人格目录，老客户端的内置人格页就多一张预览/安装必败的坏卡；
- `personas/` 整棵子树被 onboard 提取排除（`EXTRACT_EXCLUDED_ENTRIES`），
  放在那里也不会随工作区模板送达用户。

要让人设进超市（用户可搜可装），按超市口径补 `raw.md`、跑生成闸
（`NEMESIS_GEN_BUILTIN=1`）重新生成五件，再整目录迁回。
