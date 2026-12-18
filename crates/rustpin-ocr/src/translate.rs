use thiserror::Error;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Networking::WinHttp::{
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetTimeouts, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
    WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_FLAG_SECURE, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_STATUS_CODE,
};

use crate::ai_ocr::{
    build_text_request_body, extract_error_message, is_local_endpoint, normalize_endpoint,
    parse_ai_response_content, winhttp_post_json, AiApiProtocol,
};
use crate::{OcrError, OcrLine, OcrManager, OcrResult};
use rustpin_core::CapturedFrame;

#[derive(Debug, Error)]
pub enum TranslateError {
    #[error("OCR 识别失败：{0}")]
    Ocr(#[from] OcrError),
    #[error("翻译引擎尚未配置：{0}")]
    NotConfigured(String),
    #[error("翻译请求失败：{0}")]
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslateRequest {
    pub text: String,
    /// 源语言（如 `"auto"`、`"en"`、`"zh-CN"`）
    pub source_lang: String,
    /// 目标语言（如 `"zh-CN"`、`"en"`）
    pub target_lang: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslateLine {
    pub original: OcrLine,
    pub translated: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TranslateResult {
    pub source_text: String,
    pub translated_text: String,
    pub lines: Vec<TranslateLine>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranslatorKind {
    /// 免 Key 在线翻译（通过 Windows 原生 WinHTTP 自动走系统代理）
    FreeWeb,
    /// OpenAI 兼容大模型翻译（支持 DeepSeek / OpenAI / 本地 Ollama 等）
    AiChat,
    /// 自定义外部翻译接口
    CustomEndpoint,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiTranslatorConfig {
    pub protocol: AiApiProtocol,
    pub endpoint: String,
    pub api_key: String,
    pub model: String,
}

impl Default for AiTranslatorConfig {
    fn default() -> Self {
        Self {
            protocol: AiApiProtocol::OpenAi,
            endpoint: String::new(),
            api_key: String::new(),
            model: String::new(),
        }
    }
}

/// 翻译引擎选择，与 OCR 引擎完全解耦。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TranslateEngineKind {
    /// 自动：AI 已配置时优先 AI，否则使用免 Key 在线翻译。
    #[default]
    Auto,
    /// 仅使用 AI 文本翻译。
    Ai,
    /// 仅使用免 Key 在线翻译。
    Free,
}

/// 免 Key 在线翻译渠道（均无需 API Key）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FreeTranslateChannel {
    /// Microsoft Edge 浏览器翻译端点，国内通常可直连。
    #[default]
    Bing,
    /// Google gtx 匿名端点，部分网络会被限流。
    Google,
}

impl FreeTranslateChannel {
    pub fn from_key(key: &str) -> Self {
        match key {
            "google" => Self::Google,
            _ => Self::Bing,
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Bing => "Bing",
            Self::Google => "Google",
        }
    }

    /// 首选渠道在前，另一渠道作为失败回退。
    const fn fallback_order(self) -> [Self; 2] {
        match self {
            Self::Bing => [Self::Bing, Self::Google],
            Self::Google => [Self::Google, Self::Bing],
        }
    }
}

/// 翻译运行时配置（独立于 OCR 引擎）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslateConfig {
    pub engine: TranslateEngineKind,
    pub ai: AiTranslatorConfig,
    /// 目标语言：`auto` 或 `zh-CN` / `en` / `ja` / `ko` 等。
    pub target_lang: String,
    /// 免 Key 在线翻译的首选渠道，失败时自动切换到另一渠道。
    pub free_priority: FreeTranslateChannel,
}

impl Default for TranslateConfig {
    fn default() -> Self {
        Self {
            engine: TranslateEngineKind::Auto,
            ai: AiTranslatorConfig::default(),
            target_lang: "auto".into(),
            free_priority: FreeTranslateChannel::default(),
        }
    }
}

/// 统一翻译引擎抽象接口，支持在截图翻译流程中自由替换后端。
pub trait Translator: Send + Sync {
    fn kind(&self) -> TranslatorKind;
    fn name(&self) -> &'static str;
    fn is_available(&self) -> bool;
    fn translate(&self, req: &TranslateRequest) -> Result<String, TranslateError>;

    /// 按段落翻译；默认逐段调用 `translate`，保证译文与原段落一一对应。
    fn translate_paragraphs(
        &self,
        paragraphs: &[String],
        source_lang: &str,
        target_lang: &str,
    ) -> Result<Vec<String>, TranslateError> {
        paragraphs
            .iter()
            .map(|text| {
                self.translate(&TranslateRequest {
                    text: text.clone(),
                    source_lang: source_lang.into(),
                    target_lang: target_lang.into(),
                })
            })
            .collect()
    }
}

pub struct AiTranslator {
    config: AiTranslatorConfig,
}

impl AiTranslator {
    pub fn new(config: AiTranslatorConfig) -> Self {
        Self { config }
    }

    pub fn config(&self) -> &AiTranslatorConfig {
        &self.config
    }

    /// 发送一条文本请求并从响应中提取译文。
    fn request_text(&self, prompt: &str) -> Result<String, TranslateError> {
        let endpoint = normalize_endpoint(self.config.protocol, self.config.endpoint.trim());
        let body =
            build_text_request_body(self.config.protocol, self.config.model.trim(), prompt, None);
        let (status, resp) = winhttp_post_json(
            self.config.protocol,
            &endpoint,
            self.config.api_key.trim(),
            body.as_bytes(),
        )
        .map_err(|e| TranslateError::Failed(e.to_string()))?;
        if !(200..300).contains(&status) {
            let detail = extract_error_message(&resp).unwrap_or_else(|| format!("HTTP {status}"));
            return Err(TranslateError::Failed(format!("AI 翻译请求失败：{detail}")));
        }
        parse_ai_response_content(self.config.protocol, &resp)
            .ok_or_else(|| TranslateError::Failed("未能从 AI 响应中解析出译文".into()))
    }
}

impl Translator for AiTranslator {
    fn kind(&self) -> TranslatorKind {
        TranslatorKind::AiChat
    }

    fn name(&self) -> &'static str {
        "AI 模型翻译"
    }

    fn is_available(&self) -> bool {
        let ep = self.config.endpoint.trim();
        let model = self.config.model.trim();
        if ep.is_empty() || model.is_empty() {
            return false;
        }
        self.config.protocol == AiApiProtocol::Ollama
            || is_local_endpoint(ep)
            || !self.config.api_key.trim().is_empty()
    }

    fn translate(&self, req: &TranslateRequest) -> Result<String, TranslateError> {
        if !self.is_available() {
            return Err(TranslateError::NotConfigured(
                "尚未配置 AI 翻译的 Endpoint / API Key / Model".into(),
            ));
        }
        if req.text.trim().is_empty() {
            return Ok(String::new());
        }
        let target = if req.target_lang.is_empty() || req.target_lang == "auto" {
            auto_target_lang(&req.text)
        } else {
            req.target_lang.as_str()
        };
        let prompt = format!(
            "将以下内容准确翻译为{}，严格保持原有行数与换行结构，仅输出译文，不要解释：\n\n{}",
            target_desc(target),
            req.text
        );
        self.request_text(&prompt)
    }

    /// AI 翻译优先一次性提交全部段落（保持段落数量并用空行分隔），
    /// 模型未严格遵守时回退逐段翻译，确保原位覆盖的段落对应关系。
    fn translate_paragraphs(
        &self,
        paragraphs: &[String],
        _source_lang: &str,
        target_lang: &str,
    ) -> Result<Vec<String>, TranslateError> {
        if paragraphs.is_empty() {
            return Ok(Vec::new());
        }
        if !self.is_available() {
            return Err(TranslateError::NotConfigured(
                "尚未配置 AI 翻译的 Endpoint / API Key / Model".into(),
            ));
        }
        let joined = paragraphs
            .iter()
            .map(|text| text.trim())
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        if joined.is_empty() {
            return Ok(vec![String::new(); paragraphs.len()]);
        }
        let target = if target_lang.is_empty() || target_lang == "auto" {
            auto_target_lang(&joined)
        } else {
            target_lang
        };
        let prompt = format!(
            "将以下内容准确翻译为{}。保持原文的段落数量和顺序，每个段落之间用一个空行分隔；\
             仅输出译文，不要解释，不要添加任何标记：\n\n{joined}",
            target_desc(target)
        );
        let content = self.request_text(&prompt)?;
        let parts = split_translated_paragraphs(&content);
        if parts.len() == paragraphs.len() {
            return Ok(parts);
        }
        paragraphs
            .iter()
            .map(|text| {
                self.translate(&TranslateRequest {
                    text: text.clone(),
                    source_lang: "auto".into(),
                    target_lang: target_lang.into(),
                })
            })
            .collect()
    }
}

/// 根据原文语言自动决定目标语言：中文占比高则译为英文，否则译为简体中文。
pub fn auto_target_lang(text: &str) -> &'static str {
    let mut total = 0usize;
    let mut cjk = 0usize;
    for ch in text.chars() {
        if !ch.is_whitespace() {
            total += 1;
            if ('\u{4E00}'..='\u{9FFF}').contains(&ch) {
                cjk += 1;
            }
        }
    }
    if total > 0 && cjk * 4 >= total {
        "en"
    } else {
        "zh-CN"
    }
}

/// 目标语言的中文描述，用于翻译提示词。
fn target_desc(lang: &str) -> &str {
    match lang {
        "zh-CN" | "zh" => "简体中文",
        "en" => "英文",
        "ja" => "日文",
        "ko" => "韩文",
        other => other,
    }
}

/// 按空行把翻译结果切分为段落，并清理模型可能包裹的 Markdown 代码块。
pub fn split_translated_paragraphs(text: &str) -> Vec<String> {
    let text = strip_code_fence(text);
    let mut parts: Vec<String> = Vec::new();
    let mut current = String::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            if !current.trim().is_empty() {
                parts.push(current.trim().to_string());
                current.clear();
            }
        } else {
            if !current.is_empty() {
                current.push('\n');
            }
            current.push_str(line.trim_end());
        }
    }
    if !current.trim().is_empty() {
        parts.push(current.trim().to_string());
    }
    parts
}

