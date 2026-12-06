//! 零第三方依赖更新检测模块：基于 Windows 原生 WinHTTP 请求 GitHub Releases 最新版本。

use std::ffi::c_void;

use windows::{
    Win32::Networking::WinHttp::{
        INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
        WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_QUERY_FLAG_NUMBER,
        WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen,
        WinHttpOpenRequest, WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData,
        WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts,
    },
    core::{PCWSTR, w},
};

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const REPO_URL: &str = "https://github.com/Quorafind/PinCrop";
pub const RELEASES_PAGE_URL: &str = "https://github.com/Quorafind/PinCrop/releases/latest";

const MAX_RESPONSE_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub version: String,
    pub tag: String,
    pub html_url: String,
    pub published_date: String,
    pub notes_preview: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum UpdateCheckState {
    #[default]
    Idle,
    Checking,
    UpToDate {
        latest: String,
    },
    UpdateAvailable(ReleaseInfo),
    Failed(String),
}

struct WinHttpHandle(*mut c_void);

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

/// 同步查询 GitHub Releases 最新版本（请在后台线程中调用）。
pub fn check_latest_release() -> UpdateCheckState {
    match fetch_latest_release_json() {
        Ok(json) => match parse_github_release_json(&json) {
            Some(info) => {
                if is_newer_version(APP_VERSION, &info.version) {
                    UpdateCheckState::UpdateAvailable(info)
                } else {
                    UpdateCheckState::UpToDate {
                        latest: info.version,
                    }
                }
            }
            None => UpdateCheckState::Failed("解析 GitHub Release 响应数据失败".to_string()),
        },
        Err(msg) => UpdateCheckState::Failed(msg),
    }
}

fn fetch_latest_release_json() -> Result<String, String> {
    let ua_wide: Vec<u16> = format!("PinCrop/{APP_VERSION}")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    let session_raw = unsafe {
        let h = WinHttpOpen(
            PCWSTR(ua_wide.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if h.is_null() {
            WinHttpOpen(
                PCWSTR(ua_wide.as_ptr()),
                WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        } else {
            h
        }
    };
    if session_raw.is_null() {
        return Err("初始化系统网络会话失败".to_string());
    }
    let session = WinHttpHandle(session_raw);

    unsafe {
        let _ = WinHttpSetTimeouts(session.0, 5_000, 6_000, 6_000, 8_000);
    }

    let connect_raw = unsafe {
        WinHttpConnect(
            session.0,
            w!("api.github.com"),
            INTERNET_DEFAULT_HTTPS_PORT,
            0,
        )
    };
    if connect_raw.is_null() {
        return Err("无法连接 api.github.com，请检查网络或代理设置".to_string());
    }
    let connect = WinHttpHandle(connect_raw);

    let request_raw = unsafe {
        WinHttpOpenRequest(
            connect.0,
            w!("GET"),
            w!("/repos/Quorafind/PinCrop/releases/latest"),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        )
    };
    if request_raw.is_null() {
        return Err("创建 HTTPS 请求失败".to_string());
    }
    let request = WinHttpHandle(request_raw);

    let headers: Vec<u16> = "Accept: application/vnd.github+json\r\nX-GitHub-Api-Version: 2022-11-28\r\n"
        .encode_utf16()
        .collect();

    unsafe {
        if WinHttpSendRequest(request.0, Some(&headers), None, 0, 0, 0).is_err() {
            return Err("请求 GitHub 更新接口失败，请检查网络连接".to_string());
        }
        if WinHttpReceiveResponse(request.0, std::ptr::null_mut()).is_err() {
            return Err("接收 GitHub 响应超时或连接中断".to_string());
        }
    }

    let mut status_code: u32 = 0;
    let mut status_len = std::mem::size_of::<u32>() as u32;
    let status_ok = unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status_code as *mut u32 as *mut c_void),
            &mut status_len,
            std::ptr::null_mut(),
        )
        .is_ok()
    };
    if status_ok && status_code != 200 {
        return Err(match status_code {
            403 | 429 => "GitHub API 访问频率受限，请稍后再试或直接前往 Releases 页面".to_string(),
            404 => "尚未找到已发布的 Release 版本".to_string(),
            code => format!("更新接口返回异常状态码 HTTP {code}"),
        });
    }

    let mut body = Vec::new();
    loop {
        let mut avail = 0u32;
        if unsafe { WinHttpQueryDataAvailable(request.0, &mut avail) }.is_err() {
            return Err("读取响应数据流失败".to_string());
        }
        if avail == 0 {
            break;
        }
        let to_read = (avail as usize).min(16 * 1024);
        if body.len() + to_read > MAX_RESPONSE_BYTES {
            break;
        }
        let mut chunk = vec![0u8; to_read];
        let mut read = 0u32;
        if unsafe {
            WinHttpReadData(
                request.0,
                chunk.as_mut_ptr() as *mut c_void,
                to_read as u32,
                &mut read,
            )
        }
        .is_err()
        {
            return Err("读取更新信息内容失败".to_string());
        }
        if read == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..read as usize]);
    }

    String::from_utf8(body).map_err(|_| "更新接口返回的不是有效 UTF-8 文本".to_string())
}

