//! 本机开发环境工具链资源库配置（`config.dev_env.json`）。
//!
//! 双层真相源模型：
//! - `overrides` + `custom`：用户显式配置（路径覆盖 / 激活脚本 / 多实例首选 / 备注 / 开关 / 自定义工具），
//!   重新扫描永不覆盖有效配置；仅在锚点路径失效时由启动校验定向修复或标红。
//! - `last_scan`：最近一次本机探测快照缓存，避免每轮 LLM 请求现场拉起子进程。
//!
//! 渲染单一真相源：[`render_dev_env_section`] 同时供 Agent 运行时上下文注入与
//! Dashboard「预览 Agent 视图」调用，保证所见即所得、确定性字节稳定（不破 prompt cache）。

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::ErrorKind;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

/// 当前 schema 版本号。
pub const DEV_ENV_SCHEMA_VERSION: u32 = 1;

/// 自定义工具条目上限（防止异常大配置拖慢渲染与 IO）。
pub const MAX_CUSTOM_TOOLS: usize = 128;

/// Agent 注入段落总字符上限（超限时按优先级截断并附注记）。
pub const DEV_ENV_RENDER_MAX_CHARS: usize = 4096;

/// 单文件写盘串行锁（防止后台启动自检与前端保存并发互踩）。
static DEV_ENV_FILE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

pub fn dev_env_file_lock() -> &'static Mutex<()> {
    DEV_ENV_FILE_LOCK.get_or_init(|| Mutex::new(()))
}

/// 工具分类枚举（稳定排序与前端分组单一真相源）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DevEnvCategory {
    /// C/C++ 与原生工具链（MSVC / Windows SDK / MinGW / GCC / LLVM / Xcode CLT）
    Compilers,
    /// 构建与包管理（CMake / Ninja / Make / MSBuild / vcpkg / Conan / pkg-config）
    Build,
    /// 编程语言运行时（Rust / Go / Node / Python / JDK / .NET）
    Languages,
    /// 移动与跨端 SDK（Android SDK / Android NDK / Flutter）
    MobileSdk,
    /// 调试与系统工具（WinDbg / GDB / LLDB / Git / Docker / 7z / pwsh / WSL / curl / ssh）
    DebugSys,
    /// 用户自定义分类（归类其它非内置项）
    Other,
}

impl DevEnvCategory {
    pub fn id(self) -> &'static str {
        match self {
            Self::Compilers => "compilers",
            Self::Build => "build",
            Self::Languages => "languages",
            Self::MobileSdk => "mobile_sdk",
            Self::DebugSys => "debug_sys",
            Self::Other => "other",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Compilers => "C/C++ 与原生工具链",
            Self::Build => "构建与包管理",
            Self::Languages => "编程语言运行时",
            Self::MobileSdk => "移动与跨端 SDK",
            Self::DebugSys => "调试与系统工具",
            Self::Other => "其他自定义工具",
        }
    }

    pub fn sort_order(self) -> u8 {
        match self {
            Self::Compilers => 1,
            Self::Build => 2,
            Self::Languages => 3,
            Self::MobileSdk => 4,
            Self::DebugSys => 5,
            Self::Other => 6,
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "compilers" => Some(Self::Compilers),
            "build" => Some(Self::Build),
            "languages" => Some(Self::Languages),
            "mobile_sdk" => Some(Self::MobileSdk),
            "debug_sys" => Some(Self::DebugSys),
            "other" | "custom" => Some(Self::Other),
            _ => None,
        }
    }
}

/// 目标操作系统平台掩码（用于按当前 OS 过滤内置盘点项）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlatformScope {
    All,
    Windows,
    Unix,
    MacOs,
    Linux,
}

impl PlatformScope {
    pub fn matches_platform(self, platform: &str) -> bool {
        match self {
            Self::All => true,
            Self::Windows => platform == "windows",
            Self::Unix => platform != "windows",
            Self::MacOs => platform == "macos",
            Self::Linux => platform == "linux",
        }
    }
}

/// 当前编译平台标准名。
pub fn current_platform_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        "other"
    }
}

/// 内置盘点工具的静态规格定义。
#[derive(Debug, Clone, Copy)]
pub struct BuiltinToolSpec {
    pub id: &'static str,
    pub name: &'static str,
    pub category: DevEnvCategory,
    pub platform: PlatformScope,
    pub description: &'static str,
    /// 多实例工具标记（如 Visual Studio 2019/2022/Build Tools 并存）。
    pub multi_instance: bool,
}