fn strip_code_fence(text: &str) -> String {
    let trimmed = text.trim();
    if !trimmed.starts_with("```") {
        return trimmed.to_string();
    }
    let lines: Vec<&str> = trimmed.lines().collect();
    let mut start = 0;
    let mut end = lines.len();
    if lines
        .first()
        .is_some_and(|line| line.trim_start().starts_with("```"))
    {
        start = 1;
    }
    if end > start && lines.last().is_some_and(|line| line.trim() == "```") {
        end -= 1;
    }
    lines[start..end].join("\n")
}

/// 免 Key 在线翻译实现（基于 WinHTTP，零外部依赖并自动继承系统代理）。
#[derive(Debug, Default, Clone)]
pub struct FreeWebTranslator {
    priority: FreeTranslateChannel,
}

impl FreeWebTranslator {
    pub const fn new(priority: FreeTranslateChannel) -> Self {
        Self { priority }
    }
}

impl Translator for FreeWebTranslator {
    fn kind(&self) -> TranslatorKind {
        TranslatorKind::FreeWeb
    }

    fn name(&self) -> &'static str {
        "在线免 Key 翻译"
    }

    fn is_available(&self) -> bool {
        true
    }

    fn translate(&self, req: &TranslateRequest) -> Result<String, TranslateError> {
        if req.text.trim().is_empty() {
            return Ok(String::new());
        }
        let target = if req.target_lang.is_empty() || req.target_lang == "auto" {
            auto_target_lang(&req.text)
        } else {
            req.target_lang.as_str()
        };
        let mut failures = Vec::with_capacity(2);
        for channel in self.priority.fallback_order() {
            let result = match channel {
                FreeTranslateChannel::Bing => bing_translate(req, target),
                FreeTranslateChannel::Google => google_translate(req, target),
            };
            match result {
                Ok(text) if !text.trim().is_empty() => return Ok(text),
                Ok(_) => failures.push(format!("{}：返回空译文", channel.label())),
                Err(e) => failures.push(format!("{}：{e}", channel.label())),
            }
        }
        Err(TranslateError::Failed(format!(
            "免 Key 在线翻译全部渠道均失败（{}）",
            failures.join("；")
        )))
    }
}

