//! Windows RDP 主机的远程文件管理（经 WinRM 执行 PowerShell，替代 SFTP）。
//!
//! 路径约定与 SSH/SFTP 一致：对外使用规范化远程路径（`/C:/Users/...`，分隔符 `/`），
//! 内部转成 Windows 原生路径（`C:\Users\...`）交给 PowerShell；脚本参数一律用 Base64
//! 传递（防注入、支持中文/空格/引号）。小目录/元数据类操作复用 `exec_on_host`，文件内容
//! 读写走 `ops_winrm` 的原始脚本 / stdin 流式通道（二进制安全、不受命令行 8KB 长度限制）。

use base64::Engine as _;

use crate::ops::{
    join_remote_path, normalize_remote_path, parent_remote_path, OpsCompletion, OpsCompletionItem,
    OpsFileEntry, OpsFileList, OpsHostSecret, OPS_FILE_TRANSFER_LIMIT,
};
use crate::{DevXError, ErrorCode, Result};

const ERR_MARK: &str = "@@DEVX_ERR@@";
const OK_MARK: &str = "@@DEVX_OK@@";
const PATH_MARK: &str = "@@DEVX_P@@";
const ENTRY_MARK: &str = "@@DEVX_E@@";
/// 根目录盘符条目：`@@DEVX_D@@<driveType>|<size>|<free>|<b64 盘符名>|<b64 卷标>`
const DRIVE_MARK: &str = "@@DEVX_D@@";
/// 当前目录所在磁盘是否只读：`@@DEVX_RO@@0|1`（光驱/光盘等只读介质为 1）
const READONLY_MARK: &str = "@@DEVX_RO@@";
/// 上传时的 stdin 数据分块（原始字节）：Base64 后约 64KB 一行，与 WinRM Send 分块对齐
const WRITE_CHUNK_BYTES: usize = 48 * 1024;

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn unb64(text: &str) -> Option<String> {
    let raw = base64::engine::general_purpose::STANDARD.decode(text.trim()).ok()?;
    Some(String::from_utf8_lossy(&raw).to_string())
}

fn path_b64(path: &str) -> String {
    b64(path.as_bytes())
}

/// 规范化远程路径 → 交给 PowerShell 的路径字符串。
/// `/C:/Users/x` → `C:\Users\x`；空路径/`.` → `""`（脚本内回落用户主目录）；相对路径保留。
fn script_path(remote: &str) -> String {
    let t = remote.trim();
    if t.is_empty() || t == "." || t == "/" {
        return String::new();
    }
    let s = t.trim_start_matches('/');
    let bytes = s.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive = bytes[0] as char;
        if bytes.len() == 2 {
            return format!("{drive}:\\");
        }
        let rest = s[2..].replace('/', "\\");
        if rest.is_empty() {
            return format!("{drive}:\\");
        }
        return format!("{drive}:{rest}");
    }
    s.replace('/', "\\")
}

fn is_valid_write_target(target: &str) -> bool {
    !target.is_empty() && target != "." && target != "/" && !crate::ops::is_windows_drive_root(target)
}

fn marker_payload(stdout: &str, marker: &str) -> Option<String> {
    let pos = stdout.find(marker)?;
    let rest = &stdout[pos + marker.len()..];
    Some(rest.lines().next().unwrap_or("").trim().to_string())
}

fn check_marker_error(stdout: &str) -> Result<()> {
    if let Some(raw) = marker_payload(stdout, ERR_MARK) {
        let msg = unb64(&raw).filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "远程文件操作失败".into());
        return Err(DevXError::new(ErrorCode::ConnConnectFailed, friendly_fs_error(&msg)));
    }
    Ok(())
}

/// PowerShell 的原始异常文案对用户不够直观：把常见的权限/路径错误润色成中文说明。
fn friendly_fs_error(msg: &str) -> String {
    let lower = msg.to_ascii_lowercase();
    if lower.contains("access to the path") && lower.contains("denied") {
        return "拒绝访问：目标可能为只读介质（如光盘）或没有写入权限".into();
    }
    if lower.contains("could not find a part of the path") {
        return "路径不存在（上级目录缺失或路径无效）".into();
    }
    if lower.contains("the directory is not empty") {
        return "目录不为空".into();
    }
    msg.to_string()
}

fn remote_err(message: impl Into<String>, detail: &str) -> DevXError {
    let err = DevXError::new(ErrorCode::ConnConnectFailed, message.into());
    if detail.trim().is_empty() {
        err
    } else {
        let clipped: String = detail.chars().take(400).collect();
        err.with_detail(clipped)
    }
}

