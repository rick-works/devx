//! Windows RDP 主机的 WinRM 远程命令执行。
//!
//! RDP 主机（Windows、端口不是 22）没有 SSH，原先所有运维命令 / AI 排查都会被
//! `open_session` 拒绝。这里复用主机上已保存的 Windows 账号密码，直接走 WinRM
//! （HTTP 5985 + NTLMv2 会话加密）在远端执行 PowerShell —— 应用内 Web 桌面、
//! 主机概览、AI 问答/Agent 都能直接读这台机器的真实状态。
//!
//! 只依赖内核已有依赖（MD5 用 `md-5`，随机数用 `ring`，Base64 用 `base64`）：
//! - `NtlmClient`：NTLMv2 握手 + 会话签名/加密（MS-NLMP，NTLMSSP over HTTP Negotiate）；
//! - `WinRmClient`：WS-Management Create/Command/Receive/Signal/Delete 的最小客户端，
//!   请求/响应按 MS-WSMV 的 `multipart/encrypted`（`HTTP-SPNEGO-session-encrypted`）封装；
//! - 目标不支持 WinRM 时给出可操作的提示（在目标上开启 WinRM / 使用可登录的账号）。
//! 注意：WinRM 需要目标机已开启 WinRM 服务（`Enable-PSRemoting -Force`，默认 5985）。

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use md5::{Digest as _, Md5};
use ring::rand::{SecureRandom, SystemRandom};

use crate::ops::{OpsExecResult, OpsHostSecret};
use crate::{DevXError, ErrorCode};

const WINRM_PORT: u16 = 5985;
const MAX_OUTPUT_BYTES: usize = 512 * 1024;
/// 文件读取走原始脚本时允许的输出上限（Base64 后约 4/3 倍原始字节；64MB 上限 → 约 90MB）
pub const MAX_FILE_OUTPUT_BYTES: usize = 100 * 1024 * 1024;
const RECV_OP_TIMEOUT_SECS: u64 = 15;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(6);
/// 单次 WinRM Send 的 stdin 分块长度（字符）；保持在 WSMan 报文上限 153600 字节内
const STDIN_CHUNK_CHARS: usize = 64 * 1024;
/// 交互终端 REPL 的提示符哨兵：`\x1e@@DEVX_PS@@<cwd>\x1f`
const TERM_PROMPT_PREFIX: &[u8] = b"\x1e@@DEVX_PS@@";
const TERM_PROMPT_END: u8 = 0x1f;
const TERM_RECV_OP_SECS: u64 = 2;

// ------------------------------------------------------------------ 错误

enum WinRmError {
    /// 传输层（连接/读写超时）：命令可能仍在远端执行
    Io(String),
    /// 连接阶段失败（目标不可达 / WinRM 未开启）
    Connect(String),
    /// 账号密码被拒绝 / NTLM 握手失败
    Auth(String),
    /// 超时（整体命令超时）
    Timeout,
    /// SOAP 错误或协议异常
    Proto(String),
}

impl WinRmError {
    fn text(&self) -> String {
        match self {
            WinRmError::Io(msg) => format!("WinRM 通信失败：{msg}"),
            WinRmError::Connect(msg) => format!("无法连接 WinRM 服务：{msg}"),
            WinRmError::Auth(msg) => format!("WinRM 认证失败：{msg}"),
            WinRmError::Timeout => "WinRM 操作超时".into(),
            WinRmError::Proto(msg) => format!("WinRM 协议错误：{msg}"),
        }
    }

    fn into_devx(self, host: &OpsHostSecret) -> DevXError {
        let target = format!("{}@{}", host.username, host.host);
        match self {
            WinRmError::Io(msg) => DevXError::new(ErrorCode::ConnConnectFailed, "WinRM 通信失败")
                .with_detail(format!("主机：{target}\n{msg}\n请确认目标开启了 WinRM（端口 {WINRM_PORT}）且网络可达。")),
            WinRmError::Connect(msg) => DevXError::new(ErrorCode::ConnConnectFailed, "无法连接 WinRM 服务")
                .with_detail(format!(
                    "主机：{target}:{WINRM_PORT}\n{msg}\n请在目标 Windows 上执行 `Enable-PSRemoting -Force` 开启 WinRM（HTTP {WINRM_PORT}），并确认防火墙放行。"
                )),
            WinRmError::Auth(msg) => DevXError::new(ErrorCode::ConnConnectFailed, "WinRM 认证失败")
                .with_detail(format!("主机：{target}\n{msg}\n请确认主机保存的 Windows 账号/密码正确且允许远程登录。")),
            WinRmError::Timeout => DevXError::new(
                ErrorCode::ConnConnectFailed,
                "命令执行超时",
            )
            .with_detail(format!("主机：{target}（WinRM）")),
            WinRmError::Proto(msg) => DevXError::new(ErrorCode::ConnConnectFailed, "WinRM 执行失败")
                .with_detail(format!("主机：{target}\n{msg}")),
        }
    }
}

// ------------------------------------------------------------------ 对外入口

/// 通过 WinRM 在 RDP（Windows）主机上执行一条 PowerShell 命令。
/// `command` 是用户原始命令，这里按 Windows 路径包装成 `windows_exec_script` + PowerShell。
pub fn exec(host: &OpsHostSecret, command: &str, timeout_ms: u64) -> crate::Result<OpsExecResult> {
    let command = command.trim();
    if command.is_empty() {
        return Err(DevXError::new(ErrorCode::ConnInvalid, "命令不能为空"));
    }
    if host.password.is_empty() {
        return Err(DevXError::new(ErrorCode::ConnInvalid, "该 RDP 主机未保存登录密码")
            .with_detail("WinRM 需要使用 Windows 账号密码登录；请在主机「编辑主机」里填写并保存密码。"));
    }
    let started = Instant::now();
    let deadline = started + Duration::from_millis(timeout_ms.max(1_000));
    // 脚本经 stdin 传（Base64 的 UTF-16LE），命令行只留一段固定引导：
    // WinRS 命令行有 8KB 上限，概览/进程等较长脚本直接 -EncodedCommand 会报 "The command line is too long."
    let script = crate::ops::windows_powershell_script(command);
    let stdin_payload = base64::engine::general_purpose::STANDARD.encode(utf16le(&script));
    let mut client = connect(host, deadline)?;
    client
        .run(WINRM_BOOTSTRAP, &stdin_payload, deadline, started, MAX_OUTPUT_BYTES)
        .map_err(|e| e.into_devx(host))
}

/// 通过 WinRM 原样执行一段 PowerShell 脚本（不经用户命令包装；脚本经 stdin Base64 传入）。
/// 用于文件下载等需要较大输出上限的场景。
pub fn exec_script(
    host: &OpsHostSecret,
    script: &str,
    timeout_ms: u64,
    max_output: usize,
) -> crate::Result<OpsExecResult> {
    ensure_password(host)?;
    let started = Instant::now();
    let deadline = started + Duration::from_millis(timeout_ms.max(1_000));
    let stdin_payload = base64::engine::general_purpose::STANDARD.encode(utf16le(script));
    let mut client = connect(host, deadline)?;
    client
        .run(WINRM_BOOTSTRAP, &stdin_payload, deadline, started, max_output)
        .map_err(|e| e.into_devx(host))
}

/// 通过 WinRM 执行一条固定的 PowerShell 命令行（`-EncodedCommand`），并把 `stdin_payload`
/// 作为远端 stdin 输入（ASCII 文本，可分多行）。用于文件上传等二进制安全传输。
pub fn exec_command_with_stdin(
    host: &OpsHostSecret,
    command_line: &str,
    stdin_payload: &str,
    timeout_ms: u64,
    max_output: usize,
) -> crate::Result<OpsExecResult> {
    ensure_password(host)?;
    let started = Instant::now();
    let deadline = started + Duration::from_millis(timeout_ms.max(1_000));
    let mut client = connect(host, deadline)?;
    client
        .run(command_line, stdin_payload, deadline, started, max_output)
        .map_err(|e| e.into_devx(host))
}

fn ensure_password(host: &OpsHostSecret) -> crate::Result<()> {
    if host.password.is_empty() {
        return Err(DevXError::new(ErrorCode::ConnInvalid, "该 RDP 主机未保存登录密码")
            .with_detail("WinRM 需要使用 Windows 账号密码登录；请在主机「编辑主机」里填写并保存密码。"));
    }
    Ok(())
}

fn connect(host: &OpsHostSecret, deadline: Instant) -> crate::Result<WinRmClient> {
    let endpoint = crate::ops_rdp::resolve_tcp_endpoint(host, WINRM_PORT)?;
    let stream = tcp_connect(&endpoint.host, endpoint.port, deadline).map_err(|e| e.into_devx(host))?;
    let mut client = WinRmClient::new(
        stream,
        format!("{}:{}", host.host, WINRM_PORT),
        format!("http://{}:{}/wsman", host.host, WINRM_PORT),
        &host.username,
        &host.password,
    );
    client.handshake(deadline).map_err(|e| e.into_devx(host))?;
    Ok(client)
}

/// 固定引导命令：从 stdin 读入 Base64（UTF-16LE）脚本并执行。
const WINRM_BOOTSTRAP: &str = r#"powershell -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command "& ([ScriptBlock]::Create([Text.Encoding]::Unicode.GetString([Convert]::FromBase64String([Console]::In.ReadToEnd()))))""#;

fn tcp_connect(host: &str, port: u16, deadline: Instant) -> std::result::Result<TcpStream, WinRmError> {
    let addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|e| WinRmError::Connect(format!("解析地址 {host}:{port} 失败：{e}")))?
        .collect();
    if addrs.is_empty() {
        return Err(WinRmError::Connect(format!("解析地址 {host}:{port} 没有结果")));
    }
    let mut last = String::new();
    for addr in addrs {
        let remaining = deadline.saturating_duration_since(Instant::now()).min(CONNECT_TIMEOUT);
        if remaining.is_zero() {
            last = "连接超时".into();
            break;
        }
        match TcpStream::connect_timeout(&addr, remaining.max(Duration::from_millis(300))) {
            Ok(s) => {
                let _ = s.set_nodelay(true);
                return Ok(s);
            }
            Err(e) => last = format!("{addr}：{e}"),
        }
    }
    Err(WinRmError::Connect(format!("连接 WinRM（{host}:{port}）失败：{last}")))
}

