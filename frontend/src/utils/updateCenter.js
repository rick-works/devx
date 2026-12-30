// 全局「检查更新」共享状态与触发器：
// 更新弹窗只挂一份（common/UpdateCenter.vue，在 App.vue 里常驻），
// 任意工作区顶栏的「检查更新」图标都调 openUpdateCenter() 原地弹窗，不再跳转页面。
import { ref } from 'vue'

export const updateChecking = ref(false)
export const dlStatus = ref('idle') // idle | running | done | failed

let opener = null
export const registerUpdateOpener = (fn) => {
  opener = fn
}
export const openUpdateCenter = () => {
  if (opener) opener()
}
