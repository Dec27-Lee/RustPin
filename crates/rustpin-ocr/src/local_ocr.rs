use std::cmp::Ordering;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use rustpin_core::{CapturedFrame, PhysicalRect};

use crate::mmmojo_ocr::{
    find_v4_host_exe, platform_mojo_dll_name, recognize_image_native, resolve_native_launch,
    NativeLaunchSpec,
};
use crate::{OcrEngine, OcrError, OcrLine, OcrProviderKind, OcrResult};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Default)]
pub struct LocalOcrConfig {
    /// 本地 OCR 可执行文件路径（可指向任意兼容的本地客户端 OCR 组件）
    pub ocr_exe_path: Option<PathBuf>,
    /// 本地运行库目录
    pub runtime_dir: Option<PathBuf>,
    /// 可选自定义外部桥接命令路径（输入图像路径，stdout 输出纯文本或 JSON）
    pub bridge_exe: Option<PathBuf>,
}

/// 自动探测到的本机 OCR 组件路径结果。
#[derive(Debug, Clone, Default)]
pub struct DetectedLocalOcr {
    pub bridge_exe: Option<PathBuf>,
    pub ocr_exe_path: Option<PathBuf>,
    pub runtime_dir: Option<PathBuf>,
}

/// 扫描本机常见安装目录与注册表，自动发现并同代配对本地 OCR 组件、运行库目录及同目录桥接程序。
pub fn detect_local_ocr_paths() -> DetectedLocalOcr {
    let bridge_exe = detect_bridge_exe();
    let ocr_candidates = detect_ocr_candidates();
    let runtime_candidates = detect_runtime_candidates();
    let (ocr_exe_path, runtime_dir) = pick_best_ocr_pair(&ocr_candidates, &runtime_candidates);
    DetectedLocalOcr {
        bridge_exe,
        ocr_exe_path,
        runtime_dir,
    }
}

/// 按自然数字顺序比较两个路径字符串，确保 `[3.9.12.51] > [3.9.2.23]`、`70100 > 7079`。
pub(crate) fn natural_path_cmp(a: &Path, b: &Path) -> Ordering {
    natural_str_cmp(&a.to_string_lossy(), &b.to_string_lossy())
}

fn natural_str_cmp(a: &str, b: &str) -> Ordering {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let (mut i, mut j) = (0usize, 0usize);

    while i < ab.len() && j < bb.len() {
        if ab[i].is_ascii_digit() && bb[j].is_ascii_digit() {
            let i0 = i;
            while i < ab.len() && ab[i].is_ascii_digit() {
                i += 1;
            }
            let j0 = j;
            while j < bb.len() && bb[j].is_ascii_digit() {
                j += 1;
            }
            let da = &ab[i0..i];
            let db = &bb[j0..j];
            let ta = trim_leading_zeros(da);
            let tb = trim_leading_zeros(db);
            let ord = ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb));
            if ord != Ordering::Equal {
                return ord;
            }
            let raw_ord = da.len().cmp(&db.len());
            if raw_ord != Ordering::Equal {
                return raw_ord;
            }
        } else {
            let ord = ab[i].to_ascii_lowercase().cmp(&bb[j].to_ascii_lowercase());
            if ord != Ordering::Equal {
                return ord;
            }
            i += 1;
            j += 1;
        }
    }
    ab.len().cmp(&bb.len())
}

fn trim_leading_zeros(digits: &[u8]) -> &[u8] {
    let first_non_zero = digits
        .iter()
        .position(|&c| c != b'0')
        .unwrap_or(digits.len());
    &digits[first_non_zero..]
}

fn is_v4_ocr_component(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("dll"))
}

fn is_v3_ocr_component(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
}

fn is_v4_runtime_dir(dir: &Path) -> bool {
    if find_v4_host_exe(dir).is_some() {
        return true;
    }
    let lower = dir.to_string_lossy().to_ascii_lowercase();
    lower.contains("\\weixin\\") || lower.ends_with("\\weixin")
}