// ------------------------------------------------------------------ 加密原语（MS-NLMP）

fn md4(input: &[u8]) -> [u8; 16] {
    // RFC 1320
    let mut msg = input.to_vec();
    let bit_len = (msg.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    let mut a: u32 = 0x6745_2301;
    let mut b: u32 = 0xefcd_ab89;
    let mut c: u32 = 0x98ba_dcfe;
    let mut d: u32 = 0x1032_5476;
    let f = |x: u32, y: u32, z: u32| -> u32 { (x & y) | (!x & z) };
    let g = |x: u32, y: u32, z: u32| -> u32 { (x & y) | (x & z) | (y & z) };
    let h = |x: u32, y: u32, z: u32| -> u32 { x ^ y ^ z };

    for chunk in msg.chunks(64) {
        let mut x = [0u32; 16];
        for (i, w) in x.iter_mut().enumerate() {
            *w = u32::from_le_bytes([chunk[i * 4], chunk[i * 4 + 1], chunk[i * 4 + 2], chunk[i * 4 + 3]]);
        }
        let (aa, bb, cc, dd) = (a, b, c, d);
        // Round 1
        const S1: [u32; 4] = [3, 7, 11, 19];
        for i in 0..16 {
            let k = i;
            let s = S1[i % 4];
            let v = match i % 4 {
                0 => a = a.wrapping_add(f(b, c, d)).wrapping_add(x[k]).rotate_left(s),
                1 => d = d.wrapping_add(f(a, b, c)).wrapping_add(x[k]).rotate_left(s),
                2 => c = c.wrapping_add(f(d, a, b)).wrapping_add(x[k]).rotate_left(s),
                _ => b = b.wrapping_add(f(c, d, a)).wrapping_add(x[k]).rotate_left(s),
            };
            let _ = v;
        }
        // Round 2
        const S2: [u32; 4] = [3, 5, 9, 13];
        const K2: [usize; 16] = [0, 4, 8, 12, 1, 5, 9, 13, 2, 6, 10, 14, 3, 7, 11, 15];
        for i in 0..16 {
            let k = K2[i];
            let s = S2[i % 4];
            match i % 4 {
                0 => a = a.wrapping_add(g(b, c, d)).wrapping_add(x[k]).wrapping_add(0x5a82_7999).rotate_left(s),
                1 => d = d.wrapping_add(g(a, b, c)).wrapping_add(x[k]).wrapping_add(0x5a82_7999).rotate_left(s),
                2 => c = c.wrapping_add(g(d, a, b)).wrapping_add(x[k]).wrapping_add(0x5a82_7999).rotate_left(s),
                _ => b = b.wrapping_add(g(c, d, a)).wrapping_add(x[k]).wrapping_add(0x5a82_7999).rotate_left(s),
            }
        }
        // Round 3
        const S3: [u32; 4] = [3, 9, 11, 15];
        const K3: [usize; 16] = [0, 8, 4, 12, 2, 10, 6, 14, 1, 9, 5, 13, 3, 11, 7, 15];
        for i in 0..16 {
            let k = K3[i];
            let s = S3[i % 4];
            match i % 4 {
                0 => a = a.wrapping_add(h(b, c, d)).wrapping_add(x[k]).wrapping_add(0x6ed9_eba1).rotate_left(s),
                1 => d = d.wrapping_add(h(a, b, c)).wrapping_add(x[k]).wrapping_add(0x6ed9_eba1).rotate_left(s),
                2 => c = c.wrapping_add(h(d, a, b)).wrapping_add(x[k]).wrapping_add(0x6ed9_eba1).rotate_left(s),
                _ => b = b.wrapping_add(h(c, d, a)).wrapping_add(x[k]).wrapping_add(0x6ed9_eba1).rotate_left(s),
            }
        }
        a = a.wrapping_add(aa);
        b = b.wrapping_add(bb);
        c = c.wrapping_add(cc);
        d = d.wrapping_add(dd);
    }
    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a.to_le_bytes());
    out[4..8].copy_from_slice(&b.to_le_bytes());
    out[8..12].copy_from_slice(&c.to_le_bytes());
    out[12..16].copy_from_slice(&d.to_le_bytes());
    out
}

fn md5(data: &[u8]) -> [u8; 16] {
    let out = Md5::digest(data);
    let mut r = [0u8; 16];
    r.copy_from_slice(&out);
    r
}

fn hmac_md5(key: &[u8], data: &[u8]) -> [u8; 16] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        let h = md5(key);
        k[..16].copy_from_slice(&h);
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k[i];
        opad[i] ^= k[i];
    }
    let mut inner = Md5::new();
    inner.update(ipad);
    inner.update(data);
    let inner_hash = inner.finalize();
    let mut outer = Md5::new();
    outer.update(opad);
    outer.update(inner_hash);
    let out = outer.finalize();
    let mut r = [0u8; 16];
    r.copy_from_slice(&out);
    r
}

fn utf16le(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() * 2);
    for unit in text.encode_utf16() {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out
}

#[derive(Clone)]
struct Rc4 {
    s: [u8; 256],
    i: u8,
    j: u8,
}

impl Rc4 {
    fn new(key: &[u8]) -> Self {
        let mut s = [0u8; 256];
        for (i, v) in s.iter_mut().enumerate() {
            *v = i as u8;
        }
        if !key.is_empty() {
            let mut j: usize = 0;
            for i in 0..256 {
                j = (j + s[i] as usize + key[i % key.len()] as usize) & 255;
                s.swap(i, j);
            }
        }
        Rc4 { s, i: 0, j: 0 }
    }

    fn apply(&mut self, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(data.len());
        for &b in data {
            self.i = self.i.wrapping_add(1);
            self.j = self.j.wrapping_add(self.s[self.i as usize]);
            self.s.swap(self.i as usize, self.j as usize);
            let k = self.s[(self.s[self.i as usize] as usize + self.s[self.j as usize] as usize) & 255];
            out.push(b ^ k);
        }
        out
    }
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut buf = [0u8; N];
    let rng = SystemRandom::new();
    if rng.fill(&mut buf).is_err() {
        // 极端情况：改用时间种子兜底（不应发生）
        let mut x = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9e37_79b9_7f4a_7c15);
        for b in buf.iter_mut() {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *b = x as u8;
        }
    }
    buf
}

// ------------------------------------------------------------------ NTLM 客户端

const FLAG_UNICODE: u32 = 0x0000_0001;
const FLAG_OEM: u32 = 0x0000_0002;
const FLAG_REQUEST_TARGET: u32 = 0x0000_0004;
const FLAG_SIGN: u32 = 0x0000_0010;
const FLAG_SEAL: u32 = 0x0000_0020;
const FLAG_NTLM: u32 = 0x0000_0200;
const FLAG_ALWAYS_SIGN: u32 = 0x0000_8000;
const FLAG_TARGET_INFO: u32 = 0x0080_0000;
const FLAG_EXTENDED_SESSIONSECURITY: u32 = 0x0008_0000;
const FLAG_VERSION: u32 = 0x0200_0000;
const FLAG_KEY_128: u32 = 0x2000_0000;
const FLAG_KEY_EXCH: u32 = 0x4000_0000;
const FLAG_KEY_56: u32 = 0x8000_0000;

const NTLM_FLAGS: u32 = FLAG_UNICODE
    | FLAG_OEM
    | FLAG_REQUEST_TARGET
    | FLAG_SIGN
    | FLAG_SEAL
    | FLAG_NTLM
    | FLAG_ALWAYS_SIGN
    | FLAG_EXTENDED_SESSIONSECURITY
    | FLAG_VERSION
    | FLAG_KEY_128
    | FLAG_KEY_EXCH
    | FLAG_KEY_56;

const NTLM_VERSION: [u8; 8] = [6, 1, 0xb1, 0x1d, 0, 0, 0, 0x0f];

struct NtlmClient {
    username: String,
    domain: String,
    password: String,
    negotiate_msg: Vec<u8>,
    flags: u32,
    sign_key_out: [u8; 16],
    sign_key_in: [u8; 16],
    rc4_out: Rc4,
    rc4_in: Rc4,
    seq_out: u32,
    seq_in: u32,
}

fn sec_buf(len: usize, offset: usize) -> [u8; 8] {
    let mut out = [0u8; 8];
    out[0..2].copy_from_slice(&(len as u16).to_le_bytes());
    out[2..4].copy_from_slice(&(len as u16).to_le_bytes());
    out[4..8].copy_from_slice(&(offset as u32).to_le_bytes());
    out
}

impl NtlmClient {
    fn new(username: &str, password: &str) -> Self {
        let raw = username.trim();
        let (domain, user) = match raw.rsplit_once('\\') {
            Some((d, u)) if !u.is_empty() => {
                let d = if d == "." { "" } else { d };
                (d.to_string(), u.to_string())
            }
            _ => (String::new(), raw.to_string()),
        };
        NtlmClient {
            username: user,
            domain,
            password: password.to_string(),
            negotiate_msg: Vec::new(),
            flags: 0,
            sign_key_out: [0; 16],
            sign_key_in: [0; 16],
            rc4_out: Rc4::new(&[]),
            rc4_in: Rc4::new(&[]),
            seq_out: 0,
            seq_in: 0,
        }
    }

    fn negotiate(&mut self) -> Vec<u8> {
        // 与常见 NTLM 客户端一致：空域名/空主机名（偏移 40），带 8 字节 Version。
        let mut m = Vec::with_capacity(40);
        m.extend_from_slice(b"NTLMSSP\0");
        m.extend_from_slice(&1u32.to_le_bytes()); // NEGOTIATE_MESSAGE
        m.extend_from_slice(&NTLM_FLAGS.to_le_bytes());
        m.extend_from_slice(&sec_buf(0, 40)); // DomainName
        m.extend_from_slice(&sec_buf(0, 40)); // Workstation
        m.extend_from_slice(&NTLM_VERSION);
        self.negotiate_msg = m.clone();
        m
    }

