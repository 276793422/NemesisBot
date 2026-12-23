#!/usr/bin/env bash
# ============================================
# NemesisBot Rust Build Script (Linux / WSL)
# ============================================
# Usage: scripts/build-linux.sh [options]
#   No arguments  — Build release, copy to bin/bin_linux/
#   --clean       — Clean before building
#   --skip-plugin — Skip plugin .so build
#   --help        — Show help
#
# Output layout:
#   bin/bin_linux/
#   ├── nemesisbot
#   ├── plugins/
#   │   ├── plugin_ui.so
#   │   ├── plugin_onnx.so
#   │   ├── libplugin_vm.so   (image script + guest ELFs embedded; released on first use)
#   │   └── libplugin_roaming.so  (QUIC relay server + rendezvous registry; QUIC plugin
#   │                              M1 — iroh stack lives here, host exe zero increment;
#   │                              absent = relay honestly degraded)
#   │   └── libplugin_resources.so  (add-on resource carrier; persona supermarket
#   │                              upstream snapshot embedded at build time —
#   │                              FILE cache (pre-downloaded) > baseline fallback;
#   │                              absent = shop pure online)
#   │   └── libplugin_mail.so  (SMTP/POP3 servers + client + per-address
#   │                           maildir store; gate = config.mail.json
#   │                           enabled, default off; absent = mail honestly
#   │                           disabled)
#   ├── plugins_wasm/          (WASM plugin payload dir, preset empty + README;
#   │                           installed plugins land here, NOT loaded by default)
#   └── tests/               (cargo members always; Go test tools when built)
#       ├── cluster-test
#       ├── integration-test
#       ├── testaiserver.exe      (Go: test-tools/TestAIServer, optional)
#       └── mcp-test-server.exe   (Go: test-tools/mcp/server, optional)

set -euo pipefail

# Switch to project root (parent of scripts/)
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
cd "$SCRIPT_DIR/.."

# Use separate target/output dirs to avoid conflicts with Windows build
ROOT_DIR="$(pwd)"
export CARGO_TARGET_DIR="${ROOT_DIR}/target/target_linux"
BIN_DIR="bin/bin_linux"

# ============================================
# Parse Arguments
# ============================================
CLEAN=false
SKIP_PLUGIN=false

for arg in "$@"; do
    case "$arg" in
        --clean)       CLEAN=true ;;
        --skip-plugin) SKIP_PLUGIN=true ;;
        --help|-h)
            echo "Usage: scripts/build-linux.sh [--clean] [--skip-plugin] [--help]"
            echo ""
            echo "Options:"
            echo "  --clean        Clean target/target_linux before building"
            echo "  --skip-plugin  Skip plugin .so build"
            echo "  --help         Show this help"
            exit 0
            ;;
        *)
            echo "Unknown argument: $arg"
            echo "Use --help for usage information"
            exit 1
            ;;
    esac
done

# ============================================
# Selfupdate trust anchor (compile-time; same source as CI daily-release:
# SHA-256 of certs/root_cert.der). Absent file = no anchor = self-update
# apply refuses to execute (fail-closed), build itself unaffected.
# nemesis-verify/build.rs declares rerun-if-env-changed, so a value change
# (incl. appearing after an unanchored build) auto-recompiles the crate.
# ============================================
if [ -f "certs/root_cert.der" ]; then
    ANCHOR="$(sha256sum certs/root_cert.der | cut -d' ' -f1)"
    export NEMESIS_BUILD_ROOT_ANCHOR="$ANCHOR"
    echo "  OK selfupdate anchor injected: $ANCHOR"
else
    echo "  WARN certs/root_cert.der not found - no compile-time anchor, self-update refuses (fail-closed)"
fi

# ============================================
# Banner
# ============================================
VERSION="0.0.0.1"
if git describe --tags --abbrev=0 >/dev/null 2>&1; then
    VERSION="$(git describe --tags --abbrev=0)"
fi

GIT_COMMIT="unknown"
if git rev-parse --short HEAD >/dev/null 2>&1; then
    GIT_COMMIT="$(git rev-parse --short HEAD)"
fi

# BUG-20261212-043: forward the tag version into the binary (nemesisbot
# build.rs forwards NEMESISBOT_VERSION to rustc-env; absent = package
# version fallback). Banner-only before - binary never saw the tag.
export NEMESISBOT_VERSION="$VERSION"

# 编译期价目表内嵌：下载在下方 Step 2.5 预下载块完成（clean 之后、
# cargo 之前，会话内唯一网络点）；失败自动快照兜底，见 nemesis-data/build.rs

RUSTC_VERSION="$(rustc --version 2>/dev/null || echo "unknown")"