fn google_translate(req: &TranslateRequest, target: &str) -> Result<String, TranslateError> {
    let path = format!(
        "/translate_a/single?client=gtx&sl={}&tl={}&dt=t&q={}",
        url_encode(&req.source_lang),
        url_encode(target),
        url_encode(&req.text)
    );
    let body = winhttp_get("translate.googleapis.com", &path)?;
    parse_gtx_response(&body)
        .ok_or_else(|| TranslateError::Failed("返回了非预期内容（可能被限流或代理拦截）".into()))
}

fn bing_translate(req: &TranslateRequest, target: &str) -> Result<String, TranslateError> {
    let mut path = format!(
        "/translate/translatetext?to={}&isEnterpriseClient=false",
        bing_language(target)
    );
    if !req.source_lang.is_empty() && req.source_lang != "auto" {
        path.push_str("&from=");
        path.push_str(&url_encode(&req.source_lang));
    }
    let body = format!("[\"{}\"]", json_escape(&req.text));
    let (status, response) = winhttp_post("edge.microsoft.com", &path, &body)?;
    if !(200..300).contains(&status) {
        let hint = if matches!(status, 403 | 429) {
            "请求被服务端限流"
        } else {
            "服务返回异常"
        };
        return Err(TranslateError::Failed(format!("HTTP {status}：{hint}")));
    }
    parse_bing_response(&response)
        .ok_or_else(|| TranslateError::Failed("返回了非预期内容（可能被限流或代理拦截）".into()))
}