    fn authenticate(&mut self, challenge: &[u8]) -> std::result::Result<Vec<u8>, WinRmError> {
        if challenge.len() < 32 || &challenge[0..8] != b"NTLMSSP\0" {
            return Err(WinRmError::Auth("服务器返回的 NTLM 挑战格式不正确".into()));
        }
        let msg_type = u32::from_le_bytes([challenge[8], challenge[9], challenge[10], challenge[11]]);
        if msg_type != 2 {
            return Err(WinRmError::Auth(format!("期望 NTLM 挑战消息（2），收到类型 {msg_type}")));
        }
        let server_flags = u32::from_le_bytes([challenge[20], challenge[21], challenge[22], challenge[23]]);
        let mut flags = server_flags & (NTLM_FLAGS | FLAG_TARGET_INFO | 0x0007_0000);
        if flags & FLAG_NTLM == 0 {
            return Err(WinRmError::Auth("服务器未协商 NTLM 认证".into()));
        }
        if flags & FLAG_EXTENDED_SESSIONSECURITY == 0 || flags & (FLAG_SIGN | FLAG_SEAL) == 0 {
            return Err(WinRmError::Auth("服务器未协商 NTLM 会话加密（ESS/SIGN/SEAL），无法加密 WinRM 消息".into()));
        }
        // 强制带上 Version 标志，保持消息布局固定（我们总是发 Version）
        flags |= FLAG_VERSION;
        self.flags = flags;

        let server_challenge = &challenge[24..32];
        // TargetInfo（AV_PAIR 列表）：offset 40 的 security buffer
        let ti_len = u16::from_le_bytes([challenge[40], challenge[41]]) as usize;
        let ti_off = u32::from_le_bytes([challenge[44], challenge[45], challenge[46], challenge[47]]) as usize;
        let ti_raw: Vec<u8> = if ti_len > 0 && ti_off + ti_len <= challenge.len() {
            challenge[ti_off..ti_off + ti_len].to_vec()
        } else {
            Vec::new()
        };
        let mut avs = parse_av_pairs(&ti_raw);
        // 服务器带 MsvAvTimestamp 时要求 Authenticate 里带 MIC
        let mut mic_required = false;
        let mut timestamp: Option<[u8; 8]> = None;
        for (id, val) in &avs {
            if *id == 7 && val.len() == 8 {
                mic_required = true;
                let mut t = [0u8; 8];
                t.copy_from_slice(val);
                timestamp = Some(t);
            }
        }
        if mic_required {
            // 在 MsvAvFlags（id=6）里置 MIC 位（0x2）
            if let Some((_, val)) = avs.iter_mut().find(|(id, _)| *id == 6) {
                let mut cur = if val.len() >= 4 {
                    u32::from_le_bytes([val[0], val[1], val[2], val[3]])
                } else {
                    0
                };
                cur |= 0x2;
                *val = cur.to_le_bytes().to_vec();
            } else {
                avs.push((6, 2u32.to_le_bytes().to_vec()));
            }
        }
        let ti_new = serialize_av_pairs(&avs);
        let time = timestamp.unwrap_or_else(file_time_now);
        let client_challenge: [u8; 8] = random_bytes();

        // NTLMv2 ClientChallenge 块
        let mut temp = Vec::new();
        temp.extend_from_slice(&[0x01, 0x01, 0, 0, 0, 0, 0, 0]);
        temp.extend_from_slice(&time);
        temp.extend_from_slice(&client_challenge);
        temp.extend_from_slice(&[0u8; 4]);
        temp.extend_from_slice(&ti_new);
        temp.extend_from_slice(&[0u8; 4]);

        let nt_hash = md4(&utf16le(&self.password));
        let identity = utf16le(&(self.username.to_uppercase() + &self.domain));
        let response_key = hmac_md5(&nt_hash, &identity);
        let mut proof_input = Vec::with_capacity(8 + temp.len());
        proof_input.extend_from_slice(server_challenge);
        proof_input.extend_from_slice(&temp);
        let nt_proof = hmac_md5(&response_key, &proof_input);
        let mut nt_resp = Vec::with_capacity(16 + temp.len());
        nt_resp.extend_from_slice(&nt_proof);
        nt_resp.extend_from_slice(&temp);
        let lm_resp: Vec<u8> = if mic_required {
            vec![0u8; 24]
        } else {
            let mut buf = Vec::with_capacity(16);
            buf.extend_from_slice(server_challenge);
            buf.extend_from_slice(&client_challenge);
            let mut lm = hmac_md5(&response_key, &buf).to_vec();
            lm.extend_from_slice(&client_challenge);
            lm
        };
        let session_base_key = hmac_md5(&response_key, &nt_proof);

        let exchange = flags & FLAG_KEY_EXCH != 0;
        let (session_key, enc_key): ([u8; 16], Vec<u8>) = if exchange {
            let sk: [u8; 16] = random_bytes();
            let enc = Rc4::new(&session_base_key).apply(&sk);
            (sk, enc)
        } else {
            (session_base_key, Vec::new())
        };

        let mut k_out = Vec::with_capacity(16 + 44);
        k_out.extend_from_slice(&session_key);
        k_out.extend_from_slice(b"session key to client-to-server sealing key magic constant\0");
        let mut k_in = Vec::with_capacity(16 + 44);
        k_in.extend_from_slice(&session_key);
        k_in.extend_from_slice(b"session key to server-to-client sealing key magic constant\0");
        let seal_out = md5(&k_out);
        let seal_in = md5(&k_in);
        let mut s_out = Vec::with_capacity(16 + 44);
        s_out.extend_from_slice(&session_key);
        s_out.extend_from_slice(b"session key to client-to-server signing key magic constant\0");
        let mut s_in = Vec::with_capacity(16 + 44);
        s_in.extend_from_slice(&session_key);
        s_in.extend_from_slice(b"session key to server-to-client signing key magic constant\0");
        self.sign_key_out = md5(&s_out);
        self.sign_key_in = md5(&s_in);
        self.rc4_out = Rc4::new(&seal_out);
        self.rc4_in = Rc4::new(&seal_in);
        self.seq_out = 0;
        self.seq_in = 0;

        let domain_utf16 = utf16le(&self.domain);
        let user_utf16 = utf16le(&self.username);
        let ws_utf16 = utf16le("DEVX");

        // Header: 64 + version(8) + MIC(16) = 88
        let mut msg = Vec::new();
        msg.extend_from_slice(b"NTLMSSP\0");
        msg.extend_from_slice(&3u32.to_le_bytes()); // AUTHENTICATE_MESSAGE
        let mut offset = 88usize;
        msg.extend_from_slice(&sec_buf(lm_resp.len(), offset));
        offset += lm_resp.len();
        msg.extend_from_slice(&sec_buf(nt_resp.len(), offset));
        offset += nt_resp.len();
        msg.extend_from_slice(&sec_buf(domain_utf16.len(), offset));
        offset += domain_utf16.len();
        msg.extend_from_slice(&sec_buf(user_utf16.len(), offset));
        offset += user_utf16.len();
        msg.extend_from_slice(&sec_buf(ws_utf16.len(), offset));
        offset += ws_utf16.len();
        msg.extend_from_slice(&sec_buf(enc_key.len(), offset));
        msg.extend_from_slice(&flags.to_le_bytes());
        msg.extend_from_slice(&NTLM_VERSION);
        msg.extend_from_slice(&[0u8; 16]); // MIC 占位
        msg.extend_from_slice(&lm_resp);
        msg.extend_from_slice(&nt_resp);
        msg.extend_from_slice(&domain_utf16);
        msg.extend_from_slice(&user_utf16);
        msg.extend_from_slice(&ws_utf16);
        msg.extend_from_slice(&enc_key);
        if mic_required {
            let mut mic_input = Vec::new();
            mic_input.extend_from_slice(&self.negotiate_msg);
            mic_input.extend_from_slice(challenge);
            mic_input.extend_from_slice(&msg);
            let mic = hmac_md5(&session_key, &mic_input);
            msg[72..88].copy_from_slice(&mic);
        }
        Ok(msg)
    }

    /// 加密并签名一条消息 → 16 字节签名 + 密文
    fn wrap(&mut self, data: &[u8]) -> Vec<u8> {
        let cipher = self.rc4_out.apply(data);
        let mut seq = self.seq_out.to_le_bytes().to_vec();
        seq.extend_from_slice(data);
        let mut checksum = hmac_md5(&self.sign_key_out, &seq)[..8].to_vec();
        if self.flags & FLAG_KEY_EXCH != 0 {
            checksum = self.rc4_out.apply(&checksum);
        }
        let mut out = Vec::with_capacity(16 + cipher.len());
        out.extend_from_slice(&[0x01, 0, 0, 0]);
        out.extend_from_slice(&checksum);
        out.extend_from_slice(&self.seq_out.to_le_bytes());
        out.extend_from_slice(&cipher);
        self.seq_out = self.seq_out.wrapping_add(1);
        out
    }

    /// 校验签名并解密：输入 16 字节签名 + 密文
    fn unwrap(&mut self, sig: &[u8], cipher: &[u8]) -> std::result::Result<Vec<u8>, WinRmError> {
        if sig.len() != 16 {
            return Err(WinRmError::Proto(format!("WinRM 响应签名长度异常：{}", sig.len())));
        }
        let plain = self.rc4_in.apply(cipher);
        let mut seq = self.seq_in.to_le_bytes().to_vec();
        seq.extend_from_slice(&plain);
        let mut expected = hmac_md5(&self.sign_key_in, &seq)[..8].to_vec();
        if self.flags & FLAG_KEY_EXCH != 0 {
            expected = self.rc4_in.apply(&expected);
        }
        let sig_ok = sig[0..4] == [0x01, 0, 0, 0]
            && sig[4..12] == expected[..]
            && sig[12..16] == self.seq_in.to_le_bytes()[..];
        if !sig_ok {
            return Err(WinRmError::Proto("WinRM 响应签名校验失败（数据被篡改或会话状态不同步）".into()));
        }
        self.seq_in = self.seq_in.wrapping_add(1);
        Ok(plain)
    }
}