/// 执行一段 PowerShell 文件操作脚本（含 `$ErrorActionPreference='Stop'` / try-catch 标记）。
fn run_fs_script(host: &OpsHostSecret, script: &str, timeout_ms: u64) -> Result<String> {
    let out = crate::ops::exec_on_host(host, script, Some(timeout_ms))?;
    check_marker_error(&out.stdout)?;
    if out.exit_code != 0 {
        let detail = if !out.stdout.trim().is_empty() {
            out.stdout.trim().to_string()
        } else {
            out.stderr.trim().to_string()
        };
        return Err(remote_err(format!("远程文件操作失败（退出码 {}）", out.exit_code), &detail));
    }
    Ok(out.stdout)
}

fn mtime_expr(var: &str) -> String {
    format!(
        "[int64](((${var}.LastWriteTimeUtc) - [datetime]::new(1970,1,1,0,0,0,[DateTimeKind]::Utc)).TotalSeconds)"
    )
}

/// 按规范化远程路径生成 OpsFileEntry（名称取最后一段）。
fn entry_for(path: &str, is_dir: bool, size: u64, modified: u64) -> OpsFileEntry {
    let name = path
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or(path)
        .to_string();
    OpsFileEntry {
        name,
        path: path.to_string(),
        is_dir,
        size,
        modified,
        ..Default::default()
    }
}

fn parse_entry_line(line: &str, entry_path: &str, default_is_dir: bool) -> Option<OpsFileEntry> {
    let rest = line.strip_prefix(ENTRY_MARK)?;
    let mut parts = rest.splitn(4, '|');
    let is_dir = default_is_dir || parts.next()? == "1";
    let size = parts.next()?.trim().parse::<u64>().unwrap_or(0);
    let modified = parts.next()?.trim().parse::<u64>().unwrap_or(0);
    let name = parts.next().and_then(unb64);
    let mut entry = entry_for(entry_path, is_dir, size, modified);
    if let Some(name) = name.filter(|s| !s.is_empty()) {
        entry.name = name;
    }
    Some(entry)
}

// ------------------------------------------------------------------ 目录浏览