/// 优先返回同代且版本最新的有效配对（v4 `wxocr.dll` 配 4.x `Weixin` 目录，v3 `WeChatOCR.exe` 配 3.x `WeChat` 目录），
/// 彻底避免跨代错配引发子进程立即断开。
fn pick_best_ocr_pair(
    ocr_candidates: &[PathBuf],
    runtime_candidates: &[PathBuf],
) -> (Option<PathBuf>, Option<PathBuf>) {
    let mut v4_ocrs: Vec<&PathBuf> = ocr_candidates
        .iter()
        .filter(|p| is_v4_ocr_component(p))
        .collect();
    v4_ocrs.sort_by(|a, b| natural_path_cmp(a, b));

    let mut v3_ocrs: Vec<&PathBuf> = ocr_candidates
        .iter()
        .filter(|p| is_v3_ocr_component(p))
        .collect();
    v3_ocrs.sort_by(|a, b| natural_path_cmp(a, b));

    let mut v4_dirs: Vec<&PathBuf> = runtime_candidates
        .iter()
        .filter(|d| is_v4_runtime_dir(d))
        .collect();
    v4_dirs.sort_by(|a, b| natural_path_cmp(a, b));

    let mut v3_dirs: Vec<&PathBuf> = runtime_candidates
        .iter()
        .filter(|d| !is_v4_runtime_dir(d))
        .collect();
    v3_dirs.sort_by(|a, b| natural_path_cmp(a, b));

    // 1. 优先完整配对的微信 4.x（Weixin.exe + wxocr.dll）
    if let (Some(ocr), Some(dir)) = (v4_ocrs.last(), v4_dirs.last()) {
        return (Some((*ocr).clone()), Some((*dir).clone()));
    }
    // 2. 其次完整配对的微信 3.x（WeChatOCR.exe + [3.9.x.x]）
    if let (Some(ocr), Some(dir)) = (v3_ocrs.last(), v3_dirs.last()) {
        return (Some((*ocr).clone()), Some((*dir).clone()));
    }
    // 3. 若某一代运行库缺失但存在其它含 mmmojo 的目录，v3 组件也可尝试复用最新运行库目录
    if let Some(ocr) = v3_ocrs.last() {
        let mut all_dirs: Vec<&PathBuf> = runtime_candidates.iter().collect();
        all_dirs.sort_by(|a, b| natural_path_cmp(a, b));
        return (Some((*ocr).clone()), all_dirs.last().map(|d| (*d).clone()));
    }

    let mut all_ocrs: Vec<&PathBuf> = ocr_candidates.iter().collect();
    all_ocrs.sort_by(|a, b| natural_path_cmp(a, b));
    let mut all_dirs: Vec<&PathBuf> = runtime_candidates.iter().collect();
    all_dirs.sort_by(|a, b| natural_path_cmp(a, b));
    (
        all_ocrs.last().map(|p| (*p).clone()),
        all_dirs.last().map(|p| (*p).clone()),
    )
}