fn file_time_now() -> [u8; 8] {
    let ft = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| (d.as_secs() + 11_644_473_600) * 10_000_000 + d.subsec_nanos() as u64 / 100)
        .unwrap_or(0);
    ft.to_le_bytes()
}

fn parse_av_pairs(raw: &[u8]) -> Vec<(u16, Vec<u8>)> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos + 4 <= raw.len() {
        let id = u16::from_le_bytes([raw[pos], raw[pos + 1]]);
        let len = u16::from_le_bytes([raw[pos + 2], raw[pos + 3]]) as usize;
        if id == 0 {
            break;
        }
        if pos + 4 + len > raw.len() {
            break;
        }
        out.push((id, raw[pos + 4..pos + 4 + len].to_vec()));
        pos += 4 + len;
    }
    out
}

fn serialize_av_pairs(avs: &[(u16, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (id, val) in avs {
        out.extend_from_slice(&id.to_le_bytes());
        out.extend_from_slice(&(val.len() as u16).to_le_bytes());
        out.extend_from_slice(val);
    }
    out.extend_from_slice(&[0u8; 4]); // MsvAvEOL
    out
}

// ------------------------------------------------------------------ HTTP / WinRM 传输

struct HttpResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

struct RecvPacket {
    streams: Vec<(String, Vec<u8>)>,
    done: Option<i32>,
    timeout_fault: bool,
    fault: Option<String>,
}

impl HttpResponse {
    fn header(&self, name: &str) -> Option<&str> {
        let lname = name.to_ascii_lowercase();
        self.headers
            .iter()
            .find(|(k, _)| k.to_ascii_lowercase() == lname)
            .map(|(_, v)| v.as_str())
    }
}

struct WinRmClient {
    stream: TcpStream,
    buf: Vec<u8>,
    host_header: String,
    to_url: String,
    ntlm: NtlmClient,
}

impl WinRmClient {
    fn new(stream: TcpStream, host_header: String, to_url: String, username: &str, password: &str) -> Self {
        WinRmClient {
            stream,
            buf: Vec::new(),
            host_header,
            to_url,
            ntlm: NtlmClient::new(username, password),
        }
    }

    fn handshake(&mut self, deadline: Instant) -> std::result::Result<(), WinRmError> {
        let m1 = self.ntlm.negotiate();
        let auth1 = format!("Negotiate {}", base64::engine::general_purpose::STANDARD.encode(&m1));
        let resp1 = self.http_post(
            &[("Authorization", auth1.as_str())],
            "application/soap+xml;charset=UTF-8",
            &[],
            deadline,
        )?;
        if resp1.status != 401 {
            return Err(WinRmError::Auth(format!(
                "WinRM 未返回 NTLM 挑战（HTTP {}）",
                resp1.status
            )));
        }
        let token = resp1
            .header("www-authenticate")
            .and_then(extract_negotiate_token)
            .ok_or_else(|| WinRmError::Auth("WinRM 未返回 Negotiate 挑战（目标可能未启用 NTLM）".into()))?;
        let challenge = base64::engine::general_purpose::STANDARD
            .decode(token.trim())
            .map_err(|e| WinRmError::Auth(format!("NTLM 挑战 Base64 解码失败：{e}")))?;
        let m3 = self.ntlm.authenticate(&challenge)?;
        let auth3 = format!("Negotiate {}", base64::engine::general_purpose::STANDARD.encode(&m3));
        let resp3 = self.http_post(
            &[("Authorization", auth3.as_str())],
            "application/soap+xml;charset=UTF-8",
            &[],
            deadline,
        )?;
        if resp3.status == 401 || resp3.status == 403 {
            return Err(WinRmError::Auth("WinRM 账号或密码被拒绝".into()));
        }
        if resp3.status >= 400 {
            return Err(WinRmError::Proto(format!("WinRM 握手返回 HTTP {}", resp3.status)));
        }
        Ok(())
    }

    fn create_shell(&mut self, deadline: Instant) -> std::result::Result<String, WinRmError> {
        let create_xml = self.build_envelope(
            "http://schemas.xmlsoap.org/ws/2004/09/transfer/Create",
            None,
            Some(&[
                ("WINRS_NOPROFILE", "FALSE"),
                ("WINRS_CODEPAGE", "437"),
            ]),
            "<rsp:Shell><rsp:InputStreams>stdin</rsp:InputStreams><rsp:OutputStreams>stdout stderr</rsp:OutputStreams></rsp:Shell>",
            op_timeout_secs(deadline),
        );
        let create_resp = self.soap_call(&create_xml, deadline)?;
        if create_resp.0 != 200 {
            return Err(WinRmError::Proto(format!(
                "创建 WinRM shell 失败（HTTP {}）：{}",
                create_resp.0,
                clip(&create_resp.1, 400)
            )));
        }
        let shell_id = find_tag_text(&create_resp.1, "ShellId")
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| WinRmError::Proto(format!("WinRM 响应缺少 ShellId：{}", clip(&create_resp.1, 300))))?;
        Ok(shell_id.trim().to_string())
    }

    fn start_command(
        &mut self,
        shell_id: &str,
        command: &str,
        deadline: Instant,
    ) -> std::result::Result<String, WinRmError> {
        let escaped = xml_escape(command);
        let body = format!("<rsp:CommandLine><rsp:Command>{escaped}</rsp:Command></rsp:CommandLine>");
        let cmd_xml = self.build_envelope(
            "http://schemas.microsoft.com/wbem/wsman/1/windows/shell/Command",
            Some(shell_id),
            Some(&[
                ("WINRS_CONSOLEMODE_STDIN", "TRUE"),
                ("WINRS_SKIP_CMD_SHELL", "FALSE"),
            ]),
            &body,
            op_timeout_secs(deadline),
        );
        let cmd_resp = self.soap_call(&cmd_xml, deadline)?;
        if cmd_resp.0 != 200 {
            return Err(WinRmError::Proto(format!(
                "启动 WinRM 命令失败（HTTP {}）：{}",
                cmd_resp.0,
                clip(&cmd_resp.1, 400)
            )));
        }
        find_tag_text(&cmd_resp.1, "CommandId")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| WinRmError::Proto(format!("WinRM 响应缺少 CommandId：{}", clip(&cmd_resp.1, 300))))
    }

    /// 发一次 Receive 并解析输出流 / 命令结束状态。操作超时（无输出）用 `timeout_fault` 表示。
    fn receive_once(
        &mut self,
        shell_id: &str,
        command_id: &str,
        deadline: Instant,
    ) -> std::result::Result<RecvPacket, WinRmError> {
        let recv_body = format!(
            "<rsp:Receive><rsp:DesiredStream CommandId=\"{}\">stdout stderr</rsp:DesiredStream></rsp:Receive>",
            xml_escape(command_id)
        );
        let recv_xml = self.build_envelope(
            "http://schemas.microsoft.com/wbem/wsman/1/windows/shell/Receive",
            Some(shell_id),
            None,
            &recv_body,
            op_timeout_secs(deadline),
        );
        let resp = self.soap_call(&recv_xml, deadline)?;
        if resp.0 != 200 {
            if is_op_timeout_fault(&resp.1) {
                return Ok(RecvPacket {
                    streams: Vec::new(),
                    done: None,
                    timeout_fault: true,
                    fault: None,
                });
            }
            let reason = fault_reason(&resp.1).unwrap_or_else(|| clip(&resp.1, 300));
            return Ok(RecvPacket {
                streams: Vec::new(),
                done: None,
                timeout_fault: false,
                fault: Some(format!("（HTTP {}）{reason}", resp.0)),
            });
        }
        let mut streams = Vec::new();
        for (attrs, text) in elements(&resp.1, "Stream") {
            let name = attr_value(&attrs, "Name").unwrap_or_default();
            let raw = text.trim();
            if raw.is_empty() {
                continue;
            }
            let cleaned: String = raw.chars().filter(|c| !c.is_ascii_whitespace()).collect();
            let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(cleaned.as_bytes()) else {
                continue;
            };
            if !bytes.is_empty() {
                streams.push((name, bytes));
            }
        }
        let mut done = None;
        if let Some((attrs, inner)) = elements(&resp.1, "CommandState").into_iter().next() {
            let state = attr_value(&attrs, "State").unwrap_or_default();
            if state.ends_with("CommandState/Done") {
                let code = find_tag_text(&inner, "ExitCode")
                    .and_then(|s| s.trim().parse::<i32>().ok())
                    .unwrap_or(-1);
                done = Some(code);
            }
        }
        Ok(RecvPacket {
            streams,
            done,
            timeout_fault: false,
            fault: None,
        })
    }

    fn run(
        &mut self,
        command: &str,
        stdin_payload: &str,
        deadline: Instant,
        started: Instant,
        max_output: usize,
    ) -> std::result::Result<OpsExecResult, WinRmError> {
        let shell_id = self.create_shell(deadline)?;
        let outcome = self.run_in_shell(&shell_id, command, stdin_payload, deadline, started, max_output);
        // 无论成功失败都尽力删除 shell
        let _ = self.delete_shell(&shell_id, deadline);
        outcome
    }

    fn run_in_shell(
        &mut self,
        shell_id: &str,
        command: &str,
        stdin_payload: &str,
        deadline: Instant,
        started: Instant,
        max_output: usize,
    ) -> std::result::Result<OpsExecResult, WinRmError> {
        // 2) 启动命令
        let command_id = self.start_command(shell_id, command, deadline)?;

        // 2.5) 经 stdin 发送脚本（分块）并关闭 stdin，让远端 PowerShell 读到 EOF 后执行
        //
        // 远端脚本可能在读完 stdin 之前就退出（路径校验失败、拒绝访问等），此时后续 Send 会
        // 收到 HTTP 500「The pipe has been ended」。直接返回会把脚本自己写的错误标记整个吞掉；
        // 所以这里记下发送错误，给一个很短的窗口把已产生的输出 / 结束状态读回来，让调用方
        // 照常解析 @@DEVX_ERR@@ 之类的业务错误。
        let stdin_error = self
            .send_stdin_data(shell_id, &command_id, stdin_payload, true, deadline)
            .err();
        let recv_deadline = if stdin_error.is_some() {
            (Instant::now() + Duration::from_secs(4)).min(deadline)
        } else {
            deadline
        };

        // 3) 循环接收输出
        let mut stdout: Vec<u8> = Vec::new();
        let mut stderr: Vec<u8> = Vec::new();
        let mut truncated = false;
        let mut done_code: Option<i32> = None;
        loop {
            if Instant::now() >= recv_deadline {
                if stdin_error.is_some() {
                    break;
                }
                let _ = self.signal_terminate(shell_id, &command_id, Instant::now() + Duration::from_secs(2));
                return Err(WinRmError::Timeout);
            }
            let pkt = match self.receive_once(shell_id, &command_id, recv_deadline) {
                Ok(p) => p,
                Err(WinRmError::Io(msg)) if is_timeout_text(&msg) => {
                    if stdin_error.is_some() {
                        break;
                    }
                    // 本地读超时说明连接上的响应已失步，按命令超时收尾
                    let _ = self.signal_terminate(shell_id, &command_id, Instant::now() + Duration::from_secs(2));
                    return Err(WinRmError::Timeout);
                }
                Err(e) => {
                    if stdin_error.is_some() {
                        break;
                    }
                    return Err(e);
                }
            };
            if pkt.timeout_fault {
                if stdin_error.is_some() {
                    break;
                }
                continue;
            }
            if let Some(reason) = pkt.fault {
                if stdin_error.is_some() {
                    break;
                }
                return Err(WinRmError::Proto(format!("接收 WinRM 输出失败：{reason}")));
            }
            for (name, bytes) in &pkt.streams {
                let used = stdout.len() + stderr.len();
                let room = max_output.saturating_sub(used);
                if room == 0 {
                    truncated = true;
                } else if bytes.len() > room {
                    truncated = true;
                    if name == "stderr" {
                        stderr.extend_from_slice(&bytes[..room]);
                    } else {
                        stdout.extend_from_slice(&bytes[..room]);
                    }
                } else if name == "stderr" {
                    stderr.extend_from_slice(bytes);
                } else {
                    stdout.extend_from_slice(bytes);
                }
            }
            if let Some(code) = pkt.done {
                done_code = Some(code);
                break;
            }
            // 若没有 CommandState 且没有流数据，短暂等待避免空转
            if pkt.streams.is_empty() {
                std::thread::sleep(Duration::from_millis(50));
            }
        }

        let exit_code = match (done_code, stdin_error) {
            (Some(code), _) => code,
            (None, Some(err)) => {
                // 没拿到结束状态：只要读到了输出（错误标记通常已进 stdout）仍交给调用方解析；
                // 什么都没读到才抛出最初的发送错误。
                if stdout.is_empty() && stderr.is_empty() {
                    return Err(err);
                }
                -1
            }
            (None, None) => -1,
        };

        let mut out = String::from_utf8_lossy(&stdout).to_string();
        if truncated {
            out.push_str("\n...（输出过长，已截断）");
        }
        let err = String::from_utf8_lossy(&stderr).to_string();
        Ok(OpsExecResult {
            stdout: out,
            stderr: err,
            exit_code,
            duration_ms: started.elapsed().as_millis() as u64,
            truncated,
            cwd: None,
            home: None,
        })
    }

    /// 经 WinRM Send 把 stdin 数据分块喂给远端命令（`payload` 为要送进 stdin 的文本）。
    fn send_stdin_data(
        &mut self,
        shell_id: &str,
        command_id: &str,
        payload: &str,
        end: bool,
        deadline: Instant,
    ) -> std::result::Result<(), WinRmError> {
        let mut pos = 0;
        while pos < payload.len() {
            let end_pos = (pos + STDIN_CHUNK_CHARS).min(payload.len());
            self.send_stdin_chunk(shell_id, command_id, &payload[pos..end_pos], false, deadline)?;
            pos = end_pos;
        }
        if end {
            // End=true 关闭 stdin，远端 PowerShell 读到 EOF 后开始执行
            self.send_stdin_chunk(shell_id, command_id, "", true, deadline)?;
        }
        Ok(())
    }

    fn send_stdin_chunk(
        &mut self,
        shell_id: &str,
        command_id: &str,
        data: &str,
        end: bool,
        deadline: Instant,
    ) -> std::result::Result<(), WinRmError> {
        // WSMan 的 Stream 文本本身是 Base64（服务端解码一次后把原始字节写入 stdin），
        // 所以这里要把「要喂给 stdin 的字节」再 Base64 一次
        let wire = base64::engine::general_purpose::STANDARD.encode(data.as_bytes());
        let body = format!(
            "<rsp:Send><rsp:Stream CommandId=\"{}\" Name=\"stdin\" End=\"{}\">{}</rsp:Stream></rsp:Send>",
            xml_escape(command_id),
            if end { "true" } else { "false" },
            wire
        );
        let xml = self.build_envelope(
            "http://schemas.microsoft.com/wbem/wsman/1/windows/shell/Send",
            Some(shell_id),
            None,
            &body,
            op_timeout_secs(deadline),
        );
        let resp = self.soap_call(&xml, deadline)?;
        if resp.0 != 200 {
            let reason = fault_reason(&resp.1).unwrap_or_else(|| clip(&resp.1, 300));
            return Err(WinRmError::Proto(format!(
                "发送 WinRM 标准输入失败（HTTP {}）：{reason}",
                resp.0
            )));
        }
        Ok(())
    }

    fn signal_terminate(&mut self, shell_id: &str, command_id: &str, deadline: Instant) -> std::result::Result<(), WinRmError> {
        let body = format!(
            "<rsp:Signal CommandId=\"{}\"><rsp:Code>http://schemas.microsoft.com/wbem/wsman/1/windows/shell/signal/terminate</rsp:Code></rsp:Signal>",
            xml_escape(command_id)
        );
        let xml = self.build_envelope(
            "http://schemas.microsoft.com/wbem/wsman/1/windows/shell/Signal",
            Some(shell_id),
            None,
            &body,
            op_timeout_secs(deadline),
        );
        let _ = self.soap_call(&xml, deadline)?;
        Ok(())
    }

    /// 向远端命令发送 Ctrl+C（交互终端里打断当前命令）
    fn signal_ctrl_c(&mut self, shell_id: &str, command_id: &str, deadline: Instant) -> std::result::Result<(), WinRmError> {
        let body = format!(
            "<rsp:Signal CommandId=\"{}\"><rsp:Code>http://schemas.microsoft.com/wbem/wsman/1/windows/shell/signal/ctrl_c</rsp:Code></rsp:Signal>",
            xml_escape(command_id)
        );
        let xml = self.build_envelope(
            "http://schemas.microsoft.com/wbem/wsman/1/windows/shell/Signal",
            Some(shell_id),
            None,
            &body,
            op_timeout_secs(deadline),
        );
        let _ = self.soap_call(&xml, deadline)?;
        Ok(())
    }

    fn delete_shell(&mut self, shell_id: &str, deadline: Instant) -> std::result::Result<(), WinRmError> {
        let xml = self.build_envelope(
            "http://schemas.xmlsoap.org/ws/2004/09/transfer/Delete",
            Some(shell_id),
            None,
            "",
            op_timeout_secs(deadline),
        );
        let dl = deadline.max(Instant::now() + Duration::from_millis(1500));
        let _ = self.soap_call(&xml, dl)?;
        Ok(())
    }

    fn build_envelope(
        &self,
        action: &str,
        shell_id: Option<&str>,
        options: Option<&[(&str, &str)]>,
        body: &str,
        op_timeout_secs: u64,
    ) -> String {
        let mut header = String::new();
        header.push_str(&format!("<a:To>{}</a:To>", xml_escape(&self.to_url)));
        header.push_str("<a:ReplyTo><a:Address mustUnderstand=\"true\">http://schemas.xmlsoap.org/ws/2004/08/addressing/role/anonymous</a:Address></a:ReplyTo>");
        header.push_str("<w:MaxEnvelopeSize mustUnderstand=\"true\">153600</w:MaxEnvelopeSize>");
        header.push_str(&format!("<a:MessageID>uuid:{}</a:MessageID>", pseudo_uuid()));
        header.push_str("<w:Locale mustUnderstand=\"false\" xml:lang=\"en-US\"></w:Locale>");
        header.push_str("<p:DataLocale mustUnderstand=\"false\" xml:lang=\"en-US\"></p:DataLocale>");
        header.push_str(&format!("<w:OperationTimeout>PT{op_timeout_secs}S</w:OperationTimeout>"));
        header.push_str("<w:ResourceURI mustUnderstand=\"true\">http://schemas.microsoft.com/wbem/wsman/1/windows/shell/cmd</w:ResourceURI>");
        header.push_str(&format!("<a:Action mustUnderstand=\"true\">{action}</a:Action>"));
        if let Some(id) = shell_id {
            header.push_str(&format!(
                "<w:SelectorSet><w:Selector Name=\"ShellId\">{}</w:Selector></w:SelectorSet>",
                xml_escape(id)
            ));
        }
        if let Some(opts) = options {
            header.push_str("<w:OptionSet>");
            for (name, value) in opts {
                header.push_str(&format!("<w:Option Name=\"{name}\">{value}</w:Option>"));
            }
            header.push_str("</w:OptionSet>");
        }
        format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
             <env:Envelope xmlns:xsd=\"http://www.w3.org/2001/XMLSchema\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xmlns:env=\"http://www.w3.org/2003/05/soap-envelope\" xmlns:a=\"http://schemas.xmlsoap.org/ws/2004/08/addressing\" xmlns:b=\"http://schemas.dmtf.org/wbem/wsman/1/cimbinding.xsd\" xmlns:n=\"http://schemas.xmlsoap.org/ws/2004/09/enumeration\" xmlns:x=\"http://schemas.xmlsoap.org/ws/2004/09/transfer\" xmlns:w=\"http://schemas.dmtf.org/wbem/wsman/1/wsman.xsd\" xmlns:p=\"http://schemas.microsoft.com/wbem/wsman/1/wsman.xsd\" xmlns:rsp=\"http://schemas.microsoft.com/wbem/wsman/1/windows/shell\" xmlns:cfg=\"http://schemas.microsoft.com/wbem/wsman/1/config\">\
             <env:Header>{header}</env:Header><env:Body>{body}</env:Body></env:Envelope>"
        )
    }

    /// 发送一条加密 SOAP 请求并解密响应 → (HTTP 状态码, XML 文本)
    fn soap_call(&mut self, xml: &str, deadline: Instant) -> std::result::Result<(u16, String), WinRmError> {
        let wrapped = self.ntlm.wrap(xml.as_bytes());
        let mut body = Vec::new();
        body.extend_from_slice(
            format!(
                "--Encrypted Boundary\r\n\tContent-Type: application/HTTP-SPNEGO-session-encrypted\r\n\tOriginalContent: type=application/soap+xml;charset=UTF-8;Length={}\r\n--Encrypted Boundary\r\n\tContent-Type: application/octet-stream\r\n",
                xml.len()
            )
            .as_bytes(),
        );
        body.extend_from_slice(&(16u32).to_le_bytes());
        body.extend_from_slice(&wrapped);
        body.extend_from_slice(b"--Encrypted Boundary--\r\n");
        let ctype = "multipart/encrypted;protocol=\"application/HTTP-SPNEGO-session-encrypted\";boundary=\"Encrypted Boundary\"";
        let resp = self.http_post(&[], ctype, &body, deadline)?;
        let plain = decrypt_mime(&resp, &mut self.ntlm)?;
        let text = String::from_utf8_lossy(&plain).to_string();
        Ok((resp.status, text))
    }

    fn http_post(
        &mut self,
        extra_headers: &[(&str, &str)],
        content_type: &str,
        body: &[u8],
        deadline: Instant,
    ) -> std::result::Result<HttpResponse, WinRmError> {
        if Instant::now() >= deadline {
            return Err(WinRmError::Io("timeout".into()));
        }
        let mut req = String::new();
        req.push_str("POST /wsman HTTP/1.1\r\n");
        req.push_str(&format!("Host: {}\r\n", self.host_header));
        req.push_str("User-Agent: DevX WinRM client\r\n");
        req.push_str("Accept: */*\r\n");
        req.push_str("Accept-Encoding: identity\r\n");
        req.push_str("Connection: Keep-Alive\r\n");
        req.push_str(&format!("Content-Type: {content_type}\r\n"));
        req.push_str(&format!("Content-Length: {}\r\n", body.len()));
        for (k, v) in extra_headers {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        req.push_str("\r\n");
        self.stream
            .write_all(req.as_bytes())
            .and_then(|_| self.stream.write_all(body))
            .and_then(|_| self.stream.flush())
            .map_err(|e| WinRmError::Io(format!("发送 WinRM 请求失败：{e}")))?;

        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(WinRmError::Io("timeout".into()));
        }
        // 服务端按 OperationTimeout（≤15s）返回 WSMan 超时 fault；本地读超时留出余量确保能收到它
        let op_secs = remaining.as_secs().clamp(1, RECV_OP_TIMEOUT_SECS);
        let read_to = Duration::from_secs(op_secs) + Duration::from_secs(4);
        self.read_response(read_to)
    }

    fn read_response(&mut self, timeout: Duration) -> std::result::Result<HttpResponse, WinRmError> {
        let _ = self.stream.set_read_timeout(Some(timeout));
        let deadline = Instant::now() + timeout;
        // 读到响应头结束
        let head_end = loop {
            if let Some(pos) = find_subslice(&self.buf, b"\r\n\r\n") {
                break pos;
            }
            if Instant::now() >= deadline {
                // 超时：清空残余，避免半截响应污染下一请求
                self.buf.clear();
                return Err(WinRmError::Io("timeout waiting response".into()));
            }
            if !self.fill()? {
                return Err(WinRmError::Io("WinRM 连接被关闭".into()));
            }
        };
        let head = String::from_utf8_lossy(&self.buf[..head_end]).to_string();
        let body_start = head_end + 4;
        let mut lines = head.split("\r\n");
        let status_line = lines.next().unwrap_or("");
        let status = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse::<u16>().ok())
            .ok_or_else(|| WinRmError::Io(format!("无法解析 HTTP 状态行：{status_line}")))?;
        let mut headers = Vec::new();
        let mut content_length: Option<usize> = None;
        let mut chunked = false;
        for line in lines {
            let Some((k, v)) = line.split_once(':') else { continue };
            let v = v.trim().to_string();
            if k.eq_ignore_ascii_case("content-length") {
                content_length = v.parse::<usize>().ok();
            }
            if k.eq_ignore_ascii_case("transfer-encoding") && v.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            }
            headers.push((k.trim().to_string(), v));
        }
        // 读满 body
        let body: Vec<u8>;
        let consumed: usize;
        if chunked {
            loop {
                match decode_chunked(&self.buf[body_start..]) {
                    Some((data, used)) => {
                        body = data;
                        consumed = body_start + used;
                        break;
                    }
                    None => {
                        if Instant::now() >= deadline {
                            self.buf.clear();
                            return Err(WinRmError::Io("timeout waiting chunked body".into()));
                        }
                        if !self.fill()? {
                            self.buf.clear();
                            return Err(WinRmError::Io("WinRM 响应未完整返回".into()));
                        }
                    }
                }
            }
        } else if let Some(len) = content_length {
            loop {
                if self.buf.len() >= body_start + len {
                    break;
                }
                if Instant::now() >= deadline {
                    self.buf.clear();
                    return Err(WinRmError::Io("timeout waiting response body".into()));
                }
                if !self.fill()? {
                    self.buf.clear();
                    return Err(WinRmError::Io("WinRM 响应被提前关闭".into()));
                }
            }
            body = self.buf[body_start..body_start + len].to_vec();
            consumed = body_start + len;
        } else {
            // 没有长度：读到连接关闭（如部分 401/关闭连接响应）
            loop {
                match self.fill() {
                    Ok(true) => {
                        if Instant::now() >= deadline {
                            break;
                        }
                    }
                    _ => break,
                }
            }
            body = self.buf[body_start..].to_vec();
            consumed = self.buf.len();
        }
        self.buf.drain(..consumed);
        Ok(HttpResponse { status, headers, body })
    }

    /// 从 socket 读一块数据追加到 buf；返回 false 表示对端关闭
    fn fill(&mut self) -> std::result::Result<bool, WinRmError> {
        let mut tmp = [0u8; 16384];
        match self.stream.read(&mut tmp) {
            Ok(0) => Ok(false),
            Ok(n) => {
                self.buf.extend_from_slice(&tmp[..n]);
                Ok(true)
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                Err(WinRmError::Io("timeout".into()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => Ok(true),
            Err(e) => Err(WinRmError::Io(format!("读取 WinRM 响应失败：{e}"))),
        }
    }
}

// ------------------------------------------------------------------ 交互式终端（行式 PowerShell REPL）

/// 远端持久 PowerShell REPL 脚本：从 stdin 逐行读命令、在当前作用域执行，把输出与
/// 提示符哨兵（`\x1e@@DEVX_PS@@<cwd>\x1f`）写到 stdout（UTF-8）。无真实控制台，所以是
/// 行式终端：变量 / 目录 / 管道 / 错误输出都保留，交互式全屏程序不支持。
const TERM_REPL_SCRIPT: &str = r#"
$ErrorActionPreference='Continue'
$ProgressPreference='SilentlyContinue'
$enc=New-Object System.Text.UTF8Encoding($false)
$out=[Console]::OpenStandardOutput()
$wr=New-Object System.IO.StreamWriter($out,$enc)
$wr.AutoFlush=$true
$rd=New-Object System.IO.StreamReader([Console]::OpenStandardInput(),$enc,$false)
$ps=[string][char]30 + '@@DEVX_PS@@'
$pe=[string][char]31
$wr.Write($ps + (Get-Location).Path + $pe)
while($true){
  $line=$rd.ReadLine()
  if($null -eq $line){ break }
  $text=''
  try { $text = (Invoke-Expression $line 2>&1 | Out-String -Width 240) } catch { $text = $_.Exception.Message + "`r`n" }
  if($text){ $wr.Write(($text -replace "`r?`n","`r`n")) }
  $wr.Write($ps + (Get-Location).Path + $pe)
}
"#;

/// 交互式 REPL 每次等待提示符的结果。
pub enum TermPrompt {
    /// 命令执行完，回到提示符（携带当前工作目录）
    Prompt(String),
    /// 远端 PowerShell 进程已退出（如执行了 `exit`）
    Exited(i32),
    /// 收到 Ctrl+C 信号：WinRM 的 ctrl_c 会终止非交互 PowerShell 进程，此命令已被打断
    Interrupted,
}

/// 一条持久 WinRM 行式 PowerShell 终端会话。
pub struct WinRmTerminal {
    client: WinRmClient,
    shell_id: String,
    command_id: String,
    pending: Vec<u8>,
}

impl WinRmTerminal {
    /// 建立 WinRM shell 并启动持久 PowerShell REPL，返回会话与初始工作目录。
    pub fn open(host: &OpsHostSecret) -> crate::Result<(Self, String)> {
        ensure_password(host)?;
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut client = connect(host, deadline)?;
        let shell_id = client.create_shell(deadline).map_err(|e| e.into_devx(host))?;
        let encoded = base64::engine::general_purpose::STANDARD.encode(utf16le(TERM_REPL_SCRIPT));
        let cmdline = format!(
            "powershell -NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -EncodedCommand {encoded}"
        );
        let command_id = match client.start_command(&shell_id, &cmdline, deadline) {
            Ok(id) => id,
            Err(err) => {
                let _ = client.delete_shell(&shell_id, deadline);
                return Err(err.into_devx(host));
            }
        };
        let mut term = Self {
            client,
            shell_id,
            command_id,
            pending: Vec::new(),
        };
        let hard_deadline = Instant::now() + Duration::from_secs(20);
        let outcome = term.pump_until_prompt(Some(hard_deadline), &mut |_| {}, &mut || false);
        match outcome {
            Ok(TermPrompt::Prompt(cwd)) => Ok((term, cwd)),
            Ok(TermPrompt::Exited(code)) => Err(DevXError::new(
                ErrorCode::ConnConnectFailed,
                "WinRM 交互终端启动后立即退出",
            )
            .with_detail(format!("远端 PowerShell 退出码 {code}"))),
            Ok(TermPrompt::Interrupted) => Err(DevXError::new(
                ErrorCode::ConnConnectFailed,
                "WinRM 交互终端启动被中断",
            )),
            Err(msg) => {
                term.close();
                Err(DevXError::new(ErrorCode::ConnConnectFailed, "WinRM 交互终端启动失败").with_detail(msg))
            }
        }
    }

    /// 发送一行命令并读回输出，直到远端打印下一次提示符。
    pub fn run_line(
        &mut self,
        line: &str,
        on_output: &mut dyn FnMut(&[u8]),
        interrupted: &mut dyn FnMut() -> bool,
    ) -> std::result::Result<TermPrompt, String> {
        let payload = format!("{line}\n");
        let deadline = Instant::now() + Duration::from_secs(15);
        self.client
            .send_stdin_data(&self.shell_id, &self.command_id, &payload, false, deadline)
            .map_err(|e| e.text())?;
        self.pump_until_prompt(None, on_output, interrupted)
    }

    /// 向正在执行的命令发送 Ctrl+C（打断当前命令，不退出 REPL）
    pub fn send_ctrl_c(&mut self) {
        let _ = self
            .client
            .signal_ctrl_c(&self.shell_id, &self.command_id, Instant::now() + Duration::from_secs(3));
    }

    pub fn close(&mut self) {
        if self.shell_id.is_empty() {
            return;
        }
        let _ = self.client.delete_shell(&self.shell_id, Instant::now() + Duration::from_secs(2));
        self.shell_id.clear();
    }

    fn pump_until_prompt(
        &mut self,
        overall_deadline: Option<Instant>,
        on_output: &mut dyn FnMut(&[u8]),
        interrupted: &mut dyn FnMut() -> bool,
    ) -> std::result::Result<TermPrompt, String> {
        let mut ctrl_c_sent = false;
        loop {
            if let Some(dl) = overall_deadline {
                if Instant::now() >= dl {
                    return Err("等待远端 PowerShell 提示符超时".into());
                }
            }
            if interrupted() {
                let _ = self.client.signal_ctrl_c(
                    &self.shell_id,
                    &self.command_id,
                    Instant::now() + Duration::from_secs(3),
                );
                ctrl_c_sent = true;
            }
            // 单次 Receive 用短操作超时（约 2s）：无输出也能及时回到循环检查 Ctrl+C
            let recv_deadline = Instant::now() + Duration::from_secs(TERM_RECV_OP_SECS + 1);
            let pkt = self
                .client
                .receive_once(&self.shell_id, &self.command_id, recv_deadline)
                .map_err(|e| e.text())?;
            if pkt.timeout_fault {
                continue;
            }
            if let Some(reason) = pkt.fault {
                return Err(format!("接收 WinRM 输出失败：{reason}"));
            }
            for (name, bytes) in pkt.streams {
                if name == "stderr" {
                    on_output(&bytes);
                    continue;
                }
                self.pending.extend_from_slice(&bytes);
                if let Some(cwd) = drain_prompt(&mut self.pending, on_output) {
                    return Ok(TermPrompt::Prompt(cwd));
                }
            }
            if let Some(code) = pkt.done {
                if !self.pending.is_empty() {
                    on_output(&self.pending);
                    self.pending.clear();
                }
                return Ok(if ctrl_c_sent {
                    TermPrompt::Interrupted
                } else {
                    TermPrompt::Exited(code)
                });
            }
        }
    }
}

/// 从待解析输出里找提示符哨兵：把哨兵前的输出交给 `on_output`，返回其中的 cwd；
/// 暂时没凑齐完整哨兵时，只把确定不属于哨兵前缀的部分先吐出去。
fn drain_prompt(pending: &mut Vec<u8>, on_output: &mut dyn FnMut(&[u8])) -> Option<String> {
    if let Some(pos) = find_subslice(pending, TERM_PROMPT_PREFIX) {
        if pos > 0 {
            on_output(&pending[..pos]);
            pending.drain(..pos);
        }
        // pending 现在以哨兵前缀开头；等后面的结束符
        let start = TERM_PROMPT_PREFIX.len();
        let Some(rel) = pending[start..].iter().position(|b| *b == TERM_PROMPT_END) else {
            return None;
        };
        let end = start + rel;
        let cwd = String::from_utf8_lossy(&pending[start..end]).to_string();
        pending.drain(..end + 1);
        return Some(cwd);
    }
    let max_keep = pending.len().min(TERM_PROMPT_PREFIX.len() - 1);
    let mut keep = 0usize;
    for k in (1..=max_keep).rev() {
        if pending[pending.len() - k..] == TERM_PROMPT_PREFIX[..k] {
            keep = k;
            break;
        }
    }
    let flush = pending.len() - keep;
    if flush > 0 {
        on_output(&pending[..flush]);
        pending.drain(..flush);
    }
    None
}

fn find_subslice(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

fn decode_chunked(data: &[u8]) -> Option<(Vec<u8>, usize)> {
    let mut out = Vec::new();
    let mut pos = 0;
    loop {
        let line_end = find_subslice(&data[pos..], b"\r\n")? + pos;
        let size_line = std::str::from_utf8(&data[pos..line_end]).ok()?;
        let size_hex = size_line.split(';').next()?.trim();
        let size = usize::from_str_radix(size_hex, 16).ok()?;
        pos = line_end + 2;
        if size == 0 {
            // 尾部 CRLF（或 trailer）
            if data.len() >= pos + 2 && &data[pos..pos + 2] == b"\r\n" {
                return Some((out, pos + 2));
            }
            // 带 trailer：找到下一个空行
            let end = find_subslice(&data[pos..], b"\r\n\r\n")? + pos + 4;
            return Some((out, end));
        }
        if data.len() < pos + size + 2 {
            return None;
        }
        out.extend_from_slice(&data[pos..pos + size]);
        pos += size;
        if &data[pos..pos + 2] != b"\r\n" {
            return None;
        }
        pos += 2;
    }
}

fn decrypt_mime(resp: &HttpResponse, ntlm: &mut NtlmClient) -> std::result::Result<Vec<u8>, WinRmError> {
    let ctype = resp.header("content-type").unwrap_or("");
    if !ctype.to_ascii_lowercase().contains("application/http-spnego-session-encrypted") {
        return Ok(resp.body.clone());
    }
    let body = &resp.body;
    // OriginalContent: ... Length=NNN
    let marker = b"OriginalContent:";
    let mpos = find_subslice(body, marker)
        .ok_or_else(|| WinRmError::Proto("WinRM 加密响应缺少 OriginalContent 头".into()))?;
    let line_start = mpos;
    let line_end = find_subslice(&body[line_start..], b"\r\n")
        .map(|p| line_start + p)
        .unwrap_or(body.len());
    let line = String::from_utf8_lossy(&body[line_start..line_end]).to_string();
    let expected_len = line
        .split("Length=")
        .nth(1)
        .and_then(|s| s.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|s| s.parse::<usize>().ok())
        .ok_or_else(|| WinRmError::Proto(format!("WinRM 加密响应缺少 Length：{}", clip(&line, 160))))?;
    let oct = b"\tContent-Type: application/octet-stream\r\n";
    let pstart = find_subslice(body, oct)
        .map(|p| p + oct.len())
        .ok_or_else(|| WinRmError::Proto("WinRM 加密响应缺少 application/octet-stream".into()))?;
    let mut payload_end = body.len();
    let tail = b"--Encrypted Boundary--\r\n";
    if body.ends_with(tail) {
        payload_end -= tail.len();
    } else if body.ends_with(b"--Encrypted Boundary--") {
        payload_end -= b"--Encrypted Boundary--".len();
    }
    if pstart + 4 > payload_end {
        return Err(WinRmError::Proto("WinRM 加密响应长度不足".into()));
    }
    let payload = &body[pstart..payload_end];
    let sig_len = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]) as usize;
    if sig_len != 16 || payload.len() < 4 + sig_len {
        return Err(WinRmError::Proto(format!("WinRM 响应签名长度异常：{sig_len}")));
    }
    let sig = &payload[4..4 + sig_len];
    let cipher = &payload[4 + sig_len..];
    let mut plain = ntlm.unwrap(sig, cipher)?;
    if plain.len() != expected_len {
        return Err(WinRmError::Proto(format!(
            "WinRM 解密后长度不符（期望 {expected_len}，实际 {}）",
            plain.len()
        )));
    }
    // 去掉可能的尾部空格/换行
    while plain.last().is_some_and(|b| *b == 0 || *b == b'\r' || *b == b'\n') {
        plain.pop();
    }
    Ok(plain)
}

// ------------------------------------------------------------------ 小工具

fn op_timeout_secs(deadline: Instant) -> u64 {
    let remaining = deadline.saturating_duration_since(Instant::now()).as_secs();
    remaining.clamp(1, RECV_OP_TIMEOUT_SECS)
}

fn is_timeout_text(msg: &str) -> bool {
    msg.to_ascii_lowercase().contains("timeout")
}

fn is_op_timeout_fault(xml: &str) -> bool {
    xml.contains("2150858793")
}

fn extract_negotiate_token(header: &str) -> Option<&str> {
    // 可能是 "Negotiate <b64>" 或 "Negotiate"；也可能一个头里带多个方案
    for part in header.split(',') {
        let t = part.trim();
        if t.len() > 10 && t[..9].eq_ignore_ascii_case("negotiate") && t.as_bytes()[9].is_ascii_whitespace() {
            return Some(t[10..].trim());
        }
    }
    None
}

fn clip(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        out.push('…');
    }
    out
}

fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

fn pseudo_uuid() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let t = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let pid = std::process::id() as u64;
    let a = (t ^ (pid << 32) ^ n.wrapping_mul(0x9e37_79b9)) as u32;
    let b = ((t >> 32) ^ n) as u32;
    let c = pid as u16;
    let d = (n & 0xffff) as u16;
    let mixed = (t as u32) ^ (pid as u32).rotate_left(7) ^ (n as u32).wrapping_mul(2654435761);
    let e_bytes = [
        (mixed & 0xff) as u8,
        ((mixed >> 8) & 0xff) as u8,
        ((mixed >> 16) & 0xff) as u8,
        ((mixed >> 24) & 0xff) as u8,
        ((n >> 16) & 0xff) as u8,
        ((pid >> 8) & 0xff) as u8,
    ];
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:04x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        a,
        (b >> 16) as u16,
        (b & 0xffff) as u16,
        ((c & 0x0fff) | 0x4000),
        ((d & 0x3fff) | 0x8000),
        e_bytes[0],
        e_bytes[1],
        e_bytes[2],
        e_bytes[3],
        e_bytes[4],
        e_bytes[5]
    )
}

/// 遍历 XML 里指定本地名（忽略命名空间前缀）的元素 → (属性串, 内部文本)
fn elements(xml: &str, local: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while let Some(rel) = xml[pos..].find('<') {
        let start = pos + rel;
        let Some(gt_rel) = xml[start..].find('>') else { break };
        let end = start + gt_rel;
        let raw = &xml[start + 1..end];
        pos = end + 1;
        if raw.starts_with('/') || raw.starts_with('?') || raw.starts_with('!') {
            continue;
        }
        let self_close = raw.ends_with('/');
        let inner = if self_close { &raw[..raw.len() - 1] } else { raw };
        let mut parts = inner.splitn(2, |c: char| c.is_whitespace());
        let name = parts.next().unwrap_or("");
        let short = name.rsplit(':').next().unwrap_or(name);
        if short != local {
            continue;
        }
        let attrs = parts.next().unwrap_or("").trim().to_string();
        if self_close {
            out.push((attrs, String::new()));
            continue;
        }
        let cstart = end + 1;
        let mut p2 = cstart;
        let mut text_end = None;
        while let Some(r2) = xml[p2..].find("</") {
            let cs = p2 + r2;
            let Some(ce_rel) = xml[cs..].find('>') else { break };
            let ce = cs + ce_rel;
            let cname = xml[cs + 2..ce].trim();
            if cname.rsplit(':').next().unwrap_or(cname) == local {
                text_end = Some((cs, ce));
                break;
            }
            p2 = ce + 1;
        }
        match text_end {
            Some((cs, ce)) => {
                out.push((attrs, xml[cstart..cs].to_string()));
                pos = ce + 1;
            }
            None => break,
        }
    }
    out
}

