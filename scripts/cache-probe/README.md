# cache-probe — GLM 端点缓存命中受控 A/B 工具

用途：对同一对话脚本在两个纯净 home 上分别驱动基线/修复二进制串行跑多轮对话，经本地 MITM 代理全量抓包，分析缓存命中率。方法与结果解读见 `docs/REPORT/2026-12-14_缓存命中修复与30轮受控AB验证报告.md` §五。

## 文件

| 文件 | 作用 |
|------|------|
| `mitm.mjs` | 转发代理 127.0.0.1:15722 → 192.168.1.104:15721；每调用落 `meta_N`（ts/status/ms）+ `req_N`（含 cache_control）+ `resp_N`（含 usage）到 wire 目录 |
| `drive_ab.mjs` | 短对话驱动（默认 8 轮，`ROUNDS_OUT` 可改），env `WS_URL` 指网关 |
| `drive_ab30.mjs` | 30 轮长对话驱动（问答/工具/长思考/闲聊混合；`EXPECTED_ROUNDS` 校验轮数，不符 exit 1） |
| `run_ab.sh` | 场景编排：重置 home/wire → 起 gateway(41400) → node 驱动 → 停 gateway → 轮数校验 → wire 归档为 `wire_<tag>`。用法 `bash run_ab.sh <tag> <binary> <home>`，env `DRIVE_SCRIPT`/`EXPECTED_ROUNDS` |
| `analyze.mjs` | 逐调用分析 wire 目录：in/cr、命中率、cr=0 全量 miss、单调性回退检测 |

## 典型流程

```bash
# 终端 A：先起 MITM
node mitm.mjs
# 终端 B：跑一个臂
DRIVE_SCRIPT=./drive_ab30.mjs EXPECTED_ROUNDS=30 bash run_ab.sh B30 ./nemesisbot_fixed.exe C:/AI/NB-rt/cache-ab/fixed-home
# 分析
node analyze.mjs <wire 目录>
```

注意：环境不带记忆存储类输入（「帮我记一下」类消息在该 GLM 端点稳定挂死 >4 分钟，已避开）；104 账号限流（1302）时 gateway 自动退避，可能撞驱动脚本单轮超时——限流窗口消退后重试即可。
