<template>
  <div class="tool-panel">
    <div class="tool-toolbar">
      <div class="tool-controls">
        <template v-if="error">
          <span class="tool-badge is-err">{{ tt('tools.statusError') }}</span>
        </template>
        <template v-else-if="hasResult">
          <span v-if="stats.add" class="tool-badge is-ok">{{ tt('tools.diff.added') }} {{ stats.add }}</span>
          <span v-if="stats.del" class="tool-badge is-err">{{ tt('tools.diff.removed') }} {{ stats.del }}</span>
          <span v-if="stats.mod" class="tool-badge is-info">{{ tt('tools.diff.modified') }} {{ stats.mod }}</span>
          <span v-if="!stats.add && !stats.del && !stats.mod" class="tool-badge is-ok">{{ tt('tools.diff.same') }}</span>
        </template>
        <span v-else class="tool-hint">{{ tt('tools.diff.empty') }}</span>
        <label v-if="mode === 'view' && hasResult && !error" class="diff-only-toggle">
          <input v-model="onlyDiff" type="checkbox" />
          <span>{{ tt('tools.diff.onlyDiff') }}</span>
        </label>
      </div>
      <div class="tool-actions">
        <button type="button" class="tool-btn" @click="loadSample">
          <el-icon><MagicStick /></el-icon><span>{{ tt('tools.sample') }}</span>
        </button>
        <button type="button" class="tool-btn" :disabled="!left && !right" @click="swapSides">
          <el-icon><Switch /></el-icon><span>{{ tt('tools.swap') }}</span>
        </button>
        <button type="button" class="tool-btn" @click="clearAll">
          <el-icon><Delete /></el-icon><span>{{ tt('tools.clear') }}</span>
        </button>
        <button v-if="mode === 'edit'" type="button" class="tool-btn primary" @click="compare">
          <el-icon><View /></el-icon><span>{{ tt('tools.diff.compare') }}</span>
        </button>
        <button v-else type="button" class="tool-btn primary" @click="editText">
          <el-icon><EditPen /></el-icon><span>{{ tt('tools.diff.edit') }}</span>
        </button>
      </div>
    </div>

    <div v-if="error" class="diff-error">
      <div class="tool-err-banner">
        <el-icon><WarningFilled /></el-icon><span>{{ error }}</span>
      </div>
    </div>

    <!-- 编辑态：左右两块文本框 -->
    <div
      v-if="mode === 'edit'"
      class="tool-split diff-inputs"
      @keydown.ctrl.enter.prevent="compare"
      @keydown.meta.enter.prevent="compare"
    >
      <section class="tool-pane">
        <div class="tool-pane-head">
          <span class="diff-dot del"></span>
          <span class="tool-pane-title">{{ tt('tools.diff.left') }}</span>
          <span class="tool-pane-meta">{{ lineMeta(left) }}</span>
        </div>
        <textarea v-model="left" class="tool-textarea" spellcheck="false" :placeholder="tt('tools.diff.left')"></textarea>
      </section>
      <section class="tool-pane">
        <div class="tool-pane-head">
          <span class="diff-dot add"></span>
          <span class="tool-pane-title">{{ tt('tools.diff.right') }}</span>
          <span class="tool-pane-meta">{{ lineMeta(right) }}</span>
        </div>
        <textarea v-model="right" class="tool-textarea" spellcheck="false" :placeholder="tt('tools.diff.right')"></textarea>
      </section>
    </div>

    <!-- 对比态：左右两栏对齐展示，差异行直接用底色 + 行内标红/标绿 -->
    <section v-else class="tool-shell diff-shell">
      <div class="diff-head">
        <div class="diff-head-cell">
          <span class="diff-dot del"></span>
          <span class="tool-pane-title">{{ tt('tools.diff.left') }}</span>
          <span class="tool-pane-meta">{{ lineMeta(left) }}</span>
          <span class="tool-flex-spacer"></span>
          <span v-if="stats.changedLeft" class="diff-count del">− {{ stats.changedLeft }}</span>
        </div>
        <div class="diff-head-cell">
          <span class="diff-dot add"></span>
          <span class="tool-pane-title">{{ tt('tools.diff.right') }}</span>
          <span class="tool-pane-meta">{{ lineMeta(right) }}</span>
          <span class="tool-flex-spacer"></span>
          <span v-if="stats.changedRight" class="diff-count add">+ {{ stats.changedRight }}</span>
        </div>
      </div>
      <div v-if="!hasResult" class="tool-empty">
        <el-icon><Switch /></el-icon>
        <span>{{ tt('tools.diff.empty') }}</span>
      </div>
      <div v-else ref="scroller" class="diff-view">
        <template v-for="(r, i) in displayRows" :key="r.key || i">
          <div
            v-if="r.type === 'gap'"
            class="diff-gap"
            :class="{ clickable: r.expandable }"
            @click="expandGap(r)"
          >
            <span>{{ tt('tools.diff.collapsed', { n: r.count }) }}</span>
            <span v-if="r.expandable" class="diff-gap-act">{{ tt('tools.diff.expand') }}</span>
          </div>
          <div v-else class="diff-line" :class="r.type">
            <div
              v-for="side in sides"
              :key="side"
              class="diff-cell"
              :class="[side, cellClass(r, side)]"
            >
              <template v-if="r[side]">
                <span class="ln">{{ r[side].no }}</span>
                <span class="mark">{{ markOf(r, side) }}</span>
                <span class="tx">
                  <template v-for="(s, si) in segsOf(r, side)" :key="si">
                    <mark v-if="s.ch" class="seg">{{ s.t }}</mark>
                    <template v-else>{{ s.t }}</template>
                  </template>
                </span>
              </template>
            </div>
          </div>
        </template>
      </div>
    </section>
  </div>