/// 内置盘点清单（5 大类 29 项，按 OS 自动过滤展示与探测）。
pub const BUILTIN_CATALOG: &[BuiltinToolSpec] = &[
    // 1. C/C++ 与原生工具链
    BuiltinToolSpec {
        id: "msvc",
        name: "Visual Studio / MSVC",
        category: DevEnvCategory::Compilers,
        platform: PlatformScope::Windows,
        description: "Visual Studio 各版本与 Build Tools（cl.exe / vcvars64.bat）",
        multi_instance: true,
    },
    BuiltinToolSpec {
        id: "windows_sdk",
        name: "Windows SDK",
        category: DevEnvCategory::Compilers,
        platform: PlatformScope::Windows,
        description: "Windows 10/11 SDK 头文件与库",
        multi_instance: false,
    },
    BuiltinToolSpec {
        id: "mingw",
        name: "MinGW / MSYS2",
        category: DevEnvCategory::Compilers,
        platform: PlatformScope::Windows,
        description: "Windows GCC 工具链（MSYS2 ucrt64/mingw64/clang64 / MinGW-w64）",
        multi_instance: false,
    },
    BuiltinToolSpec {
        id: "gcc",
        name: "GCC / G++",
        category: DevEnvCategory::Compilers,
        platform: PlatformScope::Unix,
        description: "GNU C/C++ 编译器套件",
        multi_instance: false,
    },
    BuiltinToolSpec {
        id: "llvm",
        name: "LLVM / Clang",
        category: DevEnvCategory::Compilers,
        platform: PlatformScope::All,
        description: "Clang/LLVM 编译器工具链",
        multi_instance: false,
    },
    BuiltinToolSpec {
        id: "xcode_clt",
        name: "Xcode Command Line Tools",
        category: DevEnvCategory::Compilers,
        platform: PlatformScope::MacOs,
        description: "macOS 命令行编译与 SDK 工具集",
        multi_instance: false,
    },
    // 2. 构建与包管理
    BuiltinToolSpec {
        id: "cmake",
        name: "CMake",
        category: DevEnvCategory::Build,
        platform: PlatformScope::All,
        description: "跨平台 C/C++ 构建系统生成器",
        multi_instance: false,
    },
    BuiltinToolSpec {
        id: "ninja",
        name: "Ninja",
        category: DevEnvCategory::Build,
        platform: PlatformScope::All,
        description: "高速增量构建执行器",
        multi_instance: false,
    },
    BuiltinToolSpec {
        id: "make",
        name: "Make / NMake",
        category: DevEnvCategory::Build,
        platform: PlatformScope::All,
        description: "GNU Make / mingw32-make / nmake",
        multi_instance: false,
    },
    BuiltinToolSpec {
        id: "msbuild",
        name: "MSBuild",
        category: DevEnvCategory::Build,
        platform: PlatformScope::Windows,
        description: "Microsoft 构建引擎（.sln / .vcxproj / .csproj）",
        multi_instance: false,
    },
    BuiltinToolSpec {
        id: "vcpkg",
        name: "vcpkg",
        category: DevEnvCategory::Build,
        platform: PlatformScope::All,
        description: "C/C++ 包管理器（提供 CMake toolchain）",
        multi_instance: false,
    },
    BuiltinToolSpec {
        id: "conan",
        name: "Conan",
        category: DevEnvCategory::Build,
        platform: PlatformScope::All,
        description: "C/C++ 包管理器",
        multi_instance: false,
    },
    BuiltinToolSpec {
        id: "pkg_config",
        name: "pkg-config",
        category: DevEnvCategory::Build,
        platform: PlatformScope::All,
        description: "原生库编译与链接标志查询工具",
        multi_instance: false,
    },
    // 3. 编程语言运行时
    BuiltinToolSpec {
        id: "rust",
        name: "Rust (rustc / cargo)",
        category: DevEnvCategory::Languages,
        platform: PlatformScope::All,
        description: "Rust 工具链与已装交叉编译 target",
        multi_instance: false,
    },
    BuiltinToolSpec {
        id: "go",
        name: "Go",
        category: DevEnvCategory::Languages,
        platform: PlatformScope::All,
        description: "Go 语言编译器与工具链",
        multi_instance: false,
    },
    BuiltinToolSpec {
        id: "node",
        name: "Node.js (node / npm)",
        category: DevEnvCategory::Languages,
        platform: PlatformScope::All,
        description: "Node.js 运行时与 npm/pnpm 包管理",
        multi_instance: false,
    },
    BuiltinToolSpec {
        id: "python",
        name: "Python",
        category: DevEnvCategory::Languages,
        platform: PlatformScope::All,
        description: "Python 解释器（自动排除 WindowsApps 空壳存根）",
        multi_instance: false,
    },
    BuiltinToolSpec {
        id: "java",
        name: "Java JDK",
        category: DevEnvCategory::Languages,
        platform: PlatformScope::All,
        description: "Java 开发套件（javac / java / JAVA_HOME）",
        multi_instance: false,
    },
    BuiltinToolSpec {
        id: "dotnet",
        name: ".NET SDK",
        category: DevEnvCategory::Languages,
        platform: PlatformScope::All,
        description: ".NET CLI 与多版本 SDK",
        multi_instance: false,
    },
    // 4. 移动与跨端 SDK
    BuiltinToolSpec {
        id: "android_sdk",
        name: "Android SDK",
        category: DevEnvCategory::MobileSdk,
        platform: PlatformScope::All,
        description: "Android SDK 根目录、adb 与已装平台",
        multi_instance: false,
    },
    BuiltinToolSpec {
        id: "android_ndk",
        name: "Android NDK",
        category: DevEnvCategory::MobileSdk,
        platform: PlatformScope::All,
        description: "Android 原生 C/C++ 交叉编译套件",
        multi_instance: false,
    },
    BuiltinToolSpec {
        id: "flutter",
        name: "Flutter / Dart",
        category: DevEnvCategory::MobileSdk,
        platform: PlatformScope::All,
        description: "Flutter 跨端框架与 Dart SDK",
        multi_instance: false,
    },
    // 5. 调试与系统工具
    BuiltinToolSpec {
        id: "windbg",
        name: "WinDbg / CDB",
        category: DevEnvCategory::DebugSys,
        platform: PlatformScope::Windows,
        description: "Windows 调试器（重点提取命令行 cdb.exe 用于崩溃分析）",
        multi_instance: false,
    },
    BuiltinToolSpec {
        id: "gdb_lldb",
        name: "GDB / LLDB",
        category: DevEnvCategory::DebugSys,
        platform: PlatformScope::All,
        description: "原生程序调试器",
        multi_instance: false,
    },
    BuiltinToolSpec {
        id: "git",
        name: "Git",
        category: DevEnvCategory::DebugSys,
        platform: PlatformScope::All,
        description: "Git 版本控制工具",
        multi_instance: false,
    },
    BuiltinToolSpec {
        id: "docker",
        name: "Docker / Podman",
        category: DevEnvCategory::DebugSys,
        platform: PlatformScope::All,
        description: "容器运行时与构建工具",
        multi_instance: false,
    },
    BuiltinToolSpec {
        id: "seven_zip",
        name: "7-Zip",
        category: DevEnvCategory::DebugSys,
        platform: PlatformScope::Windows,
        description: "7z 命令行归档与解压工具",
        multi_instance: false,
    },
    BuiltinToolSpec {
        id: "pwsh",
        name: "PowerShell (pwsh)",
        category: DevEnvCategory::DebugSys,
        platform: PlatformScope::All,
        description: "跨平台 PowerShell 7+",
        multi_instance: false,
    },
    BuiltinToolSpec {
        id: "wsl",
        name: "WSL",
        category: DevEnvCategory::DebugSys,
        platform: PlatformScope::Windows,
        description: "Windows Subsystem for Linux 及已装发行版",
        multi_instance: false,
    },
    BuiltinToolSpec {
        id: "curl_ssh",
        name: "curl / ssh",
        category: DevEnvCategory::DebugSys,
        platform: PlatformScope::All,
        description: "常用命令行网络与远程运维工具",
        multi_instance: false,
    },
];