/// 将简体/繁体中文标签映射为 Bing 端点要求的 `zh-Hans` / `zh-Hant`。
fn bing_language(tag: &str) -> String {
    match tag.to_ascii_lowercase().as_str() {
        "zh" | "zh-cn" | "zh-sg" | "zh-hans" => "zh-Hans".into(),
        "zh-tw" | "zh-hk" | "zh-mo" | "zh-hant" => "zh-Hant".into(),
        _ => tag.to_string(),
    }
}

/// 将文本编码为 JSON 字符串内容（不含外层引号）。
fn json_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// 从 `[{"translations":[{"text":"译文",...}]}]` 中提取第一条译文。
fn parse_bing_response(json: &str) -> Option<String> {
    let bytes = json.as_bytes();
    let marker = json.find("\"translations\"")?;
    let mut i = marker + "\"translations\"".len();
    let key = json[i..].find("\"text\"")?;
    i += key + "\"text\"".len();
    while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b':') {
        i += 1;
    }
    read_json_string(bytes, &mut i)
}

fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push('%');
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0F) as usize] as char);
            }
        }
    }
    out
}

const HEX: &[u8; 16] = b"0123456789ABCDEF";

fn winhttp_get(host: &str, path: &str) -> Result<String, TranslateError> {
    unsafe {
        let session = WinHttpOpen(
            w!("RustPin/1.0"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if session.is_null() {
            return Err(TranslateError::Failed("初始化 WinHTTP 会话失败".into()));
        }
        // 免费接口偶发限流或代理超时，显式设置短超时避免翻译线程长时间挂起。
        let _ = WinHttpSetTimeouts(session, 8_000, 8_000, 10_000, 20_000);

        let host_w = HSTRING::from(host);
        let connect = WinHttpConnect(session, &host_w, 443, 0);
        if connect.is_null() {
            let _ = WinHttpCloseHandle(session);
            return Err(TranslateError::Failed("连接翻译服务失败".into()));
        }

        let path_w = HSTRING::from(path);
        let request = WinHttpOpenRequest(
            connect,
            w!("GET"),
            &path_w,
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        );
        if request.is_null() {
            let _ = WinHttpCloseHandle(connect);
            let _ = WinHttpCloseHandle(session);
            return Err(TranslateError::Failed("创建 HTTP 请求失败".into()));
        }

        let send_ok = WinHttpSendRequest(request, None, None, 0, 0, 0).is_ok()
            && WinHttpReceiveResponse(request, std::ptr::null_mut()).is_ok();
        if !send_ok {
            let _ = WinHttpCloseHandle(request);
            let _ = WinHttpCloseHandle(connect);
            let _ = WinHttpCloseHandle(session);
            return Err(TranslateError::Failed(
                "网络请求失败，请检查网络连接或代理设置".into(),
            ));
        }

        let mut status_code: u32 = 0;
        let mut status_size = std::mem::size_of::<u32>() as u32;
        let _ = WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status_code as *mut u32).cast()),
            &mut status_size,
            std::ptr::null_mut(),
        );

        let mut bytes = Vec::new();
        loop {
            let mut avail = 0u32;
            if WinHttpQueryDataAvailable(request, &mut avail).is_err() || avail == 0 {
                break;
            }
            let mut buf = vec![0u8; avail as usize];
            let mut read = 0u32;
            if WinHttpReadData(request, buf.as_mut_ptr().cast(), avail, &mut read).is_err()
                || read == 0
            {
                break;
            }
            bytes.extend_from_slice(&buf[..read as usize]);
        }

        let _ = WinHttpCloseHandle(request);
        let _ = WinHttpCloseHandle(connect);
        let _ = WinHttpCloseHandle(session);

        if status_code != 0 && !(200..300).contains(&status_code) {
            let snippet: String = String::from_utf8_lossy(&bytes)
                .chars()
                .filter(|ch| !ch.is_control())
                .take(96)
                .collect();
            let hint = if matches!(status_code, 301 | 302 | 307 | 308 | 403 | 429) {
                "在线免 Key 翻译被服务端限流，请配置 AI 翻译后重试"
            } else {
                "在线翻译服务返回异常，请检查网络代理或改用 AI 翻译"
            };
            return Err(TranslateError::Failed(if snippet.is_empty() {
                format!("HTTP {status_code}：{hint}")
            } else {
                format!("HTTP {status_code}：{hint}（{snippet}）")
            }));
        }

        String::from_utf8(bytes).map_err(|e| TranslateError::Failed(format!("响应编码无效: {e}")))
    }
}

