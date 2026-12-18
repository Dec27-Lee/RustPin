pub mod ai_ocr;
pub mod local_ocr;
pub mod mmmojo_ocr;
pub mod paragraph;
pub mod pp_ocr;
pub mod qr;
pub mod translate;
pub mod windows_native;

use rustpin_core::{CapturedFrame, PhysicalRect};
use thiserror::Error;

pub use ai_ocr::{AiApiProtocol, AiVisionOcrConfig, AiVisionOcrEngine};
pub use local_ocr::{detect_local_ocr_paths, DetectedLocalOcr, LocalOcrConfig, LocalOcrEngine};
pub use paragraph::{group_paragraphs, OcrParagraph};
pub use pp_ocr::{PpOcrConfig, PpOcrEngine};
pub use qr::{decode_qr_bgra, is_safe_http_url, QrDetection};
pub use translate::{
    auto_target_lang, ocr_and_translate, AiTranslator, AiTranslatorConfig, FreeTranslateChannel,
    FreeWebTranslator, TranslateConfig, TranslateEngineKind, TranslateError, TranslateLine,
    TranslateRequest, TranslateResult, Translator, TranslatorKind,
};
pub use windows_native::{WindowsOcrConfig, WindowsOcrEngine};

#[derive(Debug, Error)]
pub enum OcrError {
    #[error("无效的图像数据：{0}")]
    InvalidImage(String),
    #[error("OCR 引擎不可用：{0}")]
    Unavailable(String),
    #[error("OCR 识别失败：{0}")]
    Failed(String),
    #[error("该引擎尚未完成本地组件配置：{0}")]
    NotConfigured(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OcrWord {
    pub text: String,
    pub bounds: PhysicalRect,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OcrLine {
    pub text: String,
    pub bounds: PhysicalRect,
    pub words: Vec<OcrWord>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OcrResult {
    pub lines: Vec<OcrLine>,
}

impl OcrResult {
    /// 按行拼接全部识别文本，便于一键复制。
    pub fn full_text(&self) -> String {
        self.lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OcrProviderKind {
    /// 本地客户端 OCR（默认首选，可配置指向本地 OCR 组件）
    LocalOcr,
    /// Windows 10/11 系统原生离线 OCR（零体积增量）
    WindowsNative,
    /// PP-OCRv4 离线模型引擎（按需下载独立模型/子进程）
    PpOcr,
    /// 多模态 AI 视觉模型 OCR（支持 OpenAI 兼容接口）
    AiVision,
}

#[derive(Debug, Clone)]
pub struct OcrConfig {
    pub provider: OcrProviderKind,
    /// 首选引擎不可用时是否自动回退到 Windows 原生引擎
    pub fallback_to_windows: bool,
    pub local: LocalOcrConfig,
    pub windows: WindowsOcrConfig,
    pub pp_ocr: PpOcrConfig,
    pub ai_vision: AiVisionOcrConfig,
}

impl Default for OcrConfig {
    fn default() -> Self {
        Self {
            provider: OcrProviderKind::LocalOcr,
            fallback_to_windows: true,
            local: LocalOcrConfig::default(),
            windows: WindowsOcrConfig::default(),
            pp_ocr: PpOcrConfig::default(),
            ai_vision: AiVisionOcrConfig::default(),
        }
    }
}

/// 统一 OCR 引擎抽象接口，便于后续在设置中心动态切换与扩展实现。
pub trait OcrEngine: Send + Sync {
    fn kind(&self) -> OcrProviderKind;
    fn name(&self) -> &'static str;
    fn is_available(&self) -> bool;
    fn recognize(&self, frame: &CapturedFrame) -> Result<OcrResult, OcrError>;
}

/// 根据配置构建对应的 OCR 引擎实例。
pub fn create_engine(config: &OcrConfig) -> Box<dyn OcrEngine> {
    match config.provider {
        OcrProviderKind::LocalOcr => Box::new(LocalOcrEngine::new(config.local.clone())),
        OcrProviderKind::WindowsNative => Box::new(WindowsOcrEngine::new(config.windows.clone())),
        OcrProviderKind::PpOcr => Box::new(PpOcrEngine::new(config.pp_ocr.clone())),
        OcrProviderKind::AiVision => Box::new(AiVisionOcrEngine::new(config.ai_vision.clone())),
    }
}

/// 运行时 OCR 管理器：持有当前配置、支持热切换引擎与自动回退。
pub struct OcrManager {
    config: OcrConfig,
    engine: Box<dyn OcrEngine>,
}

impl OcrManager {
    pub fn new(config: OcrConfig) -> Self {
        let engine = create_engine(&config);
        Self { config, engine }
    }

    pub fn config(&self) -> &OcrConfig {
        &self.config
    }

    pub fn active_engine(&self) -> &dyn OcrEngine {
        self.engine.as_ref()
    }

    pub fn update_config(&mut self, config: OcrConfig) {
        self.engine = create_engine(&config);
        self.config = config;
    }

    pub fn recognize(&self, frame: &CapturedFrame) -> Result<OcrResult, OcrError> {
        self.recognize_with_provider(frame).map(|(res, _)| res)
    }

    /// 执行 OCR 识别并返回实际生效的引擎名称（便于 UI 明确提示当前引擎或是否发生回退）。
    ///
    /// 当启用 `fallback_to_windows` 时，不仅在首选引擎未配置/不可用时自动回退，
    /// 首选引擎在运行期报错（如本地 OCR 子进程异常断开、插件版本不兼容等）时也会平滑回退至 Windows 原生 OCR。
    pub fn recognize_with_provider(
        &self,
        frame: &CapturedFrame,
    ) -> Result<(OcrResult, String), OcrError> {
        self.recognize_with_fallback(frame, |f| {
            let fallback = WindowsOcrEngine::new(self.config.windows.clone());
            if !fallback.is_available() {
                return None;
            }
            Some((fallback.name(), fallback.recognize(f)))
        })
    }

    fn recognize_with_fallback<F>(
        &self,
        frame: &CapturedFrame,
        try_windows: F,
    ) -> Result<(OcrResult, String), OcrError>
    where
        F: FnOnce(&CapturedFrame) -> Option<(&'static str, Result<OcrResult, OcrError>)>,
    {
        if frame.width() == 0 || frame.height() == 0 || frame.bgra.is_empty() {
            return Err(OcrError::InvalidImage("图像尺寸为空".into()));
        }

        let primary_err = if self.engine.is_available() {
            match self.engine.recognize(frame) {
                Ok(r) => return Ok((r, self.engine.name().to_string())),
                Err(err) => Some(err),
            }
        } else {
            None
        };

        if self.config.fallback_to_windows && self.engine.kind() != OcrProviderKind::WindowsNative {
            if let Some((fb_name, Ok(r))) = try_windows(frame) {
                return Ok((r, format!("{fb_name}（已回退）")));
            }
        }

        if let Some(err) = primary_err {
            return Err(err);
        }

        Err(OcrError::NotConfigured(format!(
            "{} 当前未配置或不可用，请在设置中心「文字识别」页面填写对应参数",
            self.engine.name()
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manager_defaults_to_local_ocr_and_switches_all_providers() {
        let mut mgr = OcrManager::new(OcrConfig::default());
        assert_eq!(mgr.active_engine().kind(), OcrProviderKind::LocalOcr);
        assert!(!mgr.active_engine().is_available());

        let mut cfg = OcrConfig {
            provider: OcrProviderKind::WindowsNative,
            fallback_to_windows: false,
            ..OcrConfig::default()
        };
        mgr.update_config(cfg.clone());
        assert_eq!(mgr.active_engine().kind(), OcrProviderKind::WindowsNative);

        cfg.provider = OcrProviderKind::PpOcr;
        mgr.update_config(cfg.clone());
        assert_eq!(mgr.active_engine().kind(), OcrProviderKind::PpOcr);
        assert!(!mgr.active_engine().is_available());

        cfg.provider = OcrProviderKind::AiVision;
        mgr.update_config(cfg);
        assert_eq!(mgr.active_engine().kind(), OcrProviderKind::AiVision);
        assert!(!mgr.active_engine().is_available());

        let empty = CapturedFrame {
            bounds: PhysicalRect::default(),
            bgra: Vec::new(),
        };
        assert!(matches!(
            mgr.recognize(&empty),
            Err(OcrError::InvalidImage(_))
        ));
    }

    struct FailingEngine;

    impl OcrEngine for FailingEngine {
        fn kind(&self) -> OcrProviderKind {
            OcrProviderKind::LocalOcr
        }

        fn name(&self) -> &'static str {
            "本地 OCR"
        }

        fn is_available(&self) -> bool {
            true
        }

        fn recognize(&self, _frame: &CapturedFrame) -> Result<OcrResult, OcrError> {
            Err(OcrError::Failed("本地 OCR 子进程连接已断开".into()))
        }
    }

    #[test]
    fn runtime_failure_falls_back_to_windows_ocr_when_enabled() {
        let frame = CapturedFrame {
            bounds: PhysicalRect::new(0, 0, 4, 4),
            bgra: vec![255; 4 * 4 * 4],
        };
        let mgr_with_fb = OcrManager {
            config: OcrConfig {
                fallback_to_windows: true,
                ..OcrConfig::default()
            },
            engine: Box::new(FailingEngine),
        };
        let (res, provider) = mgr_with_fb
            .recognize_with_fallback(&frame, |_| {
                Some((
                    "Windows 原生 OCR",
                    Ok(OcrResult {
                        lines: vec![OcrLine {
                            text: "ok".into(),
                            bounds: PhysicalRect::new(0, 0, 4, 4),
                            words: Vec::new(),
                        }],
                    }),
                ))
            })
            .expect("启用回退时主引擎运行期报错应自动回退");
        assert_eq!(provider, "Windows 原生 OCR（已回退）");
        assert_eq!(res.full_text(), "ok");

        // 若关闭回退，应原样返回主引擎的运行期错误
        let mgr_no_fb = OcrManager {
            config: OcrConfig {
                fallback_to_windows: false,
                ..OcrConfig::default()
            },
            engine: Box::new(FailingEngine),
        };
        let err = mgr_no_fb
            .recognize_with_fallback(&frame, |_| panic!("禁用回退时不应调用 Windows OCR"))
            .expect_err("禁用回退时应返回主引擎错误");
        assert!(err.to_string().contains("本地 OCR 子进程连接已断开"));
    }
}