/// 按平台名过滤内置清单。
pub fn builtin_catalog_for_platform(platform: &str) -> Vec<&'static BuiltinToolSpec> {
    BUILTIN_CATALOG
        .iter()
        .filter(|s| s.platform.matches_platform(platform))
        .collect()
}

/// 按当前运行平台过滤内置清单。
pub fn builtin_catalog_for_current_os() -> Vec<&'static BuiltinToolSpec> {
    builtin_catalog_for_platform(current_platform_name())
}

/// 按 id 查内置规格。
pub fn find_builtin_spec(id: &str) -> Option<&'static BuiltinToolSpec> {
    BUILTIN_CATALOG.iter().find(|s| s.id == id)
}

/// 多实例工具（典型如 Visual Studio 多个版本并存）的单个探测实例。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DetectedInstance {
    /// 稳定实例标识（如 `vs2022-enterprise` 或 vswhere instanceId）。
    pub instance_id: String,
    /// 可读名称（如 `Visual Studio 2022 Enterprise`）。
    pub label: String,
    /// 完整版本号（如 `17.14.37710.0`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// 安装根目录。
    pub install_path: String,
    /// 环境激活脚本绝对路径（如 `vcvars64.bat` / `VsDevCmd.bat`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub init_script: Option<String>,
    /// 启动锚点校验路径（优先激活脚本或核心可执行文件，否则安装根）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_path: Option<String>,
    /// 是否包含 C/C++ 编译工具集（决定默认优选排序）。
    #[serde(default)]
    pub has_cpp_tools: bool,
    /// 关键工作负载/组件摘要。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workloads: Vec<String>,
}

impl DetectedInstance {
    /// 启动锚点检查的目标路径。
    pub fn check_anchor(&self) -> &str {
        self.anchor_path
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| self.init_script.as_deref().filter(|s| !s.is_empty()))
            .unwrap_or(self.install_path.as_str())
    }
}