/// 发送 JSON POST 请求（返回 HTTP 状态码与响应正文）。
fn winhttp_post(host: &str, path: &str, body: &str) -> Result<(u32, String), TranslateError> {
    unsafe {
        let session = WinHttpOpen(
            w!("RustPin/1.0"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if session.is_null() {
            return Err(TranslateError::Failed("初始化 WinHTTP 会话失败".into()));
        }
        let _ = WinHttpSetTimeouts(session, 8_000, 8_000, 10_000, 20_000);

        let host_w = HSTRING::from(host);
        let connect = WinHttpConnect(session, &host_w, 443, 0);
        if connect.is_null() {
            let _ = WinHttpCloseHandle(session);
            return Err(TranslateError::Failed("连接翻译服务失败".into()));
        }

        let path_w = HSTRING::from(path);
        let request = WinHttpOpenRequest(
            connect,
            w!("POST"),
            &path_w,
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        );
        if request.is_null() {
            let _ = WinHttpCloseHandle(connect);
            let _ = WinHttpCloseHandle(session);
            return Err(TranslateError::Failed("创建 HTTP 请求失败".into()));
        }

        let headers =
            HSTRING::from("Content-Type: application/json\r\nAccept: application/json\r\n");
        let _ = WinHttpAddRequestHeaders(request, headers.as_wide(), WINHTTP_ADDREQ_FLAG_ADD);

        let bytes = body.as_bytes();
        let send_ok = WinHttpSendRequest(
            request,
            None,
            Some(bytes.as_ptr() as *const _),
            bytes.len() as u32,
            bytes.len() as u32,
            0,
        )
        .is_ok()
            && WinHttpReceiveResponse(request, std::ptr::null_mut()).is_ok();
        if !send_ok {
            let _ = WinHttpCloseHandle(request);
            let _ = WinHttpCloseHandle(connect);
            let _ = WinHttpCloseHandle(session);
            return Err(TranslateError::Failed(
                "网络请求失败，请检查网络连接或代理设置".into(),
            ));
        }

        let mut status_code: u32 = 0;
        let mut status_size = std::mem::size_of::<u32>() as u32;
        let _ = WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status_code as *mut u32).cast()),
            &mut status_size,
            std::ptr::null_mut(),
        );

        let mut response = Vec::new();
        loop {
            let mut avail = 0u32;
            if WinHttpQueryDataAvailable(request, &mut avail).is_err() || avail == 0 {
                break;
            }
            let mut buf = vec![0u8; avail as usize];
            let mut read = 0u32;
            if WinHttpReadData(request, buf.as_mut_ptr().cast(), avail, &mut read).is_err()
                || read == 0
            {
                break;
            }
            response.extend_from_slice(&buf[..read as usize]);
        }

        let _ = WinHttpCloseHandle(request);
        let _ = WinHttpCloseHandle(connect);
        let _ = WinHttpCloseHandle(session);

        let text = String::from_utf8(response)
            .map_err(|e| TranslateError::Failed(format!("响应编码无效: {e}")))?;
        Ok((status_code, text))
    }
}

