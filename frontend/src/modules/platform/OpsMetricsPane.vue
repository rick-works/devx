<template>
  <div class="pane metrics-pane">
    <!-- 工具栏与进程/服务/端口等原有页签完全同款：左对齐、实时刷新按钮 + 刷新按钮 -->
    <div class="pane-toolbar">
      <div class="toolbar-actions">
        <el-button
          class="live-toggle"
          :class="{ active: autoRefresh }"
          size="small"
          :title="$t('plat.ops.liveRefreshHint')"
          @click="autoRefresh = !autoRefresh"
        >
          <i v-if="autoRefresh" class="live-dot"></i>
          <el-icon v-else><VideoPlay /></el-icon>
          {{ autoRefresh ? $t('plat.ops.liveRefreshOn') : $t('plat.ops.liveRefresh') }}
        </el-button>
        <el-button size="small" :loading="loading" @click="refresh()">
          <el-icon><Refresh /></el-icon>{{ $t('plat.ops.refresh') }}
        </el-button>
      </div>
      <span v-if="data?.collectedAt" class="metrics-stamp">{{ $t('plat.ops.collectedAt') }} · {{ fmtTime(data.collectedAt) }}</span>
    </div>

    <div v-if="loading && !data" class="pane-state">
      <el-icon class="spin"><Loading /></el-icon><span>{{ $t('plat.common.loading') }}</span>
    </div>
    <div v-else-if="error && !data" class="pane-state error">
      <el-icon><Warning /></el-icon>
      <span class="state-text">{{ $t('plat.ops.metrics.error') }}</span>
      <pre class="err-pre">{{ error }}</pre>
      <el-button size="small" @click="refresh()">{{ $t('plat.common.retry') }}</el-button>
    </div>
    <template v-else-if="data">
      <div v-if="data.note && !data.available" class="metrics-note">
        <el-icon><InfoFilled /></el-icon>{{ data.note }}
      </div>

      <div v-if="data.summary?.length" class="metrics-cards">
        <div v-for="c in data.summary" :key="c.label" class="metrics-card">
          <div class="mc-label">{{ c.label }}</div>
          <div class="mc-value" :class="summaryLevel(c)">{{ c.value }}</div>
          <div class="mc-note" :title="c.note">{{ c.note }}</div>
        </div>
      </div>

      <div v-for="(sec, i) in data.sections || []" :key="i" class="metrics-section">
        <div class="ms-head">
          <span>{{ sec.title }}</span>
          <span class="ms-count">{{ (sec.rows || []).length }}</span>
        </div>
        <div v-if="sec.bars?.length" class="ms-bars">
          <div v-for="(b, j) in sec.bars" :key="j" class="ms-bar-row">
            <span class="ms-bar-label" :title="b.label">{{ b.label }}</span>
            <div class="ms-bar-track">
              <i :style="{ width: Math.min(100, Math.max(0, Number(b.pct) || 0)) + '%' }"
                 :class="barLevel(sec, b)"></i>
            </div>
            <span class="ms-bar-val" :class="barLevel(sec, b)">{{ fmtPct(b.pct) }}</span>
          </div>
        </div>
        <div v-if="sec.rows?.length" class="ms-table-wrap">
          <table class="ms-table">
            <thead><tr><th v-for="(col, ci) in sec.columns" :key="ci">{{ col }}</th></tr></thead>
            <tbody>
              <tr v-for="(row, ri) in sec.rows" :key="ri">
                <td v-for="(cell, ci) in row" :key="ci" :class="cellLevel(cell, sec.columns?.[ci])" :title="cell">{{ cell }}</td>
              </tr>
            </tbody>
          </table>
        </div>
      </div>

      <details v-if="data.text" class="metrics-section metrics-raw-sec">
        <summary class="ms-head">
          <span>{{ $t('plat.ops.metrics.raw') }}</span>
          <el-icon class="raw-caret"><ArrowDown /></el-icon>
        </summary>
        <pre class="metrics-raw">{{ data.text }}</pre>
      </details>
    </template>
  </div>
</template>

<script setup>
import { onBeforeUnmount, ref, watch } from 'vue'
import { ArrowDown, InfoFilled, Loading, Refresh, VideoPlay, Warning } from '@element-plus/icons-vue'
import { errMsg } from '../../utils/errMsg'
import { getOpsMetrics } from '../../api/ops'