fn detect_bridge_exe() -> Option<PathBuf> {
    let names = [
        "local-ocr-bridge.exe",
        "ocr-bridge.exe",
        "wechat-ocr-cli.exe",
        "wcocr.exe",
    ];
    let mut dirs = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(p) = exe.parent() {
            dirs.push(p.to_path_buf());
        }
    }
    if let Ok(appdata) = std::env::var("APPDATA") {
        dirs.push(PathBuf::from(appdata).join("RustPin"));
    }
    for dir in dirs {
        for name in names {
            let cand = dir.join(name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

fn detect_ocr_candidates() -> Vec<PathBuf> {
    let targets = ["WeChatOCR.exe", "wxocr.dll"];
    let mut candidates: Vec<PathBuf> = Vec::new();

    for env_key in ["APPDATA", "LOCALAPPDATA"] {
        if let Ok(base_str) = std::env::var(env_key) {
            let base = PathBuf::from(&base_str).join("Tencent");
            // 3.x 插件目录与 4.x xwechat/radium 插件目录
            collect_matching_files(
                &base
                    .join("WeChat")
                    .join("XPlugin")
                    .join("Plugins")
                    .join("WeChatOCR"),
                &targets,
                4,
                &mut candidates,
            );
            collect_matching_files(&base.join("xwechat"), &targets, 8, &mut candidates);
        }
    }

    for root in install_root_candidates() {
        collect_matching_files(&root, &targets, 5, &mut candidates);
    }

    candidates
}

fn detect_runtime_candidates() -> Vec<PathBuf> {
    let mojo_name = platform_mojo_dll_name();
    let mut matches: Vec<PathBuf> = Vec::new();
    let mut push_unique = |p: PathBuf| {
        if !matches.contains(&p) {
            matches.push(p);
        }
    };
    for root in install_root_candidates() {
        if root.join(mojo_name).is_file() {
            push_unique(root.clone());
        }
        if let Ok(entries) = fs::read_dir(&root) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() && path.join(mojo_name).is_file() {
                    push_unique(path);
                }
            }
        }
    }
    matches
}

fn install_root_candidates() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for key in [
        r"HKCU\Software\Tencent\WeChat",
        r"HKCU\Software\Tencent\Weixin",
        r"HKLM\Software\Tencent\WeChat",
        r"HKLM\Software\WOW6432Node\Tencent\WeChat",
        r"HKLM\Software\Tencent\Weixin",
        r"HKLM\Software\WOW6432Node\Tencent\Weixin",
    ] {
        if let Some(p) = query_reg_install_path(key, "InstallPath") {
            if !roots.contains(&p) {
                roots.push(p);
            }
        }
    }
    for base in [
        r"C:\Program Files\Tencent\WeChat",
        r"C:\Program Files (x86)\Tencent\WeChat",
        r"C:\Program Files\Tencent\Weixin",
        r"D:\Program Files\Tencent\WeChat",
        r"D:\Program Files (x86)\Tencent\WeChat",
        r"D:\Program Files\Tencent\Weixin",
        r"D:\Tencent\WeChat",
        r"E:\Program Files\Tencent\WeChat",
        r"E:\Program Files (x86)\Tencent\WeChat",
        r"E:\Tencent\WeChat",
        r"F:\Program Files\Tencent\WeChat",
        r"F:\Tencent\WeChat",
    ] {
        let p = PathBuf::from(base);
        if p.is_dir() && !roots.contains(&p) {
            roots.push(p);
        }
    }
    roots
}

fn query_reg_install_path(key: &str, value: &str) -> Option<PathBuf> {
    let output = Command::new("reg")
        .args(["query", key, "/v", value])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines() {
        if let Some(idx) = line.find("REG_SZ") {
            let path_str = line[idx + "REG_SZ".len()..].trim();
            let p = PathBuf::from(path_str);
            if p.is_dir() {
                return Some(p);
            }
        }
    }
    None
}

fn collect_matching_files(dir: &Path, targets: &[&str], depth: usize, out: &mut Vec<PathBuf>) {
    if depth == 0 || !dir.is_dir() {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() {
            if path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| targets.iter().any(|t| n.eq_ignore_ascii_case(t)))
            {
                out.push(path);
            }
        } else if path.is_dir() {
            collect_matching_files(&path, targets, depth - 1, out);
        }
    }
}

/// 本地客户端 OCR 适配器：支持外部桥接 CLI 或直接调用兼容本地可执行组件。
pub struct LocalOcrEngine {
    config: LocalOcrConfig,
}

impl LocalOcrEngine {
    pub fn new(config: LocalOcrConfig) -> Self {
        Self { config }
    }

    pub fn config(&self) -> &LocalOcrConfig {
        &self.config
    }

    pub fn native_launch_spec(&self) -> Option<NativeLaunchSpec> {
        let ocr = self.config.ocr_exe_path.as_deref()?;
        let dir = self.config.runtime_dir.as_deref()?;
        resolve_native_launch(ocr, dir)
    }
}

impl OcrEngine for LocalOcrEngine {
    fn kind(&self) -> OcrProviderKind {
        OcrProviderKind::LocalOcr
    }

