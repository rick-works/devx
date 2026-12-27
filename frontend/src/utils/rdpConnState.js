// 应用内桌面（mstsc / Web 桌面）「已连接」状态记忆：刷新页面或浏览器重启后保持不变。
// 存 { [hostId]: 'web' | 'mstsc' }：sessionStorage（本标签页）+ localStorage 镜像（浏览器重启/新标签页恢复），
// 沿用主机页签快照的口径。
// 刷新后：主机标签页仍亮连接绿点；'web' 的主机自动重新打开应用内 Web 桌面并重连。
// 只在用户主动断开（桌面里点断开连接 / 清理会话 / 切回 mstsc 关闭 Web / 关闭主机标签页）时清除。
const KEY = 'devx_platform_rdp_conn'
const MODES = ['web', 'mstsc']

const readMap = (store) => {
  try {
    const raw = store?.getItem?.(KEY)
    if (!raw) return null
    const d = JSON.parse(raw)
    if (!d || typeof d !== 'object') return null
    const out = {}
    for (const [id, mode] of Object.entries(d)) {
      if (typeof id === 'string' && id && MODES.includes(mode)) out[id] = mode
    }
    return out
  } catch {
    return null
  }
}

const writeMap = (map) => {
  const raw = JSON.stringify(map)
  try { sessionStorage.setItem(KEY, raw) } catch { /* 存储不可用就算了 */ }
  try { localStorage.setItem(KEY, raw) } catch { /* 存储不可用就算了 */ }
}

/** 本标签页会话存储里有记录用会话的，否则（新标签页/浏览器重启）沿用上次记住的 */
const readCurrent = () => readMap(sessionStorage) || readMap(localStorage) || {}

/** 该主机刷新前记住的连接方式：'' | 'web' | 'mstsc' */
export const rdpConnMode = (hostId) => (hostId ? (readCurrent()[hostId] || '') : '')

export const isWebRdpRemembered = (hostId) => rdpConnMode(hostId) === 'web'

export const rememberRdpConn = (hostId, mode) => {
  if (!hostId || !MODES.includes(mode)) return
  writeMap({ ...readCurrent(), [hostId]: mode })
}

export const rememberWebRdp = (hostId) => rememberRdpConn(hostId, 'web')

export const forgetRdpConn = (hostId) => {
  if (!hostId) return
  const map = { ...readCurrent() }
  if (!(hostId in map)) return
  delete map[hostId]
  writeMap(map)
}

export const forgetWebRdp = (hostId) => {
  if (rdpConnMode(hostId) === 'web') forgetRdpConn(hostId)
}
