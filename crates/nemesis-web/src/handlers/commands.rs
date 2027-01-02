//! 自定义 slash 命令表管理（`config.commands.json`）。
//!
//! Dashboard「命令」页（CommandsView）的 CRUD 后端：`commands.list` 读全表、
//! `commands.save` 整表原子保存（tmp+rename）。AgentLoop 侧经 mtime 热重载
//! 同一份文件（`rewrite_custom_command`），无需重启 Bot。
//!
//! 校验（保存时）：name 非空 / 无空白 / 唯一；prompt 非空。`argument_hint`
//! 可空。`$ARGUMENTS` 占位符由 AgentLoop 改写时替换，此处不校验。

use crate::ws_router::{ModuleHandler, RequestContext};
use nemesis_config::{CommandEntry, CommandsConfig, load_commands_config, save_commands_config};
use nemesis_path::resolve_commands_config_path_in_workspace;
use std::path::{Path, PathBuf};

/// 内置命令的展示元数据（描述 / 参数提示）。**名称**的统一定义在
/// `nemesis_types::constants::BUILTIN_SLASH_COMMANDS`；这里只是 UI 标签表，
/// 未知名兜底「内置命令」（清单扩了没改这里也不会崩）。
fn builtin_display_meta(name: &str) -> (&'static str, &'static str) {
    match name {
        "help" => ("显示帮助", ""),
        "model" => ("查看/切换模型", "[alias]"),
        "show" => ("显示状态", "[model|channel|agents]"),
        "list" => ("列出资源", "[tools|models|channels|agents]"),
        "switch" => ("切换目标", "[model|channel] to <name>"),
        "compact" => ("压缩会话上下文", ""),
        "clear" => ("清空会话历史", ""),
        "undo" => ("撤销上一轮（对话截断+文件还原）", ""),
        "plan" => ("计划模式（停用文件修改）", ""),
        "build" => ("切回构建模式", ""),
        // BUG-20261118-093：gate 短路臂补入清单后同步补 UI 标签。
        "approve" => ("审批卡回执：同意", "<id>"),
        "deny" => ("审批卡回执：拒绝", "<id>"),
        "discipline" => ("纪律模式切换（本会话）", "[on|off [理由]]"),
        // （2027-01-02 历史消息选择器）清单扩项同步补 UI 标签。
        "history" => ("历史消息列表（选择旧消息重发）", ""),
        _ => ("内置命令", ""),
    }
}

pub struct CommandsHandler;

impl Default for CommandsHandler {
    fn default() -> Self {
        Self::new()
    }
}

impl CommandsHandler {
    pub fn new() -> Self {
        Self
    }

    fn config_path(&self, workspace: &str) -> PathBuf {
        resolve_commands_config_path_in_workspace(Path::new(workspace))
    }

    /// config.commands.json RMW 事务唯一入口——写串行锁在函数内取得，罩
    /// 「load → 闭包改 → 落盘」全程；闭包返回 Err 不落盘（abort 语义）。
    /// 纪律：闭包内不得再调任何 update_* / config_write_lock（非重入死锁）。
    /// （同类横扫七期补网，。）
    fn update_commands_config<T>(
        &self,
        workspace: &str,
        f: impl FnOnce(&mut nemesis_config::CommandsConfig) -> Result<T, String>,
    ) -> Result<T, String> {
        let _serial = nemesis_config::config_write_lock();
        let mut cfg = load_commands_config(&self.config_path(workspace));
        let out = f(&mut cfg)?;
        save_commands_config(&self.config_path(workspace), &cfg)?;
        Ok(out)
    }

    fn commands_list(&self, workspace: &str) -> Result<serde_json::Value, String> {
        let cfg = load_commands_config(&self.config_path(workspace));
        // （devtool-upgrade）：内置命令名随清单下发（统一定义 =
        // nemesis_types::constants:BUILTIN_SLASH_COMMANDS，与 AgentLoop 改写
        // 跳过名单同源）；这里只补 UI 展示元数据（描述/参数提示是标签不是
        // 行为）。前端补全菜单把 builtins 并进菜单数据源。
        let builtins: Vec<serde_json::Value> = nemesis_types::constants::BUILTIN_SLASH_COMMANDS
            .iter()
            .map(|name| {
                let (description, argument_hint) = builtin_display_meta(name);
                serde_json::json!({
                    "name": name,
                    "description": description,
                    "argument_hint": argument_hint,
                })
            })
            .collect();
        Ok(serde_json::json!({
            "commands": cfg.commands,
            "total": cfg.commands.len(),
            "builtins": builtins,
        }))
    }

    fn commands_save(
        &self,
        workspace: &str,
        commands: Vec<CommandEntry>,
    ) -> Result<serde_json::Value, String> {
        // 校验：name 非空/无空白/唯一；prompt 非空。错误带序号定位。
        let mut seen = std::collections::HashSet::new();
        for (i, c) in commands.iter().enumerate() {
            let at = format!("第 {} 条", i + 1);
            let name = c.name.trim();
            if name.is_empty() {
                return Err(format!("{at}：命令名称不能为空"));
            }
            if name.split_whitespace().count() != 1 {
                return Err(format!("{at}：命令名称不能包含空格（{name:?}）"));
            }
            if !seen.insert(name.to_string()) {
                return Err(format!("{at}：命令名称重复（/{name}）"));
            }
            if c.prompt.trim().is_empty() {
                return Err(format!("{at}（/{name}）：命令提示词不能为空"));
            }
        }

        // 校验通过后整表替换（锁在 update_commands_config 内，与 config.json
        // 编辑臂同基准：UI 整档快照回存也进 config 家族锁）。
        let total = self.update_commands_config(workspace, |cfg| {
            *cfg = CommandsConfig { commands };
            Ok(cfg.commands.len())
        })?;
        Ok(serde_json::json!({
            "saved": true,
            "total": total,
        }))
    }
}

#[async_trait::async_trait]
impl ModuleHandler for CommandsHandler {
    fn module_name(&self) -> &str {
        "commands"
    }

    fn commands(&self) -> &'static [&'static str] {
        &["list", "save"]
    }

    async fn handle_cmd(
        &self,
        cmd: &str,
        data: Option<serde_json::Value>,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let workspace = crate::handlers::require_workspace(ctx)?;

        match cmd {
            // 路由按 module_name 分发后 cmd 是裸名（模块前缀已被剥掉）——
            // 不要写成 "commands.list"（曾因此 100% 未知命令）。
            "list" => Ok(Some(self.commands_list(workspace)?)),
            "save" => {
                let data = data.ok_or("missing data")?;
                let commands: Vec<CommandEntry> = serde_json::from_value(
                    data.get("commands")
                        .cloned()
                        .unwrap_or(serde_json::json!([])),
                )
                .map_err(|e| format!("invalid commands payload: {e}"))?;
                Ok(Some(self.commands_save(workspace, commands)?))
            }
            _ => Err(format!("unknown command: commands.{}", cmd)),
        }
    }
}

#[cfg(test)]
mod tests;