    fn name(&self) -> &'static str {
        "本地 OCR"
    }

    fn is_available(&self) -> bool {
        let has_bridge = self
            .config
            .bridge_exe
            .as_ref()
            .is_some_and(|p| is_runnable_cli(p));
        let has_native = self.native_launch_spec().is_some();
        let has_exe = self
            .config
            .ocr_exe_path
            .as_ref()
            .is_some_and(|p| is_runnable_cli(p) && !is_wechat_mojo_exe(p));
        has_bridge || has_native || has_exe
    }

    fn recognize(&self, frame: &CapturedFrame) -> Result<OcrResult, OcrError> {
        if !self.is_available() {
            return Err(OcrError::NotConfigured(
                "尚未配置可执行的本地 OCR 桥接程序或组件/运行库路径".into(),
            ));
        }

        let temp_png = write_temp_png(frame, "local_ocr")?;
        let exec_res = if let Some(bridge) = self
            .config
            .bridge_exe
            .as_ref()
            .filter(|p| is_runnable_cli(p))
        {
            let mut cmd = Command::new(bridge);
            cmd.arg(&temp_png);
            if let Some(exe) = self
                .config
                .ocr_exe_path
                .as_ref()
                .filter(|p| !p.as_os_str().is_empty())
            {
                cmd.arg(exe);
            }
            if let Some(dir) = self
                .config
                .runtime_dir
                .as_ref()
                .filter(|p| !p.as_os_str().is_empty())
            {
                cmd.arg(dir);
            }
            run_cli_ocr(cmd, "本地 OCR 桥接器")
        } else if let Some(spec) = self.native_launch_spec() {
            recognize_image_native(&spec, &temp_png, frame.width(), frame.height())
        } else if let Some(exe) = self
            .config
            .ocr_exe_path
            .as_ref()
            .filter(|p| is_runnable_cli(p))
        {
            if is_wechat_mojo_exe(exe) {
                Err(OcrError::NotConfigured(
                    "WeChatOCR.exe 需要配合包含 mmmojo_64.dll 的同代微信运行库目录，请检查「本地 OCR 运行库目录」配置".into(),
                ))
            } else {
                let mut cmd = Command::new(exe);
                cmd.arg(&temp_png);
                if let Some(dir) = self.config.runtime_dir.as_ref().filter(|p| p.is_dir()) {
                    cmd.current_dir(dir);
                }
                run_cli_ocr(cmd, "本地 OCR 组件")
            }
        } else {
            Err(OcrError::NotConfigured(
                "未找到可用的本地 OCR 直连组件或可执行文件".into(),
            ))
        };

        let _ = fs::remove_file(&temp_png);
        exec_res
    }
}

pub(crate) fn write_temp_png(frame: &CapturedFrame, prefix: &str) -> Result<PathBuf, OcrError> {
    let png_bytes = frame
        .encode_png()
        .map_err(|e| OcrError::Failed(format!("PNG 编码失败：{e}")))?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let path = std::env::temp_dir().join(format!("rustpin_{prefix}_{nanos}.png"));
    fs::write(&path, png_bytes).map_err(|e| OcrError::Failed(format!("写入临时图失败：{e}")))?;
    Ok(path)
}

pub(crate) fn run_cli_ocr(mut cmd: Command, label: &str) -> Result<OcrResult, OcrError> {
    let output = cmd
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| OcrError::Failed(format!("{label} 启动失败：{e}")))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let code = output.status.code().unwrap_or(-1);
        let detail = if stderr.is_empty() {
            format!("退出码 {code}")
        } else {
            stderr
        };
        return Err(OcrError::Failed(format!("{label} 执行失败：{detail}")));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(parse_cli_output(&stdout))
}

pub(crate) fn parse_cli_output(stdout: &str) -> OcrResult {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return OcrResult::default();
    }

    // 优先尝试解析 JSON 中的 `"text": "..."` 字段，否则按纯文本多行直接返回
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        let extracted = extract_json_string_fields(trimmed, "text");
        if !extracted.is_empty() {
            return lines_to_result(extracted);
        }
    }

    let lines = trimmed
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    lines_to_result(lines)
}

pub(crate) fn lines_to_result(lines: Vec<String>) -> OcrResult {
    OcrResult {
        lines: lines
            .into_iter()
            .map(|text| OcrLine {
                text,
                bounds: PhysicalRect::default(),
                words: Vec::new(),
            })
            .collect(),
    }
}