const props = defineProps({
  host: { type: Object, required: true },
  kind: { type: String, required: true }
})
const data = ref(null)
const loading = ref(false)
const error = ref('')
// 与进程/服务/端口等原有页签一致：默认不自动刷新，点「实时刷新」后每 2 秒拉取
const autoRefresh = ref(false)
let timer = null
let seq = 0
const fmtPct = (v) => (Number(v) || 0).toFixed(2) + '%'
const fmtTime = (s) => {
  if (!s) return '-'
  return String(s).replace('T', ' ').slice(0, 19)
}
// 占用等级色（与概览页一致）：正常绿 / 偏高黄 / 吃紧红，文字与进度条同色
const levelClassOf = (n) => {
  if (!Number.isFinite(n)) return ''
  if (n >= 85) return 'lv-high'
  if (n >= 70) return 'lv-mid'
  return 'lv-ok'
}
// 汇总卡片数值：取其中的百分比做等级着色（多百分比取最大）；非百分比指标（核心数/负载等）保持默认色
const summaryLevel = (c) => {
  const nums = (String(c?.value ?? '').match(/(\d+(?:\.\d+)?)\s*%/g) || []).map((x) => parseFloat(x))
  return nums.length ? levelClassOf(Math.max(...nums)) : ''
}
// 进度条等级色（条与右侧数值同色）；网卡流量、连接状态是「占比分布」（最高那条恒为 100%），保持中性蓝不算告警
const barLevel = (sec, b) => {
  if (/网卡|流量|连接状态/.test(String(sec?.title || ''))) return ''
  return levelClassOf(Number(b?.pct) || 0)
}
// 表格里使用率类百分比列按等级着色；容量分解类的「占总/空闲/可用/缓存/总数/总量」不参与
const cellLevel = (cell, col = '') => {
  const head = String(col || '')
  if (/占总|空闲|可用|缓存|总数|总量/.test(head)) return ''
  const s = String(cell ?? '').trim()
  if (!s.endsWith('%')) return ''
  return levelClassOf(parseFloat(s))
}

const refresh = async () => {
  if (!props.host?.id) return
  const mine = ++seq
  loading.value = true
  try {
    const res = await getOpsMetrics(props.host.id, props.kind)
    // 2 秒自动刷新与手动刷新可能重叠：只接受最后一次发起的响应
    if (mine !== seq) return
    data.value = res
    error.value = ''
  } catch (e) {
    if (mine !== seq) return
    error.value = errMsg(e)
  } finally {
    if (mine === seq) loading.value = false
  }
}
const stopTimer = () => { if (timer) { clearInterval(timer); timer = null } }
const startTimer = () => {
  stopTimer()
  if (autoRefresh.value) timer = setInterval(refresh, 2000)
}
watch([() => props.host?.id, () => props.kind], () => {
  seq++
  data.value = null
  error.value = ''
  refresh()
}, { immediate: true })
watch(autoRefresh, startTimer)
onBeforeUnmount(stopTimer)
</script>

<style scoped>
/* 分项监控的卡片和区块数量不定（例如几十个 CPU 核心 + 进程表），
   不能用 flex column 让子元素被压缩裁切：改成普通文档流，由 .pane 纵向滚动，
   并显式显示细滚动条（宿主 .pane 默认隐藏滚动条）。 */
