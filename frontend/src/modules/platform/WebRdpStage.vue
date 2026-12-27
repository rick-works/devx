<template>
  <div ref="stageEl" class="rdp-stage">
    <input ref="fileInputEl" class="rdp-file-input" type="file" multiple @change="onFilePicked" />

    <div
      ref="viewportEl"
      class="rdp-stage-viewport"
      @dragenter="onDragEnter"
      @dragover="onDragOver"
      @dragleave="onDragLeave"
      @drop="onDrop"
    >
      <canvas
        ref="canvasEl"
        class="rdp-canvas"
        tabindex="0"
        @contextmenu.prevent
      ></canvas>

      <div v-if="filesPanelOpen" class="rdp-files-panel" @mousedown.stop @wheel.stop>
        <div class="rf-head">
          <span class="rf-title">
            <el-icon class="rf-title-ic"><Folder /></el-icon>{{ $t('plat.ops.rdp.filesTitle') }}
          </span>
          <button type="button" class="rf-close" :title="$t('plat.common.close')" @click="filesPanelOpen = false">
            <el-icon><Close /></el-icon>
          </button>
        </div>
        <div class="rf-section">
          <div class="rf-sub">{{ $t('plat.ops.rdp.filesUploadTitle') }}</div>
          <div class="rf-hint">{{ $t('plat.ops.rdp.filesUploadHint') }}</div>
          <label class="rf-auto" :title="$t('plat.ops.rdp.tip.filesAutoPaste')">
            <el-switch v-model="autoPaste" size="small" />
            <span>{{ $t('plat.ops.rdp.filesAutoPaste') }}</span>
          </label>
          <div class="rf-upload-row">
            <el-button size="small" type="primary" :disabled="status !== 'connected'" @click="pickFiles">
              <el-icon><Upload /></el-icon>{{ $t('plat.ops.rdp.filesUpload') }}
            </el-button>
            <span v-if="uploadNote" class="rf-note">{{ uploadNote }}</span>
          </div>
          <ul v-if="uploadEntries.length" class="rf-list">
            <li v-for="(e, i) in uploadEntries" :key="'up-' + i" class="rf-item">
              <span class="rf-name" :title="e.name">{{ e.name }}</span>
              <span class="rf-info">
                <span class="rf-meta">{{ formatSize(e.size) }}</span>
                <span class="rf-state" :class="stateClass(e.state)" :title="e.error || ''">{{ uploadStateText(e) }}</span>
              </span>
            </li>
          </ul>
        </div>
        <div class="rf-section">
          <div class="rf-sub">{{ $t('plat.ops.rdp.filesRemoteTitle') }}</div>
          <div v-if="!remoteFiles.length" class="rf-empty">
            <el-icon><Folder /></el-icon>
            <span>{{ $t('plat.ops.rdp.filesRemoteEmpty') }}</span>
          </div>
          <ul v-else class="rf-list">
            <li v-for="(f, i) in remoteFiles" :key="'rf-' + i" class="rf-item">
              <span class="rf-name" :title="remoteDisplayName(f)">{{ f.name }}</span>
              <span class="rf-info">
                <span class="rf-meta">{{ f.isDirectory ? $t('plat.ops.rdp.filesFolder') : formatSize(f.size) }}</span>
                <span v-if="f.state !== 'idle'" class="rf-state" :class="stateClass(f.state)" :title="f.error || ''">{{ remoteStateText(f) }}</span>
              </span>
              <el-button
                v-if="!f.isDirectory"
                class="rf-dl"
                size="small"
                text
                :disabled="status !== 'connected' || f.state === 'size' || f.state === 'downloading'"
                @click="downloadRemoteFile(i)"
              >
                <el-icon><Download /></el-icon>{{ $t('plat.ops.rdp.filesDownload') }}
              </el-button>
            </li>
          </ul>
        </div>
      </div>

      <div v-if="dragActive && status === 'connected'" class="rdp-drop-mask">
        <el-icon><UploadFilled /></el-icon>
        <span>{{ $t('plat.ops.rdp.filesDrop') }}</span>
      </div>

      <div v-if="status !== 'connected'" class="rdp-stage-overlay">
        <div v-if="status === 'connecting' || status === 'preparing'" class="rdp-stage-state">
          <el-icon class="spin"><Loading /></el-icon>
          <p>{{ status === 'preparing' ? $t('plat.ops.rdp.webPreparing') : $t('plat.ops.rdp.webConnecting') }}</p>
        </div>
        <div v-else class="rdp-stage-state is-err">
          <el-icon><WarningFilled /></el-icon>
          <p class="rdp-stage-err-title">
            {{ status === 'ended' ? $t('plat.ops.rdp.webEndedTitle') : $t('plat.ops.rdp.webFailTitle') }}
          </p>
          <pre v-if="errorText" class="rdp-stage-err">{{ errorText }}</pre>
          <div class="rdp-stage-state-btns">
            <el-button type="primary" size="small" :loading="status === 'connecting'" @click="reconnect">
              {{ errorText ? $t('plat.ops.rdp.webRetry') : $t('plat.ops.rdp.webReconnect') }}
            </el-button>
            <el-button size="small" @click="closeStage">{{ $t('plat.common.close') }}</el-button>
          </div>
        </div>
      </div>
    </div>
  </div>
</template>

