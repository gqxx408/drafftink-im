<!--
  来源：HuLaSpark/HuLa (Apache-2.0)，参考 src/components/rightBox/emoticon/index.vue
        与 src/stores/emoji.ts 的“分组网格 + 最近使用”交互。
  修改：2026-12-04，按校本 IM 极简模型重写——仅使用 Unicode emoji 直接插入文本，
        不引入自定义表情包下载、图片缓存、Worker、虚拟列表与后端资源目录。
  许可：本文件作为组合作品的一部分遵循 AGPLv3；原 Apache-2.0 声明见 THIRD_PARTY_NOTICES.md。
-->
<script setup lang="ts">
import { ref } from 'vue'

const emit = defineEmits<{ select: [emoji: string] }>()

const GROUPS = [
  { name: '常用', items: ['😀', '😂', '👍', '🙏', '👏', '❤️', '🎉', '✅', '❓', '⏰'] },
  { name: '教学', items: ['📚', '✏️', '📝', '📌', '📎', '🔔', '📢', '🧑‍🏫', '👨‍🎓', '🏫'] },
  { name: '情绪', items: ['😊', '😅', '🤔', '😭', '😡', '🥳', '😴', '🤝', '💪', '🌟'] },
]

const RECENT_KEY = 'drafftink-im-recent-emojis'
const recent = ref<string[]>(readRecent())

function readRecent(): string[] {
  try {
    const raw = localStorage.getItem(RECENT_KEY)
    const parsed: unknown = raw ? JSON.parse(raw) : []
    return Array.isArray(parsed) ? parsed.filter((item): item is string => typeof item === 'string').slice(0, 10) : []
  } catch {
    return []
  }
}

function choose(emoji: string): void {
  emit('select', emoji)
  recent.value = [emoji, ...recent.value.filter((item) => item !== emoji)].slice(0, 10)
  localStorage.setItem(RECENT_KEY, JSON.stringify(recent.value))
}
</script>

<template>
  <div class="emoji-panel">
    <template v-if="recent.length > 0">
      <div class="emoji-group-title">最近使用</div>
      <div class="emoji-grid">
        <button
          v-for="emoji in recent"
          :key="`recent-${emoji}`"
          type="button"
          class="emoji-item"
          @click="choose(emoji)"
        >
          {{ emoji }}
        </button>
      </div>
    </template>

    <template v-for="group in GROUPS" :key="group.name">
      <div class="emoji-group-title">{{ group.name }}</div>
      <div class="emoji-grid">
        <button
          v-for="emoji in group.items"
          :key="`${group.name}-${emoji}`"
          type="button"
          class="emoji-item"
          @click="choose(emoji)"
        >
          {{ emoji }}
        </button>
      </div>
    </template>
  </div>
</template>

<style scoped>
.emoji-panel {
  width: 320px;
  max-height: 320px;
  overflow-y: auto;
  padding: 10px;
}

.emoji-group-title {
  margin: 6px 0 6px;
  color: var(--muted);
  font-size: 11px;
}

.emoji-grid {
  display: grid;
  grid-template-columns: repeat(5, 1fr);
  gap: 4px;
}

.emoji-item {
  display: grid;
  place-items: center;
  height: 36px;
  border: 0;
  border-radius: 8px;
  background: transparent;
  color: var(--text);
  font-size: 20px;
  cursor: pointer;
}

.emoji-item:hover {
  background: var(--accent-soft);
}
</style>
