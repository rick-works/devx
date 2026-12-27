#!/usr/bin/env node
/**
 * 生成官网「免费下载」弹层的数据源：website/downloads.json + website/downloads.js
 * （弹层优先用 script 标签加载 downloads.js —— 和 sponsors.js 一样的取数方式，
 *  不依赖 fetch，避免某些网络/插件环境下 fetch 被拦；失败时再降级 fetch、
 *  最后用 index.html 里内联的最新版 dlFallback 兜底，保证「最新版按钮」永远能出来。）
 *
 * 来源：
 *   ① GitHub Releases API —— 全部版本与资产清单/体积；
 *   ② Gitee Release 页面 —— 该版本镜像了哪些附件（Gitee 没有 AppImage，>100MB）。
 * 每个资产优先给 Gitee 直链（国内快），Gitee 没有的给 GitHub 直链（如 AppImage）。
 * 两条都是「点一下直接下载文件」的地址，不是发布页。
 *
 * 用法（仓库根目录）：
 *   node scripts/release/gen-downloads.mjs
 *   node scripts/release/gen-downloads.mjs --no-gitee   # 全部走 GitHub 直链（Gitee 抽风时用）
 *
 * 发版时在「GitHub Release 资产齐全 + Gitee 附件同步完成」之后跑一次并提交 website/downloads.*。
 * GH_TOKEN 取环境变量，缺省读 ~/.devx/github-token。
 */
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..')
const OUT = path.join(ROOT, 'website', 'downloads.json')
const OUT_JS = path.join(ROOT, 'website', 'downloads.js')
const SITE = path.join(ROOT, 'website', 'index.html')
const REPO = 'rick-works/devx'
const USE_GITEE = !process.argv.includes('--no-gitee')

const token = (() => {
  if (process.env.GH_TOKEN) return process.env.GH_TOKEN.trim()
  try {
    return fs.readFileSync(path.join(os.homedir(), '.devx', 'github-token'), 'utf8').trim()
  } catch {
    return ''
  }
})()

const gh = async (url) => {
  const res = await fetch(url, {
    headers: {
      Accept: 'application/vnd.github+json',
      'User-Agent': 'devx-site-downloads',
      ...(token ? { Authorization: `Bearer ${token}` } : {})
    }
  })
  if (!res.ok) throw new Error(`GitHub ${res.status} ${url}`)
  return res.json()
}

const ASSET_KINDS = [
  [/setup\.exe$/i, 'windows', 'setup'],
  [/\.msi$/i, 'windows', 'msi'],
  [/portable\.zip$/i, 'windows', 'portable'],
  [/aarch64\.dmg$/i, 'macos', 'dmg-arm64'],
  [/_x64\.dmg$/i, 'macos', 'dmg-x64'],
  [/\.deb$/i, 'linux', 'deb'],
  [/\.AppImage$/i, 'linux', 'appimage']
]
const KIND_ORDER = ASSET_KINDS.map(([, , kind]) => kind)
const classify = (name) => {
  for (const [re, platform, kind] of ASSET_KINDS) if (re.test(name)) return { platform, kind }
  return null
}
const semver = (tag) =>
  String(tag)
    .replace(/^v/i, '')
    .split('.')
    .map((n) => parseInt(n, 10) || 0)

async function fetchGithubReleases() {
  const all = []
  for (let page = 1; page <= 10; page++) {
    const batch = await gh(`https://api.github.com/repos/${REPO}/releases?per_page=100&page=${page}`)
    if (!Array.isArray(batch) || !batch.length) break
    all.push(...batch)
    if (batch.length < 100) break
  }
  return all.filter((r) => r && !r.draft && !r.prerelease && r.tag_name)
}

/** Gitee 每个版本的附件名 → 直链。Gitee API 不列附件，只能读 Release 页里内嵌的 JSON。 */
async function fetchGiteeAttachments(tags) {
  const map = new Map()
  if (!USE_GITEE || !tags.length) return map
  let idx = 0
  const workers = Array.from({ length: 5 }, async () => {
    while (idx < tags.length) {
      const tag = tags[idx++]
      try {
        const res = await fetch(`https://gitee.com/${REPO}/releases/tag/${encodeURIComponent(tag)}`, {
          headers: { 'User-Agent': 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/120 Safari/537.36' }
        })
        if (!res.ok) continue
        const html = await res.text()
        const m = html.match(/"attach_files":\s*(\[[^\]]*\])/)
        if (!m) continue
        const list = JSON.parse(m[1])
        const files = new Map()
        for (const f of list) {
          if (!f || !f.name) continue
          const url = f.cli_download_url || `https://gitee.com/${REPO}/releases/download/${tag}/${encodeURIComponent(f.name)}`
          files.set(f.name, url)
        }
        if (files.size) map.set(tag, files)
      } catch (e) {
        console.warn(`  ! Gitee ${tag} 读取失败：${e.message}`)
      }
    }
  })
  await Promise.all(workers)
  return map
}