</template>

<script setup>
import { computed, nextTick, onBeforeUnmount, ref, watch } from 'vue'
import { MagicStick, Delete, Switch, WarningFilled, View, EditPen } from '@element-plus/icons-vue'
import { tt } from './toolsText'
import { errText } from './toolsUi'
import { diffLines } from './toolUtils.js'

const SAMPLE_LEFT = `{
  "name": "DevX",
  "version": "2.5.0",
  "features": ["SQL", "API Test"],
  "author": "Rick"
}`
const SAMPLE_RIGHT = `{
  "name": "DevX",
  "version": "2.6.0",
  "features": ["SQL", "API Test", "Tools"],
  "license": "Apache-2.0"
}`

const sides = ['left', 'right']
const GAP_KEEP = 4 // 「大段相同时折叠」保留首尾各 4 行
const GAP_MIN = 40 // 超过这么多行相同才折叠（避免小文件出现大量折叠条）

const left = ref('')
const right = ref('')
const rows = ref([])
const error = ref('')
const hasResult = ref(false)
const mode = ref('edit') // edit：两侧文本框；view：左右差异对比
const onlyDiff = ref(false)
const expandedGaps = ref({})
const scroller = ref(null)
let timer = 0

const lineCount = (s) => (s === '' ? 0 : String(s).replace(/\r\n/g, '\n').split('\n').length)
const lineMeta = (s) => tt('tools.diff.meta', { lines: lineCount(s), chars: s.length })

/** 行内差异：裁掉公共前后缀，只标出真正变了的那一段（返回 segments：{ t, ch? }） */
const inlineSegs = (a, b) => {
  const max = Math.min(a.length, b.length)
  let p = 0
  while (p < max && a[p] === b[p]) p++
  let s = 0
  while (s < max - p && a[a.length - 1 - s] === b[b.length - 1 - s]) s++
  const aMid = a.slice(p, a.length - s)
  const bMid = b.slice(p, b.length - s)
  if (!aMid && !bMid) return null
  const mk = (text, mid) => {
    const out = []
    if (p) out.push({ t: text.slice(0, p) })
    if (mid) out.push({ t: mid, ch: true })
    if (s) out.push({ t: text.slice(text.length - s) })
    return out
  }
  return { left: mk(a, aMid), right: mk(b, bMid) }
}

/** 把逐行 ops 排成左右对齐的行：连续的删 / 增配成「改」（mod），多出来的一侧留空 */
const splitRows = computed(() => {
  const list = rows.value
  const out = []
  let i = 0
  while (i < list.length) {
    const r = list[i]
    if (r.type === 'same') {
      out.push({
        key: 's' + i,
        type: 'same',
        left: { no: r.a, text: r.text },
        right: { no: r.b, text: r.text }
      })
      i++
      continue
    }
    const dels = []
    const adds = []
    while (i < list.length && list[i].type !== 'same') {
      if (list[i].type === 'del') dels.push(list[i])
      else adds.push(list[i])
      i++
    }
    const n = Math.max(dels.length, adds.length)
    for (let k = 0; k < n; k++) {
      const dl = dels[k] || null
      const ad = adds[k] || null
      if (dl && ad) {
        if (dl.text === ad.text) {
          out.push({
            key: 's' + i + '_' + k,
            type: 'same',
            left: { no: dl.a, text: dl.text },
            right: { no: ad.b, text: ad.text }
          })
          continue
        }
        const parts = inlineSegs(dl.text, ad.text)
        out.push({
          key: 'm' + i + '_' + k,
          type: 'mod',
          left: { no: dl.a, text: dl.text, segs: parts ? parts.left : null },
          right: { no: ad.b, text: ad.text, segs: parts ? parts.right : null }
        })
      } else if (dl) {
        out.push({ key: 'd' + i + '_' + k, type: 'del', left: { no: dl.a, text: dl.text }, right: null })
      } else {
        out.push({ key: 'a' + i + '_' + k, type: 'add', left: null, right: { no: ad.b, text: ad.text } })
      }
    }
  }
  return out
})

