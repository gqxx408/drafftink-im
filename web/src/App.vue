<script setup lang="ts">
import { onMounted, onUnmounted } from 'vue'
import { useImStore } from './stores/im'
import ConversationList from './components/ConversationList.vue'
import ChatWindow from './components/ChatWindow.vue'

const store = useImStore()

onMounted(() => {
  void store.startListeners()
  void store.initialize()
})

onUnmounted(() => {
  store.stopListeners()
})
</script>

<template>
  <div class="app-shell">
    <aside class="sidebar">
      <header class="brand">
        <div class="brand-title">校本 IM</div>
        <div class="brand-sub">消息必达 · 业务闭环 · 数据不出校</div>
      </header>

      <div class="identity">
        <span class="identity-dot" />
        <span>当前身份：{{ store.me || '加载中…' }}</span>
      </div>

      <ConversationList />

      <footer class="sidebar-footer">
        <span>{{ store.demoMode ? '离线演示模式' : 'WSS 服务端已连接' }}</span>
        <span>Protobuf · SQLite · WAL · AES-256-GCM</span>
      </footer>
    </aside>

    <main class="main-pane">
      <ChatWindow />
    </main>
  </div>
</template>