fn find_tag_text(xml: &str, local: &str) -> Option<String> {
    elements(xml, local).into_iter().next().map(|(_, t)| t)
}

fn attr_value(attrs: &str, name: &str) -> Option<String> {
    let bytes = attrs.as_bytes();
    let n = name.as_bytes();
    let mut i = 0;
    while i + n.len() + 2 <= bytes.len() {
        if bytes[i..i + n.len()].eq_ignore_ascii_case(n)
            && (i == 0 || bytes[i - 1].is_ascii_whitespace())
            && bytes[i + n.len()] == b'='
        {
            let rest = attrs[i + n.len() + 1..].trim_start();
            let mut chars = rest.chars();
            if let Some(q) = chars.next() {
                if q == '"' || q == '\'' {
                    let rest = &rest[1..];
                    if let Some(end) = rest.find(q) {
                        return Some(rest[..end].to_string());
                    }
                }
            }
        }
        i += 1;
    }
    None
}

fn fault_reason(xml: &str) -> Option<String> {
    // WSManFault 的 Message 属性优先，其次 Reason/Text 文本
    for (attrs, _) in elements(xml, "WSManFault") {
        if let Some(m) = attr_value(&attrs, "Message") {
            if !m.trim().is_empty() {
                return Some(m);
            }
        }
    }
    for tag in ["Message", "Text"] {
        if let Some(t) = find_tag_text(xml, tag) {
            let t = t.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md4_matches_rfc1320() {
        let hex = |b: [u8; 16]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
        assert_eq!(hex(md4(b"")), "31d6cfe0d16ae931b73c59d7e0c089c0");
        assert_eq!(hex(md4(b"a")), "bde52cb31de33e46245e05fbdbd6fb24");
        assert_eq!(hex(md4(b"abc")), "a448017aaf21d8525fc10ae87aa6729d");
        assert_eq!(hex(md4(b"message digest")), "d9130a8164549fe818874806e1c7014b");
        assert_eq!(
            hex(md4(b"12345678901234567890123456789012345678901234567890123456789012345678901234567890")),
            "e33b4ddc9c38f2199c3e7b164fcc0536"
        );
    }

    #[test]
    fn nt_hash_known_vector() {
        // NT hash of "Password"
        let hex = |b: [u8; 16]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
        assert_eq!(hex(md4(&utf16le("Password"))), "a4f49c406510bdcab6824ee7c30fd852");
    }

    #[test]
    fn rc4_known_vector() {
        let mut r = Rc4::new(b"Key");
        let out = r.apply(b"Plaintext");
        assert_eq!(out, vec![0xBB, 0xF3, 0x16, 0xE8, 0xD9, 0x40, 0xAF, 0x0A, 0xD3]);
    }

    #[test]
    fn hmac_md5_known_vector() {
        // RFC 2202 test case 1
        let key = [0x0bu8; 16];
        let mac = hmac_md5(&key, b"Hi There");
        let hex: String = mac.iter().map(|x| format!("{x:02x}")).collect();
        assert_eq!(hex, "9294727a3638bb1c13f48ef8158bfc9d");
    }

    #[test]
    fn sec_buf_layout() {
        let b = sec_buf(0x18, 0x58);
        assert_eq!(b, [0x18, 0, 0x18, 0, 0x58, 0, 0, 0]);
    }

    #[test]
    fn xml_helpers() {
        let xml = r#"<s:Body><rsp:ReceiveResponse><rsp:Stream Name="stdout" CommandId="x">aGVsbG8=</rsp:Stream><rsp:CommandState CommandId="x" State="http://x/CommandState/Done"><rsp:ExitCode>0</rsp:ExitCode></rsp:CommandState></rsp:ReceiveResponse></s:Body>"#;
        let streams = elements(xml, "Stream");
        assert_eq!(streams.len(), 1);
        assert_eq!(attr_value(&streams[0].0, "Name").as_deref(), Some("stdout"));
        assert_eq!(streams[0].1, "aGVsbG8=");
        let states = elements(xml, "CommandState");
        assert_eq!(states.len(), 1);
        assert!(attr_value(&states[0].0, "State").unwrap().ends_with("CommandState/Done"));
        assert_eq!(find_tag_text(&states[0].1, "ExitCode").as_deref(), Some("0"));
    }

    #[test]
    fn extract_token_handles_multiple_schemes() {
        assert_eq!(
            extract_negotiate_token("Negotiate TlRMTVNTUAACAAAA"),
            Some("TlRMTVNTUAACAAAA")
        );
        assert_eq!(extract_negotiate_token("Kerberos, NTLM"), None);
    }

    #[test]
    #[ignore]
    fn live_winrm_exec() {
        // 手工验证：DEVX_WINRM_HOST / DEVX_WINRM_USER / DEVX_WINRM_PASS 指定目标 Windows 主机
        let host = std::env::var("DEVX_WINRM_HOST").expect("DEVX_WINRM_HOST");
        let user = std::env::var("DEVX_WINRM_USER").expect("DEVX_WINRM_USER");
        let pass = std::env::var("DEVX_WINRM_PASS").expect("DEVX_WINRM_PASS");
        let host = host.split_once(':').unwrap_or((&host, "3389"));
        let secret = OpsHostSecret {
            id: "test".into(),
            name: "test".into(),
            host: host.0.into(),
            port: host.1.parse().unwrap_or(3389),
            username: user,
            auth_type: "password".into(),
            password: pass,
            key_path: String::new(),
            passphrase: String::new(),
            os: "Windows".into(),
            connect_timeout_secs: 5,
            keepalive_secs: 0,
            compress: false,
            proxy_type: "none".into(),
            jump_host: String::new(),
            jump_port: 0,
            jump_user: String::new(),
            jump_auth_type: "password".into(),
            jump_password: String::new(),
            jump_key_path: String::new(),
            jump_passphrase: String::new(),
            rdp_options: serde_json::Value::Null,
        };
        let out = exec(&secret, "whoami; Write-Output 'devx-winrm-ok'", 30_000).expect("winrm exec");
        println!("exit={} stdout={} stderr={}", out.exit_code, out.stdout, out.stderr);
        assert_eq!(out.exit_code, 0);
        assert!(out.stdout.to_lowercase().contains("administrator"));
        assert!(out.stdout.contains("devx-winrm-ok"));
        // 中文编码 + 非零退出码透传 + 错误流归并
        let out2 = exec(&secret, "Write-Output '中文输出'; Write-Error 'bad thing'; exit 3", 30_000).expect("winrm exec 2");
        println!("exit={} stdout={} stderr={}", out2.exit_code, out2.stdout, out2.stderr);
        assert_eq!(out2.exit_code, 3);
        assert!(out2.stdout.contains("中文输出"));
        assert!(out2.stdout.contains("bad thing"));
    }
}
