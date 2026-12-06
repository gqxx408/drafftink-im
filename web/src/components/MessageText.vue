<!--
  来源：HuLaSpark/HuLa (Apache-2.0)，参考 src/components/rightBox/renderMessage/Text.vue
  修改：2026-12-03 按校本 IM 极简模型重写；2026-12-05 恢复 @提及渲染，
        统一处理 URL 分段、复制、搜索命中高亮与 mention 标记。
  许可：本文件作为组合作品的一部分遵循 AGPLv3；原 Apache-2.0 声明见 THIRD_PARTY_NOTICES.md。
-->
<script setup lang="ts">
import { computed } from 'vue'
import { NButton, NTooltip } from 'naive-ui'

type SegmentKind = 'text' | 'url' | 'hit' | 'mention'
type Segment = { text: string; kind: SegmentKind }
type Marker = { start: number; end: number; kind: SegmentKind; priority: number }

const props = defineProps<{
  text: string
  highlight?: string
  mentions?: string[]
}>()

const URL_REGEX = /https?:\/\/[^\s<]+/g

const segments = computed<Segment[]>(() => {
  const source = props.text ?? ''
  const markers: Marker[] = []
  const add = (start: number, end: number, kind: SegmentKind, priority: number) => {
    if (end > start) markers.push({ start, end, kind, priority })
  }

  for (const match of source.matchAll(URL_REGEX)) {
    const start = match.index ?? 0
    add(start, start + match[0].length, 'url', 3)
  }

  const tokens = (props.mentions ?? [])
    .map((name) => `@${name}`)
    .filter((token) => token.length > 1)
    .sort((a, b) => b.length - a.length)
  for (const token of tokens) {
    let from = 0
    while (from < source.length) {
      const index = source.indexOf(token, from)
      if (index < 0) break
      add(index, index + token.length, 'mention', 4)
      from = index + token.length
    }
  }

  const keyword = props.highlight?.trim() ?? ''
  if (keyword) {
    const lower = source.toLowerCase()
    const needle = keyword.toLowerCase()
    let from = 0
    while (from < source.length) {
      const index = lower.indexOf(needle, from)
      if (index < 0) break
      add(index, index + needle.length, 'hit', 2)
      from = index + needle.length
    }
  }

  markers.sort(
    (a, b) => a.start - b.start || b.priority - a.priority || b.end - a.end,
  )
  const kept: Marker[] = []
  for (const marker of markers) {
    const last = kept[kept.length - 1]
    if (last && marker.start < last.end) continue
    kept.push(marker)
  }

  const result: Segment[] = []
  let cursor = 0
  for (const marker of kept) {
    if (marker.start > cursor) {
      result.push({ text: source.slice(cursor, marker.start), kind: 'text' })
    }
    result.push({ text: source.slice(marker.start, marker.end), kind: marker.kind })
    cursor = marker.end
  }
  if (cursor < source.length) result.push({ text: source.slice(cursor), kind: 'text' })
  return result.length > 0 ? result : [{ text: source, kind: 'text' }]
})

function copyUrl(url: string): void {
  void navigator.clipboard?.writeText(url)
}
</script>

<template>
  <span class="message-text">
    <template v-for="(segment, index) in segments" :key="index">
      <span v-if="segment.kind === 'text'">{{ segment.text }}</span>
      <mark v-else-if="segment.kind === 'hit'" class="search-hit">{{ segment.text }}</mark>
      <span v-else-if="segment.kind === 'mention'" class="mention">{{ segment.text }}</span>
      <span v-else class="url-fragment">
        <span class="url-label">{{ segment.text }}</span>
        <NTooltip placement="top" :show-arrow="false">
          <template #trigger>
            <NButton size="tiny" quaternary class="copy-url" @click.stop="copyUrl(segment.text)">
              复制
            </NButton>
          </template>
          复制网址
        </NTooltip>
      </span>
    </template>
  </span>
</template>

<style scoped>
.message-text {
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}

.url-fragment {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  max-width: 100%;
}

.url-label {
  color: var(--accent);
  text-decoration: underline;
  text-underline-offset: 2px;
}

.copy-url {
  padding: 0 4px;
  height: 18px;
}

.search-hit {
  padding: 0 2px;
  border-radius: 3px;
  background: var(--search-hit);
  color: inherit;
}

.mention {
  padding: 0 3px;
  border-radius: 4px;
  background: var(--accent-soft);
  color: var(--accent);
  font-weight: 600;
}
</style>