/** 统计按最终展示的行算（修改 = 左右配对成一行但内容不同），避免把修改拆成「新增 + 删除」看起来像整段替换 */
const stats = computed(() => {
  let add = 0
  let del = 0
  let mod = 0
  let same = 0
  for (const r of splitRows.value) {
    if (r.type === 'add') add++
    else if (r.type === 'del') del++
    else if (r.type === 'mod') mod++
    else same++
  }
  return { add, del, mod, same, changedLeft: del + mod, changedRight: add + mod }
})

/** 最终渲染的行：大段相同内容折叠成一条，可点击展开；「只看差异」时全部折叠 */
const displayRows = computed(() => {
  const src = splitRows.value
  const out = []
  let i = 0
  while (i < src.length) {
    const r = src[i]
    if (r.type !== 'same') {
      out.push(r)
      i++
      continue
    }
    let j = i
    while (j < src.length && src[j].type === 'same') j++
    const run = j - i
    if (onlyDiff.value) {
      out.push({ key: 'g' + i, type: 'gap', start: i, count: run, expandable: false })
    } else if (run > GAP_MIN && !expandedGaps.value[i]) {
      const keepHead = GAP_KEEP
      const keepTail = GAP_KEEP
      for (let k = i; k < i + keepHead; k++) out.push(src[k])
      out.push({ key: 'g' + i, type: 'gap', start: i, count: run - keepHead - keepTail, expandable: true })
      for (let k = j - keepTail; k < j; k++) out.push(src[k])
    } else {
      for (let k = i; k < j; k++) out.push(src[k])
    }
    i = j
  }
  return out
})

const expandGap = (r) => {
  if (r.type !== 'gap' || !r.expandable) return
  expandedGaps.value = { ...expandedGaps.value, [r.start]: true }
}

const cellClass = (r, side) => {
  if (!r[side]) return 'is-blank'
  if (r.type === 'same') return 'is-same'
  return side === 'left' ? 'is-del' : 'is-add'
}
const markOf = (r, side) => {
  if (r.type === 'same') return ''
  return side === 'left' ? '−' : '+'
}
const segsOf = (r, side) => {
  const cell = r[side]
  return cell.segs || [{ t: cell.text }]
}

const compute = () => {
  expandedGaps.value = {}
  if (!left.value && !right.value) {
    rows.value = []
    error.value = ''
    hasResult.value = false
    return
  }
  try {
    let res
    if (!left.value) {
      res = right.value.replace(/\r\n/g, '\n').split('\n').map((text, i) => ({ type: 'add', a: null, b: i + 1, text }))
    } else if (!right.value) {
      res = left.value.replace(/\r\n/g, '\n').split('\n').map((text, i) => ({ type: 'del', a: i + 1, b: null, text }))
    } else {
      res = diffLines(left.value, right.value)
    }
    rows.value = res
    error.value = ''
    hasResult.value = true
  } catch (e) {
    rows.value = []
    error.value = errText(e)
    hasResult.value = false
  }
}

watch([left, right], () => {
  clearTimeout(timer)
  timer = setTimeout(compute, 180)
})
watch(onlyDiff, () => {
  expandedGaps.value = {}
  nextTick(() => { if (scroller.value) scroller.value.scrollTop = 0 })
})

const compare = () => {
  clearTimeout(timer)
  compute()
  if (error.value) return
  mode.value = 'view'
  nextTick(() => { if (scroller.value) scroller.value.scrollTop = 0 })
}
const editText = () => { mode.value = 'edit' }

const loadSample = () => {
  left.value = SAMPLE_LEFT
  right.value = SAMPLE_RIGHT
  clearTimeout(timer)
  compute()
  mode.value = 'view'
  nextTick(() => { if (scroller.value) scroller.value.scrollTop = 0 })
}
const swapSides = () => {
  const tmp = left.value
  left.value = right.value
  right.value = tmp
  clearTimeout(timer)
  compute()
}
const clearAll = () => {
  clearTimeout(timer)
  left.value = ''
  right.value = ''
  rows.value = []
  error.value = ''
  hasResult.value = false
  expandedGaps.value = {}
  mode.value = 'edit'
}
onBeforeUnmount(() => clearTimeout(timer))
</script>