echo "============================================"
echo " NemesisBot Rust Build (Linux)"
echo "============================================"
echo " Version:     $VERSION"
echo " Git Commit:  $GIT_COMMIT"
echo " Rustc:       $RUSTC_VERSION"
echo " Target Dir:  target/target_linux"
echo " Output Dir:  $BIN_DIR/"
echo "============================================"
echo ""

# ============================================
# Step 1: Clean (optional)
# ============================================
if [ "$CLEAN" = true ]; then
    echo "[Step 1/5] Cleaning target/target_linux..."
    cargo clean --target-dir "$CARGO_TARGET_DIR" 2>/dev/null || true
    echo "  OK Cleaned"
    echo ""
else
    echo "[Step 1/5] Clean skipped (use --clean to enable)"
    echo ""
fi

# ============================================
# Step 2: Build Vue frontend (web dashboard)
# ============================================
echo "[Step 2/5] Building Vue frontend..."

if [ -f "web/package.json" ]; then
    # On Linux/WSL, the shared Windows filesystem may have Windows-only
    # node_modules (e.g. @rollup/rollup-win32-x64-msvc).  Detect this
    # and reinstall with the correct platform binaries.
    NEED_REINSTALL=false
    if [ -d "web/node_modules" ]; then
        # Check if node_modules has Windows-only rollup but not Linux one
        if [ -f "web/node_modules/@rollup/rollup-win32-x64-msvc/package.json" ] && \
           [ ! -d "web/node_modules/@rollup/rollup-linux-x64-gnu" ]; then
            NEED_REINSTALL=true
            echo "  Detected Windows node_modules, reinstalling for Linux..."
        fi
    fi

    if [ "$NEED_REINSTALL" = true ]; then
        rm -rf web/node_modules web/package-lock.json
    fi

    # Always run npm install to ensure all declared dependencies are present.
    # npm skips already-installed packages, so this is fast when nothing is missing.
    echo "  Checking npm dependencies..."
    (cd web && npm install 2>&1) || {
        echo "  WARN npm install failed, skipping Vue build"
        echo ""
        # fall through to step 3
    }

    if [ -d "web/node_modules" ]; then
        echo "  Cleaning stale Vite assets (orphaned hashed chunks from prior builds get embedded into the binary via include_dir!, bloating it ~2MB)..."
        rm -rf "crates/nemesis-web/static/assets"
        rm -f "web/.env"
        # G7 (D1)：Linux 工具链构建时开启用户态沙盒 UI（landlock/bwrap/Seatbelt
        # 自检面板）。用环境变量而非写 web/.env —— .env 上面刚被 rm，且 env 在
        # Vite 编译期静态替换 import.meta.env，Windows/Android 构建不设此变量
        # 时该组件整体 tree-shake 出二进制。
        export VITE_USERLAND_SANDBOX=1
        echo "  Running Vite build (VITE_USERLAND_SANDBOX=1)..."
        if (cd web && npm run build 2>&1); then
            echo "  OK Vue frontend built"
        else
            echo "  ERROR Vue build failed AFTER cleaning assets — aborting to avoid embedding a broken frontend (white screen). Fix the Vue build and re-run."
            exit 1
        fi
    fi
else
    echo "  SKIP web/package.json not found"
fi
echo ""

# ============================================
# Step 2.5: Pre-download LiteLLM price table (single network touch per build)
# ============================================
# nemesis-data/build.rs embeds the price table at compile time and this
# script runs cargo TWICE (main + vm-display pass). The old timestamp
# refresh env made BOTH passes re-download — on a bad network that meant
# two identical failures. Pre-download once here:
#   success -> NEMESIS_PRICES_FILE points build.rs at the local file
#              (zero network in either pass; refresh = size+mtime
#              fingerprint, so a later pass only reruns when the table
#              actually changed)
#   failure -> warn once, leave both envs unset: every cargo pass stays
#              offline on the bundled snapshot (no second download try)
# Mirror list mirrors crates/nemesis-data/src/pricing_filter.rs PRICE_MIRROR_URLS.
unset NEMESIS_PRICES_FILE NEMESIS_PRICES_REFRESH
PRICING_CACHE="${CARGO_TARGET_DIR}/pricing/litellm.json"

echo "[Step 2.5/5] Pre-downloading LiteLLM price table..."
if ! command -v curl >/dev/null 2>&1; then
    # No curl: fixed refresh still prevents the second pass from rerunning
    # build.rs — the first pass does its own single download inside build.rs.
    export NEMESIS_PRICES_REFRESH="${GIT_COMMIT}_legacy"
    echo "  SKIP curl not found - build.rs will fetch once itself"