/// 读取 JSON 字符串值：`bytes[*idx]` 指向起始引号，返回解码内容并把游标移到结尾引号之后。
fn read_json_string(bytes: &[u8], idx: &mut usize) -> Option<String> {
    while *idx < bytes.len() && bytes[*idx].is_ascii_whitespace() {
        *idx += 1;
    }
    if bytes.get(*idx) != Some(&b'"') {
        return None;
    }
    *idx += 1;
    let mut s = String::new();
    while *idx < bytes.len() {
        let b = bytes[*idx];
        *idx += 1;
        if b == b'"' {
            return Some(s);
        }
        if b == b'\\' && *idx < bytes.len() {
            let esc = bytes[*idx];
            *idx += 1;
            match esc {
                b'"' => s.push('"'),
                b'\\' => s.push('\\'),
                b'/' => s.push('/'),
                b'n' => s.push('\n'),
                b'r' => s.push('\r'),
                b't' => s.push('\t'),
                b'u' if *idx + 4 <= bytes.len() => {
                    let hex = std::str::from_utf8(&bytes[*idx..*idx + 4]).ok()?;
                    if let Ok(code) = u32::from_str_radix(hex, 16) {
                        if let Some(ch) = char::from_u32(code) {
                            s.push(ch);
                        }
                    }
                    *idx += 4;
                }
                other => s.push(other as char),
            }
        } else {
            let start = *idx - 1;
            let rest = std::str::from_utf8(&bytes[start..]).ok()?;
            let ch = rest.chars().next()?;
            s.push(ch);
            *idx = start + ch.len_utf8();
        }
    }
    None
}

/// 从 `[[["译文","原文",...],...],...]` 结构中提取所有译文分片。
fn parse_gtx_response(json: &str) -> Option<String> {
    let bytes = json.as_bytes();
    let mut i = 0;
    let skip_ws = |idx: &mut usize| {
        while *idx < bytes.len() && bytes[*idx].is_ascii_whitespace() {
            *idx += 1;
        }
    };

    skip_ws(&mut i);
    if bytes.get(i) != Some(&b'[') {
        return None;
    }
    i += 1;
    skip_ws(&mut i);
    if bytes.get(i) != Some(&b'[') {
        return None;
    }
    i += 1;

    let mut out = String::new();
    while i < bytes.len() {
        skip_ws(&mut i);
        if bytes.get(i) == Some(&b']') {
            break;
        }
        if bytes.get(i) == Some(&b',') {
            i += 1;
            continue;
        }
        if bytes.get(i) != Some(&b'[') {
            break;
        }
        i += 1;
        if let Some(seg) = read_json_string(bytes, &mut i) {
            out.push_str(&seg);
        }
        // 跳过当前分片数组的剩余元素
        let mut depth = 1usize;
        let mut in_str = false;
        while i < bytes.len() && depth > 0 {
            let b = bytes[i];
            i += 1;
            if in_str {
                if b == b'\\' {
                    i += 1;
                } else if b == b'"' {
                    in_str = false;
                }
            } else {
                match b {
                    b'"' => in_str = true,
                    b'[' => depth += 1,
                    b']' => depth -= 1,
                    _ => {}
                }
            }
        }
    }

    (!out.is_empty()).then_some(out)
}

