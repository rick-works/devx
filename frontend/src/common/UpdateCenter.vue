<template>
  <!-- 检查更新：Release 说明按 Markdown 渲染（下载表格 / 代码块不再是原始文本）。
       高度**自适应内容、但不超过 76vh**：内容少就矮着，内容多在 body 内部滚动，
       不会把弹窗撑成整屏。高度/滚动用内联样式（el-dialog 是 teleport 渲染的，
       scoped 里的 :deep 规则不一定命中，内联最稳） -->
  <el-dialog
    v-model="updateVisible"
    class="upd-dialog"
    width="560px"
    align-center
    :close-on-click-modal="false"
    :style="{ maxHeight: '76vh', display: 'flex', flexDirection: 'column' }"
    :body-style="{ flex: '1 1 auto', minHeight: '0', overflowY: 'auto', padding: '4px 20px 10px' }"
    @close="closeUpdateDialog(false)"
  >
    <!-- 标题走 #header 槽位（与「数据传输 / 数据对比 / 数据库 DDL」等弹窗一致）：
         圆角渐变徽标 + 文字。用 title 属性只有一行光秃秃的文字，和别的弹窗放一起显得少一截（用户反馈）。
         图标与顶栏「检查更新」按钮同源（NavIcon name=update）—— 同一动作必须同一枚图标 -->
    <template #header>
      <div class="dlg-title">
        <span class="dlg-title-ic"><NavIcon name="update" size="16" /></span>
        <span>{{ $t('update.title') }} · v{{ updateInfo && updateInfo.latest }}</span>
      </div>
    </template>
    <div v-if="updateInfo" class="upd-body">
      <p class="upd-lead">{{ $t('update.found', { v: updateInfo.latest, cur: updateInfo.current }) }}</p>
      <!-- eslint-disable-next-line vue/no-v-html -- 说明来自自家 Release，渲染器已转义 -->
      <div class="upd-notes markdown-body" v-html="updateInfo.notesHtml"></div>
      <a v-if="updateInfo.truncated" class="upd-more" :href="updateInfo.releaseUrl"
         target="_blank" rel="noopener">{{ $t('update.moreNotes') }}</a>
    </div>
    <template #footer>
      <div class="upd-footer">
        <!-- 「不再提示此版本」只在自动弹出时出现；手动点图标检查时不显示。
             右上角 × / ESC 只是关闭（不记 skip，下次有新版照常提示） -->
        <el-button v-if="updateInfo && updateInfo.isAuto" size="small" @click="closeUpdateDialog(true)">{{ $t('update.neverAgain') }}</el-button>
        <el-button size="small" @click="gotoDownload">{{ $t('update.goto') }}</el-button>
        <el-button size="small" type="primary" @click="doApplyUpdate">{{ $t('update.apply') }}</el-button>
      </div>
    </template>
  </el-dialog>

  <!-- 在线更新：安装包下载进度（关掉窗口不会中断下载） -->
  <el-dialog
    v-model="dlVisible"
    class="upd-dl"
    width="420px"
    :show-close="dlStatus === 'running'"
    :close-on-click-modal="false"
  >
    <!-- 与上面「检查更新」弹窗同款标题（同一条流程里的两屏，图标必须同一枚） -->
    <template #header>
      <div class="dlg-title">
        <span class="dlg-title-ic"><NavIcon name="update" size="16" /></span>
        <span>{{ $t('update.dlTitle') }}</span>
      </div>
    </template>
    <div class="upd-dl-body">
      <!-- 进度条居中、百分比放进条内：以前百分比孤零零挂在最右，跟进度不像一件事 -->
      <el-progress
        :percentage="dlTotal > 0 ? Math.min(100, Math.round((dlReceived / dlTotal) * 100)) : 0"
        :status="dlStatus === 'failed' ? 'exception' : dlStatus === 'done' ? 'success' : undefined"
        :stroke-width="10"
        :text-inside="true"
        :indeterminate="dlPreparing"
        :show-text="!dlPreparing"
      />
      <div class="upd-dl-stats">
        <span v-if="dlStatus === 'running'">{{ dlRunningText }}</span>
        <span v-else-if="dlStatus === 'done'" class="upd-dl-ok">{{ $t('update.dlDone') }}</span>
        <span v-else class="upd-dl-err">{{ dlError }}</span>
      </div>
      <!-- 完成态**只说一句状态**（上面那行「下载完成，正在安装更新」）。 -->
      <div v-if="dlStatus === 'done' && dlUnverified" class="upd-dl-sub">{{ $t('update.dlUnverified') }}</div>
    </div>
    <template #footer>
      <!-- 失败必须能**原地重试**：以前失败后只能重启软件，点更新图标永远弹回同一个报错页 -->
      <template v-if="dlStatus === 'failed'">
        <el-button size="small" @click="closeDownloadDialog">{{ $t('update.dlClose') }}</el-button>
        <el-button v-if="dlUrl" size="small" @click="copyText(dlUrl, $t('common.copied'))">{{ $t('update.dlCopyLink') }}</el-button>
        <el-button size="small" type="primary" @click="retryDownload">{{ $t('update.dlRetry') }}</el-button>
      </template>
      <!-- 下载完成：这里才是**真正那一步确认** —— 安装会关掉应用，得用户点头。
           「稍后」也不丢东西：包留在本地，弹窗里随时能再点「现在更新」。 -->
      <template v-else-if="dlStatus === 'done'">
        <el-button size="small" @click="closeDownloadDialog">{{ $t('update.dlLater') }}</el-button>
        <el-button size="small" type="primary" @click="doInstall">{{ $t('update.dlNow') }}</el-button>
      </template>
      <template v-else-if="dlStatus !== 'running'">
        <el-button size="small" type="primary" @click="closeDownloadDialog">{{ $t('common.confirm') }}</el-button>
      </template>
      <template v-else>
        <!-- 运行中还留了一条"自救"的路：镜像快慢随时翻转，不该让人只能干等。
             按一次 = 重新测速、换到当下最快的源，并从已下载的断点接着下 -->
        <el-button size="small" @click="switchSource">{{ $t('update.dlFaster') }}</el-button>
        <el-button size="small" type="primary" @click="closeDownloadDialog">{{ $t('update.dlBackground') }}</el-button>
      </template>
    </template>
  </el-dialog>
