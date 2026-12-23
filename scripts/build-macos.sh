#!/usr/bin/env bash
# ============================================
# NemesisBot Rust Build Script (macOS)
# ============================================
# Usage: scripts/build-macos.sh [options]
#   No arguments  — Build release, copy to bin/bin_macos/
#   --clean       — Clean before building
#   --skip-plugin — Skip plugin .dylib build
#   --help        — Show help
#
# Output layout:
#   bin/bin_macos/
#   ├── nemesisbot
#   └── plugins/
#       ├── libplugin_ui.dylib
#       ├── libplugin_onnx.dylib
#       ├── libplugin_wasm.dylib
#       └── libplugin_roaming.dylib  (QUIC relay server + rendezvous registry; QUIC plugin
#                                    M1 — iroh stack lives here, host binary zero
#                                    increment; absent = relay honestly degraded)
#
# Note: Only builds the main nemesisbot binary (+ its crate dependencies).
#       Test-tools (integration-test / cluster-test / ...) are NOT compiled.

set -euo pipefail

# Switch to project root (parent of scripts/)
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
cd "$SCRIPT_DIR/.."

# Use separate target/output dirs to avoid conflicts with Windows/Linux build
ROOT_DIR="$(pwd)"
export CARGO_TARGET_DIR="${ROOT_DIR}/target/target_macos"
BIN_DIR="bin/bin_macos"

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
            echo "Usage: scripts/build-macos.sh [--clean] [--skip-plugin] [--help]"
            echo ""
            echo "Options:"
            echo "  --clean        Clean target/target_macos before building"
            echo "  --skip-plugin  Skip plugin .dylib build"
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

# BUG-20261218-016: forward the tag version into the binary (same as
# build-linux.sh BUG-20261212-043 — absent export = package version fallback).
export NEMESISBOT_VERSION="$VERSION"

# 编译期价目表内嵌：值随构建变化 → 绕开 target 缓存强制 build.rs 重跑
# （下载 LiteLLM 最新表内嵌；失败自动快照兜底，见 nemesis-data/build.rs）
export NEMESIS_PRICES_REFRESH="${GIT_COMMIT}_$(date +%s)"

RUSTC_VERSION="$(rustc --version 2>/dev/null || echo "unknown")"

# Detect architecture (Apple Silicon vs Intel)
ARCH="$(uname -m)"
if [ "$ARCH" = "arm64" ]; then
    ARCH_LABEL="Apple Silicon (arm64)"
else
    ARCH_LABEL="Intel (x86_64)"
fi

echo "============================================"
echo " NemesisBot Rust Build (macOS)"
echo "============================================"
echo " Version:     $VERSION"
echo " Git Commit:  $GIT_COMMIT"
echo " Rustc:       $RUSTC_VERSION"
echo " Arch:        $ARCH_LABEL"
echo " Target Dir:  target/target_macos"
echo " Output Dir:  $BIN_DIR/"
echo "============================================"
echo ""

# ============================================
# Step 1: Clean (optional)
# ============================================
if [ "$CLEAN" = true ]; then
    echo "[Step 1/5] Cleaning target/target_macos..."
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
    # On macOS, node_modules from Windows/Linux may have incompatible binaries.
    # Detect mismatched platform packages and reinstall.
    NEED_REINSTALL=false
    if [ -d "web/node_modules" ]; then
        if [ "$ARCH" = "arm64" ]; then
            # Check for non-arm64 rollup
            if [ -f "web/node_modules/@rollup/rollup-linux-x64-gnu/package.json" ] && \
               [ ! -d "web/node_modules/@rollup/rollup-darwin-arm64" ]; then
                NEED_REINSTALL=true
                echo "  Detected non-macOS-arm64 node_modules, reinstalling..."
            fi
        else
            # Intel: check for non-darwin-x64
            if [ -f "web/node_modules/@rollup/rollup-linux-x64-gnu/package.json" ] && \
               [ ! -d "web/node_modules/@rollup/rollup-darwin-x64" ]; then
                NEED_REINSTALL=true
                echo "  Detected non-macOS-x64 node_modules, reinstalling..."
            fi
        fi
    fi

    if [ "$NEED_REINSTALL" = true ]; then
        rm -rf web/node_modules web/package-lock.json
    fi

    # Always run npm install to ensure all declared dependencies are present.
    echo "  Checking npm dependencies..."
    (cd web && npm install 2>&1) || {
        echo "  WARN npm install failed, skipping Vue build"
        echo ""
    }

    if [ -d "web/node_modules" ]; then
        echo "  Cleaning stale Vite assets (orphaned hashed chunks get embedded into the binary via include_dir!, bloating it ~2MB)..."
        rm -rf "crates/nemesis-web/static/assets"
        rm -f "web/.env"
        echo "  Running Vite build..."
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
# Step 3: Build main workspace (release)
# ============================================
echo "[Step 3/5] Building release (nemesisbot only, skipping test-tools)..."
START_TIME=$SECONDS