/// 比较两个语义化版本号（允许 `v` 前缀及 `-pre` 后缀），仅当 `latest > current` 时返回 `true`。
pub fn is_newer_version(current: &str, latest: &str) -> bool {
    let Some((c_num, c_pre)) = parse_semver(current) else {
        return false;
    };
    let Some((l_num, l_pre)) = parse_semver(latest) else {
        return false;
    };
    if l_num != c_num {
        return l_num > c_num;
    }
    // 同主次修订号时，正式版视为高于预发布版
    c_pre && !l_pre
}

fn parse_semver(raw: &str) -> Option<((u64, u64, u64), bool)> {
    let s = raw.trim().trim_start_matches(['v', 'V']);
    if s.is_empty() {
        return None;
    }
    let (core, is_pre) = match s.split_once('-') {
        Some((c, _)) => (c, true),
        None => (s, false),
    };
    let core = core.split_once('+').map(|(c, _)| c).unwrap_or(core);
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    Some(((major, minor, patch), is_pre))
}

/// 从 GitHub `/releases/latest` JSON 响应中提取核心字段（仅解析顶层键值，零第三方依赖）。
pub fn parse_github_release_json(raw: &str) -> Option<ReleaseInfo> {
    let tag = extract_top_level_json_string(raw, "tag_name")?;
    let version = tag.trim().trim_start_matches(['v', 'V']).to_string();
    if version.is_empty() {
        return None;
    }
    let html_url = extract_top_level_json_string(raw, "html_url")
        .filter(|u| u.starts_with("https://"))
        .unwrap_or_else(|| RELEASES_PAGE_URL.to_string());
    let published_date = extract_top_level_json_string(raw, "published_at")
        .map(|s| s.chars().take(10).collect::<String>())
        .unwrap_or_default();
    let body = extract_top_level_json_string(raw, "body").unwrap_or_default();
    let notes_preview = summarize_release_body(&body, 8);

    Some(ReleaseInfo {
        version,
        tag,
        html_url,
        published_date,
        notes_preview,
    })
}

fn summarize_release_body(body: &str, max_lines: usize) -> String {
    let mut lines = Vec::new();
    for raw in body.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with("```") || trimmed.starts_with("**Full Changelog**") {
            continue;
        }
        let clean = trimmed
            .trim_start_matches('#')
            .trim()
            .replace("**", "");
        if clean.is_empty() {
            continue;
        }
        lines.push(clean);
        if lines.len() >= max_lines {
            break;
        }
    }
    lines.join("\n")
}

/// 扫描 JSON 顶层对象，提取指定键的字符串值（自动跳过嵌套数组与子对象，避免误命中 `assets[].name` 等字段）。
fn extract_top_level_json_string(raw: &str, target_key: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    let skip_ws = |pos: &mut usize| {
        while *pos < bytes.len() && bytes[*pos].is_ascii_whitespace() {
            *pos += 1;
        }
    };
    skip_ws(&mut i);
    if bytes.get(i) != Some(&b'{') {
        return None;
    }
    i += 1;

    loop {
        skip_ws(&mut i);
        if bytes.get(i) == Some(&b'}') || i >= bytes.len() {
            return None;
        }
        let key = parse_json_string(bytes, &mut i)?;
        skip_ws(&mut i);
        if bytes.get(i) != Some(&b':') {
            return None;
        }
        i += 1;
        skip_ws(&mut i);
        if key == target_key {
            return if bytes.get(i) == Some(&b'"') {
                parse_json_string(bytes, &mut i)
            } else {
                None
            };
        }
        skip_json_value(bytes, &mut i)?;
        skip_ws(&mut i);
        match bytes.get(i) {
            Some(&b',') => i += 1,
            Some(&b'}') => return None,
            _ => return None,
        }
    }
}