/// 单项内置工具的自动探测结果。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DetectedTool {
    /// 是否检测到可用安装。
    #[serde(default)]
    pub found: bool,
    /// 探测到的主路径（可执行文件或根目录）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// 锚点校验路径（缺省回落 `path`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_path: Option<String>,
    /// 版本字符串（精简单行）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// 是否在当前系统 PATH 中可直接按名调用。
    #[serde(default)]
    pub in_path: bool,
    /// 环境激活脚本路径（如 vcvars64.bat）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub init_script: Option<String>,
    /// 附加关键元数据（如 Rust 已装 targets、Windows SDK 版本列表、WSL 发行版）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_info: Option<String>,
    /// 多实例列表（非空时为多实例工具，如 Visual Studio）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub instances: Vec<DetectedInstance>,
}

impl DetectedTool {
    pub fn missing() -> Self {
        Self::default()
    }

    /// 供启动锚点校验使用的全部关键路径。
    pub fn anchor_paths(&self) -> Vec<&str> {
        if !self.instances.is_empty() {
            return self.instances.iter().map(|i| i.check_anchor()).collect();
        }
        let p = self
            .anchor_path
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| self.path.as_deref().filter(|s| !s.is_empty()));
        p.into_iter().collect()
    }

    /// 在多实例中选取有效实例（优先用户 `preferred`，否则选含 C++ 工具集且版本最新者）。
    pub fn pick_instance(&self, preferred: Option<&str>) -> Option<&DetectedInstance> {
        if self.instances.is_empty() {
            return None;
        }
        if let Some(pref) = preferred.filter(|s| !s.trim().is_empty())
            && let Some(hit) = self
                .instances
                .iter()
                .find(|i| i.instance_id.eq_ignore_ascii_case(pref.trim()))
        {
            return Some(hit);
        }
        self.instances.first()
    }
}

/// 最近一次本机扫描快照（缓存落盘）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScanSnapshot {
    /// RFC3339 时间戳。
    #[serde(default)]
    pub scanned_at: String,
    /// 扫描时的平台标识（windows / linux / macos）。
    #[serde(default)]
    pub platform: String,
    /// 按内置工具 id 索引的探测快照。
    #[serde(default)]
    pub items: BTreeMap<String, DetectedTool>,
}

fn default_true() -> bool {
    true
}

/// 用户对某内置工具的覆盖配置。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BuiltinToolOverride {
    /// 用户手填路径（非空时覆盖自动探测路径）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// 用户手填环境激活脚本路径。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub init_script: Option<String>,
    /// 多实例工具的首选实例 id（如指定某版 VS）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_instance: Option<String>,
    /// 给 Agent 看的使用备注。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// 是否向 Agent 暴露此工具（默认 true）。
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 启动校验自动修正时的温和留痕提示（用户重新编辑后清空）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_fixed_note: Option<String>,
}

impl Default for BuiltinToolOverride {
    fn default() -> Self {
        Self {
            path: None,
            init_script: None,
            preferred_instance: None,
            note: None,
            enabled: true,
            auto_fixed_note: None,
        }
    }
}

impl BuiltinToolOverride {
    /// 是否退化为全默认（无任何用户自定义内容，可从 map 中移除保持配置干净）。
    pub fn is_effectively_empty(&self) -> bool {
        self.path.as_deref().map(str::trim).unwrap_or("").is_empty()
            && self
                .init_script
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
            && self
                .preferred_instance
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
            && self.note.as_deref().map(str::trim).unwrap_or("").is_empty()
            && self.enabled
            && self
                .auto_fixed_note
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
    }
}

/// 用户自由登记的清单外工具条目。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CustomToolEntry {
    /// 稳定唯一标识（slug：`[a-z0-9_-]+`）。
    pub id: String,
    /// 展示名（如 `Keil MDK`）。
    pub name: String,
    /// 所属分类。
    #[serde(default = "default_other_category")]
    pub category: DevEnvCategory,
    /// 可执行文件或工具根目录路径。
    pub path: String,
    /// 可选激活脚本路径。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub init_script: Option<String>,
    /// 可选版本号说明。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// 可选给 Agent 看的说明备注。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// 是否向 Agent 暴露（默认 true）。
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 启动校验自动修正留痕。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_fixed_note: Option<String>,
}

fn default_other_category() -> DevEnvCategory {
    DevEnvCategory::Other
}

fn default_version() -> u32 {
    DEV_ENV_SCHEMA_VERSION
}

/// `config.dev_env.json` 顶层结构。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DevEnvConfig {
    #[serde(default = "default_version")]
    pub version: u32,
    /// 总开关：是否把本机开发环境清单注入 Agent 上下文（默认 true）。
    #[serde(default = "default_true")]
    pub inject_enabled: bool,
    /// 对内置项的用户覆盖表（键 = 内置工具 id）。
    #[serde(default)]
    pub overrides: BTreeMap<String, BuiltinToolOverride>,
    /// 用户自由登记的自定义工具列表。
    #[serde(default)]
    pub custom: Vec<CustomToolEntry>,
    /// 最近一次扫描快照（None = 尚未扫描）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_scan: Option<ScanSnapshot>,
}