# git-https: libgit2 TLS 传输（board 档案 git 交付/repo_sync https 远端；
# macOS 走系统 SecureTransport，与 build-linux.sh 同款，BUG-20261218-016）
if ! cargo build --release -p nemesisbot --features git-https 2>&1; then
    echo ""
    echo "[ERROR] Build failed!"
    exit 1
fi

BUILD_DURATION=$(( SECONDS - START_TIME ))
echo "  OK Build completed in ${BUILD_DURATION}s"
echo ""

# ============================================
# Step 4: Build plugin shared libraries (release)
# ============================================
if [ "$SKIP_PLUGIN" = true ]; then
    echo "[Step 4/5] Plugin .dylib skipped (--skip-plugin)"
    echo ""
else
    echo "[Step 4/5] Building plugin shared libraries..."

    # --- plugin-ui ---
    PLUGIN_UI_DIR="plugins/plugin-ui"
    if [ -f "$PLUGIN_UI_DIR/Cargo.toml" ]; then
        echo "  Building plugin-ui..."
        DLL_START=$SECONDS
        if (cd "$PLUGIN_UI_DIR" && CARGO_TARGET_DIR="${ROOT_DIR}/target/target_macos/plugins/plugin-ui" cargo build --release 2>&1); then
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
        if (cd "$PLUGIN_ONNX_DIR" && CARGO_TARGET_DIR="${ROOT_DIR}/target/target_macos/plugins/plugin-onnx" cargo build --release 2>&1); then
            ONNX_DURATION=$(( SECONDS - ONNX_START ))
            echo "  OK Plugin-onnx built in ${ONNX_DURATION}s"
        else
            echo "  WARN Plugin-onnx build failed (non-fatal, continuing without plugin)"
        fi
    else
        echo "  SKIP $PLUGIN_ONNX_DIR/Cargo.toml not found"
    fi

    # --- plugin-wasm（WASM 插件宿主壳；缺席 = wasm 插件子系统诚实关闭） ---
    PLUGIN_WASM_DIR="plugins/plugin-wasm"
    if [ -f "$PLUGIN_WASM_DIR/Cargo.toml" ]; then
        echo "  Building plugin-wasm..."
        WASM_START=$SECONDS
        if (cd "$PLUGIN_WASM_DIR" && CARGO_TARGET_DIR="${ROOT_DIR}/target/target_macos/plugins/plugin-wasm" cargo build --release 2>&1); then
            WASM_DURATION=$(( SECONDS - WASM_START ))
            echo "  OK Plugin-wasm built in ${WASM_DURATION}s"
        else
            echo "  WARN Plugin-wasm build failed (non-fatal — wasm 插件子系统将不可用)"
        fi
    else
        echo "  SKIP $PLUGIN_WASM_DIR/Cargo.toml not found"
    fi
    echo ""

    # --- plugin-roaming（QUIC 中继服务器 + 名册注册表；QUIC 插件化 M1
    #     2026-10-23：iroh-relay/rcgen/rustls/axum 栈整体住进这个 .dylib，宿主
    #     二进制零增量；缺席 = 服务端面诚实降级 + CLI 动态隐藏，绝非装载失败） ---
    PLUGIN_ROAMING_DIR="plugins/plugin-roaming"
    if [ -f "$PLUGIN_ROAMING_DIR/Cargo.toml" ]; then
        echo "  Building plugin-roaming..."
        ROAMING_START=$SECONDS
        if (cd "$PLUGIN_ROAMING_DIR" && CARGO_TARGET_DIR="${ROOT_DIR}/target/target_macos/plugins/plugin-roaming" cargo build --release 2>&1); then
            ROAMING_DURATION=$(( SECONDS - ROAMING_START ))
            echo "  OK Plugin-roaming built in ${ROAMING_DURATION}s"
        else
            echo "  WARN Plugin-roaming build failed (non-fatal — QUIC relay server unavailable)"
        fi
    else
        echo "  SKIP $PLUGIN_ROAMING_DIR/Cargo.toml not found"
    fi
    echo ""

    # --- plugins_priv（私有插件子模块；外部 clone 不含它，缺席 = 诚实 SKIP——
    #     私有插件 .dylib 永不出现在公开构建。plugins_priv/plugins/ 下每个带
    #     Cargo.toml 的目录按一方插件同款构建；产物与一方插件共用 Step-5
    #     拷贝 lane 进 $BIN_DIR/plugins/。与 build-windows.bat :plugin_priv /
    #     build-linux.sh priv 段同链——BUG-20261220-008 平台孪生补齐） ---
    PRIV_BUILT=0
    if [ ! -d "plugins_priv/plugins" ]; then
        echo "  SKIP plugins_priv submodule not initialized (private plugins absent)"
    else
        for priv_dir in plugins_priv/plugins/*/; do
            [ -f "${priv_dir}Cargo.toml" ] || continue
            priv_name="$(basename "$priv_dir")"
            echo "  Building private plugin $priv_name..."
            if (cd "$priv_dir" && CARGO_TARGET_DIR="${ROOT_DIR}/target/target_macos/plugins/$priv_name" cargo build --release 2>&1); then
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
# Step 5: Copy to bin/bin_macos/
# ============================================
echo "[Step 5/5] Copying to ${BIN_DIR}/..."

mkdir -p "$BIN_DIR"

# Copy main binary (no .exe extension on macOS)
COPIED=()
RELEASE_DIR="$CARGO_TARGET_DIR/release"
if [ -f "$RELEASE_DIR/nemesisbot" ]; then
    cp "$RELEASE_DIR/nemesisbot" "$BIN_DIR/"
    chmod +x "$BIN_DIR/nemesisbot"
    SIZE=$(wc -c < "$RELEASE_DIR/nemesisbot")
    SIZE_MB=$(( SIZE / 1048576 ))
    COPIED+=("nemesisbot (${SIZE_MB} MB)")
fi

# Copy plugin .dylib to bin/bin_macos/plugins/
mkdir -p "$BIN_DIR/plugins"

# On macOS, cdylib produces .dylib (not .so)
UI_FOUND=false
for dylib_path in "target/target_macos/plugins/plugin-ui/release/libplugin_ui.dylib" \
                  "target/target_macos/plugins/plugin-ui/release/libplugin_ui.so"; do
    if [ -f "$dylib_path" ]; then
        cp "$dylib_path" "$BIN_DIR/plugins/"
        SIZE=$(wc -c < "$dylib_path")
        SIZE_MB=$(( SIZE / 1048576 ))
        COPIED+=("libplugin_ui.dylib (${SIZE_MB} MB)")
        UI_FOUND=true
        break
    fi
done
if [ "$UI_FOUND" = false ] && [ "$SKIP_PLUGIN" = false ]; then
    echo "  WARN libplugin_ui.dylib not found in build output"
fi

ONNX_FOUND=false
for dylib_path in "target/target_macos/plugins/plugin-onnx/release/libplugin_onnx.dylib" \
                  "target/target_macos/plugins/plugin-onnx/release/libplugin_onnx.so"; do
    if [ -f "$dylib_path" ]; then
        cp "$dylib_path" "$BIN_DIR/plugins/"
        SIZE=$(wc -c < "$dylib_path")
        SIZE_MB=$(( SIZE / 1048576 ))
        COPIED+=("libplugin_onnx.dylib (${SIZE_MB} MB)")
        ONNX_FOUND=true
        break
    fi
done
if [ "$ONNX_FOUND" = false ] && [ "$SKIP_PLUGIN" = false ]; then
    echo "  WARN libplugin_onnx.dylib not found in build output"
fi

# plugin-wasm 宿主壳（exe 旁 plugins/ 查找——缺席 = 子系统诚实关闭）
WASM_FOUND=false
for dylib_path in "target/target_macos/plugins/plugin-wasm/release/libplugin_wasm.dylib" \
                  "target/target_macos/plugins/plugin-wasm/release/libplugin_wasm.so"; do
    if [ -f "$dylib_path" ]; then
        cp "$dylib_path" "$BIN_DIR/plugins/"
        SIZE=$(wc -c < "$dylib_path")
        SIZE_MB=$(( SIZE / 1048576 ))
        COPIED+=("libplugin_wasm.dylib (${SIZE_MB} MB)")
        WASM_FOUND=true
        break
    fi
done
if [ "$WASM_FOUND" = false ] && [ "$SKIP_PLUGIN" = false ]; then
    echo "  WARN libplugin_wasm.dylib not found in build output (wasm 插件子系统将不可用)"
fi

# plugin-roaming QUIC 中继/名册面（exe 旁 plugins/ 查找——QUIC 插件化 M1：
# iroh 栈在 .dylib 内，宿主零增量；缺席 = 中继诚实降级 + CLI 动态隐藏）
ROAMING_FOUND=false
for dylib_path in "target/target_macos/plugins/plugin-roaming/release/libplugin_roaming.dylib" \
                  "target/target_macos/plugins/plugin-roaming/release/libplugin_roaming.so"; do
    if [ -f "$dylib_path" ]; then
        cp "$dylib_path" "$BIN_DIR/plugins/"
        SIZE=$(wc -c < "$dylib_path")
        SIZE_MB=$(( SIZE / 1048576 ))
        COPIED+=("libplugin_roaming.dylib (${SIZE_MB} MB)")
        ROAMING_FOUND=true
        break
    fi
done
if [ "$ROAMING_FOUND" = false ] && [ "$SKIP_PLUGIN" = false ]; then
    echo "  WARN libplugin_roaming.dylib not found in build output (QUIC relay server unavailable)"
fi

# 私有插件 .dylib 与一方插件共用拷贝 lane（子模块未初始化 = 空循环 no-op；
# .dylib/.so 双形态对齐本脚本既有插件拷贝惯例——BUG-20261220-008 平台孪生补齐）
if [ -d "plugins_priv/plugins" ]; then
    for priv_dir in plugins_priv/plugins/*/; do
        priv_name="$(basename "$priv_dir")"
        for dylib_path in "target/target_macos/plugins/$priv_name"/release/*.dylib \
                          "target/target_macos/plugins/$priv_name"/release/*.so; do
            if [ -f "$dylib_path" ]; then
                cp "$dylib_path" "$BIN_DIR/plugins/"
                SIZE=$(wc -c < "$dylib_path")
                SIZE_MB=$(( SIZE / 1048576 ))
                COPIED+=("$(basename "$dylib_path") (${SIZE_MB} MB)")
            fi
        done
    done
fi

echo "  OK Copied ${#COPIED[@]} file(s) to $BIN_DIR/"
echo ""

# ============================================
# Summary
# ============================================
echo "============================================"
echo " Build Summary (macOS)"
echo "============================================"
echo " Version: $VERSION"
echo " Commit:  $GIT_COMMIT"
echo " Arch:    $ARCH_LABEL"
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
