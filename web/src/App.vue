<script setup lang="ts">
import { onMounted, onUnmounted, ref, watch } from 'vue'
import * as api from './api'
import { useImStore } from './stores/im'
import ConversationList from './components/ConversationList.vue'
import OrgDirectory from './components/OrgDirectory.vue'
import ChatWindow from './components/ChatWindow.vue'
import AuthDialog from './components/AuthDialog.vue'

const store = useImStore()
const activeTab = ref<'chats' | 'contacts'>('chats')
const theme = ref<'dark' | 'light'>('light')
const showServerDialog = ref(false)
const serverInput = ref('wss://127.0.0.1:9443')
const serverError = ref('')
const savingServer = ref(false)
const showAuthDialog = ref(false)
const loggedIn = ref(false)

async function checkServerConfig() {
  try {
    const configured = await api.getServerUrl()
    if (configured === null) {
      showServerDialog.value = true
      return
    }
    await refreshAuthState(configured)
  } catch {
    showServerDialog.value = true
  }
}

async function refreshAuthState(serverUrl: string) {
  try {
    const state = await api.authState()
    loggedIn.value = state.loggedIn
    // 离线演示（空地址）无需登录；连接服务端则未登录时弹登录框。
    if (serverUrl && !state.loggedIn) showAuthDialog.value = true
  } catch {
    // 查询失败不阻塞主流程
  }
}

// 强制鉴权的服务端会让 bootstrap 失败：出现未授权错误时引导重新登录。
watch(
  () => store.error,
  (value) => {
    if (value.includes('E_IM_UNAUTHORIZED') || value.includes('E_IM_NOT_FOUND')) {
      void api
        .authState()
        .then((state) => {
          loggedIn.value = state.loggedIn
          if (!state.loggedIn && state.serverUrl) showAuthDialog.value = true
        })
        .catch(() => {})
    }
  },
)

function openServerDialog() {
  serverInput.value = 'wss://127.0.0.1:9443'
  serverError.value = ''
  showServerDialog.value = true
}

async function saveServer() {
  const url = serverInput.value.trim()
  if (url && !/^wss?:\/\//i.test(url)) {
    serverError.value = '请输入 ws:// 或 wss:// 开头的地址'
    return
  }
  savingServer.value = true
  serverError.value = ''
  try {
    await api.setServerUrl(url)
    // 保存后 Rust 侧会重启应用，这里不再继续。
  } catch (err) {
    serverError.value = err instanceof Error ? err.message : String(err)
    savingServer.value = false
  }
}

async function useOffline() {
  await api.setServerUrl('')
}

function applyTheme(next: 'dark' | 'light') {
  theme.value = next
  document.documentElement.dataset.theme = next
  localStorage.setItem('drafftink-im-theme', next)
}

function toggleTheme() {
  applyTheme(theme.value === 'dark' ? 'light' : 'dark')
}

async function openChatFromDirectory(convId: string) {
  activeTab.value = 'chats'
  await store.selectConversation(convId)
}

onMounted(() => {
  const saved = localStorage.getItem('drafftink-im-theme')
  applyTheme(saved === 'dark' ? 'dark' : 'light')
  void checkServerConfig()
  void store.startListeners()
  void store.initialize()
})

onUnmounted(() => {
  store.stopListeners()
})
</script>