impl Default for DevEnvConfig {
    fn default() -> Self {
        Self {
            version: DEV_ENV_SCHEMA_VERSION,
            inject_enabled: true,
            overrides: BTreeMap::new(),
            custom: Vec::new(),
            last_scan: None,
        }
    }
}

/// 合并后的来源状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectiveSource {
    Detected,
    User,
    Custom,
    Missing,
}

/// 前端展示与 Agent 渲染共用的单条合并视图。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EffectiveToolView {
    pub id: String,
    pub name: String,
    pub category: DevEnvCategory,
    pub category_label: String,
    pub description: String,
    pub builtin: bool,
    pub multi_instance: bool,
    pub source: EffectiveSource,
    /// 最终生效路径（空 = 未找到）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// 最终生效版本。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// 是否在 PATH 中直接可见。
    pub in_path: bool,
    /// 最终生效的激活脚本路径。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub init_script: Option<String>,
    /// 附加元数据（目标平台、SDK 版本等）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_info: Option<String>,
    /// 给 Agent 的备注。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// 是否向 Agent 告知。
    pub enabled: bool,
    /// 路径当前在磁盘上是否存在（Missing 态恒 false）。
    pub path_valid: bool,
    /// 是否存在用户覆盖。
    pub has_override: bool,
    /// 多实例全部检出列表（如多个 VS 版本）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub instances: Vec<DetectedInstance>,
    /// 多实例当前选中的 instance_id。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_instance: Option<String>,
    /// 启动自检自动修正留痕。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_fixed_note: Option<String>,
    /// 原始探测路径（便于 UI 在用户覆盖时展示原自动探测结果）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detected_path: Option<String>,
}

impl EffectiveToolView {
    /// 是否可注入给 Agent（启用 + 非 Missing + 路径在盘上有效）。
    pub fn is_agent_ready(&self) -> bool {
        self.enabled
            && self.source != EffectiveSource::Missing
            && self.path_valid
            && self.path.as_deref().is_some_and(|p| !p.trim().is_empty())
    }
}

/// 整体合并视图（WSAPI `coding.dev_env.get` / `scan` 的权威返回载体）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EffectiveDevEnvView {
    pub platform: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scanned_at: Option<String>,
    pub inject_enabled: bool,
    pub ready_count: usize,
    pub total_count: usize,
    pub invalid_count: usize,
    pub items: Vec<EffectiveToolView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rendered_preview: Option<String>,
}

/// 校验自定义工具 id 合法性（`[a-z0-9_-]{1,64}` 且不与内置 id 冲突）。
pub fn validate_custom_id(id: &str) -> Result<(), String> {
    let trimmed = id.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err("自定义工具 ID 长度须在 1..=64 字符内".to_string());
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
    {
        return Err("自定义工具 ID 仅支持小写字母、数字、下划线与连字符".to_string());
    }
    if find_builtin_spec(trimmed).is_some() {
        return Err(format!("自定义工具 ID `{trimmed}` 与内置项冲突"));
    }
    Ok(())
}

/// 保存前配置校验（保存面 loud 拒绝非法形状）。
pub fn validate_dev_env_config(cfg: &DevEnvConfig) -> Result<(), String> {
    if cfg.custom.len() > MAX_CUSTOM_TOOLS {
        return Err(format!(
            "自定义工具数量超出上限（最多 {} 条，当前 {} 条）",
            MAX_CUSTOM_TOOLS,
            cfg.custom.len()
        ));
    }
    let mut seen = HashSet::new();
    for entry in &cfg.custom {
        validate_custom_id(&entry.id)?;
        if !seen.insert(entry.id.trim().to_string()) {
            return Err(format!("自定义工具 ID 重复：{}", entry.id));
        }
        if entry.name.trim().is_empty() {
            return Err(format!("自定义工具 `{}` 名称不能为空", entry.id));
        }
        if entry.path.trim().is_empty() {
            return Err(format!("自定义工具 `{}` 路径不能为空", entry.id));
        }
    }
    Ok(())
}

/// 读盘加载（fail-closed：文件不存在或 JSON 损坏时返回 Default + WARN，不崩溃）。
pub fn load_dev_env_config(path: &Path) -> DevEnvConfig {
    let content = match std::fs::read_to_string(path) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return DevEnvConfig::default(),
        Err(e) => {
            tracing::warn!(
                path = %path.display(),
                error = %e,
                "[DevEnv] failed to read config.dev_env.json, falling back to default"
            );
            return DevEnvConfig::default();
        }
    };
    match serde_json::from_str::<DevEnvConfig>(&content) {
        Ok(cfg) => cfg,
        Err(e) => {
            tracing::warn!(
                path = %path.display(),
                error = %e,
                "[DevEnv] malformed config.dev_env.json, falling back to default"
            );
            DevEnvConfig::default()
        }
    }
}

