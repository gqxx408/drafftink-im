<!--
  登录弹窗：账号口令换取服务端 token 并同步会话密钥，成功后由 Rust 侧重启生效。
  仅在已配置服务器地址时弹出；离线演示模式无需登录。
-->
<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import * as api from '../api'
import { useImStore } from '../stores/im'

const emit = defineEmits<{ close: [] }>()
const store = useImStore()

const userId = ref('')
const password = ref('')
const submitting = ref(false)
const localError = ref('')
const apiServerUrl = ref<string | null>(null)

const serverUrl = computed(() => apiServerUrl.value ?? '')

onMounted(async () => {
  try {
    const state = await api.authState()
    apiServerUrl.value = state.serverUrl
    if (state.userId && !userId.value) {
      userId.value = state.userId
    }
  } catch {
    // 忽略：登录界面仍可用
  }
})

async function submit() {
  const id = userId.value.trim()
  if (!id || !password.value) {
    localError.value = '请输入用户名和密码'
    return
  }
  submitting.value = true
  localError.value = ''
  try {
    await api.login(id, password.value)
    // 成功后 Rust 侧重启应用；此处不会再执行。
  } catch (err) {
    const text = err instanceof Error ? err.message : String(err)
    localError.value = text.includes('E_IM_UNAUTHORIZED')
      ? '用户名或密码错误'
      : text.includes('E_IM_TRANSPORT')
        ? '无法连接服务器，请检查服务端是否开启登录鉴权'
        : text
    submitting.value = false
    password.value = ''
  }
}

function cancel() {
  emit('close')
}
</script>

<template>
  <div class="auth-dialog-mask">
    <div class="auth-dialog" role="dialog" aria-modal="true" aria-labelledby="auth-title">
      <h2 id="auth-title">登录校本 IM</h2>
      <p class="auth-desc">
        使用学校分配的账号登录；登录后服务端按成员身份下发会话密钥，
        消息正文按会话加密，跨端可解密。服务器：{{ serverUrl || '未配置' }}
      </p>

      <input
        v-model="userId"
        class="auth-input"
        type="text"
        autocomplete="username"
        spellcheck="false"
        placeholder="用户名，例如 teacher_1"
        @keydown.enter="submit"
      />
      <input
        v-model="password"
        class="auth-input"
        type="password"
        autocomplete="current-password"
        placeholder="密码"
        @keydown.enter="submit"
      />

      <div v-if="localError" class="auth-error">{{ localError }}</div>
      <div v-else-if="store.error" class="auth-error">{{ store.error }}</div>

      <div class="auth-actions">
        <button type="button" class="auth-secondary" @click="cancel">稍后再说</button>
        <button
          type="button"
          class="auth-primary"
          :disabled="submitting"
          @click="submit"
        >
          {{ submitting ? '登录中…' : '登录并重启' }}
        </button>
      </div>
    </div>
  </div>
</template>

<style scoped>
.auth-dialog-mask {
  position: fixed;
  inset: 0;
  z-index: 1100;
  display: grid;
  place-items: center;
  background: rgba(8, 14, 28, 0.55);
  backdrop-filter: blur(6px);
}

.auth-dialog {
  width: 420px;
  max-width: calc(100vw - 40px);
  padding: 28px;
  border: 1px solid var(--border);
  border-radius: 20px;
  background: var(--panel);
  box-shadow: 0 24px 70px rgba(8, 14, 28, 0.35);
}

.auth-dialog h2 {
  margin: 0 0 8px;
  font-size: 20px;
}

.auth-desc {
  margin: 0 0 18px;
  color: var(--muted);
  font-size: 12px;
  line-height: 1.6;
}

.auth-input {
  width: 100%;
  margin-bottom: 12px;
  padding: 11px 14px;
  border: 1px solid var(--border);
  border-radius: 12px;
  background: var(--panel-soft);
  color: var(--text);
  font-size: 13px;
  outline: none;
}

.auth-input:focus {
  border-color: var(--accent);
  box-shadow: 0 0 0 3px var(--accent-soft);
}

.auth-error {
  margin: 4px 0 8px;
  color: var(--danger);
  font-size: 11px;
}

.auth-actions {
  display: flex;
  justify-content: flex-end;
  gap: 10px;
  margin-top: 16px;
}

.auth-actions button {
  padding: 9px 16px;
  border-radius: 10px;
  font-size: 12px;
  cursor: pointer;
}

.auth-secondary {
  border: 1px solid var(--border);
  background: var(--panel-soft);
  color: var(--muted);
}

.auth-primary {
  border: 0;
  background: linear-gradient(135deg, #6aa1ff, #3f6cf0);
  color: #fff;
  box-shadow: 0 8px 18px rgba(63, 108, 240, 0.25);
}

.auth-primary:disabled {
  opacity: 0.6;
  cursor: default;
}
</style>