<template>
  <div class="app-shell">
    <nav class="rail" aria-label="主导航">
      <img class="rail-logo" src="./assets/app-icon.png" alt="校本 IM" />
      <div
        class="rail-btn"
        :class="{ active: activeTab === 'chats' }"
        title="消息"
        @click="activeTab = 'chats'"
      >
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
          <path d="M21 11.5a8.4 8.4 0 0 1-9 8.4 9.1 9.1 0 0 1-4-.9L3 21l1.9-4.8A8.4 8.4 0 0 1 12 3.1a8.4 8.4 0 0 1 9 8.4Z" />
        </svg>
      </div>
      <div
        class="rail-btn"
        :class="{ active: activeTab === 'contacts' }"
        title="通讯录"
        @click="activeTab = 'contacts'"
      >
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
          <path d="M16 21v-2a4 4 0 0 0-4-4H6a4 4 0 0 0-4 4v2" />
          <circle cx="9" cy="7" r="4" />
          <path d="M22 21v-2a4 4 0 0 0-3-3.9M16 3.1a4 4 0 0 1 0 7.8" />
        </svg>
      </div>
      <div class="rail-btn" title="收藏（即将支持）">
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
          <path d="m12 3 2.7 5.5 6.1.9-4.4 4.3 1 6.1-5.4-2.9-5.4 2.9 1-6.1L3.2 9.4l6.1-.9L12 3Z" />
        </svg>
      </div>
      <div class="rail-btn" title="设置（即将支持）">
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
          <circle cx="12" cy="12" r="3" />
          <path d="M19.4 15a1.7 1.7 0 0 0 .3 1.9l.1.1-2.8 2.8-.1-.1a1.7 1.7 0 0 0-1.9-.3 1.7 1.7 0 0 0-1 1.6V21h-4v-.1a1.7 1.7 0 0 0-1-1.6 1.7 1.7 0 0 0-1.9.3l-.1.1L4.2 17l.1-.1a1.7 1.7 0 0 0 .3-1.9 1.7 1.7 0 0 0-1.6-1H3v-4h.1a1.7 1.7 0 0 0 1.6-1 1.7 1.7 0 0 0-.3-1.9L4.2 7 7 4.2l.1.1a1.7 1.7 0 0 0 1.9.3A1.7 1.7 0 0 0 10 3V3h4v.1a1.7 1.7 0 0 0 1 1.6 1.7 1.7 0 0 0 1.9-.3l.1-.1L19.8 7l-.1.1a1.7 1.7 0 0 0-.3 1.9 1.7 1.7 0 0 0 1.6 1H21v4h-.1a1.7 1.7 0 0 0-1.5 1Z" />
        </svg>
      </div>
      <div class="rail-spacer" />
      <button type="button" class="rail-btn" :title="theme === 'dark' ? '切换浅色' : '切换深色'" @click="toggleTheme">
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
          <circle cx="12" cy="12" r="4" />
          <path d="M12 2v2M12 20v2M4.9 4.9l1.4 1.4M17.7 17.7l1.4 1.4M2 12h2M20 12h2M4.9 19.1l1.4-1.4M17.7 6.3l1.4-1.4" />
        </svg>
      </button>
      <div class="rail-avatar" :title="store.me">{{ (store.me || '我').slice(0, 1).toUpperCase() }}</div>
    </nav>

    <aside class="sidebar">
      <header class="brand">
        <div class="brand-title">{{ activeTab === 'chats' ? '消息' : '通讯录' }}</div>
        <div class="brand-sub">家校沟通 · 安全可信</div>
      </header>

      <div class="identity">
        <span class="identity-dot" />
        <span>当前身份：{{ store.me || '加载中…' }}</span>
      </div>

      <ConversationList v-if="activeTab === 'chats'" />
      <OrgDirectory v-else @open-chat="openChatFromDirectory" />

      <footer class="sidebar-footer">
        <span>
          {{ store.demoMode ? '离线演示模式' : store.connected ? 'WSS 服务端已连接' : '连接中断 · 自动重连中' }}
        </span>
        <button type="button" class="footer-link" @click="openServerDialog">服务器设置</button>
        <button type="button" class="footer-link" @click="showAuthDialog = true">
          {{ loggedIn ? '切换账号' : '登录' }}
        </button>
        <span>Protobuf · SQLite · WAL · AES-256-GCM</span>
        <a
          class="source-link"
          href="https://github.com/gqxx408/drafftink-im"
          target="_blank"
          rel="noopener noreferrer"
        >源码 / AGPLv3</a>
      </footer>
    </aside>

    <main class="main-pane">
      <ChatWindow />
    </main>
  </div>

  <div v-if="showServerDialog" class="server-dialog-mask">
    <div class="server-dialog" role="dialog" aria-modal="true" aria-labelledby="server-dialog-title">
      <img class="dialog-logo" src="./assets/app-icon.png" alt="" />
      <h2 id="server-dialog-title">连接服务端</h2>
      <p class="dialog-desc">输入 WSS 服务端地址后保存，应用会自动重启并使用该地址。</p>
      <input
        v-model="serverInput"
        class="server-input"
        type="url"
        spellcheck="false"
        placeholder="wss://127.0.0.1:9443"
        @keydown.enter="saveServer"
      />
      <div v-if="serverError" class="server-error">{{ serverError }}</div>
      <div class="dialog-hint">本机默认服务：wss://127.0.0.1:9443</div>
      <div class="dialog-actions">
        <button type="button" class="dialog-secondary" @click="useOffline">离线演示</button>
        <button type="button" class="dialog-primary" :disabled="savingServer" @click="saveServer">
          {{ savingServer ? '保存中…' : '保存并重启' }}
        </button>
      </div>
    </div>
  </div>

  <AuthDialog v-if="showAuthDialog" @close="showAuthDialog = false" />
