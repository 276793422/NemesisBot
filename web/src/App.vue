<script setup lang="ts">
import { onMounted, onUnmounted } from 'vue'
import { useAuthStore } from './stores/auth'
import { useAppStore } from './stores/app'
import AuthOverlay from './components/AuthOverlay.vue'
import AppLayout from './components/AppLayout.vue'
// M6（devtool-upgrade 阶段 7）：Ctrl+K 命令面板（三源合一）。
import CommandPalette from './components/CommandPalette.vue'
import { useCommandPalette } from './composables/useCommandPalette'
// 全局自定义右键菜单（2026-11-12 子需求 B）：listener 注册 + 浮层挂载。
import ContextMenu from './components/ContextMenu.vue'
import { installContextMenu } from './composables/useContextMenu'

const auth = useAuthStore()
const appStore = useAppStore()
const palette = useCommandPalette()

function handleKeydown(e: KeyboardEvent) {
  if (e.ctrlKey && e.key === 'b') {
    e.preventDefault()
    appStore.toggleSidebar()
  }
  // M6：Ctrl/Cmd+K 命令面板（preventDefault 拦浏览器地址栏聚焦；metaKey
  // 覆盖 macOS ⌘K）。认证覆盖层打开时无意义，可见性由 AppLayout 挂载点
  // 决定（AuthOverlay 分支不渲染面板）。
  if ((e.ctrlKey || e.metaKey) && (e.key === 'k' || e.key === 'K')) {
    e.preventDefault()
    palette.toggle()
  }
}

onMounted(async () => {
  document.addEventListener('keydown', handleKeydown)
  // 右键菜单 listener 一次性注册（开关 off 态 = listener 直通，零行为变化）。
  installContextMenu()

  // BUG-20261207-016：preview 绕过钉死在 dev 构建（import.meta.env.DEV 生产恒 false，回落正常认证链）。
  const isPreview = import.meta.env.DEV && new URLSearchParams(location.search).has('preview')
  if (isPreview) {
    auth.authenticated = true
    return
  }

  // Auto-login: try various token sources
  let tokenFromURL = ''

  // URL fragment token
  if (location.hash.includes('__dashboard_token=')) {
    const match = location.hash.match(/__dashboard_token=([^&#]+)/)
    if (match) {
      tokenFromURL = decodeURIComponent(match[1])
      history.replaceState(null, '', location.pathname + location.search)
    }
  }

  if (tokenFromURL) {
    await auth.autoLogin(tokenFromURL)
  } else if (window.__DASHBOARD_TOKEN__) {
    await auth.autoLogin(window.__DASHBOARD_TOKEN__)
  } else if (window.runtime && window.runtime.EventsOn) {
    window.runtime.EventsOn('dashboard-token', async (token: string) => {
      if (token && !auth.authenticated) {
        await auth.autoLogin(token)
      }
    })
  } else {
    const token = localStorage.getItem('nemesisbot_auth_token')
    if (token) {
      await auth.autoLogin(token)
    }
  }
})

onUnmounted(() => {
  document.removeEventListener('keydown', handleKeydown)
})
</script>

<template>
  <AuthOverlay v-if="!auth.authenticated" />
  <AppLayout v-else />
  <!-- M6：Teleport to body，挂哪都行；认证后才有意义，跟随 AppLayout 分支。 -->
  <CommandPalette v-if="auth.authenticated" />
  <!-- 全局自定义右键菜单浮层（Teleport to body；off 态永不显示）。 -->
  <ContextMenu />
</template>