/// 截图翻译流水线：先执行 OCR 提取文字与行边界，再调用翻译引擎生成译文（支持逐行原位覆盖渲染）。
pub fn ocr_and_translate(
    ocr: &OcrManager,
    translator: &dyn Translator,
    frame: &CapturedFrame,
    source_lang: &str,
    target_lang: &str,
) -> Result<TranslateResult, TranslateError> {
    let ocr_result: OcrResult = ocr.recognize(frame)?;
    let source_text = ocr_result.full_text();
    if source_text.trim().is_empty() {
        return Ok(TranslateResult::default());
    }

    let translated_text = translator.translate(&TranslateRequest {
        text: source_text.clone(),
        source_lang: source_lang.into(),
        target_lang: target_lang.into(),
    })?;

    let mut translated_lines = translated_text.lines();
    let lines = ocr_result
        .lines
        .into_iter()
        .map(|original| {
            let translated = translated_lines
                .next()
                .unwrap_or(original.text.as_str())
                .to_string();
            TranslateLine {
                original,
                translated,
            }
        })
        .collect();

    Ok(TranslateResult {
        source_text,
        translated_text,
        lines,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_paragraphs_on_blank_lines() {
        let parts = split_translated_paragraphs("第一段\n第二行\n\n第二段\n\n\n第三段");
        assert_eq!(parts, vec!["第一段\n第二行", "第二段", "第三段"]);
    }

    #[test]
    fn strips_markdown_code_fence() {
        let parts = split_translated_paragraphs("```\nHello\n\nWorld\n```");
        assert_eq!(parts, vec!["Hello", "World"]);
    }

    #[test]
    fn auto_target_lang_handles_cjk_and_ascii() {
        assert_eq!(auto_target_lang("你好，世界"), "en");
        assert_eq!(auto_target_lang("hello world"), "zh-CN");
        assert_eq!(auto_target_lang(""), "zh-CN");
    }

    #[test]
    fn target_desc_maps_common_languages() {
        assert_eq!(target_desc("zh-CN"), "简体中文");
        assert_eq!(target_desc("en"), "英文");
        assert_eq!(target_desc("ja"), "日文");
        assert_eq!(target_desc("fr"), "fr");
    }

    #[test]
    fn parses_bing_translation_response() {
        let json = r#"[{"detectedLanguage":{"language":"en","score":0.9},"translations":[{"text":"你好，世界","to":"zh-Hans","sentLen":{"srcSentLen":[11],"transSentLen":[5]}}]}]"#;
        assert_eq!(parse_bing_response(json).as_deref(), Some("你好，世界"));
    }

    #[test]
    fn parses_bing_escaped_translation_text() {
        let json = r#"[{"translations":[{"text":"引号 \" 与换行\n结束"}]}]"#;
        assert_eq!(
            parse_bing_response(json).as_deref(),
            Some("引号 \" 与换行\n结束")
        );
    }

    #[test]
    fn rejects_invalid_bing_response() {
        assert_eq!(parse_bing_response(r#"{"error":"quota"}"#), None);
    }

    #[test]
    fn maps_chinese_tags_for_bing() {
        assert_eq!(bing_language("zh-CN"), "zh-Hans");
        assert_eq!(bing_language("zh"), "zh-Hans");
        assert_eq!(bing_language("zh-TW"), "zh-Hant");
        assert_eq!(bing_language("en"), "en");
    }

    #[test]
    fn free_channel_priority_orders_fallback() {
        assert_eq!(
            FreeTranslateChannel::Bing.fallback_order(),
            [FreeTranslateChannel::Bing, FreeTranslateChannel::Google]
        );
        assert_eq!(
            FreeTranslateChannel::Google.fallback_order(),
            [FreeTranslateChannel::Google, FreeTranslateChannel::Bing]
        );
        assert_eq!(
            FreeTranslateChannel::from_key("google"),
            FreeTranslateChannel::Google
        );
        assert_eq!(
            FreeTranslateChannel::from_key("unknown"),
            FreeTranslateChannel::Bing
        );
    }
}