</template>

<script setup>
import { ref, computed, onMounted } from 'vue'
import { ElMessage, ElMessageBox } from 'element-plus'
import NavIcon from './NavIcon.vue'
import { renderMarkdown } from '../utils/markdown'
import { openExternal } from '../utils/externalLinks'
import { t } from '../utils/i18n'
import {
  updateChecking, dlStatus, registerUpdateOpener
} from '../utils/updateCenter'
import {
  checkUpdate as checkUpdateApi, applyUpdate as applyUpdateApi, updateProgress as updateProgressApi,
  cancelUpdate as cancelUpdateApi, installUpdate as installUpdateApi,
  dismissUpdate as dismissUpdateApi
} from '../api'

// ===== 检查更新：与 GitHub 最新 Release 比对；有新版可在线下载安装 =====
// 说明正文按 Markdown 渲染（Release body 里带下载表格），不再显示原始文本
const updateInfo = ref(null)   // { latest, current, notesHtml, releaseUrl }
const updateVisible = ref(false)
// 下载进度（后台任务在跑，前端只轮询展示）
const fmtBytes = (n) => {
  const v = Number(n) || 0
  if (v < 1024) return `${v} B`
  if (v < 1024 * 1024) return `${(v / 1024).toFixed(0)} KB`
  return `${(v / 1024 / 1024).toFixed(1)} MB`
}
const dlVisible = ref(false)
// 初值必须是 idle：以前写成 'running'，于是**还没开始下载**时顶栏图标的提示就已经是
// 「查看下载进度」，点开却是个空进度 —— 用户一眼就看出不对。
const dlReceived = ref(0)
const dlTotal = ref(0)
const dlSpeed = ref(0)
const dlError = ref('')
const dlUrl = ref('')
// 走了镜像又没官方 sha256 时可自证性为 0，界面必须说清（这条是风险提示，不随"完成态精简"去掉）
const dlUnverified = ref(false)
// 后台跑完（成功/失败）只提示一次：轮询会反复读到同一个终态
const announced = ref(false)
// 进度条下方那一行：已下载 / 速度 / 剩余时间（源由后端自动挑，界面不提供选择）
const dlPreparing = computed(() => dlStatus.value === 'running' && Number(dlTotal.value) === 0 && Number(dlReceived.value) === 0)