<style scoped>
.diff-only-toggle {
  display: inline-flex; align-items: center; gap: 5px; cursor: pointer; user-select: none;
  font-size: 12px; color: var(--dc-text-dim); white-space: nowrap;
}
.diff-only-toggle input { width: 13px; height: 13px; margin: 0; accent-color: var(--dc-primary); }
.diff-inputs { flex: 1; min-height: 0; }
.diff-error { flex-shrink: 0; }
.diff-error .tool-err-banner { margin: 0; }

.diff-shell { flex: 1; min-height: 0; }
.diff-head {
  flex-shrink: 0; display: grid; grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
  background: var(--dc-bg-soft); border-bottom: 1px solid var(--dc-border-soft);
}
.diff-head-cell {
  display: flex; align-items: center; gap: 8px; min-width: 0; min-height: 34px;
  padding: 6px 12px; box-sizing: border-box;
}
.diff-head-cell + .diff-head-cell { border-left: 1px solid var(--dc-border-soft); }
.diff-dot { width: 8px; height: 8px; border-radius: 50%; flex-shrink: 0; }
.diff-dot.del { background: var(--dc-danger); }
.diff-dot.add { background: var(--dc-success); }
.diff-count {
  flex-shrink: 0; font-size: 11px; font-weight: 700; padding: 1px 7px; border-radius: 999px;
  font-variant-numeric: tabular-nums;
}
.diff-count.del { color: var(--dc-danger); background: var(--dc-danger-wash); }
.diff-count.add { color: var(--dc-success); background: var(--dc-success-wash); }

.diff-view {
  flex: 1; min-height: 0; overflow: auto; padding: 2px 0 10px;
  font-family: var(--dc-mono-font); font-size: 12.5px; line-height: 20px;
}
.diff-line { display: grid; grid-template-columns: minmax(0, 1fr) minmax(0, 1fr); min-height: 20px; }
.diff-cell { display: flex; align-items: flex-start; min-width: 0; min-height: 20px; }
.diff-cell.left { padding-right: 10px; }
.diff-cell.right { padding-left: 10px; border-left: 1px solid var(--dc-border-soft); }
.diff-cell .ln {
  flex: 0 0 46px; padding-right: 8px; box-sizing: border-box; text-align: right;
  color: var(--dc-text-weak); font-size: 11.5px; font-variant-numeric: tabular-nums; user-select: none;
}
.diff-cell .mark {
  flex: 0 0 16px; text-align: center; font-weight: 700; user-select: none; color: var(--dc-text-weak);
}
.diff-cell .tx {
  flex: 1 1 auto; min-width: 0; white-space: pre-wrap; overflow-wrap: anywhere;
  color: var(--dc-text); tab-size: 2;
}

/* 差异行：整行淡色底 + 外侧 3px 竖条；对侧空白用斜纹底纹，一眼看出只在一侧存在 */
.diff-cell.is-del { background: var(--dc-danger-wash); box-shadow: inset 3px 0 0 var(--dc-danger); }
.diff-cell.is-del .ln, .diff-cell.is-del .mark { color: var(--dc-danger); }
.diff-cell.is-add { background: var(--dc-success-wash); box-shadow: inset -3px 0 0 var(--dc-success); }
.diff-cell.is-add .ln, .diff-cell.is-add .mark { color: var(--dc-success); }
.diff-line:hover .diff-cell.is-del { background: color-mix(in srgb, var(--dc-danger) 22%, transparent); }
.diff-line:hover .diff-cell.is-add { background: color-mix(in srgb, var(--dc-success) 20%, transparent); }
.diff-cell.is-blank {
  background: repeating-linear-gradient(135deg, transparent 0 5px, var(--dc-bg-soft) 5px 10px);
}

/* 行内高亮：只标出这一行里真正变了的那几个字 */
.diff-cell .seg {
  background: color-mix(in srgb, var(--dc-danger) 32%, transparent); color: inherit;
  border-radius: 2px; padding: 0 1px;
  box-shadow: 0 0 0 1px color-mix(in srgb, var(--dc-danger) 50%, transparent) inset;
}
.diff-cell.right .seg {
  background: color-mix(in srgb, var(--dc-success) 30%, transparent);
  box-shadow: 0 0 0 1px color-mix(in srgb, var(--dc-success) 50%, transparent) inset;
}

.diff-gap {
  display: flex; align-items: center; justify-content: center; gap: 8px; height: 26px;
  color: var(--dc-text-weak); font-size: 11.5px; background: var(--dc-bg-soft);
  border-top: 1px dashed var(--dc-border-soft); border-bottom: 1px dashed var(--dc-border-soft);
}
.diff-gap.clickable { cursor: pointer; }
.diff-gap.clickable:hover { color: var(--dc-primary); }
.diff-gap-act { color: var(--dc-primary); }
</style>