/// 原子写盘（进程内 Mutex 串行 + 写临时文件 rename）。
pub fn save_dev_env_config(path: &Path, cfg: &DevEnvConfig) -> Result<(), String> {
    validate_dev_env_config(cfg)?;
    let _guard = dev_env_file_lock()
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    save_dev_env_config_unlocked(path, cfg)
}

/// 已持锁状态下写盘（供启动自检等「读-改-写」原子事务复用）。
pub fn save_dev_env_config_unlocked(path: &Path, cfg: &DevEnvConfig) -> Result<(), String> {
    validate_dev_env_config(cfg)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("创建配置目录失败 ({}): {e}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(cfg).map_err(|e| format!("序列化配置失败: {e}"))?;
    let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
    std::fs::write(&tmp, json.as_bytes())
        .map_err(|e| format!("写入临时文件失败 ({}): {e}", tmp.display()))?;
    // Windows 上 rename 覆盖已有目标前先确保替换兼容：std::fs::rename 在 Windows
    // 底层调用 MoveFileExW(MOVEFILE_REPLACE_EXISTING)，若遇短暂占用做一次 remove+rename 兜底。
    if let Err(first_err) = std::fs::rename(&tmp, path) {
        if path.exists() {
            let _ = std::fs::remove_file(path);
            if let Err(second_err) = std::fs::rename(&tmp, path) {
                let _ = std::fs::remove_file(&tmp);
                return Err(format!(
                    "原子替换配置文件失败 ({}): {first_err} / {second_err}",
                    path.display()
                ));
            }
        } else {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!(
                "原子替换配置文件失败 ({}): {first_err}",
                path.display()
            ));
        }
    }
    Ok(())
}

// BUG-20261229-005：存在性探针三态 sticky——metadata Ok/NotFound 落定并
// 缓存；其他 Err（瞬时 IO 噪声：AV/索引器瞬时句柄、外部编辑器原子保存的
// delete-pending 窗口）回落上一已知结果。稳定块 `# Local Dev Environment`
// 段字节不随瞬时失败翻动（翻动 = 全史 prompt cache rebill ×2/次，见
// render_dev_env_section 模块头「确定性字节稳定」承诺）。
fn sticky_probe_cache() -> &'static Mutex<HashMap<String, bool>> {
    static CACHE: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 三态判定纯函数（可测）：Ok 落定 true/false；NotFound 落定 false（真实