// 进度条下方那一行：准备中说"正在检测下载源…"；真开始后报 已下载 / 速度 / 剩余时间
const dlRunningText = computed(() => {
  if (dlPreparing.value) return t('update.dlPreparing')
  const base = t('update.dlProgress', {
    done: fmtBytes(dlReceived.value), total: fmtBytes(dlTotal.value), speed: fmtBytes(dlSpeed.value)
  })
  return dlEtaText.value ? base + ' · ' + t('update.dlEta', { time: dlEtaText.value }) : base
})

// 剩余时间：有总大小与速度才算得出来，否则留空（不要瞎猜）
const dlEtaText = computed(() => {
  const rest = (Number(dlTotal.value) || 0) - (Number(dlReceived.value) || 0)
  const sp = Number(dlSpeed.value) || 0
  if (rest <= 0 || sp <= 0) return ''
  const s = Math.round(rest / sp)
  return Math.floor(s / 60) + ':' + String(s % 60).padStart(2, '0')
})

// 弹窗只放「更新摘要」：Release 全文动辄几千字，整篇塞进弹窗会把弹窗撑满屏、
// 还要滚动才看得到按钮。这里截取开头一小段 + 给「查看完整更新说明」链接。
const UPDATE_NOTES_LIMIT = 320
// Release 正文是给 GitHub 页面看的，除了更新要点还捎带两样在应用里没用的东西：
//   ① `## 更新说明` 这个小标题；
//   ② `## 安装包` 那张表。
// 先摘掉再截断，否则那 320 字额度会被表格吃掉，要点还没显示完就被截了。
const stripReleaseExtras = (s) => String(s || '')
  .replace(/^##\s*更新说明\s*$/m, '')
  .split(/^##\s*(安装包|Assets|Downloads|Packages)\s*$/m)[0]
const showUpdateDialog = (r, isAuto) => {
  const raw = stripReleaseExtras(r.notes).trim()
  let cut = raw.slice(0, UPDATE_NOTES_LIMIT)
  const br = cut.lastIndexOf('\n\n')
  if (br > 120) cut = cut.slice(0, br)
  const notes = cut.trim()
  updateInfo.value = {
    latest: r.latest,
    current: r.current,
    notesHtml: renderMarkdown(notes),
    truncated: raw.length > notes.length,
    isAuto: !!isAuto,
    releaseUrl: r.releaseUrl || `https://github.com/rick-works/devx/releases/tag/v${r.latest}`
  }

  updateVisible.value = true
}

// 关闭弹窗：neverAgain = true 时记住「不再提示此版本」
const closeUpdateDialog = (neverAgain) => {
  if (neverAgain && updateInfo.value) {
    try { localStorage.setItem(UPDATE_SKIP_LS, updateInfo.value.latest) } catch { }
  }
  updateVisible.value = false
}

// 点「在线更新」直接开始下载 —— 确认挪到了下载完成之后
const doApplyUpdate = async () => {
  updateVisible.value = false
  await startDownload('')
}

// 失败后原地重试：仍是同一个目录（系统的「下载」），后端会接着已下载的 .part 续传
const retryDownload = () => { startDownload('') }

// 「换个更快的源」：先取消、再重新开始
const switchSource = async () => {
  try { await cancelUpdateApi() } catch { /* 取消失败也让下面再试一次 */ }
  await new Promise((r) => setTimeout(r, 900))
  await startDownload('')
}

// ===== 下载完成后的那一步：问一次，再装 =====
const announceReady = async () => {
  const v = (updateInfo.value && updateInfo.value.latest) || ''
  try {
    await ElMessageBox.confirm(t('update.installAskBody', { v }), t('update.dlReadyTitle'), {
      confirmButtonText: t('update.dlNow'),
      cancelButtonText: t('update.dlLater'),
      type: 'info',
      autofocus: false,
      closeOnClickModal: false,
      customClass: 'upd-box'
    })
  } catch {
    return
  }
  doInstall()
}

const clearPendingUpdate = () => {
  try { localStorage.removeItem(PENDING_LS) } catch { /* 隐私模式等：只影响这次提示 */ }
}

const doInstall = async () => {
  try { localStorage.setItem(PENDING_LS, String((updateInfo.value && updateInfo.value.latest) || '')) } catch { /* 忽略 */ }
  try {
    const r = await installUpdateApi()
    if (!r || r.success === false) {
      clearPendingUpdate()
      ElMessage.error((r && r.message) || t('update.applyFail'))
      return
    }
    dlVisible.value = false
  } catch (e) {
    clearPendingUpdate()
    ElMessage.error((e && e.message) || t('update.applyFail'))
  }
}

// 后台下载失败：同样主动弹一次，而不是等用户自己点回进度窗才看见
const announceDownloadFail = async () => {
  try {
    await ElMessageBox.confirm(dlError.value || t('update.applyFail'), t('update.dlFailTitle'), {
      confirmButtonText: t('update.dlRetry'),
      cancelButtonText: t('update.dlClose'),
      type: 'error',
      customClass: 'upd-box'
    })
  } catch {
    return
  }
  retryDownload()
}

// 真正开始下载（目录已定）
const startDownload = async (dir) => {
  dlVisible.value = true
  dlStatus.value = 'running'
  dlReceived.value = 0
  dlTotal.value = 0
  dlSpeed.value = 0
  dlError.value = ''
  dlUrl.value = ''
  dlUnverified.value = false
  announced.value = false
  startProgressPolling()
  try {
    const res = await applyUpdateApi(dir)
    if (!res || res.success === false) {
      dlStatus.value = 'failed'
      dlError.value = (res && res.message) || t('update.applyFail')
    }
  } catch (e) {
    dlStatus.value = 'failed'
    dlError.value = (e && e.message) || t('update.applyFail')
  }
}

// 轮询下载进度：弹窗打开时500ms（进度条要顺），关掉后3s
let dlTimer = null
const startProgressPolling = (fast = true) => {
  stopProgressPolling()
  const tick = async () => {
    try {
      const p = await updateProgressApi()
      dlReceived.value = p.received || 0
      dlTotal.value = p.total || 0
      dlSpeed.value = p.speed || 0
      dlUrl.value = p.url || ''
      dlUnverified.value = !!p.unverified
      if (p.status === 'done' || p.status === 'failed') {
        const wasOpen = dlVisible.value
        dlStatus.value = p.status
        if (p.status === 'failed') dlError.value = p.error || t('update.applyFail')
        stopProgressPolling()
        if (!wasOpen && !announced.value) {
          announced.value = true
          if (p.status === 'done') announceReady()
          else announceDownloadFail()
        }
      } else {
        dlStatus.value = p.status || 'running'
      }
    } catch {
      // 单次轮询失败不打断（网络抖动），下一拍继续
    }
  }
  dlTimer = setInterval(tick, fast ? 500 : 3000)
}
const stopProgressPolling = () => {
  if (dlTimer) { clearInterval(dlTimer); dlTimer = null }
}
const closeDownloadDialog = () => {
  dlVisible.value = false
  if (dlStatus.value === 'running') {
    startProgressPolling(false)
    ElMessage.info(t('update.dlBackgroundHint'))
    return
  }
  if (dlStatus.value === 'failed') { try { dismissUpdateApi() } catch { /* 忽略 */ } }
}

const gotoDownload = () => {
  const url = updateInfo.value && updateInfo.value.releaseUrl
  updateVisible.value = false
  if (url) openExternal(url)
}

// ===== 更新成功提示 =====
const VERSION_LS = 'devx_last_version'
const PENDING_LS = 'devx_pending_update'
const cmpVersion = (a, b) => {
  const pa = String(a).split('.').map((n) => parseInt(n, 10) || 0)
  const pb = String(b).split('.').map((n) => parseInt(n, 10) || 0)
  for (let i = 0; i < Math.max(pa.length, pb.length); i++) {
    const d = (pa[i] || 0) - (pb[i] || 0)
    if (d !== 0) return d
  }
  return 0
}
const maybeAnnounceUpgraded = (cur) => {
  if (!cur) return
  let prev = ''
  try { prev = localStorage.getItem(VERSION_LS) || '' } catch { /* 隐私模式等：只影响这次提示 */ }
  try { localStorage.setItem(VERSION_LS, String(cur)) } catch { }
  try {
    const pending = localStorage.getItem(PENDING_LS) || ''
    if (pending) {
      localStorage.removeItem(PENDING_LS)
      if (cmpVersion(pending, cur) > 0) {
        ElMessageBox.alert(
          t('update.installMissedBody', { want: pending, now: cur }),
          t('update.installMissedTitle'),
          { confirmButtonText: t('update.doneOk'), type: 'warning', customClass: 'upd-box' }
        )
      }
    }
  } catch { /* 隐私模式等：只影响这次提示 */ }
  if (!prev || cmpVersion(cur, prev) <= 0) return
  ElMessageBox.alert(t('update.doneBody', { v: cur }), t('update.doneTitle'), {
    confirmButtonText: t('update.doneOk'),
    type: 'success',
    customClass: 'upd-box'
  })
}

// 「包已经下好了」那一屏：进度 100% + 「现在更新」
const showReadyDialog = (p) => {
  dlVisible.value = true
  dlStatus.value = 'done'
  dlReceived.value = (p && p.received) || 0
  dlTotal.value = (p && p.total) || 0
  dlSpeed.value = 0
  dlUrl.value = (p && p.url) || ''
  dlUnverified.value = !!(p && p.unverified)
  dlError.value = ''
}

const checkUpdate = async () => {
  if (updateChecking.value) return
  updateChecking.value = true
  try {
    // 先看后端有没有**上一轮留下的下载任务**（它活在进程里，关掉进度窗也不会没）
    let p = null
    try { p = await updateProgressApi() } catch { /* 进度接口不可用就走正常检查 */ }

    // 1) 正在下：直接把进度窗调出来
    if (p && p.status === 'running') {
      dlVisible.value = true
      dlStatus.value = 'running'
      dlReceived.value = p.received || 0
      dlTotal.value = p.total || 0
      dlSpeed.value = p.speed || 0
      dlUrl.value = p.url || ''
      dlUnverified.value = !!p.unverified
      startProgressPolling()
      return
    }

    const r = await checkUpdateApi()
    if (!r || r.success === false) { ElMessage.error((r && r.message) || t('update.checkFail')); return }
    maybeAnnounceUpgraded(r.current)   // 这次启动是不是刚更新完

    if (r.downloaded && !(p && p.status === 'done')) {
      try { p = await updateProgressApi() } catch { /* 读不到就按普通流程走 */ }
    }

    // 2) **包已经下好了**：直接把完成态那一屏给他
    const pIsLatest = !!((p && p.version) && String(p.version).trim() === String(r.latest).trim())
    if (p && p.status === 'done' && r.hasNew && pIsLatest) {
      showReadyDialog(p)
      return
    }
    // 3) 用不上的终态（失败的、已过期的包）：清掉
    if (p && (p.status === 'done' || p.status === 'failed')) {
      try { await dismissUpdateApi() } catch { /* 清不掉也不挡检查 */ }
    }

    if (!r.hasNew) { ElMessage.success(t('update.upToDate', { v: r.current })); return }
    showUpdateDialog(r, false)   // 手动检查：不显示「不再提示此版本」
  } catch {
    ElMessage.error(t('update.checkFail'))
  } finally {
    updateChecking.value = false
  }
}

// ===== 启动自动检测新版本：延迟后静默检查；有新版才弹窗 =====
const UPDATE_SKIP_LS = 'devx_update_skip'
const READY_LS = 'devx_update_ready'
onMounted(() => {
  setTimeout(autoCheckUpdate, 3000)
  // 启动时也看一眼有没有正在跑的下载任务：有就让顶栏图标进入「查看进度」状态
  setTimeout(async () => {
    try {
      const p = await updateProgressApi()
      if (p && p.status === 'running') {
        dlStatus.value = 'running'
        dlReceived.value = p.received || 0
        dlTotal.value = p.total || 0
        startProgressPolling(false)
      }
    } catch { }
  }, 1500)
})
const autoCheckUpdate = async () => {
  try {
    const r = await checkUpdateApi()
    if (!r || r.success === false) throw new Error('check failed')
    maybeAnnounceUpgraded(r.current)
    if (!r.hasNew) return
    let skipped = ''
    try { skipped = localStorage.getItem(UPDATE_SKIP_LS) || '' } catch { }
    if (skipped === r.latest) return
    if (r.downloaded) {
      let told = ''
      try { told = localStorage.getItem(READY_LS) || '' } catch { }
      if (told === r.latest) return
      try { localStorage.setItem(READY_LS, r.latest) } catch { }
      try { showReadyDialog(await updateProgressApi()) } catch { showReadyDialog(null) }
      return
    }
    showUpdateDialog(r, true)    // 自动弹出：给「不再提示此版本」
  } catch {
    setTimeout(autoCheckUpdate, 8000)
  }
}

// 复制文本到剪贴板（navigator.clipboard 不可用时降级 textarea + execCommand）
const copyText = (text, tip) => {
  const fallback = () => {
    const ta = document.createElement('textarea')
    ta.value = text
    ta.style.position = 'fixed'
    ta.style.opacity = '0'
    document.body.appendChild(ta)
    ta.select()
    try { document.execCommand('copy'); ElMessage.success(tip) } catch { ElMessage.error(t('sqlq.copyFailed')) }
    document.body.removeChild(ta)
  }
  if (navigator.clipboard?.writeText) {
    navigator.clipboard.writeText(text).then(() => ElMessage.success(tip)).catch(fallback)
  } else {
    fallback()
  }
}

registerUpdateOpener(checkUpdate)
</script>

<style scoped>
/* ===== 检查更新弹窗 ===== */
:global(.el-dialog.upd-dialog .el-dialog__body) { padding: 4px 20px 8px; }
:global(.el-dialog.upd-dialog .el-dialog__header) { padding: 16px 20px 12px; }
:global(.el-dialog.upd-dialog .el-dialog__footer) { padding: 10px 20px 14px; }
.upd-lead { margin: 0 0 10px; font-size: 13px; color: var(--dc-text-mid, #555); }
.upd-notes { font-size: 12.5px; line-height: 1.7; color: var(--dc-text, #333); }
.upd-notes :deep(h1), .upd-notes :deep(h2), .upd-notes :deep(h3),
.upd-notes :deep(h4), .upd-notes :deep(h5) { margin: 12px 0 6px; font-size: 13.5px; font-weight: 700; }
.upd-notes :deep(h1:first-child), .upd-notes :deep(h2:first-child), .upd-notes :deep(p:first-child) { margin-top: 0; }
.upd-notes :deep(p) { margin: 0 0 8px; }
.upd-notes :deep(ul), .upd-notes :deep(ol) { margin: 0 0 10px; padding-left: 20px; }
.upd-notes :deep(li) { margin-bottom: 4px; }
.upd-notes :deep(code) {
  background: var(--dc-bg-soft, #f4f5f7); border-radius: 4px; padding: 1px 5px;
  font-family: var(--dc-mono, Consolas, monospace); font-size: 12px;
}
.upd-notes :deep(pre) {
  background: var(--dc-bg-soft, #f4f5f7); border-radius: 6px; padding: 10px 12px;
  overflow-x: auto; margin: 8px 0 12px;
}
.upd-notes :deep(pre code) { background: none; padding: 0; font-size: 11.5px; line-height: 1.6; }
.upd-notes :deep(table) { width: 100%; border-collapse: collapse; margin: 8px 0 12px; font-size: 12.5px; }
.upd-notes :deep(th), .upd-notes :deep(td) {
  border: 1px solid var(--dc-border, #e3e6eb); padding: 6px 10px; text-align: left;
}
.upd-notes :deep(th) { background: var(--dc-bg-soft, #f4f5f7); font-weight: 600; }
.upd-notes :deep(blockquote) {
  margin: 8px 0; padding: 6px 12px; border-left: 3px solid var(--dc-border, #dcdfe6);
  background: var(--dc-bg-soft, #fafbfc); color: var(--dc-text-dim, #888); border-radius: 0 6px 6px 0;
}
.upd-notes :deep(hr) { border: none; border-top: 1px solid var(--dc-border, #e3e6eb); margin: 12px 0; }
.upd-notes :deep(a) { color: var(--dc-link, #409eff); }
.upd-dir { display: flex; align-items: center; gap: 8px; margin: 0 0 12px; padding: 8px 10px; border: 1px solid var(--dc-border, #e3e6eb); border-radius: 8px; background: var(--dc-bg-soft, #fafbfc); }
.upd-dir-hint { margin: 8px 0 0; font-size: 12px; color: var(--dc-text-dim, #999); line-height: 1.6; }
.upd-dir-icon { color: var(--dc-text-dim, #999); font-size: 15px; }
.upd-footer { display: flex; align-items: center; justify-content: flex-end; gap: 8px; }
.upd-dl-body { padding: 10px 8px 6px; }
.upd-dl :deep(.el-progress-bar__innerText) { font-size: 10px; line-height: 10px; }
.upd-dl-stats { margin-top: 18px; font-size: 13px; color: var(--dc-text-mid, #666); text-align: center; }
.upd-dl-ok { color: var(--el-color-success, #67c23a); }
.upd-dl-err { color: var(--el-color-danger, #f56c6c); word-break: break-all; line-height: 1.7; }
.upd-dl-sub { margin-top: 10px; font-size: 12px; color: var(--dc-text-dim, #888); text-align: center; line-height: 1.7; word-break: break-all; }
.upd-more {
  display: inline-block; margin-top: 6px; font-size: 12.5px;
  color: var(--dc-link, #409eff); text-decoration: none;
}
.upd-more:hover { text-decoration: underline; }
.dlg-title { display: flex; align-items: center; gap: 8px; flex: 1; }
.dlg-title > span:nth-child(2) { flex: 1; }
.dlg-title-ic {
  width: 26px; height: 26px; border-radius: 7px; display: inline-flex;
  align-items: center; justify-content: center; color: var(--dc-on-primary);
  background: linear-gradient(135deg, var(--dc-primary), var(--dc-primary-deep));
  box-shadow: 0 2px 8px var(--dc-primary-glow);
}
</style>

<style>
/* 在线更新流程里的消息框，两个共用（customClass: upd-box）：
   **必须放在全局块**：消息框是 Element 用 JS 创建再 teleport 到 body 的。 */
.upd-box .el-message-box__title { font-weight: 400; }
.upd-box .el-message-box__content { padding: 0; }
.upd-confirm-body { font-size: 13.5px; line-height: 1.85; color: var(--dc-text-mid, #666); }
.upd-confirm-body p { margin: 0; }
.upd-box .el-message-box__btns { padding-top: 16px; }
.upd-box .el-message-box__btns .el-button {
  height: 24px; padding: 5px 11px; font-size: 12px; border-radius: 5px;
}
.upd-box .el-message-box__btns .el-button + .el-button { margin-left: 10px; }
</style>