else
    mkdir -p "$(dirname "$PRICING_CACHE")"
    for url in \
        "https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json" \
        "https://fastly.jsdelivr.net/gh/BerriAI/litellm@main/model_prices_and_context_window.json" \
        "https://cdn.jsdelivr.net/gh/BerriAI/litellm@main/model_prices_and_context_window.json"; do
        if [ -f "$PRICING_CACHE" ]; then break; fi
        echo "  trying $url ..."
        if ! curl -fsSL --connect-timeout 15 --max-time 90 -o "$PRICING_CACHE" "$url"; then
            rm -f "$PRICING_CACHE"
        fi
    done
    if [ -s "$PRICING_CACHE" ]; then
        export NEMESIS_PRICES_FILE="$PRICING_CACHE"
        export NEMESIS_PRICES_REFRESH="$(stat -c %s "$PRICING_CACHE")_$(stat -c %y "$PRICING_CACHE")"
        echo "  OK price table cached ($(wc -c < "$PRICING_CACHE") bytes) - both cargo passes read this file, no further downloads"
    else
        echo "  WARN price table download failed - this build embeds the bundled snapshot; later passes will NOT retry"
    fi
fi
echo ""

# ============================================
# Step 3: Build main workspace (release)
# ============================================
echo "[Step 3/5] Building release..."
START_TIME=$SECONDS

if ! cargo build --release --features git-https 2>&1; then
    echo ""
    echo "[ERROR] Build failed!"
    exit 1
fi

# vm-display pass（plugin-vm 宿主 loader；plugin-vm 包 = VM 能力栈唯一分发
# 依赖，打包件 exe 必须带显示 loader。增量：仅 nemesisbot crate 重编；
# 失败保留默认 exe，非致命）
echo "  Building nemesisbot with vm-display (plugin-vm loader)..."
if ! cargo build --release -p nemesisbot --features vm-display,git-https 2>&1; then
    echo "  WARN vm-display build failed, keeping default exe (VM display relay unavailable)"
fi

BUILD_DURATION=$(( SECONDS - START_TIME ))
echo "  OK Build completed in ${BUILD_DURATION}s"
echo ""

# ============================================
# Step 4: Build plugin shared libraries (release)
# ============================================
if [ "$SKIP_PLUGIN" = true ]; then
    echo "[Step 4/5] Plugin .so skipped (--skip-plugin)"
    echo ""