/// 缺失如实反映）；其他 Err 回落上一已知值（无历史则 false，保持旧行为）。
fn sticky_path_exists_with(
    path: &str,
    probe: std::io::Result<bool>,
    cache: &mut HashMap<String, bool>,
) -> bool {
    match probe {
        Ok(valid) => {
            cache.insert(path.to_string(), valid);
            valid
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {
            cache.insert(path.to_string(), false);
            false
        }
        Err(_) => cache.get(path).copied().unwrap_or(false),
    }
}

/// 默认路径存在性检查函数（三态 sticky，见 [`sticky_probe_cache`] 注记）。
pub fn default_path_exists(p: &str) -> bool {
    let trimmed = p.trim();
    if trimmed.is_empty() {
        return false;
    }
    let probe = std::fs::metadata(trimmed).map(|_| true);
    let mut cache = sticky_probe_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    sticky_path_exists_with(trimmed, probe, &mut cache)
}

/// 合并内置清单 + 探测快照 + 用户覆盖 + 自定义条目（纯函数，支持注入路径检查回调）。
pub fn resolve_effective_view_with_exists<F>(
    cfg: &DevEnvConfig,
    platform: &str,
    path_exists: F,
) -> EffectiveDevEnvView
where
    F: Fn(&str) -> bool,
{
    let catalog = builtin_catalog_for_platform(platform);
    let scan_items = cfg.last_scan.as_ref().map(|s| &s.items);
    let mut items: Vec<EffectiveToolView> = Vec::with_capacity(catalog.len() + cfg.custom.len());

    for spec in catalog {
        let detected = scan_items.and_then(|m| m.get(spec.id));
        let ov = cfg.overrides.get(spec.id);
        let enabled = ov.map(|o| o.enabled).unwrap_or(true);
        let note = ov
            .and_then(|o| o.note.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let auto_fixed_note = ov
            .and_then(|o| o.auto_fixed_note.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let user_path = ov
            .and_then(|o| o.path.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let user_init = ov
            .and_then(|o| o.init_script.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let preferred_instance = ov
            .and_then(|o| o.preferred_instance.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        let instances = detected.map(|d| d.instances.clone()).unwrap_or_default();
        let picked_inst = detected.and_then(|d| d.pick_instance(preferred_instance.as_deref()));

        let detected_path = picked_inst
            .map(|i| i.install_path.clone())
            .or_else(|| detected.and_then(|d| d.path.clone()));
        let detected_version = picked_inst
            .and_then(|i| i.version.clone())
            .or_else(|| detected.and_then(|d| d.version.clone()));
        let detected_init = picked_inst
            .and_then(|i| i.init_script.clone())
            .or_else(|| detected.and_then(|d| d.init_script.clone()));
        let detected_extra = if let Some(inst) = picked_inst {
            let mut parts = vec![inst.label.clone()];
            if !inst.workloads.is_empty() {
                parts.push(inst.workloads.join(", "));
            }
            Some(parts.join(" · "))
        } else {
            detected.and_then(|d| d.extra_info.clone())
        };
        let detected_found = detected.map(|d| d.found).unwrap_or(false)
            && detected_path.as_deref().is_some_and(|p| !p.is_empty());

        let (source, path, path_valid, in_path) = if let Some(up) = user_path {
            let valid = path_exists(&up);
            (EffectiveSource::User, Some(up), valid, false)
        } else if detected_found {
            let dp = detected_path.clone().unwrap_or_default();
            let check_target = picked_inst
                .map(|i| i.check_anchor())
                .or_else(|| {
                    detected
                        .and_then(|d| d.anchor_path.as_deref())
                        .filter(|s| !s.is_empty())
                })
                .unwrap_or(dp.as_str());
            let valid = path_exists(check_target);
            (
                EffectiveSource::Detected,
                Some(dp),
                valid,
                detected.map(|d| d.in_path).unwrap_or(false),
            )
        } else {
            (EffectiveSource::Missing, None, false, false)
        };

        let init_script = user_init.or(detected_init);
        let has_override = ov.is_some_and(|o| !o.is_effectively_empty());

        items.push(EffectiveToolView {
            id: spec.id.to_string(),
            name: spec.name.to_string(),
            category: spec.category,
            category_label: spec.category.label().to_string(),
            description: spec.description.to_string(),
            builtin: true,
            multi_instance: spec.multi_instance,
            source,
            path,
            version: detected_version,
            in_path,
            init_script,
            extra_info: detected_extra,
            note,
            enabled,
            path_valid,
            has_override,
            instances,
            selected_instance: picked_inst.map(|i| i.instance_id.clone()),
            auto_fixed_note,
            detected_path,
        });
    }

    // 自定义条目按 (category.sort_order, id) 稳定排序，确保渲染逐字节确定。
    let mut custom_sorted = cfg.custom.clone();
    custom_sorted.sort_by(|a, b| {
        a.category
            .sort_order()
            .cmp(&b.category.sort_order())
            .then_with(|| a.id.cmp(&b.id))
    });
    for entry in custom_sorted {
        let p = entry.path.trim().to_string();
        let valid = path_exists(&p);
        items.push(EffectiveToolView {
            id: entry.id,
            name: entry.name,
            category: entry.category,
            category_label: entry.category.label().to_string(),
            description: "用户自定义工具".to_string(),
            builtin: false,
            multi_instance: false,
            source: EffectiveSource::Custom,
            path: Some(p),
            version: entry
                .version
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned),
            in_path: false,
            init_script: entry
                .init_script
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned),
            extra_info: None,
            note: entry
                .note
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned),
            enabled: entry.enabled,
            path_valid: valid,
            has_override: true,
            instances: Vec::new(),
            selected_instance: None,
            auto_fixed_note: entry
                .auto_fixed_note
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned),
            detected_path: None,
        });
    }

    let ready_count = items.iter().filter(|i| i.is_agent_ready()).count();
    let invalid_count = items
        .iter()
        .filter(|i| i.source != EffectiveSource::Missing && !i.path_valid)
        .count();
    let total_count = items.len();
    let rendered_preview = render_dev_env_from_items(cfg.inject_enabled, &items);

    EffectiveDevEnvView {
        platform: platform.to_string(),
        scanned_at: cfg
            .last_scan
            .as_ref()
            .map(|s| s.scanned_at.clone())
            .filter(|s| !s.is_empty()),
        inject_enabled: cfg.inject_enabled,
        ready_count,
        total_count,
        invalid_count,
        items,
        rendered_preview,
    }
}

/// 使用默认磁盘 `Path::exists` 合并当前平台有效视图。
pub fn resolve_effective_view(cfg: &DevEnvConfig) -> EffectiveDevEnvView {
    resolve_effective_view_with_exists(cfg, current_platform_name(), default_path_exists)
}

/// 渲染给 Agent 上下文注入的 `# Local Dev Environment` 段落（单一真相源）。
///
/// - `inject_enabled == false` 或无任何就绪项 → `None`（零字节注入，不污染上下文）。
/// - 仅纳入 `is_agent_ready()` 项（启用 + 路径有效），失效路径绝不喂给 LLM。
/// - 排序确定：用户自定义/覆盖项优先保底，其次按内置分类顺序与 id 稳定排列。
/// - 严格执行 [`DEV_ENV_RENDER_MAX_CHARS`] 字符上限（按字符边界截断，绝不 panic）。
pub fn render_dev_env_section_with_exists<F>(
    cfg: &DevEnvConfig,
    platform: &str,
    path_exists: F,
) -> Option<String>
where
    F: Fn(&str) -> bool,
{
    if !cfg.inject_enabled {
        return None;
    }
    let view = resolve_effective_view_with_exists(cfg, platform, path_exists);
    view.rendered_preview
}

pub fn render_dev_env_section(cfg: &DevEnvConfig) -> Option<String> {
    render_dev_env_section_with_exists(cfg, current_platform_name(), default_path_exists)
}

fn format_tool_line(item: &EffectiveToolView) -> String {
    let mut line = String::from("- ");
    if !item.builtin {
        line.push_str("[自定义] ");
    }
    line.push_str(&item.name);
    if let Some(ref ver) = item.version
        && !ver.is_empty()
    {
        line.push_str(&format!(" ({ver})"));
    }
    if item.source == EffectiveSource::User {
        line.push_str(" [用户指定]");
    }
    if let Some(ref path) = item.path {
        line.push_str(&format!(": {path}"));
    }
    if !item.in_path && item.init_script.is_none() {
        line.push_str(" [未在 PATH，请使用全路径或先加入 PATH]");
    }
    if let Some(ref init) = item.init_script {
        if init.ends_with(".bat") || init.ends_with(".cmd") {
            line.push_str(&format!(" | 激活: call \"{init}\""));
        } else {
            line.push_str(&format!(" | 激活脚本: {init}"));
        }
    }
    if let Some(ref extra) = item.extra_info
        && !extra.is_empty()
    {
        line.push_str(&format!(" | {extra}"));
    }
    if let Some(ref note) = item.note
        && !note.is_empty()
    {
        line.push_str(&format!(" — 备注: {note}"));
    }
    line
}

fn render_dev_env_from_items(inject_enabled: bool, items: &[EffectiveToolView]) -> Option<String> {
    if !inject_enabled {
        return None;
    }
    let mut ready: Vec<&EffectiveToolView> = items.iter().filter(|i| i.is_agent_ready()).collect();
    if ready.is_empty() {
        return None;
    }
    // 优先级排序：用户自定义/覆盖项在截断预算下优先保留，但最终展示仍保持按分类+id清晰分组：
    // 先按优先级挑出放得下的集合，再按原展示顺序输出，兼顾可读性与预算保底。
    let header = "# Local Dev Environment (本机开发工具链)\n\
        以下工具链已在当前主机探测或由用户配置；编译/调试项目时请优先使用所列路径或先执行对应激活脚本，未列出的工具不保证已安装：\n";
    let trunc_footer = "\n…(其余工具因长度上限已省略)";

    let mut ranked: Vec<(usize, &EffectiveToolView)> = ready.drain(..).enumerate().collect();
    ranked.sort_by_key(|(idx, item)| {
        let tier = match item.source {
            EffectiveSource::Custom | EffectiveSource::User => 0u8,
            EffectiveSource::Detected => match item.category {
                DevEnvCategory::Compilers => 1,
                DevEnvCategory::Build => 2,
                DevEnvCategory::Languages => 3,
                DevEnvCategory::MobileSdk => 4,
                DevEnvCategory::DebugSys | DevEnvCategory::Other => 5,
            },
            EffectiveSource::Missing => 9,
        };
        (tier, *idx)
    });

    let header_chars = header.chars().count();
    let footer_chars = trunc_footer.chars().count();
    let mut used = header_chars;
    let mut picked: Vec<(usize, String)> = Vec::new();
    let mut truncated = false;

    for (orig_idx, item) in ranked {
        let line = format_tool_line(item);
        let line_chars = line.chars().count() + 1; // + '\n'
        // 预算恒预留截断尾注空间（保守：footer 只在真截断时出现，但
        // 提前预留可避免「加完最后一行又截断」的超帽往返）。
        let limit = DEV_ENV_RENDER_MAX_CHARS.saturating_sub(footer_chars);
        if used + line_chars > limit {
            truncated = true;
            continue;
        }
        used += line_chars;
        picked.push((orig_idx, line));
    }

    if picked.is_empty() {
        return None;
    }
    // 恢复稳定的自然展示序（分类 → 内置顺序 → 自定义 id）。
    picked.sort_by_key(|(orig_idx, _)| *orig_idx);

    let mut out = String::from(header);
    for (i, (_, line)) in picked.into_iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str(&line);
    }
    if truncated {
        out.push_str(trunc_footer);
    }
    Some(out)
}

#[cfg(test)]
#[path = "dev_env_tests.rs"]
mod tests;
