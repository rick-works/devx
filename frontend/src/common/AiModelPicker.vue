<template>
  <el-dropdown
    ref="dropRef"
    trigger="click"
    :placement="placement"
    popper-class="ai-model-dropdown ai-model-picker-pop"
    @visible-change="onVisibleChange"
  >
    <button class="composer-pick" type="button" :title="currentLabel">
      <el-icon :size="12"><Cpu /></el-icon>
      <span class="composer-pick-tx">{{ currentLabel }}</span>
      <el-icon :size="12" class="composer-pick-caret"><ArrowDown /></el-icon>
    </button>
    <template #dropdown>
      <div class="mp-wrap">
        <!-- 左侧：当前（或悬停）模型详情 + 思考强度 / 上下文（自动选择且未悬停时不显示） -->
        <div v-if="activeModel" class="mp-detail">
          <div class="mp-head">
            <div class="mp-name">{{ activeModel.name || activeModel.model }}</div>
            <div class="mp-sub">{{ activeModel.model }}<template v-if="hostOf(activeModel.baseUrl)"> · {{ hostOf(activeModel.baseUrl) }}</template></div>
          </div>
          <div class="mp-info">
            <div class="mp-info-row">
              <span class="mp-info-label">{{ $t('ai.modelDetailModel') }}</span>
              <span class="mp-info-val" :title="activeModel.model">{{ activeModel.model || '—' }}</span>
            </div>
            <div class="mp-info-row">
              <span class="mp-info-label">{{ $t('ai.modelDetailBaseUrl') }}</span>
              <span class="mp-info-val" :title="activeModel.baseUrl">{{ hostOf(activeModel.baseUrl) || '—' }}</span>
            </div>
          </div>

          <div class="mp-block">
            <div class="mp-block-title">{{ $t('ai.thoughtStrength') }}</div>
            <input
              class="mp-range"
              type="range"
              min="0"
              :max="EFFORTS.length - 1"
              step="1"
              :value="effortIndex"
              :style="{ '--pct': effortPct + '%' }"
              :aria-label="$t('ai.thoughtStrength')"
              @input="onEffortInput"
              @change="commitEffort"
            />
            <div class="mp-ticks">
              <button
                v-for="(level, i) in EFFORTS"
                :key="level.value"
                type="button"
                class="mp-tick"
                :class="{ active: i === effortIndex }"
                @click="setEffort(i)"
              >{{ $t(level.labelKey) }}</button>
            </div>
          </div>

          <div class="mp-block">
            <div class="mp-block-title">{{ $t('ai.contextSize') }}</div>
            <input
              class="mp-range"
              type="range"
              min="0"
              :max="CONTEXTS.length - 1"
              step="1"
              :value="contextIndex"
              :style="{ '--pct': contextPct + '%' }"
              :aria-label="$t('ai.contextSize')"
              @input="onContextInput"
              @change="commitContext"
            />
            <div class="mp-ticks">
              <button
                v-for="(item, i) in CONTEXTS"
                :key="item.value"
                type="button"
                class="mp-tick"
                :class="{ active: i === contextIndex }"
                @click="setContext(i)"
              >{{ item.label }}</button>
            </div>
          </div>
          <div v-if="saving" class="mp-saving">{{ $t('ai.modelSaving') }}</div>
        </div>

        <!-- 右侧：模型清单（悬停预览参数，点击选中） -->
        <div class="mp-list">
          <div class="ai-dd-head">{{ $t('ai.pickModel') }}</div>
          <div class="mp-items">
            <button
              type="button"
              class="mp-item"
              :class="{ active: !modelValue || modelValue === 'auto' }"
              :title="$t('ai.modelAutoTip')"
              @click="choose('auto')"
              @mouseenter="hoverId = ''"
            >
              <span class="mp-item-name">{{ $t('ai.modelAuto') }}</span>
              <el-icon v-if="!modelValue || modelValue === 'auto'" class="mp-check"><Select /></el-icon>
            </button>
            <button
              v-for="m in models"
              :key="m.id"
              type="button"
              class="mp-item"
              :class="{ active: modelValue === m.id }"
              :title="m.baseUrl || m.model"
              @click="choose(m.id)"
              @mouseenter="hoverId = m.id"
            >
              <span class="mp-item-name">{{ m.name || m.model }}</span>
              <el-icon v-if="modelValue === m.id" class="mp-check"><Select /></el-icon>
            </button>
          </div>
        </div>
      </div>
    </template>
  </el-dropdown>