async function main() {
  console.log('读取 GitHub Releases…')
  const releases = await fetchGithubReleases()
  console.log(`  GitHub 共 ${releases.length} 个正式版本`)
  const tags = releases.map((r) => r.tag_name)
  console.log(USE_GITEE ? '读取 Gitee Release 附件列表…' : '跳过 Gitee（--no-gitee）')
  const gitee = await fetchGiteeAttachments(tags)
  console.log(`  Gitee 有附件的版本 ${gitee.size} 个`)

  const versions = []
  for (const rel of releases) {
    const tag = rel.tag_name
    const gFiles = gitee.get(tag)
    const assets = []
    for (const a of rel.assets || []) {
      const kind = classify(a.name || '')
      if (!kind) continue
      const giteeUrl = gFiles && gFiles.get(a.name)
      assets.push({
        name: a.name,
        size: a.size || 0,
        platform: kind.platform,
        kind: kind.kind,
        url: giteeUrl || a.browser_download_url,
        ...(giteeUrl ? { mirror: a.browser_download_url } : {})
      })
    }
    if (!assets.length) continue
    assets.sort((x, y) => KIND_ORDER.indexOf(x.kind) - KIND_ORDER.indexOf(y.kind))
    versions.push({
      tag,
      version: tag.replace(/^v/i, ''),
      date: String(rel.published_at || rel.created_at || '').slice(0, 10),
      assets
    })
  }
  versions.sort((a, b) => {
    const x = semver(a.tag)
    const y = semver(b.tag)
    for (let i = 0; i < Math.max(x.length, y.length); i++) {
      const d = (y[i] || 0) - (x[i] || 0)
      if (d) return d
    }
    return 0
  })

  const manifest = {
    updated: new Date().toISOString(),
    repo: REPO,
    versions
  }
  fs.writeFileSync(OUT, JSON.stringify(manifest) + '\n', 'utf8')
  fs.writeFileSync(OUT_JS, `window.DEVX_DOWNLOADS = ${JSON.stringify(manifest)};\n`, 'utf8')
  const patched = writeInlineFallback(versions[0])
  const giteeCount = versions.reduce((n, v) => n + v.assets.filter((a) => !a.mirror).length, 0)
  const total = versions.reduce((n, v) => n + v.assets.length, 0)
  console.log(`已写入 website/downloads.json、website/downloads.js：${versions.length} 个版本，${total} 个文件（Gitee 直链 ${giteeCount}，GitHub 直链 ${total - giteeCount}）`)
  console.log(`内联最新版兜底（index.html dlFallback / 首屏版本徽标）：${patched ? '已更新' : '未找到标记，跳过'}`)
  console.log(`最新：${versions[0]?.tag || '—'}`)
}

/** 把最新版数据写进 index.html 的 dlFallback 块（offline 兜底：脚本/接口都取不到时仍能下载最新版）。 */
function writeInlineFallback(latest) {
  if (!latest || !fs.existsSync(SITE)) return false
  const MARK_A = '<!-- dl-fallback:start -->'
  const MARK_B = '<!-- dl-fallback:end -->'
  const html = fs.readFileSync(SITE, 'utf8')
  const a = html.indexOf(MARK_A)
  const b = html.indexOf(MARK_B)
  if (a < 0 || b < 0 || b < a) return false
  const payload = JSON.stringify({ tag: latest.tag, version: latest.version, date: latest.date, assets: latest.assets })
    .replace(/</g, '\\u003c')
  const block = `${MARK_A}\n        <script id="dlFallback" type="application/json">${payload}</script>\n        ${MARK_B}`
  const next0 = html.slice(0, a) + block + html.slice(b + MARK_B.length)
  // 首屏截图右上角的版本徽标文本也跟随最新版（不用 JS 也能看到正确版本号）
  const next = next0.replace(/(<span id="stageVer">)[^<]*(<\/span>)/, `$1${latest.tag}$2`)
  if (next !== html) fs.writeFileSync(SITE, next, 'utf8')
  return true
}

main().catch((e) => {
  console.error(e)
  process.exit(1)
})
