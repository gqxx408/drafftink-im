<script setup lang="ts">
import { computed, ref } from 'vue'
import { NButton, NVirtualList } from 'naive-ui'
import { useImStore } from '../stores/im'
import MessageBubble from './MessageBubble.vue'

const store = useImStore()
const draft = ref('')

const title = computed(() => store.activeConversation?.title ?? '请选择会话')
const kindLabel = computed(() =>
  store.activeConversation?.kind === 'group' ? '教研组 · 工作通知' : '家校通知 · 单线私聊',
)

function submit() {
  if (!draft.value.trim()) return
  void store.send(draft.value)
  draft.value = ''
}

function onKeydown(event: KeyboardEvent) {
  if (event.key === 'Enter' && !event.shiftKey) {
    event.preventDefault()
    submit()
  }
}
</script>

<template>
  <section class="chat-pane">
    <header class="chat-header">
      <div>
        <div class="chat-title">{{ title }}</div>
        <div class="chat-subtitle">{{ kindLabel }} · 会话级序号保证不丢不重有序</div>
      </div>
      <div class="chat-actions">
        <NButton size="small" secondary :disabled="store.busy" @click="store.sync()">
          拉取增量
        </NButton>
        <NButton
          v-if="store.demoMode"
          size="small"
          secondary
          type="primary"
          :disabled="store.busy"
          @click="store.demoReply('收到，我会按时提交。')"
        >
          模拟家长回复
        </NButton>
        <span v-else class="mode-chip">WSS 已连接</span>
      </div>
    </header>

    <div v-if="store.error" class="error-banner">{{ store.error }}</div>

    <div class="message-area">
      <div v-if="store.messages.length === 0" class="empty-hint chat-empty">
        暂无消息。发送一条通知，或点击「模拟家长回复」验证回执闭环。
      </div>
      <NVirtualList v-else :items="store.messages" :item-size="86" style="height: 100%">
        <template #default="{ item }">
          <MessageBubble :message="item" />
        </template>
      </NVirtualList>
    </div>

    <footer class="composer">
      <textarea
        v-model="draft"
        class="composer-input"
        rows="2"
        placeholder="输入通知内容，Enter 发送，Shift+Enter 换行"
        @keydown="onKeydown"
      />
      <NButton type="primary" :disabled="!draft.trim() || store.busy" @click="submit">
        发送
      </NButton>
    </footer>
  </section>
</template>