<script setup>
import { onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { ElMessage } from 'element-plus'
import { Close, Download, Folder, Loading, Upload, UploadFilled, WarningFilled } from '@element-plus/icons-vue'
// 包 exports 只声明了 "."，子路径 wasm 会被拦；用相对路径直接指向 node_modules 里的 wasm，
// 由 Vite 作为静态资源产出（`?url` 返回最终 URL，init(wasmUrl) 再拉取编译）。
import wasmUrl from '../../../node_modules/ironrdp-wasm/pkg/rdp_client_bg.wasm?url'
import { getOpsRdpWebInfo } from '../../api/ops'
import { errMsg } from '../../utils/errMsg'
import { t } from '../../utils/i18n'
import { pickSaveTarget, saveToTarget } from '../../utils/useExportTask'

const props = defineProps({
  host: { type: Object, required: true },
  options: { type: Object, default: () => ({}) }
})
const emit = defineEmits(['close', 'status', 'fullscreen'])

// PS/2 Set 1 扫描码：IronRDP 的 DeviceEvent 只认扫描码（与 mstsc 一致，不受本机键盘布局影响）
const SCANCODE_MAP = {
  Escape: 0x01, Digit1: 0x02, Digit2: 0x03, Digit3: 0x04, Digit4: 0x05, Digit5: 0x06, Digit6: 0x07,
  Digit7: 0x08, Digit8: 0x09, Digit9: 0x0a, Digit0: 0x0b, Minus: 0x0c, Equal: 0x0d, Backspace: 0x0e,
  Tab: 0x0f, KeyQ: 0x10, KeyW: 0x11, KeyE: 0x12, KeyR: 0x13, KeyT: 0x14, KeyY: 0x15, KeyU: 0x16,
  KeyI: 0x17, KeyO: 0x18, KeyP: 0x19, BracketLeft: 0x1a, BracketRight: 0x1b, Enter: 0x1c,
  ControlLeft: 0x1d, KeyA: 0x1e, KeyS: 0x1f, KeyD: 0x20, KeyF: 0x21, KeyG: 0x22, KeyH: 0x23,
  KeyJ: 0x24, KeyK: 0x25, KeyL: 0x26, Semicolon: 0x27, Quote: 0x28, Backquote: 0x29,
  ShiftLeft: 0x2a, Backslash: 0x2b, KeyZ: 0x2c, KeyX: 0x2d, KeyC: 0x2e, KeyV: 0x2f, KeyB: 0x30,
  KeyN: 0x31, KeyM: 0x32, Comma: 0x33, Period: 0x34, Slash: 0x35, ShiftRight: 0x36,
  NumpadMultiply: 0x37, AltLeft: 0x38, Space: 0x39, CapsLock: 0x3a, F1: 0x3b, F2: 0x3c, F3: 0x3d,
  F4: 0x3e, F5: 0x3f, F6: 0x40, F7: 0x41, F8: 0x42, F9: 0x43, F10: 0x44, NumLock: 0x45,
  ScrollLock: 0x46, Numpad7: 0x47, Numpad8: 0x48, Numpad9: 0x49, NumpadSubtract: 0x4a,
  Numpad4: 0x4b, Numpad5: 0x4c, Numpad6: 0x4d, NumpadAdd: 0x4e, Numpad1: 0x4f, Numpad2: 0x50,
  Numpad3: 0x51, Numpad0: 0x52, NumpadDecimal: 0x53, F11: 0x57, F12: 0x58, NumpadEnter: 0xe01c,
  ControlRight: 0xe01d, NumpadDivide: 0xe035, PrintScreen: 0xe037, AltRight: 0xe038,
  Home: 0xe047, ArrowUp: 0xe048, PageUp: 0xe049, ArrowLeft: 0xe04b, ArrowRight: 0xe04d,
  End: 0xe04f, ArrowDown: 0xe050, PageDown: 0xe051, Insert: 0xe052, Delete: 0xe053,
  MetaLeft: 0xe05b, MetaRight: 0xe05c, ContextMenu: 0xe05d, Pause: 0xe11d45
}

const status = ref('preparing') // preparing | connecting | connected | ended | error
const errorText = ref('')
const fullscreen = ref(false)
const stageEl = ref(null)
const viewportEl = ref(null)
const canvasEl = ref(null)

let ironrdp = null
let session = null
let disposed = false
let connectAttempt = 0
let resizeObserver = null
let inputCleanups = []

// ---------- Web 桌面文件传输（CLIPRDR） ----------
// ironrdp-wasm 1.3.0 自带文件剪贴板能力：上传 = 把本地文件的元数据放进远程剪贴板，
// 远程（资源管理器/桌面）按 Ctrl+V 时远端逐个发 FileContentsRequest，这里回传文件字节；
// 下载 = 远程 Ctrl+C 复制文件后 files_available 回调列出文件，再按范围请求字节。
// 注意：这里走 CLIPRDR 文件剪贴板，不是盘符重定向（RDPDR drives，需更新 wasm 客户端才支持）。
const FILE_FLAG_SIZE = 0x00000001
const FILE_FLAG_RANGE = 0x00000002
const MAX_REMOTE_FILE_BYTES = Number.MAX_SAFE_INTEGER
// 下载按 4 MiB 顺序分块：内存只占一块，可下载超过 4 GB 的大文件（边收边写盘）
const DOWNLOAD_CHUNK_BYTES = 4 * 1024 * 1024
// 上传后等远程剪贴板同步完，自动在远程按一次 Ctrl+V（可用面板开关关闭）
const AUTO_PASTE_DELAY = 800
const AUTO_PASTE_KEY = 'devx_rdp_auto_paste'

const fileInputEl = ref(null)
const filesPanelOpen = ref(false)
const dragActive = ref(false)
const uploadEntries = ref([])
const uploadNote = ref('')
const remoteFiles = ref([])
const readAutoPaste = () => {
  try { return localStorage.getItem(AUTO_PASTE_KEY) !== '0' } catch { return true }
}
const autoPaste = ref(readAutoPaste())
watch(autoPaste, (v) => {
  try { localStorage.setItem(AUTO_PASTE_KEY, v ? '1' : '0') } catch { /* ignore */ }
})

let uploadedFiles = new Map()
let pendingFileStreams = new Map()
let nextFileStreamId = 1
let remoteClipDataId = null
let dragDepth = 0
let uploadBatchRequested = false
let uploadToastShown = false
let pasteTimers = []

const clearPasteTimers = () => {
  for (const tmr of pasteTimers) clearTimeout(tmr)
  pasteTimers = []
}

const formatSize = (bytes) => {
  const n = Math.max(0, Number(bytes) || 0)
  if (n < 1024) return `${n} B`
  const units = ['KB', 'MB', 'GB', 'TB']
  let value = n / 1024
  let i = 0
  while (value >= 1024 && i < units.length - 1) { value /= 1024; i += 1 }
  return `${value >= 100 ? value.toFixed(0) : value.toFixed(1)} ${units[i]}`
}

/** 把同一 streamId 的多帧响应合并成一块（最多 want 字节） */
const joinChunks = (chunks, want) => {
  const total = chunks.reduce((n, c) => n + c.length, 0)
  if (chunks.length === 1) return chunks[0]
  const out = new Uint8Array(Math.min(want > 0 ? want : total, total))
  let off = 0
  for (const c of chunks) {
    if (off >= out.length) break
    const take = Math.min(c.length, out.length - off)
    out.set(c.subarray(0, take), off)
    off += take
  }
  return out
}

const resetFileTransfer = () => {
  clearPasteTimers()
  uploadedFiles.clear()
  pendingFileStreams.clear()
  uploadEntries.value = []
  uploadNote.value = ''
  remoteFiles.value = []
  remoteClipDataId = null
  nextFileStreamId = 1
  dragDepth = 0
  dragActive.value = false
  uploadBatchRequested = false
  uploadToastShown = false
}

const allocFileStreamId = () => nextFileStreamId++

const remoteDisplayName = (f) => (f?.path ? `${f.path}\\${f.name}` : (f?.name || ''))

const stateClass = (state) => {
  if (state === 'error') return 'is-err'
  if (state === 'done') return 'is-done'
  if (state === 'waiting' || state === 'size') return 'is-wait'
  return 'is-busy'
}

const uploadStateText = (e) => {
  if (e.state === 'waiting') return t('plat.ops.rdp.filesWaitingPaste')
  if (e.state === 'sending') {
    const pct = e.size > 0 ? Math.min(100, Math.round((e.sent / e.size) * 100)) : 100
    return t('plat.ops.rdp.filesTransferring', { pct })
  }
  if (e.state === 'done') return t('plat.ops.rdp.filesDone')
  if (e.state === 'error') return t('plat.ops.rdp.filesFailed')
  return ''
}

const remoteStateText = (f) => {
  if (f.state === 'size') return t('plat.ops.rdp.filesDownloading', { pct: 0 })
  if (f.state === 'downloading') {
    const pct = f.total > 0 ? Math.min(100, Math.round((f.received / f.total) * 100)) : 0
    return t('plat.ops.rdp.filesDownloading', { pct })
  }
  if (f.state === 'done') return t('plat.ops.rdp.filesDone')
  if (f.state === 'error') return f.error || t('plat.ops.rdp.filesFailed')
  return ''
}

// 连接状态变化上报给 HostDetail：connected 时顶部主机标签页亮绿点
watch(status, (s) => emit('status', s))

const loadIronRdp = async () => {
  if (ironrdp) return ironrdp
  const mod = await import('ironrdp-wasm')
  await mod.default(wasmUrl)
  ironrdp = mod
  return mod
}

const describeError = (e) => {
  if (!e) return t('plat.ops.rdp.webErrUnknown')
  try {
    if (typeof e.kind === 'function') {
      const k = e.kind()
      const kindKeys = {
        0: 'plat.ops.rdp.webErrGeneral',
        1: 'plat.ops.rdp.webErrWrongPassword',
        2: 'plat.ops.rdp.webErrLogon',
        3: 'plat.ops.rdp.webErrAccessDenied',
        4: 'plat.ops.rdp.webErrProxy',
        5: 'plat.ops.rdp.webErrProxyConnect',
        6: 'plat.ops.rdp.webErrNegotiation'
      }
      const kind = t(kindKeys[k] || 'plat.ops.rdp.webErrGeneral')
      const extra = []
      const details = typeof e.rdcleanpathDetails === 'function' ? e.rdcleanpathDetails() : null
      if (details) {
        if (details.errorCode != null) extra.push('errorCode=' + details.errorCode)
        if (details.httpStatusCode != null) extra.push('httpStatus=' + details.httpStatusCode)
        if (details.wsaErrorCode != null) extra.push('wsaError=' + details.wsaErrorCode)
      }
      let bt = ''
      if (typeof e.backtrace === 'function') {
        bt = String(e.backtrace() || '').trim().split('\n').map((s) => s.trim()).filter(Boolean).slice(0, 5).join('\n')
        if (bt.length > 900) bt = bt.slice(0, 900) + '…'
      }
      return `${kind}${extra.length ? '（' + extra.join(', ') + '）' : ''}${bt ? '\n' + bt : ''}`
    }
    if (e instanceof Error && e.message) return e.message
    if (typeof e === 'string') return e
    if (typeof e === 'object') {
      try { return JSON.stringify(e) } catch { return String(e) }
    }
  } catch { /* 退回通用文案 */ }
  return errMsg(e) || t('plat.ops.rdp.webErrUnknown')
}

const fitCanvas = () => {
  const vp = viewportEl.value
  const cv = canvasEl.value
  if (!vp || !cv) return
  const dw = cv.width || 1280
  const dh = cv.height || 720
  const availW = vp.clientWidth - 16
  const availH = vp.clientHeight - 16
  if (availW <= 0 || availH <= 0) return
  const scale = Math.min(availW / dw, availH / dh)
  cv.style.width = Math.max(1, Math.floor(dw * scale)) + 'px'
  cv.style.height = Math.max(1, Math.floor(dh * scale)) + 'px'
}

const cleanupInputs = () => {
  for (const fn of inputCleanups) {
    try { fn() } catch { /* ignore */ }
  }
  inputCleanups = []
}

const cleanupSession = () => {
  cleanupInputs()
  const s = session
  session = null
  if (s) {
    try { s.releaseAllInputs() } catch { /* ignore */ }
    try { s.shutdown() } catch { /* ignore */ }
  }
  if (canvasEl.value) canvasEl.value.style.cursor = 'default'
  resetFileTransfer()
}

const sendFileContents = (streamId, data, isError) => {
  if (!session || !ironrdp) return
  try {
    const payload = data instanceof Uint8Array ? data : new Uint8Array(data || 0)
    session.invokeExtension(new ironrdp.Extension('submit_file_contents', {
      stream_id: streamId,
      is_error: !!isError,
      data: payload
    }))
  } catch { /* 会话已断开 */ }
}

const notifyUploadDone = () => {
  if (uploadToastShown) return
  if (!uploadEntries.value.length || !uploadEntries.value.every((x) => x.state === 'done')) return
  uploadToastShown = true
  ElMessage.success(t('plat.ops.rdp.filesUploaded', { n: uploadEntries.value.length }))
}

const sendRemotePaste = () => {
  if (!session || !ironrdp || status.value !== 'connected') return
  const mod = ironrdp
  const steps = [
    () => mod.DeviceEvent.keyPressed(0x1d), // Ctrl down
    () => mod.DeviceEvent.keyPressed(0x2f), // V down
    () => mod.DeviceEvent.keyReleased(0x2f),
    () => mod.DeviceEvent.keyReleased(0x1d)
  ]
  steps.forEach((make, i) => {
    const tmr = setTimeout(() => {
      if (!session || status.value !== 'connected') return
      sendEvent(mod, make)
    }, i * 30)
    pasteTimers.push(tmr)
  })
}

const scheduleRemotePaste = () => {
  clearPasteTimers()
  const tmr = setTimeout(() => {
    // 远程已经开始拉文件（粘贴已生效）就不重复发；否则代用户按一次 Ctrl+V
    if (uploadBatchRequested) return
    sendRemotePaste()
  }, AUTO_PASTE_DELAY)
  pasteTimers.push(tmr)
}

const onFileContentsRequest = async (request) => {
  const req = request || {}
  const streamId = Number(req.streamId) || 0
  const index = Number(req.index)
  const flags = Number(req.flags) || 0
  const entry = Number.isInteger(index) ? uploadEntries.value[index] : null
  const file = Number.isInteger(index) ? uploadedFiles.get(index) : null
  if (!entry || !file) {
    sendFileContents(streamId, new Uint8Array(0), true)
    if (entry) { entry.state = 'error'; entry.error = t('plat.ops.rdp.filesFailed') }
    return
  }
  // 远程发来文件读取请求说明粘贴已生效（自动粘贴的定时器据此不再补发）
  uploadBatchRequested = true
  try {
    const onlySize = (flags & FILE_FLAG_SIZE) !== 0 && (flags & FILE_FLAG_RANGE) === 0
    const onlyRange = (flags & FILE_FLAG_RANGE) !== 0 && (flags & FILE_FLAG_SIZE) === 0
    if (!onlySize && !onlyRange) throw new Error(`invalid file contents flags: ${flags}`)
    if (onlySize) {
      const buf = new Uint8Array(8)
      new DataView(buf.buffer).setBigUint64(0, BigInt(Math.max(0, Math.trunc(Number(file.size) || 0))), true)
      sendFileContents(streamId, buf, false)
      if (entry.size === 0) { entry.state = 'done'; notifyUploadDone() }
      return
    }
    const start = Math.max(0, Math.trunc(Number(req.position) || 0))
    const size = Math.max(0, Math.trunc(Number(req.size) || 0))
    // Windows 按 256 KiB 顺序分块请求，这里按需切片读取，不会整文件进内存
    const data = new Uint8Array(await file.slice(start, start + size).arrayBuffer())
    if (status.value !== 'connected' || !session) return
    sendFileContents(streamId, data, false)
    entry.sent = Math.min(entry.size, start + data.length)
    const done = entry.size === 0 || start + data.length >= entry.size
    entry.state = done ? 'done' : 'sending'
    if (done) notifyUploadDone()
  } catch (e) {
    entry.state = 'error'
    entry.error = errMsg(e)
    sendFileContents(streamId, new Uint8Array(0), true)
  }
}

/** 丢弃下载写入流（流式保存时用）：abort 未关闭的写流，避免锁住目标文件 */
const dropEntrySink = (entry) => {
  const sink = entry?._sink
  if (!entry) return
  entry._sink = null
  if (sink && sink.kind === 'fs' && sink.writer) {
    try { Promise.resolve(sink.writer.abort()).catch(() => {}) } catch { /* ignore */ }
  }
}

const abortRemoteFile = (entry, message = '') => {
  if (!entry) return
  dropEntrySink(entry)
  entry.state = 'error'
  entry.error = message || t('plat.ops.rdp.filesFailed')
  entry._chunks = []
  entry._target = null
  for (const [sid, pending] of pendingFileStreams) {
    if (pending.entry === entry) pendingFileStreams.delete(sid)
  }
}

const stopFileTransfers = () => {
  clearPasteTimers()
  pendingFileStreams.clear()
  uploadEntries.value.forEach((e) => {
    if (e.state === 'waiting' || e.state === 'sending') { e.state = 'error'; e.error = '' }
  })
  remoteFiles.value.forEach((f) => {
    dropEntrySink(f)
    if (f.state === 'size' || f.state === 'downloading') { f.state = 'error'; f.error = '' }
    f._chunks = []
    f._target = null
  })
}

const finishRemoteFile = async (entry) => {
  const sink = entry._sink
  entry._sink = null
  const target = entry._target || null
  entry._target = null
  try {
    if (sink && sink.kind === 'fs') {
      // 流式写入（File System Access）：边收边写，结束时关闭流即可
      await sink.writer.close()
      entry._chunks = []
      entry.state = 'done'
      entry.error = ''
      return
    }
    // 桌面壳原生路径 / 浏览器 <a download> 兜底：收齐后一次性保存
    const chunks = entry._chunks || []
    entry._chunks = []
    const blob = new Blob(chunks, { type: 'application/octet-stream' })
    const res = await saveToTarget(blob, entry._saveName || entry.name, undefined, target, t('plat.ops.rdp.filesSaveDialogTitle'))
    if (res && res.ok) {
      entry.state = 'done'
      entry.error = ''
    } else if (!res || !res.notified) {
      abortRemoteFile(entry)
    } else {
      entry.state = 'error'
      entry.error = t('plat.ops.rdp.filesFailed')
    }
  } catch (e) {
    entry.state = 'error'
    entry.error = errMsg(e)
  }
}

/** 发起一次 request_file_contents，并把 streamId → 等待状态登记好（响应是异步回调） */
const startRemoteRequest = (entry, flags, position, size, pendingState) => {
  if (!session || !ironrdp) { abortRemoteFile(entry); return 0 }
  const streamId = allocFileStreamId()
  pendingFileStreams.set(streamId, { ...pendingState, entry })
  const payload = { stream_id: streamId, file_index: entry.index, flags, position, size }
  if (remoteClipDataId != null) payload.clip_data_id = remoteClipDataId
  try {
    session.invokeExtension(new ironrdp.Extension('request_file_contents', payload))
    return streamId
  } catch (e) {
    pendingFileStreams.delete(streamId)
    abortRemoteFile(entry, errMsg(e))
    return 0
  }
}

/** 发出下一块 4 MiB 的范围请求（位置为 u64，单块大小 <= u32，支持 >4 GB 大文件） */
const startRangeRequest = (entry) => {
  if (!session || status.value !== 'connected') { abortRemoteFile(entry); return }
  const position = entry.received
  const remain = Math.max(0, entry.total - position)
  if (remain <= 0) { finishRemoteFile(entry); return }
  const size = Math.min(DOWNLOAD_CHUNK_BYTES, remain)
  startRemoteRequest(entry, FILE_FLAG_RANGE, position, size, {
    kind: 'range', chunks: [], received: 0, expected: size
  })
}

/** 一块数据收齐：先落盘/入缓存，再推进进度并请求下一块 */
const consumeRemoteChunk = async (entry, chunk) => {
  try {
    const sink = entry._sink
    if (sink && sink.kind === 'fs') await sink.writer.write(chunk)
    else entry._chunks.push(chunk)
    entry.received += chunk.length
    if (entry.received >= entry.total) {
      await finishRemoteFile(entry)
      return
    }
    entry.state = 'downloading'
    startRangeRequest(entry)
  } catch (e) {
    abortRemoteFile(entry, errMsg(e))
  }
}

const downloadRemoteFile = async (index) => {
  const entry = remoteFiles.value[index]
  if (!entry || entry.isDirectory || !session || status.value !== 'connected') return
  if (entry.state === 'size' || entry.state === 'downloading') return
  entry.error = ''
  entry.received = 0
  entry.total = 0
  entry._chunks = []
  entry._target = null
  dropEntrySink(entry)
  const safePath = entry.path ? entry.path.replace(/[\\/]+/g, '_') + '_' : ''
  entry._saveName = safePath + entry.name
  entry.state = 'size'
  // 必须在用户点击的手势内挑保存位置（桌面壳 WebKit 用原生另存为，Chromium 用 File System Access，浏览器兜底 <a download>）
  try {
    const target = await pickSaveTarget(entry._saveName, undefined, t('plat.ops.rdp.filesSaveDialogTitle'))
    if (target && target.canceled) { entry.state = 'idle'; return }
    if (target && target.failed) { abortRemoteFile(entry, t('plat.ops.rdp.filesSaveFailed')); return }
    entry._target = target || null
    if (target && typeof target.createWritable === 'function') {
      // Chromium：开流式写入，边下载边写盘（大文件不进内存）
      const writer = await target.createWritable()
      entry._sink = { kind: 'fs', writer }
    }
  } catch (e) {
    abortRemoteFile(entry, errMsg(e))
    return
  }
  if (!session || status.value !== 'connected') {
    dropEntrySink(entry)
    entry._chunks = []
    entry._target = null
    entry.state = 'idle'
    return
  }
  startRemoteRequest(entry, FILE_FLAG_SIZE, 0, 8, { kind: 'size', chunks: [] })
}

const onFileContentsResponse = (response) => {
  const res = response || {}
  const streamId = Number(res.streamId)
  const pending = pendingFileStreams.get(streamId)
  if (!pending) return
  const entry = pending.entry
  if (res.isError) {
    pendingFileStreams.delete(streamId)
    abortRemoteFile(entry)
    return
  }
  const data = res.data instanceof Uint8Array ? res.data : new Uint8Array(res.data || 0)
  if (pending.kind === 'size') {
    pending.chunks.push(data)
    let len = 0
    for (const c of pending.chunks) len += c.length
    if (len < 8) return
    pendingFileStreams.delete(streamId)
    const buf = new Uint8Array(8)
    let off = 0
    for (const c of pending.chunks) {
      const take = Math.min(c.length, 8 - off)
      buf.set(c.subarray(0, take), off)
      off += take
      if (off >= 8) break
    }
    const total = Number(new DataView(buf.buffer).getBigUint64(0, true))
    if (!Number.isFinite(total) || total < 0 || total > MAX_REMOTE_FILE_BYTES) {
      abortRemoteFile(entry, Number.isFinite(total) && total > MAX_REMOTE_FILE_BYTES ? t('plat.ops.rdp.filesTooLarge') : '')
      return
    }
    entry.total = total
    entry.received = 0
    if (total === 0) { finishRemoteFile(entry); return }
    entry.state = 'downloading'
    startRangeRequest(entry)
    return
  }
  // RANGE 响应：Windows 可能把同一请求拆成多帧（同 streamId），累计到本块 expected 才算完
  pending.chunks.push(data)
  pending.received += data.length
  if (pending.received < pending.expected) return
  pendingFileStreams.delete(streamId)
  consumeRemoteChunk(entry, joinChunks(pending.chunks, pending.expected))
}

const onRemoteFilesAvailable = (files, clipDataId) => {
  remoteClipDataId = clipDataId === undefined || clipDataId === null || !Number.isFinite(Number(clipDataId))
    ? null
    : Number(clipDataId)
  // 远程剪贴板换了一批文件：中断旧的进行中下载并释放写流
  remoteFiles.value.forEach((f) => {
    if (f.state === 'size' || f.state === 'downloading') abortRemoteFile(f)
    else dropEntrySink(f)
  })
  pendingFileStreams.clear()
  const list = Array.isArray(files) ? files : []
  remoteFiles.value = list.map((f, i) => ({
    index: i,
    name: String(f?.name || `file_${i + 1}`),
    path: f?.path ? String(f.path) : '',
    size: Math.max(0, Number(f?.size) || 0),
    isDirectory: !!f?.isDirectory,
    state: 'idle',
    received: 0,
    total: 0,
    error: '',
    _chunks: [],
    _target: null,
    _sink: null,
    _saveName: ''
  }))
  if (list.length && !filesPanelOpen.value) {
    // 直接弹开文件面板列出可下载文件，省去再去点顶栏「文件」
    filesPanelOpen.value = true
    ElMessage.info(t('plat.ops.rdp.filesAvailable', { n: list.length }))
  }
}

const uploadFiles = (files) => {
  const list = Array.from(files || [])
  if (!list.length || !session || !ironrdp || status.value !== 'connected') return
  uploadedFiles = new Map()
  uploadEntries.value = list.map((file) => ({
    name: String(file.name || ''),
    size: Math.max(0, Math.trunc(Number(file.size) || 0)),
    sent: 0,
    state: 'waiting',
    error: ''
  }))
  const descriptors = list.map((file, index) => {
    uploadedFiles.set(index, file)
    return {
      name: String(file.name || ''),
      size: Math.max(0, Math.trunc(Number(file.size) || 0)),
      lastModified: Math.max(0, Math.trunc(Number(file.lastModified) || 0))
    }
  })
  try {
    session.invokeExtension(new ironrdp.Extension('initiate_file_copy', descriptors))
    uploadBatchRequested = false
    uploadToastShown = false
    uploadNote.value = t(autoPaste.value ? 'plat.ops.rdp.filesSentAuto' : 'plat.ops.rdp.filesSent')
    if (autoPaste.value) scheduleRemotePaste()
  } catch (e) {
    uploadNote.value = ''
    const msg = errMsg(e)
    uploadEntries.value.forEach((item) => { item.state = 'error'; item.error = msg })
    ElMessage.error(t('plat.ops.rdp.filesPickFail', { msg }))
  }
}

const pickFiles = () => {
  if (status.value !== 'connected' || !session) return
  fileInputEl.value?.click()
}

const onFilePicked = (e) => {
  const files = Array.from(e?.target?.files || [])
  try { if (e?.target) e.target.value = '' } catch { /* ignore */ }
  if (files.length) uploadFiles(files)
}

const dragHasFiles = (e) => Array.from(e?.dataTransfer?.types || []).includes('Files')

const onDragEnter = (e) => {
  if (!dragHasFiles(e) || status.value !== 'connected') return
  e.preventDefault()
  dragDepth += 1
  dragActive.value = true
}

const onDragOver = (e) => {
  if (!dragHasFiles(e) || status.value !== 'connected') return
  e.preventDefault()
  try { e.dataTransfer.dropEffect = 'copy' } catch { /* ignore */ }
}

const onDragLeave = () => {
  if (!dragActive.value) return
  dragDepth = Math.max(0, dragDepth - 1)
  if (!dragDepth) dragActive.value = false
}

const onDrop = (e) => {
  dragDepth = 0
  dragActive.value = false
  if (!dragHasFiles(e)) return
  e.preventDefault()
  const files = Array.from(e?.dataTransfer?.files || [])
  if (files.length) uploadFiles(files)
}

const sendEvent = (mod, makeEvent) => {
  if (!session) return
  try {
    const tx = new mod.InputTransaction()
    tx.addEvent(makeEvent())
    session.applyInputs(tx)
  } catch { /* 会话刚断开时忽略输入错误 */ }
}

const bindInputs = (mod, s) => {
  const canvas = canvasEl.value
  if (!canvas) return
  const onKeyDown = (e) => {
    const scancode = SCANCODE_MAP[e.code]
    if (scancode === undefined) return
    e.preventDefault()
    e.stopPropagation()
    sendEvent(mod, () => mod.DeviceEvent.keyPressed(scancode))
  }
  const onKeyUp = (e) => {
    const scancode = SCANCODE_MAP[e.code]
    if (scancode === undefined) return
    e.preventDefault()
    e.stopPropagation()
    sendEvent(mod, () => mod.DeviceEvent.keyReleased(scancode))
  }
  const toRemote = (e) => {
    const rect = canvas.getBoundingClientRect()
    if (!rect.width || !rect.height) return null
    const x = Math.round(((e.clientX - rect.left) * (canvas.width || 1)) / rect.width)
    const y = Math.round(((e.clientY - rect.top) * (canvas.height || 1)) / rect.height)
    return { x, y }
  }
  const onMouseMove = (e) => {
    const p = toRemote(e)
    if (!p) return
    sendEvent(mod, () => mod.DeviceEvent.mouseMove(p.x, p.y))
  }
  const onMouseDown = (e) => {
    e.preventDefault()
    canvas.focus()
    sendEvent(mod, () => mod.DeviceEvent.mouseButtonPressed(e.button))
  }
  const onMouseUp = (e) => {
    e.preventDefault()
    sendEvent(mod, () => mod.DeviceEvent.mouseButtonReleased(e.button))
  }
  const onWheel = (e) => {
    e.preventDefault()
    if (e.deltaY !== 0) {
      const amount = e.deltaY > 0 ? -1 : 1
      sendEvent(mod, () => mod.DeviceEvent.wheelRotations(true, amount, 1))
    }
    if (e.deltaX !== 0) {
      const amount = e.deltaX > 0 ? -1 : 1
      sendEvent(mod, () => mod.DeviceEvent.wheelRotations(false, amount, 1))
    }
  }
  const onBlur = () => {
    try { s.releaseAllInputs() } catch { /* ignore */ }
  }
  canvas.addEventListener('keydown', onKeyDown)
  canvas.addEventListener('keyup', onKeyUp)
  canvas.addEventListener('mousemove', onMouseMove)
  canvas.addEventListener('mousedown', onMouseDown)
  canvas.addEventListener('mouseup', onMouseUp)
  canvas.addEventListener('wheel', onWheel, { passive: false })
  canvas.addEventListener('blur', onBlur)
  window.addEventListener('mouseup', onMouseUp)
  inputCleanups.push(() => {
    canvas.removeEventListener('keydown', onKeyDown)
    canvas.removeEventListener('keyup', onKeyUp)
    canvas.removeEventListener('mousemove', onMouseMove)
    canvas.removeEventListener('mousedown', onMouseDown)
    canvas.removeEventListener('mouseup', onMouseUp)
    canvas.removeEventListener('wheel', onWheel)
    canvas.removeEventListener('blur', onBlur)
    window.removeEventListener('mouseup', onMouseUp)
  })
  canvas.focus()
}

const connect = async () => {
  const attempt = ++connectAttempt
  cleanupSession()
  errorText.value = ''
  status.value = 'preparing'
  try {
    const info = await getOpsRdpWebInfo(props.host.id)
    if (disposed || attempt !== connectAttempt) return
    status.value = 'connecting'
    const mod = await loadIronRdp()
    if (disposed || attempt !== connectAttempt) return
    const webOpts = props.options || {}
    const clipboardOn = webOpts.redirectClipboard !== false
    const canvas = canvasEl.value
    const width = Math.max(640, Math.min(7680, Number(info.width) || 1440))
    const height = Math.max(480, Math.min(4320, Number(info.height) || 900))
    canvas.width = width
    canvas.height = height

    const builder = new mod.SessionBuilder()
    builder.username(info.username || '')
    if (info.domain) builder.serverDomain(String(info.domain))
    builder.password(info.password || '')
    builder.destination(String(info.destination || `${props.host.host}:${props.host.port}`))
    const wsProto = location.protocol === 'https:' ? 'wss:' : 'ws:'
    builder.proxyAddress(`${wsProto}//${location.host}/api/ops/hosts/${encodeURIComponent(props.host.id)}/rdp/ws`)
    builder.authToken('devx')
    builder.desktopSize(new mod.DesktopSize(width, height))
    builder.renderCanvas(canvas)
    // 应用内 Web 桌面支持的选项：NLA（CredSSP）、兼容画面（32 位无损）；其余项见 HostDetail 说明
    builder.extension(new mod.Extension('enable_credssp', webOpts.nla !== false))
    builder.extension(new mod.Extension('legacy_graphics', !!webOpts.webLegacyGraphics))
    // CLIPRDR 文件剪贴板回调（上传时远端要文件字节；下载时返回远程文件列表与内容）
    builder.extension(new mod.Extension('files_available_callback', onRemoteFilesAvailable))
    builder.extension(new mod.Extension('file_contents_request_callback', onFileContentsRequest))
    builder.extension(new mod.Extension('file_contents_response_callback', onFileContentsResponse))
    builder.extension(new mod.Extension('lock_callback', () => {}))
    builder.extension(new mod.Extension('unlock_callback', () => {}))
    builder.extension(new mod.Extension('locks_expired_callback', () => {}))
    builder.setCursorStyleCallbackContext(canvas)
    builder.setCursorStyleCallback(function (kind, data, hx, hy) {
      try {
        if (kind === 'url' && data) {
          canvas.style.cursor = `url(${data}) ${Number(hx) || 0} ${Number(hy) || 0}, default`
        } else if (kind === 'none') {
          canvas.style.cursor = 'none'
        } else if (typeof kind === 'string' && kind && kind !== 'default') {
          canvas.style.cursor = kind
        } else {
          canvas.style.cursor = 'default'
        }
      } catch {
        canvas.style.cursor = 'default'
      }
    })

    // 剪贴板：远程内容变化时写信到本机剪贴板，远程请求粘贴时把本机文本传过去
    // （remoteClipboardChangedCallback 必须注册：WasmClipboard 仅在它存在时创建，文件传输也依赖它）
    builder.remoteClipboardChangedCallback((clipboardData) => {
      if (!clipboardOn) return
      try {
        if (!clipboardData || clipboardData.isEmpty()) return
        const items = clipboardData.items() || []
        for (const item of items) {
          const mime = String(item.mimeType() || '')
          if (!mime.startsWith('text/')) continue
          Promise.resolve(item.value()).then((raw) => {
            const text = typeof raw === 'string' ? raw : (raw && typeof raw.text === 'string' ? raw.text : '')
            if (text) navigator.clipboard?.writeText?.(text).catch(() => {})
          }).catch(() => {})
          break
        }
      } catch { /* 剪贴板同步失败不影响桌面 */ }
    })
    builder.forceClipboardUpdateCallback(async () => {
      try {
        const data = new mod.ClipboardData()
        if (clipboardOn) {
          try {
            const text = await navigator.clipboard.readText()
            if (text) data.addText('text/plain', text)
          } catch { /* 未授权读剪贴板时发送空内容 */ }
        }
        if (session) await session.onClipboardPaste(data)
        else if (typeof data.free === 'function') data.free()
      } catch { /* ignore */ }
    })

    const s = await builder.connect()
    if (disposed || attempt !== connectAttempt) {
      try { s.shutdown() } catch { /* ignore */ }
      return
    }
    session = s
    status.value = 'connected'
    const ds = s.desktopSize?.()
    if (ds?.width > 0 && ds?.height > 0) {
      canvas.width = ds.width
      canvas.height = ds.height
    }
    fitCanvas()
    bindInputs(mod, s)
    requestAnimationFrame(fitCanvas)

    s.run().then((term) => {
      if (session !== s) return
      session = null
      cleanupInputs()
      stopFileTransfers()
      status.value = 'ended'
      let reason = ''
      try { reason = term?.reason?.() || '' } catch { /* ignore */ }
      errorText.value = reason ? `${t('plat.ops.rdp.webEnded')}：${reason}` : ''
    }).catch((e) => {
      if (session !== s) return
      session = null
      cleanupInputs()
      stopFileTransfers()
      status.value = 'error'
      errorText.value = describeError(e)
    })
  } catch (e) {
    if (disposed || attempt !== connectAttempt) return
    cleanupSession()
    status.value = 'error'
    errorText.value = describeError(e)
  }
}

const reconnect = () => {
  if (status.value === 'connecting') return
  connect()
}

const closeStage = () => {
  connectAttempt++
  cleanupSession()
  if (document.fullscreenElement) document.exitFullscreen?.().catch(() => {})
  emit('close')
}

const onFullscreenChange = () => {
  fullscreen.value = !!document.fullscreenElement && document.fullscreenElement === viewportEl.value
  emit('fullscreen', fullscreen.value)
  requestAnimationFrame(fitCanvas)
}

const toggleFullscreen = async () => {
  const vp = viewportEl.value
  if (!vp) return
  try {
    if (document.fullscreenElement === vp) {
      await document.exitFullscreen()
    } else {
      await vp.requestFullscreen()
      ElMessage.destroy?.()
    }
  } catch {
    ElMessage.warning(t('plat.ops.rdp.webFullscreenFail'))
  }
}

defineExpose({ toggleFullscreen })

onMounted(() => {
  document.addEventListener('fullscreenchange', onFullscreenChange)
  resizeObserver = new ResizeObserver(() => fitCanvas())
  if (viewportEl.value) resizeObserver.observe(viewportEl.value)
  if (canvasEl.value) {
    canvasEl.value.width = 1280
    canvasEl.value.height = 720
  }
  connect()
})

onBeforeUnmount(() => {
  disposed = true
  connectAttempt++
  document.removeEventListener('fullscreenchange', onFullscreenChange)
  if (document.fullscreenElement === viewportEl.value) document.exitFullscreen?.().catch(() => {})
  resizeObserver?.disconnect()
  resizeObserver = null
  cleanupSession()
})
</script>

<style scoped>
.rdp-stage {
  position: absolute; inset: 0; z-index: 20;
  display: flex; flex-direction: column; min-width: 0; min-height: 0;
  background: #0b0d12; color: var(--dc-text);
}
.rdp-file-input { display: none; }
.rdp-stage-viewport {
  position: relative; flex: 1; min-width: 0; min-height: 0;
  display: flex; align-items: center; justify-content: center;
  padding: 8px; background: #05070b; overflow: hidden;
}
.rdp-stage-viewport:fullscreen { padding: 0; background: #000; }
.rdp-canvas {
  display: block; outline: none; background: #000; cursor: default;
  box-shadow: 0 0 0 1px rgba(255, 255, 255, .06);
  image-rendering: auto;
}
.rdp-stage-overlay {
  position: absolute; inset: 0; display: flex; align-items: center; justify-content: center;
  padding: 24px; background: rgba(5, 7, 11, .78); backdrop-filter: blur(2px);
}
.rdp-stage-state {
  display: flex; flex-direction: column; align-items: center; gap: 10px;
  max-width: min(620px, 100%); text-align: center; color: var(--dc-text-mid); font-size: 13px;
}
.rdp-stage-state > .el-icon { font-size: 26px; color: var(--dc-primary); }
.rdp-stage-state.is-err > .el-icon { color: var(--dc-danger); }
.rdp-stage-state p { margin: 0; }
.rdp-stage-err-title { font-weight: 600; color: var(--dc-text-strong); font-size: 14px; }
.rdp-stage-err {
  max-width: 100%; max-height: 220px; margin: 0; padding: 10px 12px; overflow: auto;
  border: 1px solid rgba(255, 97, 97, .35); border-radius: 8px; background: rgba(255, 97, 97, .08);
  color: var(--dc-danger); font-size: 12px; line-height: 1.55; text-align: left;
  white-space: pre-wrap; word-break: break-word;
}
.rdp-stage-state-btns { display: flex; gap: 8px; margin-top: 2px; }
.rdp-files-panel {
  position: absolute; top: 10px; right: 10px; z-index: 5;
  display: flex; flex-direction: column; width: min(400px, calc(100% - 20px)); max-height: calc(100% - 20px);
  overflow: hidden; border: 1px solid var(--dc-border, #2a2f3d); border-radius: 12px;
  background: rgba(17, 20, 28, .97); box-shadow: 0 16px 40px rgba(0, 0, 0, .6);
  backdrop-filter: blur(10px); color: var(--dc-text); font-size: 12px;
}
.rf-head {
  display: flex; align-items: center; justify-content: space-between; flex-shrink: 0;
  padding: 10px 12px; border-bottom: 1px solid var(--dc-border-soft);
  background: rgba(255, 255, 255, .02);
}
.rf-title {
  display: inline-flex; align-items: center; gap: 6px;
  font-size: 12.5px; font-weight: 600; color: var(--dc-text-strong);
}
.rf-title-ic { font-size: 14px; color: var(--dc-primary); }
.rf-close {
  display: inline-flex; align-items: center; justify-content: center; width: 24px; height: 24px;
  padding: 0; border: 0; border-radius: 6px; background: transparent; color: var(--dc-text-dim); cursor: pointer;
  transition: background .15s, color .15s;
}
.rf-close:hover { background: rgba(255, 255, 255, .08); color: var(--dc-text-strong); }
.rf-section { padding: 10px 12px 12px; overflow: auto; min-height: 0; }
.rf-section + .rf-section { border-top: 1px solid var(--dc-border-soft); }
.rf-sub {
  display: flex; align-items: center; gap: 6px;
  font-size: 11.5px; font-weight: 600; color: var(--dc-text-mid);
}
.rf-sub::before {
  content: ''; width: 3px; height: 11px; border-radius: 2px; background: var(--dc-primary); flex-shrink: 0;
}
.rf-hint { margin-top: 5px; color: var(--dc-text-dim); font-size: 11px; line-height: 1.65; }
.rf-auto {
  display: inline-flex; align-items: center; gap: 6px; margin-top: 6px;
  color: var(--dc-text-mid); font-size: 11px; cursor: pointer; user-select: none;
}
.rf-upload-row { display: flex; align-items: center; flex-wrap: wrap; gap: 8px; margin-top: 8px; }
.rf-upload-row :deep(.el-button) { height: 26px; padding: 0 10px; border-radius: 7px; font-size: 11.5px; }
.rf-note { color: var(--dc-success, #4ad07a); font-size: 11px; line-height: 1.5; }
.rf-list { list-style: none; margin: 8px 0 0; padding: 0; display: flex; flex-direction: column; gap: 6px; }
.rf-item {
  display: grid; grid-template-columns: minmax(0, 1fr) auto; align-items: center;
  column-gap: 8px; row-gap: 3px; min-width: 0;
  padding: 7px 8px 7px 10px; border: 1px solid var(--dc-border-soft); border-radius: 8px;
  background: rgba(255, 255, 255, .03); transition: background .15s, border-color .15s;
}
.rf-item:hover { background: rgba(255, 255, 255, .055); border-color: var(--dc-border); }
.rf-name {
  grid-column: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap;
  color: var(--dc-text-strong); font-size: 12px; font-weight: 500;
}
.rf-info { grid-column: 1; display: flex; align-items: center; flex-wrap: wrap; gap: 5px; min-width: 0; }
.rf-meta { color: var(--dc-text-dim); font-size: 10.5px; white-space: nowrap; }
.rf-state {
  display: inline-block; max-width: 150px; height: 16px; padding: 0 6px; overflow: hidden;
  text-overflow: ellipsis; white-space: nowrap; border-radius: 999px;
  background: rgba(79, 140, 255, .16); color: #8fb2ff; font-size: 10.5px; line-height: 16px;
}
.rf-state.is-wait { background: rgba(148, 163, 184, .16); color: #a9b6c9; }
.rf-state.is-done { background: rgba(74, 208, 122, .16); color: #67dc95; }
.rf-state.is-err { background: rgba(255, 97, 97, .16); color: #ff8585; }
.rf-dl { grid-column: 2; grid-row: 1 / span 2; align-self: center; }
.rf-item :deep(.el-button) {
  height: 24px; margin-left: 0; padding: 0 8px; border-radius: 6px; font-size: 11px;
  border: 1px solid var(--dc-border); background: rgba(255, 255, 255, .04); color: var(--dc-text);
}
.rf-item :deep(.el-button:hover) {
  border-color: var(--dc-primary); background: rgba(79, 140, 255, .08); color: var(--dc-primary);
}
.rf-empty {
  display: flex; flex-direction: column; align-items: center; gap: 6px;
  margin-top: 8px; padding: 16px 12px; border: 1px dashed var(--dc-border); border-radius: 8px;
  background: rgba(255, 255, 255, .015); color: var(--dc-text-dim); font-size: 11px; line-height: 1.6; text-align: center;
}
.rf-empty .el-icon { font-size: 20px; opacity: .55; }
.rdp-drop-mask {
  position: absolute; inset: 8px; z-index: 6; pointer-events: none;
  display: flex; flex-direction: column; align-items: center; justify-content: center; gap: 8px;
  border: 1.5px dashed var(--dc-primary); border-radius: 10px;
  background: rgba(11, 13, 18, .78); color: var(--dc-text-strong); font-size: 13px;
}
.rdp-drop-mask .el-icon { font-size: 26px; color: var(--dc-primary); }
.spin { animation: rdp-spin 1s linear infinite; }
@keyframes rdp-spin { from { transform: rotate(0deg); } to { transform: rotate(360deg); } }
</style>