const LIST_SCRIPT_HEAD: &str = r#"
$ErrorActionPreference='Stop'
function __e($m){ Write-Output ('@@DEVX_ERR@@'+[Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($m))); exit 2 }
try {
  $p=[Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('__PATH_B64__'))
  if(-not $p){ $p=$env:USERPROFILE }
  if($p -eq '~'){ $p=$env:USERPROFILE }
  if($p -match '^[A-Za-z]:$'){ $p=$p+'\' }
  if($p -notmatch '^[A-Za-z]:\\' -and -not $p.StartsWith('\\')){ $p=Join-Path $env:USERPROFILE $p }
  $p=[IO.Path]::GetFullPath($p)
  if(-not (Test-Path -LiteralPath $p -PathType Container)){ __e ('无法打开远程目录：'+$p) }
  $rp=(Resolve-Path -LiteralPath $p).ProviderPath
  $rem=$rp -replace '\\','/'
  if($rem -match '^[A-Za-z]:'){ $rem='/'+$rem }
  Write-Output ('@@DEVX_P@@'+[Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($rem)))
  $ro=0
  try {
    $rt=[IO.Path]::GetPathRoot($rp)
    if($rt -match '^[A-Za-z]:\\$'){
      $di=New-Object System.IO.DriveInfo($rt)
      if($di.IsReady -and [int]$di.DriveType -eq 5){ $ro=1 }
    }
  } catch {}
  Write-Output ('@@DEVX_RO@@'+$ro)
  Get-ChildItem -LiteralPath $rp -Force -ErrorAction Stop | ForEach-Object {
    $n=[Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($_.Name))
    $d= if($_.PSIsContainer){1}else{0}
    $s= if($_.PSIsContainer){0}else{$_.Length}
    $m=0
    try { $m=__MTIME__ } catch { $m=0 }
    Write-Output ("@@DEVX_E@@$d|$s|$m|$n")
  }
} catch { __e $_.Exception.Message }
"#;

const DRIVES_SCRIPT: &str = r#"
$ErrorActionPreference='Stop'
function __e($m){ Write-Output ('@@DEVX_ERR@@'+[Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($m))); exit 2 }
try {
  Write-Output ('@@DEVX_P@@'+[Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes('/')))
  $disks=$null
  try { $disks=@(Get-CimInstance -ClassName Win32_LogicalDisk -ErrorAction Stop) } catch { $disks=$null }
  if($null -eq $disks -or $disks.Count -eq 0){
    $disks=@(Get-PSDrive -PSProvider FileSystem -ErrorAction Stop | Where-Object { $_.Root } | ForEach-Object {
      $dn=[string]$_.Name
      if($dn -match '^[A-Za-z]$'){ $dn=$dn+':' }
      $sz=0; $fr=0
      try { if($_.Used -ne $null){ $sz=[int64]$_.Used } } catch {}
      try { if($_.Free -ne $null){ $fr=[int64]$_.Free; $sz=$sz+$fr } } catch {}
      [pscustomobject]@{ DeviceID=$dn; DriveType=3; Size=$sz; FreeSpace=$fr; VolumeName='' }
    })
  }
  foreach($d in $disks){
    $name=[string]$d.DeviceID
    if($name -notmatch '^[A-Za-z]:$'){ continue }
    $dt=3
    try { if($d.DriveType -ne $null){ $dt=[int]$d.DriveType } } catch {}
    $sz=0
    try { if($d.Size -ne $null){ $sz=[int64]$d.Size } } catch {}
    $fr=0
    try { if($d.FreeSpace -ne $null){ $fr=[int64]$d.FreeSpace } } catch {}
    $vl=''
    try { if($d.VolumeName){ $vl=[string]$d.VolumeName } } catch {}
    $n=[Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($name))
    $v=[Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($vl))
    Write-Output ("@@DEVX_D@@$dt|$sz|$fr|$n|$v")
  }
} catch { __e $_.Exception.Message }
"#;

/// 列出远程目录（目录在前，其余按名称不区分大小写排序，与 SFTP 路径输出一致）。
pub fn list_files(host: &OpsHostSecret, path: &str) -> Result<OpsFileList> {
    let raw = path.trim();
    let raw_remote = if raw.is_empty() { ".".to_string() } else { raw.replace('\\', "/") };
    let normalized = normalize_remote_path(&raw_remote);
    let script = if normalized == "/" {
        DRIVES_SCRIPT.to_string()
    } else {
        LIST_SCRIPT_HEAD
            .replace("__PATH_B64__", &path_b64(&script_path(&normalized)))
            .replace("__MTIME__", &mtime_expr("_"))
    };
    let stdout = run_fs_script(host, &script, 20_000)?;
    let mut base = String::new();
    let mut entries: Vec<OpsFileEntry> = Vec::new();
    let mut read_only: Option<bool> = None;
    for line in stdout.lines() {
        let line = line.trim_end_matches('\r').trim();
        if let Some(raw) = line.strip_prefix(PATH_MARK) {
            let decoded = unb64(raw).unwrap_or_default();
            let rem = normalize_remote_path(&decoded);
            base = if rem.is_empty() || rem == "." { "/".to_string() } else { rem };
            continue;
        }
        if let Some(raw) = line.strip_prefix(READONLY_MARK) {
            read_only = Some(raw.trim() == "1");
            continue;
        }
        if line.starts_with(ENTRY_MARK) {
            let Some(mut entry) = parse_entry_line(line, "", false) else { continue };
            if entry.name.is_empty() || entry.name == "." || entry.name == ".." {
                continue;
            }
            entry.path = join_remote_path(&base, &entry.name);
            entries.push(entry);
            continue;
        }
        if let Some(raw) = line.strip_prefix(DRIVE_MARK) {
            let parts: Vec<&str> = raw.splitn(5, '|').collect();
            if parts.len() < 5 {
                continue;
            }
            let name = unb64(parts[3]).unwrap_or_default().trim().to_string();
            if name.is_empty() {
                continue;
            }
            let label = unb64(parts[4]).unwrap_or_default().trim().to_string();
            let mut entry = entry_for(&join_remote_path(&base, &name), true, parts[1].trim().parse().unwrap_or(0), 0);
            entry.name = name;
            entry.drive_type = Some(parts[0].trim().parse().unwrap_or(3));
            entry.free_space = Some(parts[2].trim().parse().unwrap_or(0));
            entry.volume_label = if label.is_empty() { None } else { Some(label) };
            entries.push(entry);
        }
    }
    if base.is_empty() {
        base = if normalized == "/" { "/".to_string() } else { normalized };
    }
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(OpsFileList {
        parent: parent_remote_path(&base),
        path: base,
        entries,
        read_only,
    })
}

// ------------------------------------------------------------------ 读取 / 写入

const READ_SCRIPT: &str = r#"
$ErrorActionPreference='Stop'
function __e($m){ Write-Output ('@@DEVX_ERR@@'+[Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($m))); exit 2 }
try {
  $p=[Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('__PATH_B64__'))
  if($p -match '^[A-Za-z]:$'){ $p=$p+'\' }
  if($p -notmatch '^[A-Za-z]:\\' -and -not $p.StartsWith('\\')){ $p=Join-Path $env:USERPROFILE $p }
  $p=[IO.Path]::GetFullPath($p)
  if(-not (Test-Path -LiteralPath $p)){ __e ('文件不存在：'+$p) }
  $fi=Get-Item -LiteralPath $p -Force
  if($fi.PSIsContainer){ __e '目标路径是目录，不能按文件读取' }
  if($fi.Length -gt __LIMIT__){ __e '文件超过 __LIMIT_MB__ MB 上限，暂不支持在线传输' }
  $fs=[IO.File]::OpenRead($p)
  $buf=New-Object byte[] 393216
  $o=[Console]::OpenStandardOutput()
  try {
    while(($n=$fs.Read($buf,0,$buf.Length)) -gt 0){
      $b=[Convert]::ToBase64String($buf,0,$n)
      $by=[Text.Encoding]::ASCII.GetBytes($b)
      $o.Write($by,0,$by.Length)
      $o.Flush()
    }
  } finally { $fs.Close() }
} catch { __e $_.Exception.Message }
"#;

/// 读取远程文件（Base64 经 WinRM stdout 传回，最高支持 [`OPS_FILE_TRANSFER_LIMIT`]）。
pub fn read_file(host: &OpsHostSecret, path: &str) -> Result<Vec<u8>> {
    let target = normalize_remote_path(path);
    if target.is_empty() || target == "." {
        return Err(DevXError::new(ErrorCode::ConnInvalid, "文件路径不能为空"));
    }
    if target == "/" || crate::ops::is_windows_drive_root(&target) {
        return Err(DevXError::new(ErrorCode::ConnInvalid, "目标路径是目录，不能按文件读取"));
    }
    let script = READ_SCRIPT
        .replace("__PATH_B64__", &path_b64(&script_path(&target)))
        .replace("__LIMIT__", &OPS_FILE_TRANSFER_LIMIT.to_string())
        .replace("__LIMIT_MB__", &(OPS_FILE_TRANSFER_LIMIT / 1024 / 1024).to_string());
    // 文件读取的传输超时放宽到 5 分钟；大文件本地网络也能完成
    let out = crate::ops_winrm::exec_script(host, &script, 300_000, crate::ops_winrm::MAX_FILE_OUTPUT_BYTES)?;
    check_marker_error(&out.stdout)?;
    if out.exit_code != 0 {
        return Err(remote_err(
            format!("读取远程文件失败（退出码 {}）", out.exit_code),
            out.stdout.trim(),
        ));
    }
    if out.truncated {
        return Err(DevXError::new(ErrorCode::ConnConnectFailed, "远程文件内容超过 WinRM 回传上限"));
    }
    let cleaned: String = out.stdout.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(cleaned.as_bytes())
        .map_err(|e| {
            DevXError::new(ErrorCode::ConnConnectFailed, format!("解析远程文件内容失败：{e}"))
                .with_detail(path)
        })?;
    if bytes.len() as u64 > OPS_FILE_TRANSFER_LIMIT {
        return Err(DevXError::new(
            ErrorCode::ConnInvalid,
            format!(
                "文件超过 {} MB 上限，暂不支持在线传输",
                OPS_FILE_TRANSFER_LIMIT / 1024 / 1024
            ),
        ));
    }
    Ok(bytes)
}

/// 上传前预检：目录存在、目标不是目录、有写入权限（只读光驱 / 只读文件 / 无权限在这里
/// 就明确报错，而不是等后面的数据流写到一半被远程脚本提前退出）。
const WRITE_PREFLIGHT_SCRIPT: &str = r#"
$ErrorActionPreference='Stop'
function __e($m){ Write-Output ('@@DEVX_ERR@@'+[Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($m))); exit 2 }
try {
  $p=[Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('__PATH_B64__'))
  if($p -match '^[A-Za-z]:$'){ $p=$p+'\' }
  if($p -notmatch '^[A-Za-z]:\\' -and -not $p.StartsWith('\\')){ $p=Join-Path $env:USERPROFILE $p }
  $p=[IO.Path]::GetFullPath($p)
  if(Test-Path -LiteralPath $p){
    $fi=Get-Item -LiteralPath $p -Force
    if($fi.PSIsContainer){ __e '目标路径是目录，不能写入文件' }
    try {
      $fs=[IO.File]::Open($p,[IO.FileMode]::Open,[IO.FileAccess]::Write,[IO.FileShare]::ReadWrite)
      $fs.Close()
    } catch { __e ('无法写入目标文件（目标为只读或没有写入权限）：'+$p) }
  } else {
    $dir=[IO.Path]::GetDirectoryName($p)
    if($dir -and -not (Test-Path -LiteralPath $dir -PathType Container)){ __e ('目标目录不存在：'+$dir) }
    $probe=Join-Path $dir ('.devx_write_probe_'+[guid]::NewGuid().ToString('N'))
    try {
      $fs=[IO.File]::Open($probe,[IO.FileMode]::CreateNew,[IO.FileAccess]::Write,[IO.FileShare]::None)
      $fs.Close()
      Remove-Item -LiteralPath $probe -Force -ErrorAction Stop
    } catch {
      try { if(Test-Path -LiteralPath $probe){ Remove-Item -LiteralPath $probe -Force -ErrorAction SilentlyContinue } } catch {}
      __e ('无法在目标目录写入文件（目标为只读介质或没有写入权限）：'+$dir)
    }
  }
  Write-Output '@@DEVX_OK@@'
} catch { __e $_.Exception.Message }
"#;

const WRITE_SCRIPT: &str = r#"
$ErrorActionPreference='Stop'
function __e($m){ Write-Output ('@@DEVX_ERR@@'+[Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($m))); exit 2 }
try {
  $rd=New-Object System.IO.StreamReader([Console]::OpenStandardInput(),[Text.Encoding]::ASCII,$false)
  $p=[Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($rd.ReadLine()))
  if($p -match '^[A-Za-z]:$'){ $p=$p+'\' }
  if($p -notmatch '^[A-Za-z]:\\' -and -not $p.StartsWith('\\')){ $p=Join-Path $env:USERPROFILE $p }
  $p=[IO.Path]::GetFullPath($p)
  if(Test-Path -LiteralPath $p){
    if((Get-Item -LiteralPath $p -Force).PSIsContainer){ __e '目标路径是目录，不能写入文件' }
  }
  $dir=[IO.Path]::GetDirectoryName($p)
  if($dir -and -not (Test-Path -LiteralPath $dir -PathType Container)){ __e ('目标目录不存在：'+$dir) }
  $fs=[IO.File]::Open($p,[IO.FileMode]::Create,[IO.FileAccess]::Write,[IO.FileShare]::Read)
  try {
    while($true){
      $l=$rd.ReadLine()
      if($null -eq $l){ break }
      if($l.Length -eq 0){ continue }
      $b=[Convert]::FromBase64String($l)
      $fs.Write($b,0,$b.Length)
    }
  } finally { $fs.Close() }
  $fi=Get-Item -LiteralPath $p -Force
  $m=[int64](($fi.LastWriteTimeUtc - [datetime]::new(1970,1,1,0,0,0,[DateTimeKind]::Utc)).TotalSeconds)
  Write-Output ("@@DEVX_OK@@$($fi.Length)|$m")
} catch { __e $_.Exception.Message }
"#;

fn encode_ps_command(script: &str) -> String {
    // 命令头长度固定，脚本本身只有几百字符（UTF-16LE 后 Base64 远小于 WinRS 8KB 上限）
    let mut bytes = Vec::with_capacity(script.len() * 2);
    for unit in script.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    format!(
        "powershell -NoProfile -NonInteractive -ExecutionPolicy Bypass -EncodedCommand {}",
        b64(&bytes)
    )
}

/// 上传 / 覆盖远程文件（内容经 stdin 以 Base64 行分块送入，二进制安全）。
pub fn write_file(host: &OpsHostSecret, path: &str, data: &[u8]) -> Result<OpsFileEntry> {
    let target = normalize_remote_path(path);
    if target.is_empty() || target == "." {
        return Err(DevXError::new(ErrorCode::ConnInvalid, "文件路径不能为空"));
    }
    if !is_valid_write_target(&target) {
        return Err(DevXError::new(ErrorCode::ConnInvalid, "目标路径不合法"));
    }
    if data.len() as u64 > OPS_FILE_TRANSFER_LIMIT {
        return Err(DevXError::new(
            ErrorCode::ConnInvalid,
            format!(
                "文件超过 {} MB 上限，暂不支持在线传输",
                OPS_FILE_TRANSFER_LIMIT / 1024 / 1024
            ),
        ));
    }
    // 先预检目标（目录存在、不是目录、可写），避免只读介质 / 无权限时先传完数据再报一句
    // 被 WinRM 协议错误盖住的失败
    let preflight = WRITE_PREFLIGHT_SCRIPT.replace("__PATH_B64__", &path_b64(&script_path(&target)));
    run_fs_script(host, &preflight, 20_000)?;

    let mut payload = String::with_capacity(data.len() / 3 * 4 + 256);
    payload.push_str(&path_b64(&script_path(&target)));
    payload.push('\n');
    for chunk in data.chunks(WRITE_CHUNK_BYTES) {
        payload.push_str(&b64(chunk));
        payload.push('\n');
    }
    let cmd = encode_ps_command(WRITE_SCRIPT);
    let out = crate::ops_winrm::exec_command_with_stdin(host, &cmd, &payload, 300_000, 64 * 1024)?;
    check_marker_error(&out.stdout)?;
    if out.exit_code != 0 {
        let detail = if !out.stdout.trim().is_empty() {
            out.stdout.trim()
        } else {
            out.stderr.trim()
        };
        return Err(remote_err(
            format!("写入远程文件失败（退出码 {}）", out.exit_code),
            detail,
        ));
    }
    let Some(raw) = marker_payload(&out.stdout, OK_MARK) else {
        return Err(remote_err("写入远程文件失败", out.stdout.trim()));
    };
    let mut parts = raw.split('|');
    let size = parts.next().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(data.len() as u64);
    let modified = parts.next().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0);
    Ok(entry_for(&target, false, size, modified))
}

// ------------------------------------------------------------------ 新建 / 重命名 / 删除

fn metadata_tail() -> String {
    format!(
        r#"
  $fi=Get-Item -LiteralPath $p -Force
  $d= if($fi.PSIsContainer){{1}}else{{0}}
  $s= if($fi.PSIsContainer){{0}}else{{$fi.Length}}
  $m=0
  try {{ $m=[int64](($fi.LastWriteTimeUtc - [datetime]::new(1970,1,1,0,0,0,[DateTimeKind]::Utc)).TotalSeconds) }} catch {{ $m=0 }}
  Write-Output ("@@DEVX_OK@@$d|$s|$m")
"#
    )
}

fn parse_ok_entry(stdout: &str, entry_path: &str, default_is_dir: bool) -> Result<OpsFileEntry> {
    let Some(raw) = marker_payload(stdout, OK_MARK) else {
        return Err(remote_err("远程文件操作未返回结果", stdout.trim()));
    };
    let mut parts = raw.split('|');
    let is_dir = default_is_dir || parts.next().unwrap_or("0") == "1";
    let size = parts.next().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0);
    let modified = parts.next().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0);
    Ok(entry_for(entry_path, is_dir, size, modified))
}

/// 新建远程目录（单级；父目录需已存在）。
pub fn make_dir(host: &OpsHostSecret, path: &str) -> Result<OpsFileEntry> {
    let target = normalize_remote_path(path);
    if !is_valid_write_target(&target) {
        return Err(DevXError::new(ErrorCode::ConnInvalid, "目录路径不合法"));
    }
    let path_lit = path_b64(&script_path(&target));
    let script = format!(
        r#"
$ErrorActionPreference='Stop'
function __e($m){{ Write-Output ('@@DEVX_ERR@@'+[Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($m))); exit 2 }}
try {{
  $p=[Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{path_lit}'))
  if($p -match '^[A-Za-z]:$'){{ $p=$p+'\' }}
  if($p -notmatch '^[A-Za-z]:\\' -and -not $p.StartsWith('\\')){{ $p=Join-Path $env:USERPROFILE $p }}
  $p=[IO.Path]::GetFullPath($p)
  New-Item -ItemType Directory -Path $p -ErrorAction Stop | Out-Null
{tail}
}} catch {{ __e $_.Exception.Message }}
"#,
        tail = metadata_tail()
    );
    let stdout = run_fs_script(host, &script, 20_000)?;
    parse_ok_entry(&stdout, &target, true)
}

/// 重命名/移动远程文件或目录（目标已存在时覆盖文件）。
pub fn rename_path(host: &OpsHostSecret, from: &str, to: &str) -> Result<OpsFileEntry> {
    let src = normalize_remote_path(from);
    let dst = normalize_remote_path(to);
    if !is_valid_write_target(&src) {
        return Err(DevXError::new(ErrorCode::ConnInvalid, "源路径不合法"));
    }
    if !is_valid_write_target(&dst) {
        return Err(DevXError::new(ErrorCode::ConnInvalid, "目标路径不合法"));
    }
    let src_lit = path_b64(&script_path(&src));
    let dst_lit = path_b64(&script_path(&dst));
    let script = format!(
        r#"
$ErrorActionPreference='Stop'
function __e($m){{ Write-Output ('@@DEVX_ERR@@'+[Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($m))); exit 2 }}
try {{
  $s=[Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{src_lit}'))
  $d=[Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{dst_lit}'))
  if($s -match '^[A-Za-z]:$'){{ $s=$s+'\' }}
  if($d -match '^[A-Za-z]:$'){{ $d=$d+'\' }}
  if($s -notmatch '^[A-Za-z]:\\' -and -not $s.StartsWith('\\')){{ $s=Join-Path $env:USERPROFILE $s }}
  if($d -notmatch '^[A-Za-z]:\\' -and -not $d.StartsWith('\\')){{ $d=Join-Path $env:USERPROFILE $d }}
  $s=[IO.Path]::GetFullPath($s)
  $d=[IO.Path]::GetFullPath($d)
  if(-not (Test-Path -LiteralPath $s)){{ __e ('源路径不存在：'+$s) }}
  if($s -ne $d){{ Move-Item -LiteralPath $s -Destination $d -Force -ErrorAction Stop }}
  $p=$d
{tail}
}} catch {{ __e $_.Exception.Message }}
"#,
        tail = metadata_tail()
    );
    let stdout = run_fs_script(host, &script, 20_000)?;
    parse_ok_entry(&stdout, &dst, false)
}

/// 删除远程文件或空目录。
pub fn delete_path(host: &OpsHostSecret, path: &str) -> Result<bool> {
    let target = normalize_remote_path(path);
    if !is_valid_write_target(&target) {
        return Err(DevXError::new(ErrorCode::ConnInvalid, "不能删除该路径"));
    }
    let path_lit = path_b64(&script_path(&target));
    let script = format!(
        r#"
$ErrorActionPreference='Stop'
function __e($m){{ Write-Output ('@@DEVX_ERR@@'+[Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($m))); exit 2 }}
try {{
  $p=[Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{path_lit}'))
  if($p -match '^[A-Za-z]:$'){{ $p=$p+'\' }}
  if($p -notmatch '^[A-Za-z]:\\' -and -not $p.StartsWith('\\')){{ $p=Join-Path $env:USERPROFILE $p }}
  $p=[IO.Path]::GetFullPath($p)
  if(-not (Test-Path -LiteralPath $p)){{ __e ('要删除的路径不存在：'+$p) }}
  $fi=Get-Item -LiteralPath $p -Force
  if($fi.PSIsContainer){{
    if(@(Get-ChildItem -LiteralPath $p -Force -ErrorAction Stop).Count -gt 0){{ __e '删除远程目录失败（目录需为空）' }}
    Remove-Item -LiteralPath $p -Force -ErrorAction Stop
  }} else {{
    Remove-Item -LiteralPath $p -Force -ErrorAction Stop
  }}
  Write-Output ('@@DEVX_OK@@1')
}} catch {{ __e $_.Exception.Message }}
"#
    );
    let stdout = run_fs_script(host, &script, 20_000)?;
    if marker_payload(&stdout, OK_MARK).is_none() {
        return Err(remote_err("删除远程路径失败", stdout.trim()));
    }
    Ok(true)
}

// ------------------------------------------------------------------ 终端补全

/// Windows 终端的命令名补全：常用 PowerShell cmdlet / 原生命令的静态清单（不额外建连）。
pub fn complete_command(token: &str) -> OpsCompletion {
    const NAMES: &[&str] = &[
        "cd", "cls", "copy", "del", "dir", "echo", "exit", "findstr", "get-childitem",
        "get-command", "get-content", "get-date", "get-help", "get-item", "get-process",
        "get-service", "get-volume", "get-location", "hostname", "ipconfig", "ls", "mkdir",
        "move-item", "netstat", "ping", "powershell", "pwd", "remove-item", "rename-item",
        "set-location", "sl", "start-process", "start-service", "stop-process", "stop-service",
        "tasklist", "test-connection", "test-netconnection", "test-path", "type", "whoami",
    ];
    let needle = token.to_ascii_lowercase();
    let mut names: Vec<String> = NAMES
        .iter()
        .filter(|n| n.to_ascii_lowercase().starts_with(&needle))
        .map(|n| n.to_string())
        .collect();
    names.sort_by(|a, b| a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase()));
    names.truncate(200);
    OpsCompletion {
        candidates: names
            .into_iter()
            .map(|value| OpsCompletionItem { value, is_dir: false })
            .collect(),
    }
}

fn terminal_cwd_path(raw: &str, cwd: Option<&str>, home: Option<&str>) -> String {
    let joined = if let Some(rest) = raw.strip_prefix("~/") {
        let base = home.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(".");
        join_remote_path(&normalize_remote_path(base), rest)
    } else if raw.starts_with('/') || raw.starts_with('\\') || is_drive_prefixed(raw) {
        normalize_remote_path(&raw.replace('\\', "/"))
    } else {
        let base = cwd
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| home.map(str::trim).filter(|s| !s.is_empty()))
            .unwrap_or(".");
        let base_norm = normalize_remote_path(&base.replace('\\', "/"));
        if base_norm.is_empty() || base_norm == "." {
            normalize_remote_path(raw)
        } else {
            join_remote_path(&base_norm, raw)
        }
    };
    normalize_remote_path(&joined.replace('\\', "/"))
}

fn is_drive_prefixed(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

/// Windows 终端的路径名补全（按已输入路径列出目录项并过滤前缀）。
pub fn complete_path(
    host: &OpsHostSecret,
    token: &str,
    cwd: Option<&str>,
    home: Option<&str>,
    dirs_only: bool,
) -> Result<OpsCompletion> {
    if token == "~" {
        return Ok(OpsCompletion {
            candidates: vec![OpsCompletionItem {
                value: "~/".to_string(),
                is_dir: true,
            }],
        });
    }
    let slash = token.rfind(['/', '\\']);
    let (display_dir, raw_base) = match slash {
        Some(idx) => (&token[..=idx], &token[idx + 1..]),
        None => ("", token),
    };
    let base = raw_base.replace('`', "");
    let dir_raw = if display_dir.is_empty() {
        cwd.map(str::to_string).or_else(|| home.map(str::to_string)).unwrap_or_default()
    } else {
        display_dir.to_string()
    };
    let dir_path = terminal_cwd_path(&dir_raw, cwd, home);
    let listing = match list_files(host, &dir_path) {
        Ok(l) => l,
        Err(_) => return Ok(OpsCompletion::default()),
    };
    let sep = if display_dir.is_empty() {
        String::new()
    } else if display_dir.ends_with('/') {
        "/".to_string()
    } else {
        "\\".to_string()
    };
    let needle = base.to_ascii_lowercase();
    let mut candidates: Vec<OpsCompletionItem> = listing
        .entries
        .into_iter()
        .filter(|e| e.is_dir || !dirs_only)
        .filter(|e| {
            if base.is_empty() {
                true
            } else {
                e.name.to_ascii_lowercase().starts_with(&needle)
            }
        })
        .map(|e| {
            let mut value = format!("{display_dir}{}{}", e.name, if e.is_dir { sep.as_str() } else { "" });
            if value.is_empty() {
                value = e.name;
            }
            OpsCompletionItem {
                value,
                is_dir: e.is_dir,
            }
        })
        .collect();
    candidates.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.value.to_ascii_lowercase().cmp(&b.value.to_ascii_lowercase()))
    });
    candidates.truncate(200);
    Ok(OpsCompletion { candidates })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_path_converts_virtual_windows_paths() {
        assert_eq!(script_path("/C:/Users/Administrator"), r"C:\Users\Administrator");
        assert_eq!(script_path("/C:"), r"C:\");
        assert_eq!(script_path("C:\\Temp\\a.txt"), r"C:\Temp\a.txt");
        assert_eq!(script_path(""), "");
        assert_eq!(script_path("."), "");
        assert_eq!(script_path("/"), "");
        assert_eq!(script_path("sub/dir"), r"sub\dir");
    }

    #[test]
    fn target_validation_rejects_roots() {
        assert!(!is_valid_write_target(""));
        assert!(!is_valid_write_target("."));
        assert!(!is_valid_write_target("/"));
        assert!(!is_valid_write_target("/C:"));
        assert!(is_valid_write_target("/C:/Users/a.txt"));
    }

    #[test]
    fn marker_helpers_decode_utf8_base64() {
        let msg = format!("{ERR_MARK}{}", b64("目录不存在".as_bytes()));
        let err = check_marker_error(&msg).unwrap_err();
        assert_eq!(err.message, "目录不存在");
        let ok = format!("{OK_MARK}1|0|1700000000");
        assert_eq!(marker_payload(&ok, OK_MARK).as_deref(), Some("1|0|1700000000"));
    }

    #[test]
    fn entry_line_parses_name_and_meta() {
        let line = format!("{ENTRY_MARK}0|123|1700000000|{}", b64("中文 文件.txt".as_bytes()));
        let e = parse_entry_line(&line, "/C:/Temp/中文 文件.txt", false).unwrap();
        assert_eq!(e.name, "中文 文件.txt");
        assert_eq!(e.size, 123);
        assert_eq!(e.modified, 1700000000);
        assert!(!e.is_dir);
        assert_eq!(e.path, "/C:/Temp/中文 文件.txt");
    }

    #[test]
    fn friendly_fs_error_translates_access_denied() {
        let msg = format!(
            "{ERR_MARK}{}",
            b64(b"Exception calling \"Open\" with \"3\" argument(s): Access to the path 'D:\\x' is denied.")
        );
        let err = check_marker_error(&msg).unwrap_err();
        assert!(err.message.contains("只读介质"), "{}", err.message);
        assert_eq!(friendly_fs_error("The directory is not empty."), "目录不为空");
        assert_eq!(friendly_fs_error("文件不存在"), "文件不存在");
    }

    #[test]
    fn terminal_cwd_resolves_relative_and_home() {
        assert_eq!(
            terminal_cwd_path("Documents", Some("C:\\Users\\Administrator"), None),
            "/C:/Users/Administrator/Documents"
        );
        assert_eq!(
            terminal_cwd_path("~/Temp", Some("C:\\Users\\Administrator"), Some("C:\\Users\\Administrator")),
            "/C:/Users/Administrator/Temp"
        );
    }
}