fn parse_json_string(bytes: &[u8], pos: &mut usize) -> Option<String> {
    if bytes.get(*pos) != Some(&b'"') {
        return None;
    }
    *pos += 1;
    let mut out = String::new();
    while *pos < bytes.len() {
        let b = bytes[*pos];
        if b == b'"' {
            *pos += 1;
            return Some(out);
        }
        if b == b'\\' {
            *pos += 1;
            let esc = *bytes.get(*pos)?;
            *pos += 1;
            match esc {
                b'"' => out.push('"'),
                b'\\' => out.push('\\'),
                b'/' => out.push('/'),
                b'n' => out.push('\n'),
                b'r' => out.push('\r'),
                b't' => out.push('\t'),
                b'b' => out.push('\u{0008}'),
                b'f' => out.push('\u{000C}'),
                b'u' => {
                    let hex = std::str::from_utf8(bytes.get(*pos..*pos + 4)?).ok()?;
                    let code = u16::from_str_radix(hex, 16).ok()?;
                    *pos += 4;
                    if (0xD800..=0xDBFF).contains(&code)
                        && bytes.get(*pos..*pos + 2) == Some(b"\\u")
                    {
                        let hex2 = std::str::from_utf8(bytes.get(*pos + 2..*pos + 6)?).ok()?;
                        let low = u16::from_str_radix(hex2, 16).ok()?;
                        *pos += 6;
                        out.push_str(&String::from_utf16_lossy(&[code, low]));
                    } else if let Some(ch) = char::from_u32(code as u32) {
                        out.push(ch);
                    }
                }
                _ => return None,
            }
        } else {
            let rest = std::str::from_utf8(&bytes[*pos..]).ok()?;
            let ch = rest.chars().next()?;
            out.push(ch);
            *pos += ch.len_utf8();
        }
    }
    None
}

fn skip_json_value(bytes: &[u8], pos: &mut usize) -> Option<()> {
    while *pos < bytes.len() && bytes[*pos].is_ascii_whitespace() {
        *pos += 1;
    }
    match *bytes.get(*pos)? {
        b'"' => {
            let _ = parse_json_string(bytes, pos)?;
            Some(())
        }
        b'{' | b'[' => {
            let mut depth = 0usize;
            while *pos < bytes.len() {
                match bytes[*pos] {
                    b'"' => {
                        let _ = parse_json_string(bytes, pos)?;
                    }
                    b'{' | b'[' => {
                        depth += 1;
                        *pos += 1;
                    }
                    b'}' | b']' => {
                        depth = depth.saturating_sub(1);
                        *pos += 1;
                        if depth == 0 {
                            return Some(());
                        }
                    }
                    _ => *pos += 1,
                }
            }
            None
        }
        _ => {
            while *pos < bytes.len()
                && !matches!(bytes[*pos], b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n')
            {
                *pos += 1;
            }
            Some(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_handles_prefixes_prereleases_and_multidigit() {
        assert!(is_newer_version("0.2.0", "0.2.1"));
        assert!(is_newer_version("0.2.0", "v0.3.0"));
        assert!(is_newer_version("0.2.0", "v0.10.0"));
        assert!(is_newer_version("0.2.0", "1.0.0"));
        assert!(is_newer_version("0.2.0-beta.1", "0.2.0"));
        assert!(!is_newer_version("0.2.0", "0.2.0"));
        assert!(!is_newer_version("0.2.0", "v0.1.9"));
        assert!(!is_newer_version("0.2.0", "0.2.0-rc.1"));
    }

    #[test]
    fn github_release_json_parser_ignores_nested_fields() {
        let raw = r###"{
            "author": { "html_url": "https://github.com/someone" },
            "assets": [ { "name": "v9.9.9", "browser_download_url": "https://example.com" } ],
            "tag_name": "v0.3.0",
            "html_url": "https://github.com/Quorafind/PinCrop/releases/tag/v0.3.0",
            "published_at": "2026-12-08T10:20:30Z",
            "body": "## 更新内容\n- **活跃浮窗** 新增实景视图\n- 新增设置弹窗与检测更新\n**Full Changelog**: https://github.com/..."
        }"###;
        let info = parse_github_release_json(raw).expect("parse release");
        assert_eq!(info.tag, "v0.3.0");
        assert_eq!(info.version, "0.3.0");
        assert_eq!(
            info.html_url,
            "https://github.com/Quorafind/PinCrop/releases/tag/v0.3.0"
        );
        assert_eq!(info.published_date, "2026-12-08");
        assert!(info.notes_preview.contains("活跃浮窗 新增实景视图"));
        assert!(!info.notes_preview.contains("Full Changelog"));
    }
}