</template>

<script setup>
import { computed, ref, watch } from 'vue'
import { ElMessage } from 'element-plus'
import { ArrowDown, Cpu, Select } from '@element-plus/icons-vue'
import { getAiConfig, saveAiConfig } from '../api'
import { t } from '../utils/i18n'
import { errMsg } from '../utils/errMsg'

const props = defineProps({
  /** 当前选中的模型 id；'auto' = 自动挑选 */
  modelValue: { type: String, default: 'auto' },
  /** /api/ai/config 返回的模型列表（每项带 reasoningEffort / contextSizeKb） */
  models: { type: Array, default: () => [] },
  placement: { type: String, default: 'top-start' }
})
const emit = defineEmits(['update:modelValue', 'visible-change', 'saved'])

const EFFORTS = [
  { value: 'low', labelKey: 'ai.effortLow' },
  { value: 'medium', labelKey: 'ai.effortMedium' },
  { value: 'high', labelKey: 'ai.effortHigh' },
  { value: 'xhigh', labelKey: 'ai.effortXHigh' },
  { value: 'max', labelKey: 'ai.effortMax' }
]
const CONTEXTS = [
  { value: 300, label: '300K' },
  { value: 600, label: '600K' },
  { value: 1000, label: '1M' }
]

const dropRef = ref(null)
const hoverId = ref('')
const draftEffort = ref('high')
const draftContext = ref(300)
const saving = ref(false)
let queuedPatch = null

const normalizeEffort = (raw) => {
  const value = String(raw || '').trim().toLowerCase().replace(/[-_\s]/g, '')
  if (value === 'low' || value === 'medium' || value === 'high' || value === 'xhigh' || value === 'max') return value
  if (value === 'extrahigh') return 'xhigh'
  if (value === 'maximum') return 'max'
  return 'high'
}
const normalizeContext = (raw) => {
  const n = Number(raw) || 0
  if (n <= 450) return 300
  if (n <= 800) return 600
  return 1000
}

const currentLabel = computed(() => {
  if (!props.modelValue || props.modelValue === 'auto') return 'Auto'
  const m = props.models.find(x => x.id === props.modelValue)
  return (m && (m.name || m.model)) || 'Auto'
})

const isAutoSelected = computed(() => !props.modelValue || props.modelValue === 'auto')

const activeModel = computed(() => {
  const list = Array.isArray(props.models) ? props.models : []
  // 悬停任意模型项都展示它的配置卡片（自动选择时也能悬停预览某个模型的参数）
  if (hoverId.value) {
    const hovered = list.find(m => m.id === hoverId.value)
    if (hovered) return hovered
  }
  // 自动选择且没有悬停时不展示固定模型的参数卡片
  if (isAutoSelected.value) return null
  return list.find(m => m.id === props.modelValue) || null
})

const syncDraft = () => {
  const m = activeModel.value
  draftEffort.value = normalizeEffort(m?.reasoningEffort)
  draftContext.value = normalizeContext(m?.contextSizeKb)
}
watch(
  () => [activeModel.value?.id, activeModel.value?.reasoningEffort, activeModel.value?.contextSizeKb],
  syncDraft,
  { immediate: true }
)