pub(crate) fn extract_json_string_fields(json: &str, key: &str) -> Vec<String> {
    let needle = format!("\"{key}\"");
    let mut results = Vec::new();
    let mut rest = json;
    while let Some(pos) = rest.find(&needle) {
        let after_key = &rest[pos + needle.len()..];
        let Some(colon) = after_key.find(':') else {
            break;
        };
        let after_colon = after_key[colon + 1..].trim_start();
        if let Some(after_quote) = after_colon.strip_prefix('"') {
            let (val, consumed) = unescape_json_str(after_quote);
            if !val.trim().is_empty() {
                results.push(val);
            }
            rest = &after_quote[consumed..];
        } else {
            rest = after_colon;
        }
    }
    results
}

pub(crate) fn unescape_json_str(s: &str) -> (String, usize) {
    let mut out = String::new();
    let mut chars = s.char_indices();
    while let Some((idx, ch)) = chars.next() {
        if ch == '"' {
            return (out, idx + 1);
        }
        if ch == '\\' {
            if let Some((_, esc)) = chars.next() {
                match esc {
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    '/' => out.push('/'),
                    'u' => {
                        let mut hex = String::with_capacity(4);
                        for _ in 0..4 {
                            if let Some((_, h)) = chars.next() {
                                hex.push(h);
                            }
                        }
                        if let Ok(code) = u32::from_str_radix(&hex, 16) {
                            if let Some(decoded) = char::from_u32(code) {
                                out.push(decoded);
                            }
                        }
                    }
                    other => out.push(other),
                }
            }
        } else {
            out.push(ch);
        }
    }
    (out, s.len())
}

/// 判断路径是否为微信 MMMojo 协议的 `WeChatOCR.exe`（不能直接当作普通 CLI 传入图片路径启动）。
fn is_wechat_mojo_exe(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("WeChatOCR.exe"))
}

/// 仅允许 `.exe` / `.bat` / `.cmd` 直接作为 CLI 启动，避免将 `wxocr.dll` 等动态库误当作可执行程序拉起（os error 193）。
fn is_runnable_cli(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("exe")
                || ext.eq_ignore_ascii_case("bat")
                || ext.eq_ignore_ascii_case("cmd")
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_path_cmp_orders_wechat_versions_numerically() {
        let v_392 = Path::new(r"C:\Program Files (x86)\Tencent\WeChat\[3.9.2.23]");
        let v_3912 = Path::new(r"C:\Program Files (x86)\Tencent\WeChat\[3.9.12.51]");
        assert_eq!(natural_path_cmp(v_392, v_3912), Ordering::Less);

        let p_7079 = Path::new(r"C:\Users\a\WeChatOCR\7079\extracted\WeChatOCR.exe");
        let p_70100 = Path::new(r"C:\Users\a\WeChatOCR\70100\extracted\WeChatOCR.exe");
        assert_eq!(natural_path_cmp(p_7079, p_70100), Ordering::Less);
    }

    #[test]
    fn pick_best_ocr_pair_avoids_cross_generation_v3_v4_mismatch() {
        // 同时残留 4.x wxocr.dll 与 3.9.2.23 运行库时，应配对同代 3.x WeChatOCR.exe 与 [3.9.12.51]/[3.9.2.23]，
        // 绝不把 wxocr.dll 错配给 3.x WeChat 目录。
        let ocrs = vec![
            PathBuf::from(
                r"C:\Users\u\AppData\Roaming\Tencent\WeChat\XPlugin\Plugins\WeChatOCR\7057\extracted\WeChatOCR.exe",
            ),
            PathBuf::from(
                r"C:\Users\u\AppData\Roaming\Tencent\xwechat\xplugin\plugins\WeChatOcr\7079\extracted\wxocr.dll",
            ),
        ];
        let dirs = vec![
            PathBuf::from(r"C:\Program Files (x86)\Tencent\WeChat\[3.9.2.23]"),
            PathBuf::from(r"C:\Program Files (x86)\Tencent\WeChat\[3.9.12.51]"),
        ];
        let (ocr, dir) = pick_best_ocr_pair(&ocrs, &dirs);
        assert_eq!(
            ocr.as_deref(),
            Some(Path::new(
                r"C:\Users\u\AppData\Roaming\Tencent\WeChat\XPlugin\Plugins\WeChatOCR\7057\extracted\WeChatOCR.exe"
            ))
        );
        assert_eq!(
            dir.as_deref(),
            Some(Path::new(
                r"C:\Program Files (x86)\Tencent\WeChat\[3.9.12.51]"
            ))
        );
    }
}