else
    echo "[Step 4/5] Building plugin shared libraries..."

    # --- persona snapshot pre-download（对齐价目表 FILE 模式：脚本在此把上游
    #     tarball 预下载到缓存 = 本构建会话唯一网络点，成功 ->
    #     NEMESIS_PERSONA_FILE 指缓存 + NEMESIS_PERSONA_REFRESH=<40位SHA>
    #     （manifest 溯源 commit + rerun-if-env-changed 重跑信号——同 commit
    #     的后续 pass 读缓存零网络）；ls-remote 或下载任一失败 -> 两变量落空 =
    #     plugin-resources build.rs 仓库基线兜底 fail-open（cargo:warning，绝不
    #     炸构建）。日常 cargo 构建不带这些变量 = 纯离线基线；
    #     NEMESIS_PERSONA_OFFLINE=1 可强制基线） ---
    # BUG-20261207-014: || true 防 set -e 在 ls-remote 失败时静默杀脚本（下方基线兜底才是设计路径）
    PERSONA_UPSTREAM_COMMIT="$(git ls-remote https://github.com/msitarzewski/agency-agents.git main 2>/dev/null | awk '{print $1; exit}' || true)"
    if [ -z "$PERSONA_UPSTREAM_COMMIT" ]; then
        echo "  Persona snapshot: upstream probe failed (offline?) - baseline fallback"
    elif ! command -v curl >/dev/null 2>&1; then
        # No curl: fixed refresh still pins the fingerprint - build.rs does its
        # own single download inside the plugin pass (prices legacy shape).
        export NEMESIS_PERSONA_REFRESH="$PERSONA_UPSTREAM_COMMIT"
        echo "  SKIP curl not found - build.rs will fetch once itself"
    else
        PERSONA_CACHE="${ROOT_DIR}/target/persona/agency-agents.tar.gz"
        mkdir -p "${ROOT_DIR}/target/persona"
        echo "  Persona snapshot: downloading upstream tarball (${PERSONA_UPSTREAM_COMMIT})..."
        if curl -fsSL --connect-timeout 15 --max-time 300 -o "$PERSONA_CACHE" \
                "https://codeload.github.com/msitarzewski/agency-agents/tar.gz/refs/heads/main"; then
            export NEMESIS_PERSONA_FILE="$PERSONA_CACHE"
            export NEMESIS_PERSONA_REFRESH="$PERSONA_UPSTREAM_COMMIT"
            echo "  OK persona tarball cached - commit ${PERSONA_UPSTREAM_COMMIT} (plugin pass reads this file, no further downloads)"
        else
            rm -f "$PERSONA_CACHE"
            echo "  WARN persona tarball download failed - baseline fallback"
        fi
    fi

    # --- plugin-ui ---
    PLUGIN_UI_DIR="plugins/plugin-ui"
    if [ -f "$PLUGIN_UI_DIR/Cargo.toml" ]; then
        echo "  Building plugin-ui..."
        DLL_START=$SECONDS
        if (cd "$PLUGIN_UI_DIR" && CARGO_TARGET_DIR="${ROOT_DIR}/target/target_linux/plugins/plugin-ui" cargo build --release 2>&1); then
            DLL_DURATION=$(( SECONDS - DLL_START ))
            echo "  OK Plugin-ui built in ${DLL_DURATION}s"
        else
            echo "  WARN Plugin-ui build failed (non-fatal, continuing without plugin)"
        fi
    else
        echo "  SKIP $PLUGIN_UI_DIR/Cargo.toml not found"
    fi

    # --- plugin-onnx ---
    PLUGIN_ONNX_DIR="plugins/plugin-onnx"
    if [ -f "$PLUGIN_ONNX_DIR/Cargo.toml" ]; then
        echo "  Building plugin-onnx..."
        ONNX_START=$SECONDS
        if (cd "$PLUGIN_ONNX_DIR" && CARGO_TARGET_DIR="${ROOT_DIR}/target/target_linux/plugins/plugin-onnx" cargo build --release 2>&1); then
            ONNX_DURATION=$(( SECONDS - ONNX_START ))
            echo "  OK Plugin-onnx built in ${ONNX_DURATION}s"
        else
            echo "  WARN Plugin-onnx build failed (non-fatal, continuing without plugin)"
        fi
    else
        echo "  SKIP $PLUGIN_ONNX_DIR/Cargo.toml not found"
    fi
    echo ""

    # --- plugin-wasm（WASM 插件宿主壳；缺席 = wasm 插件子系统诚实关闭） ---
    PLUGIN_WASM_DIR="plugins/plugin-wasm"
    if [ -f "$PLUGIN_WASM_DIR/Cargo.toml" ]; then
        echo "  Building plugin-wasm..."
        WASM_START=$SECONDS
        if (cd "$PLUGIN_WASM_DIR" && CARGO_TARGET_DIR="${ROOT_DIR}/target/target_linux/plugins/plugin-wasm" cargo build --release 2>&1); then
            WASM_DURATION=$(( SECONDS - WASM_START ))
            echo "  OK Plugin-wasm built in ${WASM_DURATION}s"
        else
            echo "  WARN Plugin-wasm build failed (non-fatal — wasm 插件子系统将不可用)"
        fi
    else
        echo "  SKIP $PLUGIN_WASM_DIR/Cargo.toml not found"
    fi
    echo ""

    # --- guest 产物（musl 交叉编译；必须先于 plugin-vm 构建——资源内嵌纪律：
    #     镜像脚本 + guest ELF 编译期内嵌进插件库，NMB_VM_REQUIRE_RESOURCES=1
    #     时缺席资源 fail-closed 拒绝出包，guest 必须先在场。build.rs 要双架构
    #     都在场，守卫按各架构单查；失败打日志尾部不吞声） ---
    if [ ! -f "bin/bin_guest/x86_64/nemesis-guest" ] || [ ! -f "bin/bin_guest/aarch64/nemesis-guest" ]; then
        if rustup target list --installed 2>/dev/null | grep -q x86_64-unknown-linux-musl; then
            echo "  Building guest binaries (scripts/build-guest.sh, log: target/build-guest.log)..."
            mkdir -p target
            bash scripts/build-guest.sh > target/build-guest.log 2>&1 \
                || { echo "  WARN guest build failed (plugin-vm needs both arches, fail-closed) — log tail:"; tail -n 40 target/build-guest.log; }
        else
            echo "  WARN x86_64-unknown-linux-musl target not installed — guest resources absent (plugin-vm embed will fail honestly)"
        fi
    fi

    # --- plugin-vm（显示中继 .so 放 plugins/ 子目录；单文件部署：镜像脚本 +
    #     guest ELF 编译期内嵌，宿主首次使用时释放——没有 plugin_vm/ 资源目录。
    #     NMB_VM_REQUIRE_RESOURCES=1 = fail-closed：缺席资源拒绝出包） ---
    PLUGIN_VM_DIR="plugins/plugin-vm"
    if [ -f "$PLUGIN_VM_DIR/Cargo.toml" ]; then
        echo "  Building plugin-vm..."
        VM_START=$SECONDS
        if (cd "$PLUGIN_VM_DIR" && NMB_VM_REQUIRE_RESOURCES=1 CARGO_TARGET_DIR="${ROOT_DIR}/target/target_linux/plugins/plugin-vm" cargo build --release 2>&1); then
            VM_DURATION=$(( SECONDS - VM_START ))
            echo "  OK Plugin-vm built in ${VM_DURATION}s"
        else
            echo "  WARN Plugin-vm build failed (non-fatal — VM 显示中继将不可用)"
        fi
    else
        echo "  SKIP $PLUGIN_VM_DIR/Cargo.toml not found"
    fi
    echo ""

    # --- plugin-roaming（QUIC 中继服务器 + 名册注册表；QUIC 插件化 M1
    #     2026-10-23：iroh-relay/rcgen/rustls/axum 栈整体住进这个 .so，宿主
    #     二进制零增量；缺席 = 服务端面诚实降级 + CLI 动态隐藏，绝非装载失败） ---
    PLUGIN_ROAMING_DIR="plugins/plugin-roaming"
    if [ -f "$PLUGIN_ROAMING_DIR/Cargo.toml" ]; then
        echo "  Building plugin-roaming..."
        ROAMING_START=$SECONDS
        if (cd "$PLUGIN_ROAMING_DIR" && CARGO_TARGET_DIR="${ROOT_DIR}/target/target_linux/plugins/plugin-roaming" cargo build --release 2>&1); then
            ROAMING_DURATION=$(( SECONDS - ROAMING_START ))
            echo "  OK Plugin-roaming built in ${ROAMING_DURATION}s"
        else
            echo "  WARN Plugin-roaming build failed (non-fatal — QUIC relay server unavailable)"
        fi
    else
        echo "  SKIP $PLUGIN_ROAMING_DIR/Cargo.toml not found"
    fi
    echo ""

    # --- plugin-resources（附加资源载体 C-ABI 插件；人格超市上游快照编译期
    #     内嵌：Step 4 预下载缓存（NEMESIS_PERSONA_FILE）> 缓存缺席 = 仓库基
    #     线兜底（fail-open，build.rs 内 cargo:warning，绝不炸构建）；插件缺席
    #     = 人格超市纯在线（现有行为）。dev 产物未签名经 loader 签名闸放行
    #     仅限 dev 形态，release 出包走签名流程） ---
    PLUGIN_RESOURCES_DIR="plugins/plugin-resources"
    if [ -f "$PLUGIN_RESOURCES_DIR/Cargo.toml" ]; then
        echo "  Building plugin-resources..."
        RES_START=$SECONDS
        if (cd "$PLUGIN_RESOURCES_DIR" && CARGO_TARGET_DIR="${ROOT_DIR}/target/target_linux/plugins/plugin-resources" cargo build --release 2>&1); then
            RES_DURATION=$(( SECONDS - RES_START ))
            echo "  OK Plugin-resources built in ${RES_DURATION}s"
        else
            echo "  WARN Plugin-resources build failed (non-fatal — 人格超市快照将不可用)"
        fi
    else
        echo "  SKIP $PLUGIN_RESOURCES_DIR/Cargo.toml not found"
    fi
    echo ""

    # --- plugin-mail（SMTP/POP3 服务端 + SMTP 客户端 + 按地址 maildir 存储；
    #     邮件基础设施 C-ABI 插件第四例；缺席 = 邮件子系统诚实关闭——装载闸
    #     是 config.mail.json enabled（缺省 false），文件在场也不自动起） ---
    PLUGIN_MAIL_DIR="plugins/plugin-mail"
    if [ -f "$PLUGIN_MAIL_DIR/Cargo.toml" ]; then
        echo "  Building plugin-mail..."
        MAIL_START=$SECONDS
        if (cd "$PLUGIN_MAIL_DIR" && CARGO_TARGET_DIR="${ROOT_DIR}/target/target_linux/plugins/plugin-mail" cargo build --release 2>&1); then
            MAIL_DURATION=$(( SECONDS - MAIL_START ))
            echo "  OK Plugin-mail built in ${MAIL_DURATION}s"
        else
            echo "  WARN Plugin-mail build failed (non-fatal — 邮件子系统将不可用)"
        fi
    else
        echo "  SKIP $PLUGIN_MAIL_DIR/Cargo.toml not found"
    fi
    echo ""

    # --- plugins_priv（私有插件子模块；外部 clone 不含它，缺席 = 诚实 SKIP——
    #     私有插件 .so 永不出现在公开构建。plugins_priv/plugins/ 下每个带
    #     Cargo.toml 的目录按一方插件同款构建；产物与一方插件共用 Step-5
    #     拷贝 lane 进 $BIN_DIR/plugins/。与 build-windows.bat :plugin_priv
    #     同链——BUG-20261220-008：此前仅 Windows 侧构建+拷贝，Linux 初始化
    #     子模块后被静默忽略（平台孪生断档，BUG-20261218-031 同族）） ---
    PRIV_BUILT=0
    if [ ! -d "plugins_priv/plugins" ]; then
        echo "  SKIP plugins_priv submodule not initialized (private plugins absent)"
    else
        for priv_dir in plugins_priv/plugins/*/; do
            [ -f "${priv_dir}Cargo.toml" ] || continue
            priv_name="$(basename "$priv_dir")"
            echo "  Building private plugin $priv_name..."
            if (cd "$priv_dir" && CARGO_TARGET_DIR="${ROOT_DIR}/target/target_linux/plugins/$priv_name" cargo build --release 2>&1); then
                PRIV_BUILT=$((PRIV_BUILT + 1))
                echo "  OK Private plugin $priv_name built"
            else
                echo "  WARN Private plugin $priv_name build failed (non-fatal, continuing without it)"
            fi
        done
    fi
    echo "  Private plugins built: $PRIV_BUILT"
    echo ""
fi

# ============================================
# Step 5: Copy to bin/bin_linux/
# ============================================
echo "[Step 5/5] Copying to ${BIN_DIR}/..."

mkdir -p "$BIN_DIR"

# Copy main binary (no .exe extension on Linux)
COPIED=()
RELEASE_DIR="$CARGO_TARGET_DIR/release"
if [ -f "$RELEASE_DIR/nemesisbot" ]; then
    cp "$RELEASE_DIR/nemesisbot" "$BIN_DIR/"
    chmod +x "$BIN_DIR/nemesisbot"
    SIZE=$(wc -c < "$RELEASE_DIR/nemesisbot")
    SIZE_MB=$(( SIZE / 1048576 ))
    COPIED+=("nemesisbot (${SIZE_MB} MB)")
fi

# Copy plugin .so to bin/bin_linux/plugins/
mkdir -p "$BIN_DIR/plugins"

DLL_FOUND=false
for so_path in "target/target_linux/plugins/plugin-ui/release/libplugin_ui.so" \
               "target/target_linux/plugins/plugin-ui/release/libplugin_ui.so"; do
    if [ -f "$so_path" ]; then
        cp "$so_path" "$BIN_DIR/plugins/"
        SIZE=$(wc -c < "$so_path")
        SIZE_MB=$(( SIZE / 1048576 ))
        COPIED+=("libplugin_ui.so (${SIZE_MB} MB)")
        DLL_FOUND=true
        break
    fi
done
if [ "$DLL_FOUND" = false ] && [ "$SKIP_PLUGIN" = false ]; then
    echo "  WARN libplugin_ui.so not found in build output"
fi

ONNX_DLL_FOUND=false
for so_path in "target/target_linux/plugins/plugin-onnx/release/libplugin_onnx.so" \
               "target/target_linux/plugins/plugin-onnx/release/libplugin_onnx.so"; do
    if [ -f "$so_path" ]; then
        cp "$so_path" "$BIN_DIR/plugins/"
        SIZE=$(wc -c < "$so_path")
        SIZE_MB=$(( SIZE / 1048576 ))
        COPIED+=("libplugin_onnx.so (${SIZE_MB} MB)")
        ONNX_DLL_FOUND=true
        break
    fi
done
if [ "$ONNX_DLL_FOUND" = false ] && [ "$SKIP_PLUGIN" = false ]; then
    echo "  WARN libplugin_onnx.so not found in build output"
fi

# plugin-wasm 宿主壳（exe 旁 plugins/ 查找——缺席 = 子系统诚实关闭）
WASM_DLL_FOUND=false
for so_path in "target/target_linux/plugins/plugin-wasm/release/libplugin_wasm.so"; do
    if [ -f "$so_path" ]; then
        cp "$so_path" "$BIN_DIR/plugins/"
        SIZE=$(wc -c < "$so_path")
        SIZE_MB=$(( SIZE / 1048576 ))
        COPIED+=("libplugin_wasm.so (${SIZE_MB} MB)")
        WASM_DLL_FOUND=true
        break
    fi
done
if [ "$WASM_DLL_FOUND" = false ] && [ "$SKIP_PLUGIN" = false ]; then
    echo "  WARN libplugin_wasm.so not found in build output (wasm 插件子系统将不可用)"
fi

# plugin-roaming QUIC 中继/名册面（exe 旁 plugins/ 查找——QUIC 插件化 M1：
# iroh 栈在 .so 内，宿主零增量；缺席 = 中继诚实降级 + CLI 动态隐藏）
ROAMING_DLL_FOUND=false
for so_path in "target/target_linux/plugins/plugin-roaming/release/libplugin_roaming.so"; do
    if [ -f "$so_path" ]; then
        cp "$so_path" "$BIN_DIR/plugins/"
        SIZE=$(wc -c < "$so_path")
        SIZE_MB=$(( SIZE / 1048576 ))
        COPIED+=("libplugin_roaming.so (${SIZE_MB} MB)")
        ROAMING_DLL_FOUND=true
        break
    fi
done
if [ "$ROAMING_DLL_FOUND" = false ] && [ "$SKIP_PLUGIN" = false ]; then
    echo "  WARN libplugin_roaming.so not found in build output (QUIC relay server unavailable)"
fi

# plugin-resources 附加资源载体（exe 旁 plugins/ 查找——缺席 = 人格超市纯在线）
RESOURCES_DLL_FOUND=false
for so_path in "target/target_linux/plugins/plugin-resources/release/libplugin_resources.so"; do
    if [ -f "$so_path" ]; then
        cp "$so_path" "$BIN_DIR/plugins/"
        SIZE=$(wc -c < "$so_path")
        SIZE_MB=$(( SIZE / 1048576 ))
        COPIED+=("libplugin_resources.so (${SIZE_MB} MB)")
        RESOURCES_DLL_FOUND=true
        break
    fi
done
if [ "$RESOURCES_DLL_FOUND" = false ] && [ "$SKIP_PLUGIN" = false ]; then
    echo "  WARN libplugin_resources.so not found in build output (人格超市快照将不可用)"
fi

# plugin-mail 邮件基础设施面（exe 旁 plugins/ 查找——缺席 = 邮件子系统诚实
# 关闭；运行闸 workspace config.mail.json enabled，缺省 false）
MAIL_DLL_FOUND=false
for so_path in "target/target_linux/plugins/plugin-mail/release/libplugin_mail.so"; do
    if [ -f "$so_path" ]; then
        cp "$so_path" "$BIN_DIR/plugins/"
        SIZE=$(wc -c < "$so_path")
        SIZE_MB=$(( SIZE / 1048576 ))
        COPIED+=("libplugin_mail.so (${SIZE_MB} MB)")
        MAIL_DLL_FOUND=true
        break
    fi
done
if [ "$MAIL_DLL_FOUND" = false ] && [ "$SKIP_PLUGIN" = false ]; then
    echo "  WARN libplugin_mail.so not found in build output (邮件子系统将不可用)"
fi

# 私有插件 .so 与一方插件共用拷贝 lane（子模块未初始化 = 空循环 no-op；
# 与 build-windows.bat Step-5 私有段同语义——BUG-20261220-008 平台孪生补齐）
if [ -d "plugins_priv/plugins" ]; then
    for priv_dir in plugins_priv/plugins/*/; do
        priv_name="$(basename "$priv_dir")"
        for so_path in "target/target_linux/plugins/$priv_name"/release/*.so; do
            if [ -f "$so_path" ]; then
                cp "$so_path" "$BIN_DIR/plugins/"
                SIZE=$(wc -c < "$so_path")
                SIZE_MB=$(( SIZE / 1048576 ))
                COPIED+=("$(basename "$so_path") (${SIZE_MB} MB)")
            fi
        done
    done
fi

# 预置空 plugins_wasm/ 目录（2026-10-22 纪律：WASM 插件载荷落用户可见的
# plugins\ 平级目录；安装落此处；默认不加载——开关记录在 workspace
# config/config.plugin.wasm.json，Dashboard 插件页 / CLI plugin enable 切换）。
mkdir -p "$BIN_DIR/plugins_wasm"
if [ ! -f "$BIN_DIR/plugins_wasm/README.txt" ]; then
    cat > "$BIN_DIR/plugins_wasm/README.txt" <<'EOF'
WASM plugin payload directory.

Install via the Dashboard Plugins page, or:  nemesisbot plugin install <dir>
Hand-copying a payload dir here also works; run "nemesisbot plugin list" to see it.

Plugins here are NOT loaded by default. Open the load switch on the
Dashboard Plugins page or run:  nemesisbot plugin enable <slug>
Switch state is persisted in workspace config/config.plugin.wasm.json.
EOF
    COPIED+=("plugins_wasm/README.txt")
fi

# plugin-vm 显示中继（plugins/ 子目录查找——loader 语义，exe 同目录仅旧部署回落）。
# 单文件部署：镜像脚本 + guest ELF 已内嵌 DLL，宿主首次使用时自动释放——
# 没有 plugin_vm/ 资源目录（2026-10-22 纪律）
VM_DLL_FOUND=false
for so_path in "target/target_linux/plugins/plugin-vm/release/libplugin_vm.so"; do
    if [ -f "$so_path" ]; then
        cp "$so_path" "$BIN_DIR/plugins/"
        SIZE=$(wc -c < "$so_path")
        SIZE_MB=$(( SIZE / 1048576 ))
        COPIED+=("plugins/libplugin_vm.so (${SIZE_MB} MB)")
        VM_DLL_FOUND=true
        break
    fi
done
if [ "$VM_DLL_FOUND" = false ] && [ "$SKIP_PLUGIN" = false ]; then
    echo "  WARN libplugin_vm.so not found in build output (VM 显示中继将不可用)"
fi

# Copy test-tools binaries to bin/bin_linux/tests/
# BUG-20261220-008（BUG-20261218-031 的 Linux 孪生）：旧循环的 mcp-server 是
# 全仓零生产者死条目（Cargo 成员无此 [[bin]]；Go 测试工具真名 testaiserver.exe /
# mcp-test-server.exe——Go -o 名硬编码 .exe 后缀，跨平台沿用）。Cargo 成员从
# cargo target 目录拷；Go 产物 copy-if-present + 诚实 SKIP（bat 侧同契约）。
mkdir -p "$BIN_DIR/tests"
for exe in cluster-test integration-test; do
    if [ -f "$RELEASE_DIR/$exe" ]; then
        cp "$RELEASE_DIR/$exe" "$BIN_DIR/tests/"
        chmod +x "$BIN_DIR/tests/$exe"
        SIZE=$(wc -c < "$RELEASE_DIR/$exe")
        SIZE_MB=$(( SIZE / 1048576 ))
        COPIED+=("$exe (${SIZE_MB} MB)")
    fi
done
if [ -f "test-tools/TestAIServer/testaiserver.exe" ]; then
    cp "test-tools/TestAIServer/testaiserver.exe" "$BIN_DIR/tests/"
    chmod +x "$BIN_DIR/tests/testaiserver.exe"
    SIZE=$(wc -c < "test-tools/TestAIServer/testaiserver.exe")
    SIZE_MB=$(( SIZE / 1048576 ))
    COPIED+=("testaiserver.exe (${SIZE_MB} MB)")
else
    echo "  SKIP testaiserver.exe not built (Go: cd test-tools/TestAIServer && go build -o testaiserver.exe)"
fi
if [ -f "test-tools/mcp/server/mcp-test-server.exe" ]; then
    cp "test-tools/mcp/server/mcp-test-server.exe" "$BIN_DIR/tests/"
    chmod +x "$BIN_DIR/tests/mcp-test-server.exe"
    SIZE=$(wc -c < "test-tools/mcp/server/mcp-test-server.exe")
    SIZE_MB=$(( SIZE / 1048576 ))
    COPIED+=("mcp-test-server.exe (${SIZE_MB} MB)")
else
    echo "  SKIP mcp-test-server.exe not built (Go: cd test-tools/mcp/server && go build -o mcp-test-server.exe main.go)"
fi

echo "  OK Copied ${#COPIED[@]} file(s) to $BIN_DIR/"
echo ""

# ============================================
# Optional: build skins (.nbskin) — skins/ 子模块在场且 Node 可用才构建。
# 本地构建只打包不签名（.nbskin 无签名照常可用，管理面标 ⚪ unsigned）；
# 签名分发走 daily-release CI 统一铸叶签署。
# ============================================
if [ -d "skins" ]; then
    if command -v node >/dev/null 2>&1; then
        echo "  Building skins (.nbskin)..."
        mkdir -p "$BIN_DIR/skins"
        SKIN_COUNT=0
        for skin_dir in skins/*/; do
            [ -f "${skin_dir}dev/pack.mjs" ] || continue
            echo "    skin: $(basename "$skin_dir")"
            (
                cd "$skin_dir"
                if [ -f "ui-src/package.json" ] && [ ! -d "ui-src/node_modules" ]; then
                    npm install --no-fund --no-audit >/dev/null 2>&1
                fi
                if [ -f "ui-src/package.json" ]; then
                    npm run build >/dev/null 2>&1
                fi
                node dev/pack.mjs
            ) || {
                echo "    WARN skin $(basename "$skin_dir") package failed (non-fatal, continuing)"
                continue
            }
            if cp "${skin_dir}dist/"*.nbskin "$BIN_DIR/skins/" 2>/dev/null; then
                SKIN_COUNT=$((SKIN_COUNT+1))
            fi
        done
        if [ "$SKIN_COUNT" -eq 0 ]; then
            echo "  SKIP no skins/*/dev/pack.mjs found"
        else
            echo "  OK $SKIN_COUNT skin package(s) copied to $BIN_DIR/skins/"
        fi
    else
        echo "  WARN Node.js not found in PATH — skipping .nbskin skin packaging"
    fi
else
    echo "  SKIP skins/ not found — no .nbskin packaging"
fi
echo ""

# ============================================
# Summary
# ============================================
echo "============================================"
echo " Build Summary (Linux)"
echo "============================================"
echo " Version: $VERSION"
echo " Commit:  $GIT_COMMIT"
echo ""
echo " $BIN_DIR/"
for item in "${COPIED[@]}"; do
    echo "   ├── $item"
done
echo ""
echo "[SUCCESS] Build completed!"
echo ""
echo "Run: ./$BIN_DIR/nemesisbot gateway"
echo "============================================"