const effortIndex = computed(() => Math.max(0, EFFORTS.findIndex(e => e.value === draftEffort.value)))
const contextIndex = computed(() => Math.max(0, CONTEXTS.findIndex(c => c.value === draftContext.value)))
const effortPct = computed(() => (effortIndex.value / (EFFORTS.length - 1)) * 100)
const contextPct = computed(() => (contextIndex.value / (CONTEXTS.length - 1)) * 100)

const hostOf = (url) => {
  const raw = String(url || '').trim()
  if (!raw) return ''
  try { return new URL(raw).host } catch { return raw.replace(/^https?:\/\//, '').split('/')[0] }
}

const persist = async (patch) => {
  if (saving.value) {
    queuedPatch = { ...(queuedPatch || {}), ...patch }
    return
  }
  const target = activeModel.value
  if (!target) return
  const id = target.id
  saving.value = true
  try {
    // 取完整配置（保留其它模型、密钥与全局开关），只改这个模型的这两项
    const full = await getAiConfig()
    const list = Array.isArray(full?.models) ? full.models : []
    const item = list.find(m => m.id === id)
    if (!item) throw new Error(t('ai.modelMissing'))
    Object.assign(item, patch)
    const res = await saveAiConfig({ ...full, models: list })
    const saved = Array.isArray(res?.models) ? res.models.find(m => m.id === id) : null
    if (saved) {
      target.reasoningEffort = saved.reasoningEffort
      target.contextSizeKb = saved.contextSizeKb
    }
    emit('saved', { id, reasoningEffort: target.reasoningEffort, contextSizeKb: target.contextSizeKb })
  } catch (e) {
    ElMessage.error(t('ai.modelSaveFailed', { msg: errMsg(e) }))
    syncDraft()
  } finally {
    saving.value = false
    if (queuedPatch) {
      const next = queuedPatch
      queuedPatch = null
      persist(next)
    }
  }
}

const onEffortInput = (e) => {
  draftEffort.value = EFFORTS[Number(e.target.value) || 0]?.value || 'high'
}
const commitEffort = () => {
  const target = activeModel.value
  if (!target) return
  if (normalizeEffort(target.reasoningEffort) === draftEffort.value) return
  persist({ reasoningEffort: draftEffort.value })
}
const setEffort = (i) => {
  draftEffort.value = EFFORTS[i]?.value || 'high'
  commitEffort()
}
const onContextInput = (e) => {
  draftContext.value = CONTEXTS[Number(e.target.value) || 0]?.value || 300
}
const commitContext = () => {
  const target = activeModel.value
  if (!target) return
  if (normalizeContext(target.contextSizeKb) === draftContext.value) return
  persist({ contextSizeKb: draftContext.value })
}
const setContext = (i) => {
  draftContext.value = CONTEXTS[i]?.value || 300
  commitContext()
}

const choose = (id) => {
  emit('update:modelValue', id)
  hoverId.value = ''
  dropRef.value?.handleClose?.()
}
const onVisibleChange = (visible) => {
  if (visible) { hoverId.value = ''; syncDraft() }
  emit('visible-change', visible)
}

const handleClose = () => { dropRef.value?.handleClose?.() }
defineExpose({ handleClose, close: handleClose })
</script>

<style scoped>
.composer-pick {
  display: inline-flex; align-items: center; gap: 4px; height: 28px; max-width: 140px;
  padding: 0 9px; border: 1px solid var(--dc-border); border-radius: 8px;
  background: transparent; color: var(--dc-text); font-size: 12px; font-family: inherit;
  cursor: pointer; transition: border-color .15s ease, color .15s ease, background .15s ease;
}
.composer-pick:hover { border-color: var(--dc-primary); color: var(--dc-primary); }
.composer-pick :deep(.el-icon) { font-size: 12px; color: currentColor; opacity: .8; }
.composer-pick-tx { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.composer-pick-caret { flex-shrink: 0; }
:global(.el-dropdown.icon-only .composer-pick) { padding: 0 8px; max-width: none; }
:global(.el-dropdown.icon-only .composer-pick-tx) { display: none; }
</style>