</template>

<style scoped>
.footer-link {
  align-self: flex-start;
  padding: 0;
  border: 0;
  background: transparent;
  color: var(--accent);
  font-size: 10px;
  cursor: pointer;
}

.footer-link:hover {
  text-decoration: underline;
}

.server-dialog-mask {
  position: fixed;
  inset: 0;
  z-index: 1000;
  display: grid;
  place-items: center;
  background: rgba(8, 14, 28, 0.55);
  backdrop-filter: blur(6px);
}

.server-dialog {
  width: 420px;
  max-width: calc(100vw - 40px);
  padding: 28px;
  border: 1px solid var(--border);
  border-radius: 20px;
  background: var(--panel);
  box-shadow: 0 24px 70px rgba(8, 14, 28, 0.35);
}

.dialog-logo {
  width: 44px;
  height: 44px;
  display: grid;
  place-items: center;
  margin-bottom: 16px;
  border-radius: 14px;
  background: linear-gradient(135deg, #6aa1ff, #3f6cf0);
  color: #fff;
  font-weight: 800;
  box-shadow: 0 8px 20px rgba(63, 108, 240, 0.3);
}

.server-dialog h2 {
  margin: 0 0 8px;
  font-size: 20px;
}

.dialog-desc {
  margin: 0 0 18px;
  color: var(--muted);
  font-size: 12px;
  line-height: 1.6;
}

.server-input {
  width: 100%;
  padding: 11px 14px;
  border: 1px solid var(--border);
  border-radius: 12px;
  background: var(--panel-soft);
  color: var(--text);
  font-size: 13px;
  outline: none;
}

.server-input:focus {
  border-color: var(--accent);
  box-shadow: 0 0 0 3px var(--accent-soft);
}

.server-error {
  margin-top: 8px;
  color: var(--danger);
  font-size: 11px;
}

.dialog-hint {
  margin-top: 10px;
  color: var(--muted);
  font-size: 11px;
}

.dialog-actions {
  display: flex;
  justify-content: flex-end;
  gap: 10px;
  margin-top: 24px;
}

.dialog-actions button {
  padding: 9px 16px;
  border-radius: 10px;
  font-size: 12px;
  cursor: pointer;
}

.dialog-secondary {
  border: 1px solid var(--border);
  background: var(--panel-soft);
  color: var(--muted);
}

.dialog-primary {
  border: 0;
  background: linear-gradient(135deg, #6aa1ff, #3f6cf0);
  color: #fff;
  box-shadow: 0 8px 18px rgba(63, 108, 240, 0.25);
}

.dialog-primary:disabled {
  opacity: 0.6;
  cursor: default;
}

img.rail-logo,
img.dialog-logo {
  display: block;
  padding: 0;
  background: transparent;
  box-shadow: none;
  object-fit: contain;
}
</style>