.metrics-pane.metrics-pane {
  display: block;
  overflow-y: auto;
  overflow-x: hidden;
  padding: 9px 0 16px;
  /* 与宿主 .pane 一致：隐藏滚动条，鼠标滚轮仍可正常滚动 */
  scrollbar-width: none;
  -ms-overflow-style: none;
}
.metrics-pane::-webkit-scrollbar { display: none; }
/* 以下工具栏 / 加载态 / 实时刷新按钮与 HostDetail 原有页签保持同一套样式 */
.pane-toolbar { display: flex; align-items: center; justify-content: space-between; gap: 10px 12px; flex-shrink: 0; margin-bottom: 12px; padding: 7px 10px; flex-wrap: wrap; border: 1px solid var(--dc-border-soft); border-radius: 10px; background: var(--dc-bg-card); }
.toolbar-actions { display: flex; align-items: center; gap: 8px; flex-shrink: 0; flex-wrap: wrap; }
.metrics-stamp { margin-left: auto; font-size: 11.5px; color: var(--dc-text-dim); font-variant-numeric: tabular-nums; white-space: nowrap; }
.pane-state { display: flex; flex-direction: column; align-items: center; justify-content: center; gap: 10px; min-height: 220px; color: var(--dc-text-dim); font-size: 13px; text-align: center; }
.pane-state.error { color: var(--dc-danger); }
.pane-state .state-text { color: var(--dc-text); }
.err-pre { max-width: 640px; max-height: 140px; overflow: auto; padding: 10px 12px; border-radius: 8px; background: var(--dc-bg-code); color: var(--dc-text-mid); font-size: 12px; white-space: pre-wrap; text-align: left; margin: 0; }
.spin { animation: spin 1s linear infinite; }
@keyframes spin { to { transform: rotate(360deg); } }
:deep(.el-button.live-toggle.active) {
  --el-button-text-color: var(--dc-success); --el-button-bg-color: var(--dc-success-wash); --el-button-border-color: color-mix(in srgb, var(--dc-success) 45%, transparent);
  --el-button-hover-text-color: var(--dc-success); --el-button-hover-bg-color: color-mix(in srgb, var(--dc-success) 20%, transparent); --el-button-hover-border-color: color-mix(in srgb, var(--dc-success) 65%, transparent);
  --el-button-active-text-color: var(--dc-success); --el-button-active-bg-color: color-mix(in srgb, var(--dc-success) 24%, transparent); --el-button-active-border-color: color-mix(in srgb, var(--dc-success) 70%, transparent);
  color: var(--dc-success);
  background: var(--dc-success-wash);
}
:deep(.el-button.live-toggle.active:hover) { color: var(--dc-success); background: color-mix(in srgb, var(--dc-success) 20%, transparent); }
.live-dot { width: 6px; height: 6px; border-radius: 50%; background: var(--dc-success); margin-right: 5px; box-shadow: 0 0 0 0 color-mix(in srgb, var(--dc-success) 55%, transparent); animation: live-pulse 1.6s infinite; }
@keyframes live-pulse {
  0% { box-shadow: 0 0 0 0 color-mix(in srgb, var(--dc-success) 55%, transparent); }
  70% { box-shadow: 0 0 0 5px color-mix(in srgb, var(--dc-success) 0%, transparent); }
  100% { box-shadow: 0 0 0 0 color-mix(in srgb, var(--dc-success) 0%, transparent); }
}
.metrics-note {
  display: flex; align-items: center; gap: 6px; padding: 8px 10px; margin-bottom: 10px; border-radius: 7px;
  background: var(--dc-bg-soft); border: 1px solid var(--dc-border); font-size: 12px; color: var(--dc-text-dim);
}
.metrics-cards { display: grid; grid-template-columns: repeat(auto-fit, minmax(190px, 1fr)); gap: 12px; margin-bottom: 12px; }
.metrics-card {
  padding: 13px 15px 12px 15px; border: 1px solid var(--dc-border-soft); border-radius: 12px;
  background: linear-gradient(180deg, var(--dc-bg-card), var(--dc-bg-soft)); min-width: 0; overflow: hidden;
  transition: border-color .15s;
}
.metrics-card:hover { border-color: var(--dc-border-strong, var(--dc-border)); }
.mc-label { font-size: 11.5px; color: var(--dc-text-dim); letter-spacing: .01em; }
.mc-value { font-size: 23px; line-height: 1.2; font-weight: 650; color: var(--dc-text-strong); margin: 6px 0 4px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; font-variant-numeric: tabular-nums; }
.mc-value.lv-ok { color: var(--dc-success); }
.mc-value.lv-mid { color: var(--dc-warning); }
.mc-value.lv-high { color: var(--dc-danger); }
.mc-note { font-size: 11px; color: var(--dc-text-weak); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.metrics-section {
  border: 1px solid var(--dc-border-soft); border-radius: 12px; background: var(--dc-bg-card);
  margin-bottom: 12px; overflow: hidden;
}
.ms-head {
  display: flex; align-items: center; justify-content: space-between; gap: 8px;
  padding: 10px 14px; font-size: 12.5px; font-weight: 600; color: var(--dc-text-strong);
  border-bottom: 1px solid var(--dc-border-soft); background: var(--dc-bg-soft);
}
.ms-head > span:first-child { display: inline-flex; align-items: center; gap: 7px; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: var(--dc-primary); }
.ms-count { font-size: 11px; color: var(--dc-text-weak); font-weight: 400; padding: 0 6px; border-radius: 999px; background: var(--dc-bg-hover); }
.ms-bars { display: flex; flex-direction: column; gap: 7px; padding: 10px 14px; }
.ms-bar-row { display: grid; grid-template-columns: 86px minmax(0, 1fr) 58px; align-items: center; gap: 10px; font-size: 11.5px; }
.ms-bar-label { color: var(--dc-text-mid); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.ms-bar-track { height: 8px; border-radius: 999px; background: var(--dc-bg-hover); overflow: hidden; }
.ms-bar-track i { display: block; height: 100%; border-radius: 999px; background: linear-gradient(90deg, var(--dc-primary), var(--dc-primary-light)); transition: width .3s; }
.ms-bar-track i.warn { background: linear-gradient(90deg, #f59e0b, #fbbf24); }
.ms-bar-track i.lv-ok { background: linear-gradient(90deg, var(--dc-success), color-mix(in srgb, var(--dc-success) 72%, white)); }
.ms-bar-track i.lv-mid { background: linear-gradient(90deg, var(--dc-warning), color-mix(in srgb, var(--dc-warning) 72%, white)); }
.ms-bar-track i.lv-high { background: linear-gradient(90deg, var(--dc-danger), color-mix(in srgb, var(--dc-danger) 72%, white)); }
.ms-bar-val { text-align: right; color: var(--dc-text); font-variant-numeric: tabular-nums; font-weight: 550; }
.ms-bar-val.lv-ok { color: var(--dc-success); }
.ms-bar-val.lv-mid { color: var(--dc-warning); }
.ms-bar-val.lv-high { color: var(--dc-danger); }
.ms-bar-val.warn { color: var(--dc-warning); }
.ms-table-wrap { overflow-x: auto; scrollbar-width: none; -ms-overflow-style: none; }
.ms-table-wrap::-webkit-scrollbar { display: none; }
.ms-table { width: 100%; border-collapse: collapse; font-size: 11.5px; }
.ms-table th { padding: 8px 12px; text-align: left; color: var(--dc-text-dim); font-weight: 600; font-size: 11px; letter-spacing: .02em; background: var(--dc-bg-soft); border-bottom: 1px solid var(--dc-border-soft); white-space: nowrap; }
.ms-table td { padding: 7px 12px; text-align: left; border-top: 1px solid var(--dc-border-soft); white-space: nowrap; max-width: 340px; overflow: hidden; text-overflow: ellipsis; color: var(--dc-text); font-family: ui-monospace, SFMono-Regular, Consolas, Menlo, monospace; font-variant-numeric: tabular-nums; }
.ms-table tbody tr:first-child td { border-top: none; }
.ms-table tbody tr:nth-child(even) { background: color-mix(in srgb, var(--dc-bg-soft) 45%, transparent); }
.ms-table tbody tr:hover { background: var(--dc-bg-hover); }
.ms-table td.lv-ok { color: var(--dc-success); }
.ms-table td.lv-mid { color: var(--dc-warning); }
.ms-table td.lv-high { color: var(--dc-danger); font-weight: 600; }
.ms-table td.warn { color: var(--dc-warning); font-weight: 600; }
.metrics-raw-sec > summary { list-style: none; cursor: pointer; user-select: none; }
.metrics-raw-sec > summary::-webkit-details-marker { display: none; }
.raw-caret { font-size: 12px; color: var(--dc-text-dim); transition: transform .18s; flex-shrink: 0; }
.metrics-raw-sec[open] .raw-caret { transform: rotate(180deg); }
.metrics-raw {
  margin: 0; padding: 10px 14px; font-size: 11.5px; color: var(--dc-text-mid);
  font-family: ui-monospace, SFMono-Regular, Consolas, Menlo, monospace;
  white-space: pre-wrap; word-break: break-all; max-height: 240px; overflow: auto;
}
</style>
