use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use rustpin_core::{PhysicalRect, Rgba};
use rustpin_ocr::{
    AiApiProtocol, AiTranslatorConfig, AiVisionOcrConfig, FreeTranslateChannel, LocalOcrConfig,
    OcrConfig, OcrProviderKind, PpOcrConfig, TranslateConfig, TranslateEngineKind,
    WindowsOcrConfig,
};
use rustpin_platform::{
    local_datetime_stamp, parse_hotkey, DEFAULT_CAPTURE_HOTKEY, MAX_EXTRA_CAPTURE_HOTKEYS,
};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegGetValueW, RegOpenKeyExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ,
};

use crate::canvas::{
    ArrowStyle, LineStyle, MosaicEffect, ShapeKind, StepFormat, StrokeMode, COLOR_PALETTE,
};
use crate::theme;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const RUN_REG_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE_NAME: &str = "RustPin";
const DATA_DIR_REG_SUBKEY: PCWSTR = w!("Software\\RustPin");
const DATA_DIR_REG_VALUE: PCWSTR = w!("DataDir");

static ACTIVE_DATA_DIR: OnceLock<RwLock<PathBuf>> = OnceLock::new();

/// 标注工具样式持久化偏好（粗细、颜色、线型、箭头、圆角、字号、序号、马赛克、水印与子工具记忆）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnnotationPrefs {
    pub palette: [Rgba; 6],
    pub color: Rgba,
    pub thickness: u32,
    pub shape_kind: ShapeKind,
    pub shape_filled: bool,
    pub shape_corner_radius: u32,
    pub line_style: LineStyle,
    pub arrow_style: ArrowStyle,
    pub text_size: u32,
    pub text_bold: bool,
    pub text_italic: bool,
    pub text_outline: bool,
    pub step_format: StepFormat,
    pub step_size: u32,
    pub mosaic_mode: StrokeMode,
    pub mosaic_effect: MosaicEffect,
    pub mosaic_strength: u32,
    pub mosaic_brush_size: u32,
    pub eraser_mode: StrokeMode,
    pub eraser_size: u32,
    pub watermark_text: String,
    pub watermark_color: Rgba,
    pub watermark_size: u32,
    pub watermark_opacity: u8,
    pub watermark_angle: i32,
    pub watermark_spacing: u32,
    pub arrow_group_polyline: bool,
    pub text_group_watermark: bool,
}

impl Default for AnnotationPrefs {
    fn default() -> Self {
        Self {
            palette: COLOR_PALETTE,
            color: Rgba::new(0xD9, 0x4B, 0x38, 0xFF),
            thickness: 6,
            shape_kind: ShapeKind::Rect,
            shape_filled: false,
            shape_corner_radius: 0,
            line_style: LineStyle::Solid,
            arrow_style: ArrowStyle::OpenSingle,
            text_size: 50,
            text_bold: true,
            text_italic: false,
            text_outline: true,
            step_format: StepFormat::Arabic,
            step_size: 36,
            mosaic_mode: StrokeMode::Rect,
            mosaic_effect: MosaicEffect::Pixelate,
            mosaic_strength: 14,
            mosaic_brush_size: 24,
            eraser_mode: StrokeMode::Brush,
            eraser_size: 16,
            watermark_text: "仅供内部使用".into(),
            watermark_color: Rgba::new(0x88, 0x90, 0x9E, 0xFF),
            watermark_size: 24,
            watermark_opacity: 28,
            watermark_angle: -30,
            watermark_spacing: 90,
            arrow_group_polyline: false,
            text_group_watermark: false,
        }
    }
}

/// 应用全局持久化配置（零外部序列化依赖，以标准 TOML 键值落盘至 `%APPDATA%\RustPin\config.toml`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppConfig {
    pub auto_save: bool,
    pub save_dir: String,
    pub file_prefix: String,
    pub save_name_format: String,
    pub pin_card_style: String,
    pub pin_double_click: String,
    pub pin_default_topmost: bool,
    pub ocr_engine: String,
    pub ocr_fallback_windows: bool,
    pub local_ocr_bridge: String,
    pub local_ocr_exe: String,
    pub local_ocr_dir: String,
    pub pp_ocr_worker: String,
    pub pp_ocr_models: String,
    pub ai_ocr_protocol: String,
    pub ai_ocr_endpoint: String,
    pub ai_ocr_model: String,
    pub ai_ocr_api_key: String,
    /// 独立翻译引擎：`auto` / `ai` / `free`。
    pub translate_engine: String,
    pub translate_protocol: String,
    pub translate_endpoint: String,
    pub translate_model: String,
    pub translate_api_key: String,
    /// 目标语言：`auto` / `zh-CN` / `en` / `ja` / `ko`。
    pub translate_target_lang: String,
    /// 免 Key 在线翻译首选渠道：`bing` / `google`，失败时自动切换另一渠道。
    pub translate_free_priority: String,
    pub auto_start: bool,
    /// 是否在启动进入系统托盘后显示提示通知。
    pub notify_on_startup: bool,
    /// 设置中心主按钮色，支持 #RRGGBB 或 #RRGGBBAA。
    pub theme_button_color: String,
    /// 主按钮悬停色。
    pub theme_button_hover_color: String,
    /// 卡片、弹层和下拉菜单边框色。
    pub theme_border_color: String,
    /// 输入框、次级按钮和复选框边界色。
    pub theme_control_border_color: String,
    /// 检查更新源：`cnb` / `github`。
    pub update_source: String,
    /// 启动时自动检查新版本并展示托盘/红点/桌面提醒（关闭后仍可手动检查更新）。
    pub auto_check_update: bool,
    /// 用户选择暂不提醒的版本标签（例如 `v0.4.0`）。
    pub ignored_update_version: String,
    /// 自动检查频率：`daily` / `weekly` / `manual`。
    pub update_check_interval: String,
    /// 最近一次成功检查的 Unix 时间戳（秒）。
    pub last_check_time: u64,
    /// 跳过提醒的版本标签。
    pub skipped_version: String,
    /// 更新源条件请求缓存标识。
    pub update_etag: String,
    /// 下次自动重试时间及连续失败次数。
    pub update_retry_at: u64,
    pub update_failures: u8,
    pub show_shortcut_guide: bool,
    pub default_window_snap: bool,
    pub history_limit: usize,
    pub hotkey_capture: String,
    pub hotkey_capture_extra: Vec<String>,
    pub hotkey_quick_copy: String,
    /// 延迟截图的全局快捷键，留空表示未绑定。
    pub hotkey_delayed_capture: String,
    pub hotkey_pin: String,
    pub hotkey_toggle_pins: String,
    /// 全局翻译截图快捷键：空表示使用默认 `Ctrl+Alt+T`。
    pub hotkey_translate: String,
    pub recent_colors: Vec<String>,
    pub last_selection: Option<PhysicalRect>,
    pub annotation: AnnotationPrefs,
    /// 上次录屏选择的容器格式：`mp4` / `gif`。
    pub record_format: String,
    /// 上次录屏选择的帧率（15 / 24 / 30 / 60）。
    pub record_fps: u32,
    /// 上次录屏选择的延迟秒数（0 / 1 / 2 / 3 / 5 / 10）。
    pub record_delay: u32,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            auto_save: false,
            save_dir: default_save_dir().to_string_lossy().into_owned(),
            file_prefix: "RustPin".into(),
            save_name_format: "datetime".into(),
            pin_card_style: "elevated".into(),
            pin_double_click: "close".into(),
            pin_default_topmost: true,
            record_format: "mp4".into(),
            record_fps: 30,
            record_delay: 3,
            ocr_engine: "local".into(),
            ocr_fallback_windows: true,
            local_ocr_bridge: String::new(),
            local_ocr_exe: String::new(),
            local_ocr_dir: String::new(),
            pp_ocr_worker: String::new(),
            pp_ocr_models: String::new(),
            ai_ocr_protocol: "openai".into(),
            ai_ocr_endpoint: String::new(),
            ai_ocr_model: String::new(),
            ai_ocr_api_key: String::new(),
            translate_engine: "auto".into(),
            translate_protocol: "openai".into(),
            translate_endpoint: String::new(),
            translate_model: String::new(),
            translate_api_key: String::new(),
            translate_target_lang: "auto".into(),
            translate_free_priority: "bing".into(),
            auto_start: false,
            notify_on_startup: true,
            theme_button_color: "#2589FF".into(),
            theme_button_hover_color: "#1976EB".into(),
            theme_border_color: "#E2E6ED".into(),
            theme_control_border_color: "#D8DEE8".into(),
            update_source: "cnb".into(),
            auto_check_update: true,
            ignored_update_version: String::new(),
            update_check_interval: "daily".into(),
            last_check_time: 0,
            skipped_version: String::new(),
            update_etag: String::new(),
            update_retry_at: 0,
            update_failures: 0,
            show_shortcut_guide: true,
            default_window_snap: false,
            history_limit: 50,
            hotkey_capture: String::new(),
            hotkey_capture_extra: Vec::new(),
            hotkey_quick_copy: String::new(),
            hotkey_delayed_capture: String::new(),
            hotkey_pin: String::new(),
            hotkey_toggle_pins: String::new(),
            hotkey_translate: String::new(),
            recent_colors: Vec::new(),
            last_selection: None,
            annotation: AnnotationPrefs::default(),
        }
    }
}

impl AppConfig {
    /// 获取默认配置与数据根目录（`%APPDATA%\RustPin`）。
    pub fn default_app_data_dir() -> PathBuf {
        if let Ok(appdata) = std::env::var("APPDATA") {
            return PathBuf::from(appdata).join("RustPin");
        }
        PathBuf::from("RustPinData")
    }

    /// 获取当前生效的配置与数据根目录（默认 `%APPDATA%\RustPin`，可通过设置迁移至自定义路径）。
    pub fn app_data_dir() -> PathBuf {
        let lock = ACTIVE_DATA_DIR.get_or_init(|| RwLock::new(resolve_initial_data_dir()));
        lock.read()
            .map(|p| p.clone())
            .unwrap_or_else(|_| Self::default_app_data_dir())
    }

    /// 判断当前是否正在使用自定义配置与数据目录。
    pub fn is_custom_data_dir() -> bool {
        normalize_dir_key(&Self::app_data_dir()) != normalize_dir_key(&Self::default_app_data_dir())
    }

    pub fn config_path() -> PathBuf {
        Self::app_data_dir().join("config.toml")
    }

    /// 切换配置与数据根目录（传入 `None` 表示恢复默认的 `%APPDATA%\RustPin`）。
    ///
    /// - 若目标目录尚无 `config.toml`，会自动迁移当前 `config.toml`、`history/` 与 `error.log` 并清理旧目录残留；
    /// - 若目标目录已存在 `config.toml`，则直接切换并加载目标目录配置，避免覆盖已有备份。
    pub fn change_data_dir(
        current: &Self,
        target: Option<&Path>,
    ) -> Result<DataDirSwitchOutcome, String> {
        let old_dir = Self::app_data_dir();
        let new_dir = match target {
            Some(p) => {
                let s = p.to_string_lossy().trim().to_string();
                if s.is_empty() {
                    return Err("目标目录路径不能为空".into());
                }
                PathBuf::from(s)
            }
            None => Self::default_app_data_dir(),
        };

        if normalize_dir_key(&old_dir) == normalize_dir_key(&new_dir) {
            return Ok(DataDirSwitchOutcome::Unchanged);
        }

        // 切换前确保当前内存配置至少已落盘（若目标目录尚无配置则随迁移一起带过去）
        let _ = current.save_to(&old_dir.join("config.toml"));

        let used_existing =
            migrate_data_dir_files(&old_dir, &new_dir).map_err(|e| format!("迁移目录失败：{e}"))?;

        let custom_reg =
            if normalize_dir_key(&new_dir) == normalize_dir_key(&Self::default_app_data_dir()) {
                None
            } else {
                Some(new_dir.as_path())
            };
        write_custom_data_dir_to_registry(custom_reg)
            .map_err(|e| format!("保存数据目录路径失败：{e}"))?;

        let lock = ACTIVE_DATA_DIR.get_or_init(|| RwLock::new(new_dir.clone()));
        if let Ok(mut guard) = lock.write() {
            *guard = new_dir.clone();
        }

        if used_existing {
            Ok(DataDirSwitchOutcome::SwitchedExisting(Self::load_from(
                &new_dir.join("config.toml"),
            )))
        } else {
            if !new_dir.join("config.toml").is_file() {
                current
                    .save_to(&new_dir.join("config.toml"))
                    .map_err(|e| format!("写入新配置文件失败：{e}"))?;
            }
            Ok(DataDirSwitchOutcome::Migrated(Self::load_from(
                &new_dir.join("config.toml"),
            )))
        }
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        Self::load_from(&path)
    }

    pub fn load_from(path: &Path) -> Self {
        let Ok(content) = fs::read_to_string(path) else {
            return Self::default();
        };
        Self::from_toml_str(&content)
    }

    pub fn save(&self) -> std::io::Result<()> {
        let path = Self::config_path();
        self.save_to(&path)
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        use std::io::Write;
        use windows::Win32::Storage::FileSystem::{
            MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
        };
        // 所有保存都在主线程合并最新配置；锁和同目录原子替换避免半写入文件。
        static SAVE_LOCK: Mutex<()> = Mutex::new(());
        let _guard = SAVE_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let temp = path.with_extension(format!("toml.{}.tmp", std::process::id()));
        let result = (|| {
            let mut file = fs::File::create(&temp)?;
            file.write_all(self.to_toml_string().as_bytes())?;
            file.sync_all()?;
            drop(file);
            let from = windows::core::HSTRING::from(temp.as_os_str());
            let to = windows::core::HSTRING::from(path.as_os_str());
            unsafe {
                MoveFileExW(
                    &from,
                    &to,
                    MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
                )
            }
            .map_err(std::io::Error::from)
        })();
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result
    }

    /// 更新结果只在 UI 线程合并，不让网络线程覆盖其他用户设置。
    pub fn record_update_check(&mut self, check: &crate::updater::ReleaseCheck, automatic: bool) {
        if let crate::updater::UpdateCheckResult::Failed(error) = &check.result {
            if automatic {
                self.update_failures = self.update_failures.saturating_add(1).min(3);
                self.update_retry_at = crate::update_schedule::unix_now().saturating_add(
                    crate::update_schedule::retry_delay(
                        self.update_failures,
                        &self.update_check_interval,
                        self.last_check_time,
                    ),
                );
                tracing::warn!(%error, failures = self.update_failures, "automatic update check failed; retry scheduled");
            }
        } else {
            self.last_check_time = crate::update_schedule::unix_now();
            self.update_retry_at = 0;
            self.update_failures = 0;
            if let Some(etag) = &check.etag {
                self.update_etag.clone_from(etag);
            }
        }
    }

    /// 同步后台检查元数据，不改动设置页正在编辑的用户选项。
    pub fn copy_update_metadata(&mut self, other: &Self) {
        self.last_check_time = other.last_check_time;
        self.update_retry_at = other.update_retry_at;
        self.update_failures = other.update_failures;
        self.update_etag.clone_from(&other.update_etag);
    }

    /// 合并磁盘快照中的录屏偏好（录屏浮窗会绕过主程序内存副本直接写盘）。
    pub(crate) fn merge_record_prefs_from(&mut self, disk: &Self) {
        self.record_format = disk.record_format.clone();
        self.record_fps = disk.record_fps;
        self.record_delay = disk.record_delay;
    }

    /// 保存配置，但保留磁盘上由录屏浮窗独立写入的最新录屏偏好。
    /// 主程序持有的是启动时的内存快照，直接整体保存会把录屏选择覆盖回旧值。
    pub fn save_merging_record_prefs(&mut self) -> std::io::Result<()> {
        self.merge_record_prefs_from(&Self::load());
        self.save()
    }

    /// 记录最近取色值（去重并置顶，最多保留 10 条）。
    pub fn push_recent_color(&mut self, color: &str) {
        let trimmed = color.trim();
        if trimmed.is_empty() {
            return;
        }
        self.recent_colors
            .retain(|c| !c.eq_ignore_ascii_case(trimmed));
        self.recent_colors.insert(0, trimmed.to_string());
        self.recent_colors.truncate(10);
    }

    /// 将应用持久化配置转换为 `rustpin-ocr` 运行时配置。
    pub fn to_ocr_config(&self) -> OcrConfig {
        let provider = match self.ocr_engine.as_str() {
            "windows" => OcrProviderKind::WindowsNative,
            "pp_ocr" => OcrProviderKind::PpOcr,
            "ai" => OcrProviderKind::AiVision,
            _ => OcrProviderKind::LocalOcr,
        };
        let opt_path = |s: &str| {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
        };
        OcrConfig {
            provider,
            fallback_to_windows: self.ocr_fallback_windows,
            local: LocalOcrConfig {
                ocr_exe_path: opt_path(&self.local_ocr_exe),
                runtime_dir: opt_path(&self.local_ocr_dir),
                bridge_exe: opt_path(&self.local_ocr_bridge),
            },
            windows: WindowsOcrConfig::default(),
            pp_ocr: PpOcrConfig {
                worker_exe: opt_path(&self.pp_ocr_worker),
                model_dir: opt_path(&self.pp_ocr_models),
                ..PpOcrConfig::default()
            },
            ai_vision: AiVisionOcrConfig {
                protocol: AiApiProtocol::from_key(&self.ai_ocr_protocol),
                endpoint: self.ai_ocr_endpoint.trim().to_string(),
                api_key: self.ai_ocr_api_key.trim().to_string(),
                model: self.ai_ocr_model.trim().to_string(),
                ..AiVisionOcrConfig::default()
            },
        }
    }

    /// 将应用持久化配置转换为独立的翻译运行时配置。
    pub fn to_translate_config(&self) -> TranslateConfig {
        TranslateConfig {
            engine: match self.translate_engine.as_str() {
                "ai" => TranslateEngineKind::Ai,
                "free" => TranslateEngineKind::Free,
                _ => TranslateEngineKind::Auto,
            },
            ai: AiTranslatorConfig {
                protocol: AiApiProtocol::from_key(&self.translate_protocol),
                endpoint: self.translate_endpoint.trim().to_string(),
                api_key: self.translate_api_key.trim().to_string(),
                model: self.translate_model.trim().to_string(),
            },
            target_lang: self.translate_target_lang.clone(),
            free_priority: FreeTranslateChannel::from_key(&self.translate_free_priority),
        }
    }

    /// 按当前命名格式生成自动保存截图的文件名（不含目录）。
    pub fn format_auto_save_filename(&self) -> String {
        let prefix = if self.file_prefix.trim().is_empty() {
            "RustPin"
        } else {
            self.file_prefix.trim()
        };
        if self.save_name_format == "timestamp" {
            let ts = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            format!("{prefix}_{ts}.png")
        } else {
            format!("{prefix}_{}.png", local_datetime_stamp())
        }
    }

    /// 导出脱敏配置（清除 AI API Key，适合备份分享）。
    /// 读取配置中的主按钮色，手动编辑出错时回退默认蓝。
    pub fn theme_accent_rgba(&self) -> Rgba {
        parse_theme_color(&self.theme_button_color).unwrap_or(theme::ACCENT)
    }

    /// 读取配置中的主按钮悬停色。
    pub fn theme_accent_hover_rgba(&self) -> Rgba {
        parse_theme_color(&self.theme_button_hover_color).unwrap_or(theme::ACCENT_HOVER)
    }

    /// 读取配置中的卡片和弹出层边框色。
    pub fn theme_border_color_rgba(&self) -> Rgba {
        parse_theme_color(&self.theme_border_color).unwrap_or(theme::TOOLBAR_BORDER)
    }

    /// 读取配置中的输入框、次级按钮边界色。
    pub fn theme_control_border_color_rgba(&self) -> Rgba {
        parse_theme_color(&self.theme_control_border_color).unwrap_or(theme::CONTROL_BORDER)
    }

    pub fn to_toml_string_redacted(&self) -> String {
        let mut copy = self.clone();
        copy.ai_ocr_api_key.clear();
        copy.translate_api_key.clear();
        copy.to_toml_string()
    }

    pub fn to_toml_string(&self) -> String {
        let mut out = String::new();
        out.push_str("# RustPin 配置文件\n");
        out.push_str(&format!("auto_save = {}\n", self.auto_save));
        out.push_str(&format!("save_dir = \"{}\"\n", escape_toml(&self.save_dir)));
        out.push_str(&format!(
            "file_prefix = \"{}\"\n",
            escape_toml(&self.file_prefix)
        ));
        out.push_str(&format!(
            "save_name_format = \"{}\"\n",
            escape_toml(&self.save_name_format)
        ));
        out.push_str(&format!(
            "pin_card_style = \"{}\"\n",
            escape_toml(&self.pin_card_style)
        ));
        out.push_str(&format!(
            "pin_double_click = \"{}\"\n",
            escape_toml(&self.pin_double_click)
        ));
        out.push_str(&format!(
            "pin_default_topmost = {}\n",
            self.pin_default_topmost
        ));
        out.push_str(&format!(
            "ocr_engine = \"{}\"\n",
            escape_toml(&self.ocr_engine)
        ));
        out.push_str(&format!(
            "ocr_fallback_windows = {}\n",
            self.ocr_fallback_windows
        ));
        out.push_str(&format!(
            "local_ocr_bridge = \"{}\"\n",
            escape_toml(&self.local_ocr_bridge)
        ));
        out.push_str(&format!(
            "local_ocr_exe = \"{}\"\n",
            escape_toml(&self.local_ocr_exe)
        ));
        out.push_str(&format!(
            "local_ocr_dir = \"{}\"\n",
            escape_toml(&self.local_ocr_dir)
        ));
        out.push_str(&format!(
            "pp_ocr_worker = \"{}\"\n",
            escape_toml(&self.pp_ocr_worker)
        ));
        out.push_str(&format!(
            "pp_ocr_models = \"{}\"\n",
            escape_toml(&self.pp_ocr_models)
        ));
        out.push_str(&format!(
            "ai_ocr_protocol = \"{}\"\n",
            escape_toml(&self.ai_ocr_protocol)
        ));
        out.push_str(&format!(
            "ai_ocr_endpoint = \"{}\"\n",
            escape_toml(&self.ai_ocr_endpoint)
        ));
        out.push_str(&format!(
            "ai_ocr_model = \"{}\"\n",
            escape_toml(&self.ai_ocr_model)
        ));
        out.push_str(&format!(
            "ai_ocr_api_key = \"{}\"\n",
            escape_toml(&self.ai_ocr_api_key)
        ));
        out.push_str(&format!(
            "translate_engine = \"{}\"\n",
            escape_toml(&self.translate_engine)
        ));
        out.push_str(&format!(
            "translate_protocol = \"{}\"\n",
            escape_toml(&self.translate_protocol)
        ));
        out.push_str(&format!(
            "translate_endpoint = \"{}\"\n",
            escape_toml(&self.translate_endpoint)
        ));
        out.push_str(&format!(
            "translate_model = \"{}\"\n",
            escape_toml(&self.translate_model)
        ));
        out.push_str(&format!(
            "translate_api_key = \"{}\"\n",
            escape_toml(&self.translate_api_key)
        ));
        out.push_str(&format!(
            "translate_target_lang = \"{}\"\n",
            escape_toml(&self.translate_target_lang)
        ));
        out.push_str(&format!(
            "translate_free_priority = \"{}\"\n",
            escape_toml(&self.translate_free_priority)
        ));
        out.push_str(&format!("auto_start = {}\n", self.auto_start));
        out.push_str(&format!("notify_on_startup = {}\n", self.notify_on_startup));
        out.push_str(&format!(
            "theme_button_color = \"{}\"\n",
            escape_toml(&self.theme_button_color)
        ));
        out.push_str(&format!(
            "theme_button_hover_color = \"{}\"\n",
            escape_toml(&self.theme_button_hover_color)
        ));
        out.push_str(&format!(
            "theme_border_color = \"{}\"\n",
            escape_toml(&self.theme_border_color)
        ));
        out.push_str(&format!(
            "theme_control_border_color = \"{}\"\n",
            escape_toml(&self.theme_control_border_color)
        ));
        out.push_str(&format!(
            "update_source = \"{}\"\n",
            escape_toml(&self.update_source)
        ));
        out.push_str(&format!("auto_check_update = {}\n", self.auto_check_update));
        out.push_str(&format!(
            "update_check_interval = \"{}\"\nlast_check_time = {}\nupdate_retry_at = {}\nupdate_failures = {}\n",
            self.update_check_interval,
            self.last_check_time,
            self.update_retry_at,
            self.update_failures
        ));
        if !self.skipped_version.is_empty() {
            out.push_str(&format!(
                "skipped_version = \"{}\"\n",
                escape_toml(&self.skipped_version)
            ));
        }
        if !self.update_etag.is_empty() {
            out.push_str(&format!(
                "update_etag = \"{}\"\n",
                escape_toml(&self.update_etag)
            ));
        }
        if !self.ignored_update_version.trim().is_empty() {
            out.push_str(&format!(
                "ignored_update_version = \"{}\"\n",
                escape_toml(&self.ignored_update_version)
            ));
        }
        out.push_str(&format!(
            "show_shortcut_guide = {}\n",
            self.show_shortcut_guide
        ));
        out.push_str(&format!(
            "default_window_snap = {}\n",
            self.default_window_snap
        ));
        out.push_str(&format!("history_limit = {}\n", self.history_limit));
        out.push_str(&format!(
            "record_format = \"{}\"\n",
            escape_toml(&self.record_format)
        ));
        out.push_str(&format!("record_fps = {}\n", self.record_fps));
        out.push_str(&format!("record_delay = {}\n", self.record_delay));
        out.push_str(&format!(
            "hotkey_capture = \"{}\"\n",
            escape_toml(&self.hotkey_capture)
        ));
        if !self.hotkey_capture_extra.is_empty() {
            out.push_str(&format!(
                "hotkey_capture_extra = \"{}\"\n",
                escape_toml(&self.hotkey_capture_extra.join("|"))
            ));
        }
        out.push_str(&format!(
            "hotkey_quick_copy = \"{}\"\n",
            escape_toml(&self.hotkey_quick_copy)
        ));
        out.push_str(&format!(
            "hotkey_delayed_capture = \"{}\"\n",
            escape_toml(&self.hotkey_delayed_capture)
        ));
        out.push_str(&format!(
            "hotkey_pin = \"{}\"\n",
            escape_toml(&self.hotkey_pin)
        ));
        out.push_str(&format!(
            "hotkey_toggle_pins = \"{}\"\n",
            escape_toml(&self.hotkey_toggle_pins)
        ));
        out.push_str(&format!(
            "hotkey_translate = \"{}\"\n",
            escape_toml(&self.hotkey_translate)
        ));
        if !self.recent_colors.is_empty() {
            out.push_str(&format!(
                "recent_colors = \"{}\"\n",
                escape_toml(&self.recent_colors.join("|"))
            ));
        }
        if let Some(r) = self.last_selection {
            out.push_str(&format!(
                "last_selection = \"{},{},{},{}\"\n",
                r.x, r.y, r.width, r.height
            ));
        }
        let a = &self.annotation;
        let palette_csv = a
            .palette
            .iter()
            .map(|&c| format_hex_rgb(c))
            .collect::<Vec<_>>()
            .join(",");
        out.push_str(&format!("anno_palette = \"{palette_csv}\"\n"));
        out.push_str(&format!("anno_color = \"{}\"\n", format_hex_rgb(a.color)));
        out.push_str(&format!("anno_thickness = {}\n", a.thickness));
        out.push_str(&format!(
            "anno_shape_kind = \"{}\"\n",
            shape_kind_key(a.shape_kind)
        ));
        out.push_str(&format!("anno_shape_filled = {}\n", a.shape_filled));
        out.push_str(&format!(
            "anno_shape_corner_radius = {}\n",
            a.shape_corner_radius
        ));
        out.push_str(&format!(
            "anno_line_style = \"{}\"\n",
            line_style_key(a.line_style)
        ));
        out.push_str(&format!(
            "anno_arrow_style = \"{}\"\n",
            arrow_style_key(a.arrow_style)
        ));
        out.push_str(&format!("anno_text_size = {}\n", a.text_size));
        out.push_str(&format!("anno_text_bold = {}\n", a.text_bold));
        out.push_str(&format!("anno_text_italic = {}\n", a.text_italic));
        out.push_str(&format!("anno_text_outline = {}\n", a.text_outline));
        out.push_str(&format!(
            "anno_step_format = \"{}\"\n",
            step_format_key(a.step_format)
        ));
        out.push_str(&format!("anno_step_size = {}\n", a.step_size));
        out.push_str(&format!(
            "anno_mosaic_mode = \"{}\"\n",
            stroke_mode_key(a.mosaic_mode)
        ));
        out.push_str(&format!(
            "anno_mosaic_effect = \"{}\"\n",
            mosaic_effect_key(a.mosaic_effect)
        ));
        out.push_str(&format!("anno_mosaic_strength = {}\n", a.mosaic_strength));
        out.push_str(&format!(
            "anno_mosaic_brush_size = {}\n",
            a.mosaic_brush_size
        ));
        out.push_str(&format!(
            "anno_eraser_mode = \"{}\"\n",
            stroke_mode_key(a.eraser_mode)
        ));
        out.push_str(&format!("anno_eraser_size = {}\n", a.eraser_size));
        out.push_str(&format!(
            "anno_watermark_text = \"{}\"\n",
            escape_toml(&a.watermark_text)
        ));
        out.push_str(&format!(
            "anno_watermark_color = \"{}\"\n",
            format_hex_rgb(a.watermark_color)
        ));
        out.push_str(&format!("anno_watermark_size = {}\n", a.watermark_size));
        out.push_str(&format!(
            "anno_watermark_opacity = {}\n",
            a.watermark_opacity
        ));
        out.push_str(&format!("anno_watermark_angle = {}\n", a.watermark_angle));
        out.push_str(&format!(
            "anno_watermark_spacing = {}\n",
            a.watermark_spacing
        ));
        out.push_str(&format!(
            "anno_arrow_group_polyline = {}\n",
            a.arrow_group_polyline
        ));
        out.push_str(&format!(
            "anno_text_group_watermark = {}\n",
            a.text_group_watermark
        ));
        out
    }

    pub fn from_toml_str(src: &str) -> Self {
        let mut cfg = Self::default();
        let mut has_interval = false;
        for raw in src.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let key = k.trim();
            let val = v.trim();
            match key {
                "auto_save" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.auto_save = b;
                    }
                }
                "auto_start" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.auto_start = b;
                    }
                }
                "notify_on_startup" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.notify_on_startup = b;
                    }
                }
                "show_shortcut_guide" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.show_shortcut_guide = b;
                    }
                }
                "default_window_snap" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.default_window_snap = b;
                    }
                }
                "history_limit" => {
                    if let Ok(n) = val.parse::<usize>() {
                        cfg.history_limit = n.clamp(5, 500);
                    }
                }
                "record_format" => {
                    let s = unescape_toml(val);
                    if matches!(s.as_str(), "mp4" | "gif") {
                        cfg.record_format = s;
                    }
                }
                "record_fps" => {
                    if let Ok(n) = val.parse::<u32>() {
                        if matches!(n, 15 | 24 | 30 | 60) {
                            cfg.record_fps = n;
                        }
                    }
                }
                "record_delay" => {
                    if let Ok(n) = val.parse::<u32>() {
                        if matches!(n, 0 | 1 | 2 | 3 | 5 | 10) {
                            cfg.record_delay = n;
                        }
                    }
                }
                "save_dir" => cfg.save_dir = unescape_toml(val),
                "file_prefix" => {
                    let s = unescape_toml(val);
                    if !s.is_empty() {
                        cfg.file_prefix = s;
                    }
                }
                "save_name_format" => {
                    let s = unescape_toml(val);
                    if matches!(s.as_str(), "datetime" | "timestamp") {
                        cfg.save_name_format = s;
                    }
                }
                "pin_card_style" => {
                    let s = unescape_toml(val);
                    if matches!(s.as_str(), "elevated" | "minimal") {
                        cfg.pin_card_style = s;
                    }
                }
                "pin_double_click" => {
                    let s = unescape_toml(val);
                    if matches!(s.as_str(), "close" | "reset" | "none") {
                        cfg.pin_double_click = s;
                    }
                }
                "pin_default_topmost" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.pin_default_topmost = b;
                    }
                }
                "ocr_engine" => {
                    let s = unescape_toml(val);
                    if matches!(s.as_str(), "local" | "windows" | "pp_ocr" | "ai") {
                        cfg.ocr_engine = s;
                    }
                }
                "ocr_fallback_windows" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.ocr_fallback_windows = b;
                    }
                }
                "local_ocr_bridge" => cfg.local_ocr_bridge = unescape_toml(val),
                "local_ocr_exe" => cfg.local_ocr_exe = unescape_toml(val),
                "local_ocr_dir" => cfg.local_ocr_dir = unescape_toml(val),
                "pp_ocr_worker" => cfg.pp_ocr_worker = unescape_toml(val),
                "pp_ocr_models" => cfg.pp_ocr_models = unescape_toml(val),
                "ai_ocr_protocol" => {
                    let s = unescape_toml(val);
                    if matches!(s.as_str(), "openai" | "ollama" | "anthropic") {
                        cfg.ai_ocr_protocol = s;
                    }
                }
                "theme_button_color" => {
                    cfg.theme_button_color = normalize_theme_color(val, "#2589FF")
                }
                "theme_button_hover_color" => {
                    cfg.theme_button_hover_color = normalize_theme_color(val, "#1976EB")
                }
                "theme_border_color" => {
                    cfg.theme_border_color = normalize_theme_color(val, "#E2E6ED")
                }
                "theme_control_border_color" => {
                    cfg.theme_control_border_color = normalize_theme_color(val, "#D8DEE8")
                }
                "update_source" => {
                    let s = unescape_toml(val);
                    if matches!(s.as_str(), "auto" | "cnb" | "github") {
                        cfg.update_source = if s == "auto" { "cnb".into() } else { s };
                    }
                }
                "auto_check_update" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.auto_check_update = b;
                    }
                }
                "ignored_update_version" => cfg.ignored_update_version = unescape_toml(val),
                "update_check_interval" => {
                    let value = unescape_toml(val);
                    if matches!(value.as_str(), "daily" | "weekly" | "manual") {
                        cfg.update_check_interval = value;
                        has_interval = true;
                    }
                }
                "last_check_time" => cfg.last_check_time = val.parse().unwrap_or(0),
                "skipped_version" => cfg.skipped_version = unescape_toml(val),
                "update_etag" => cfg.update_etag = unescape_toml(val),
                "update_retry_at" => cfg.update_retry_at = val.parse().unwrap_or(0),
                "update_failures" => cfg.update_failures = val.parse::<u8>().unwrap_or(0).min(3),
                "ai_ocr_endpoint" => cfg.ai_ocr_endpoint = unescape_toml(val),
                "ai_ocr_model" => cfg.ai_ocr_model = unescape_toml(val),
                "ai_ocr_api_key" => cfg.ai_ocr_api_key = unescape_toml(val),
                "translate_engine" => {
                    let s = unescape_toml(val);
                    if matches!(s.as_str(), "auto" | "ai" | "free") {
                        cfg.translate_engine = s;
                    }
                }
                "translate_protocol" => {
                    let s = unescape_toml(val);
                    if matches!(s.as_str(), "openai" | "ollama" | "anthropic") {
                        cfg.translate_protocol = s;
                    }
                }
                "translate_endpoint" => cfg.translate_endpoint = unescape_toml(val),
                "translate_model" => cfg.translate_model = unescape_toml(val),
                "translate_api_key" => cfg.translate_api_key = unescape_toml(val),
                "translate_target_lang" => {
                    let s = unescape_toml(val);
                    if matches!(s.as_str(), "auto" | "zh-CN" | "en" | "ja" | "ko") {
                        cfg.translate_target_lang = s;
                    }
                }
                "translate_free_priority" => {
                    let s = unescape_toml(val);
                    if matches!(s.as_str(), "bing" | "google") {
                        cfg.translate_free_priority = s;
                    }
                }
                "hotkey_capture" => cfg.hotkey_capture = unescape_toml(val),
                "hotkey_capture_extra" => {
                    let s = unescape_toml(val);
                    cfg.hotkey_capture_extra = s
                        .split('|')
                        .map(str::trim)
                        .filter(|k| !k.is_empty())
                        .take(MAX_EXTRA_CAPTURE_HOTKEYS)
                        .map(ToString::to_string)
                        .collect();
                }
                "hotkey_quick_copy" => cfg.hotkey_quick_copy = unescape_toml(val),
                "hotkey_delayed_capture" => cfg.hotkey_delayed_capture = unescape_toml(val),
                "hotkey_pin" => cfg.hotkey_pin = unescape_toml(val),
                "hotkey_toggle_pins" => cfg.hotkey_toggle_pins = unescape_toml(val),
                "hotkey_translate" => cfg.hotkey_translate = unescape_toml(val),
                "recent_colors" => {
                    let s = unescape_toml(val);
                    cfg.recent_colors = s
                        .split('|')
                        .map(str::trim)
                        .filter(|c| !c.is_empty())
                        .take(10)
                        .map(ToString::to_string)
                        .collect();
                }
                "last_selection" => {
                    let s = unescape_toml(val);
                    let parts: Vec<&str> = s.split(',').collect();
                    if parts.len() == 4 {
                        if let (Ok(x), Ok(y), Ok(w), Ok(h)) = (
                            parts[0].parse::<i32>(),
                            parts[1].parse::<i32>(),
                            parts[2].parse::<u32>(),
                            parts[3].parse::<u32>(),
                        ) {
                            if w > 0 && h > 0 {
                                cfg.last_selection = Some(PhysicalRect::new(x, y, w, h));
                            }
                        }
                    }
                }
                "anno_palette" => {
                    let s = unescape_toml(val);
                    let parsed: Vec<Rgba> =
                        s.split(',').filter_map(parse_theme_color).take(6).collect();
                    if parsed.len() == 6 {
                        cfg.annotation.palette.copy_from_slice(&parsed);
                    }
                }
                "anno_color" => {
                    if let Some(c) = parse_theme_color(&unescape_toml(val)) {
                        cfg.annotation.color = c;
                    }
                }
                "anno_thickness" => {
                    if let Ok(n) = val.parse::<u32>() {
                        cfg.annotation.thickness = n.clamp(1, 100);
                    }
                }
                "anno_shape_kind" => {
                    cfg.annotation.shape_kind = parse_shape_kind(&unescape_toml(val));
                }
                "anno_shape_filled" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.annotation.shape_filled = b;
                    }
                }
                "anno_shape_corner_radius" => {
                    if let Ok(n) = val.parse::<u32>() {
                        cfg.annotation.shape_corner_radius = n.min(200);
                    }
                }
                "anno_line_style" => {
                    cfg.annotation.line_style = parse_line_style(&unescape_toml(val));
                }
                "anno_arrow_style" => {
                    cfg.annotation.arrow_style = parse_arrow_style(&unescape_toml(val));
                }
                "anno_text_size" => {
                    if let Ok(n) = val.parse::<u32>() {
                        cfg.annotation.text_size = n.clamp(12, 80);
                    }
                }
                "anno_text_bold" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.annotation.text_bold = b;
                    }
                }
                "anno_text_italic" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.annotation.text_italic = b;
                    }
                }
                "anno_text_outline" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.annotation.text_outline = b;
                    }
                }
                "anno_step_format" => {
                    cfg.annotation.step_format = parse_step_format(&unescape_toml(val));
                }
                "anno_step_size" => {
                    if let Ok(n) = val.parse::<u32>() {
                        cfg.annotation.step_size = n.clamp(18, 90);
                    }
                }
                "anno_mosaic_mode" => {
                    cfg.annotation.mosaic_mode = parse_stroke_mode(&unescape_toml(val));
                }
                "anno_mosaic_effect" => {
                    cfg.annotation.mosaic_effect = parse_mosaic_effect(&unescape_toml(val));
                }
                "anno_mosaic_strength" => {
                    if let Ok(n) = val.parse::<u32>() {
                        cfg.annotation.mosaic_strength = n.clamp(4, 48);
                    }
                }
                "anno_mosaic_brush_size" => {
                    if let Ok(n) = val.parse::<u32>() {
                        cfg.annotation.mosaic_brush_size = n.clamp(6, 100);
                    }
                }
                "anno_eraser_mode" => {
                    cfg.annotation.eraser_mode = parse_stroke_mode(&unescape_toml(val));
                }
                "anno_eraser_size" => {
                    if let Ok(n) = val.parse::<u32>() {
                        cfg.annotation.eraser_size = n.clamp(6, 100);
                    }
                }
                "anno_watermark_text" => {
                    let s = unescape_toml(val);
                    if !s.trim().is_empty() {
                        cfg.annotation.watermark_text = s;
                    }
                }
                "anno_watermark_color" => {
                    if let Some(c) = parse_theme_color(&unescape_toml(val)) {
                        cfg.annotation.watermark_color = c;
                    }
                }
                "anno_watermark_size" => {
                    if let Ok(n) = val.parse::<u32>() {
                        cfg.annotation.watermark_size = n.clamp(12, 64);
                    }
                }
                "anno_watermark_opacity" => {
                    if let Ok(n) = val.parse::<u8>() {
                        cfg.annotation.watermark_opacity = n.clamp(5, 100);
                    }
                }
                "anno_watermark_angle" => {
                    if let Ok(n) = val.parse::<i32>() {
                        if matches!(n, -45 | -30 | 0 | 30) {
                            cfg.annotation.watermark_angle = n;
                        }
                    }
                }
                "anno_watermark_spacing" => {
                    if let Ok(n) = val.parse::<u32>() {
                        cfg.annotation.watermark_spacing = n.clamp(36, 240);
                    }
                }
                "anno_arrow_group_polyline" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.annotation.arrow_group_polyline = b;
                    }
                }
                "anno_text_group_watermark" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.annotation.text_group_watermark = b;
                    }
                }
                _ => {}
            }
        }
        if !has_interval && !cfg.auto_check_update {
            cfg.update_check_interval = "manual".into();
        }
        if cfg.skipped_version.is_empty() {
            cfg.skipped_version.clone_from(&cfg.ignored_update_version);
        }
        cfg.ignored_update_version.clone_from(&cfg.skipped_version);
        cfg.auto_check_update = cfg.update_check_interval != "manual";
        cfg.hotkey_capture_extra =
            normalize_extra_capture_hotkeys(&cfg.hotkey_capture, cfg.hotkey_capture_extra);
        cfg
    }
}

/// 切换配置与数据目录的结果。
#[derive(Debug, Clone)]
pub enum DataDirSwitchOutcome {
    Unchanged,
    Migrated(AppConfig),
    SwitchedExisting(AppConfig),
}

/// 规范化附加全局截图快捷键列表：解析格式化、去重（含与主快捷键冲突）并限制上限。
pub fn normalize_extra_capture_hotkeys(primary: &str, extras: Vec<String>) -> Vec<String> {
    let primary_effective = if primary.trim().is_empty() {
        DEFAULT_CAPTURE_HOTKEY
    } else {
        primary.trim()
    };
    let primary_label = parse_hotkey(primary_effective)
        .map(|p| p.label)
        .unwrap_or_else(|| primary_effective.to_string());

    let mut out = Vec::with_capacity(MAX_EXTRA_CAPTURE_HOTKEYS);
    for raw in extras {
        let Some(parsed) = parse_hotkey(&raw) else {
            continue;
        };
        if parsed.label.eq_ignore_ascii_case(&primary_label)
            || out
                .iter()
                .any(|e: &String| e.eq_ignore_ascii_case(&parsed.label))
        {
            continue;
        }
        out.push(parsed.label);
        if out.len() >= MAX_EXTRA_CAPTURE_HOTKEYS {
            break;
        }
    }
    out
}

fn normalize_dir_key(path: &Path) -> String {
    let s = path.to_string_lossy().trim().replace('/', "\\");
    s.trim_end_matches('\\').to_ascii_lowercase()
}

fn resolve_initial_data_dir() -> PathBuf {
    if let Some(custom) = read_custom_data_dir_from_registry() {
        if !custom.as_os_str().is_empty() {
            return custom;
        }
    }
    AppConfig::default_app_data_dir()
}

fn read_custom_data_dir_from_registry() -> Option<PathBuf> {
    unsafe {
        let mut bytes: u32 = 0;
        let status = RegGetValueW(
            HKEY_CURRENT_USER,
            DATA_DIR_REG_SUBKEY,
            DATA_DIR_REG_VALUE,
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut bytes),
        );
        if status != ERROR_SUCCESS || bytes < 2 {
            return None;
        }
        let mut buf = vec![0u16; (bytes as usize).div_ceil(2) + 1];
        let mut actual_bytes = (buf.len() * 2) as u32;
        let status = RegGetValueW(
            HKEY_CURRENT_USER,
            DATA_DIR_REG_SUBKEY,
            DATA_DIR_REG_VALUE,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut actual_bytes),
        );
        if status != ERROR_SUCCESS {
            return None;
        }
        let nul = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let val = String::from_utf16_lossy(&buf[..nul]).trim().to_string();
        (!val.is_empty()).then(|| PathBuf::from(val))
    }
}

fn write_custom_data_dir_to_registry(path: Option<&Path>) -> std::io::Result<()> {
    unsafe {
        match path {
            Some(dir) => {
                let mut hkey = HKEY::default();
                let status = RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    DATA_DIR_REG_SUBKEY,
                    0,
                    None,
                    REG_OPTION_NON_VOLATILE,
                    KEY_SET_VALUE,
                    None,
                    &mut hkey,
                    None,
                );
                if status != ERROR_SUCCESS {
                    return Err(std::io::Error::other(format!(
                        "RegCreateKeyExW failed: {:?}",
                        status
                    )));
                }
                let wide: Vec<u16> = dir
                    .to_string_lossy()
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();
                let bytes = std::slice::from_raw_parts(wide.as_ptr().cast::<u8>(), wide.len() * 2);
                let set_status = RegSetValueExW(hkey, DATA_DIR_REG_VALUE, 0, REG_SZ, Some(bytes));
                let _ = RegCloseKey(hkey);
                if set_status != ERROR_SUCCESS {
                    return Err(std::io::Error::other(format!(
                        "RegSetValueExW failed: {:?}",
                        set_status
                    )));
                }
            }
            None => {
                let mut hkey = HKEY::default();
                let open_status = RegOpenKeyExW(
                    HKEY_CURRENT_USER,
                    DATA_DIR_REG_SUBKEY,
                    0,
                    KEY_SET_VALUE,
                    &mut hkey,
                );
                if open_status == ERROR_FILE_NOT_FOUND || open_status == ERROR_PATH_NOT_FOUND {
                    return Ok(());
                }
                if open_status != ERROR_SUCCESS {
                    return Err(std::io::Error::other(format!(
                        "RegOpenKeyExW failed: {:?}",
                        open_status
                    )));
                }
                let del_status = RegDeleteValueW(hkey, DATA_DIR_REG_VALUE);
                let _ = RegCloseKey(hkey);
                if del_status != ERROR_SUCCESS
                    && del_status != ERROR_FILE_NOT_FOUND
                    && del_status != ERROR_PATH_NOT_FOUND
                {
                    return Err(std::io::Error::other(format!(
                        "RegDeleteValueW failed: {:?}",
                        del_status
                    )));
                }
            }
        }
    }
    Ok(())
}

/// 将 `old_dir` 下的 `config.toml`、`history/` 与 `error.log` 迁移到 `new_dir`。
///
/// 返回 `Ok(true)` 表示目标目录已存在 `config.toml`（直接切换而不覆盖原有备份）；
/// 返回 `Ok(false)` 表示已完成迁移并清理旧目录文件。
fn migrate_data_dir_files(old_dir: &Path, new_dir: &Path) -> std::io::Result<bool> {
    fs::create_dir_all(new_dir)?;
    // 校验目标目录可写权限后再执行迁移，避免切换后无法保存配置与历史截图
    let probe = new_dir.join(".rustpin_write_probe");
    fs::write(&probe, b"ok")?;
    let _ = fs::remove_file(&probe);

    if new_dir.join("config.toml").is_file() {
        return Ok(true);
    }

    let old_cfg = old_dir.join("config.toml");
    if old_cfg.is_file() {
        fs::copy(&old_cfg, new_dir.join("config.toml"))?;
    }

    let old_log = old_dir.join("error.log");
    if old_log.is_file() {
        let _ = fs::copy(&old_log, new_dir.join("error.log"));
    }

    let old_hist = old_dir.join("history");
    let new_hist = new_dir.join("history");
    if old_hist.is_dir() {
        fs::create_dir_all(&new_hist)?;
        for entry in fs::read_dir(&old_hist)? {
            let entry = entry?;
            let src = entry.path();
            if src.is_file() {
                let file_name = entry.file_name();
                if file_name == "index.tsv" {
                    continue;
                }
                fs::copy(&src, new_hist.join(&file_name))?;
            }
        }
        let old_index = old_hist.join("index.tsv");
        if old_index.is_file() {
            if let Ok(content) = fs::read_to_string(&old_index) {
                let mut rewritten = String::new();
                for line in content.lines() {
                    let parts: Vec<&str> = line.split('\t').collect();
                    if parts.len() >= 6 {
                        let fname = Path::new(parts[5])
                            .file_name()
                            .map(|n| new_hist.join(n))
                            .unwrap_or_else(|| PathBuf::from(parts[5]));
                        rewritten.push_str(&format!(
                            "{}\t{}\t{}\t{}\t{}\t{}\n",
                            parts[0],
                            parts[1],
                            parts[2],
                            parts[3],
                            parts[4],
                            fname.display()
                        ));
                    }
                }
                fs::write(new_hist.join("index.tsv"), rewritten)?;
            }
        }
        let _ = fs::remove_dir_all(&old_hist);
    }

    let _ = fs::remove_file(&old_cfg);
    let _ = fs::remove_file(&old_log);
    let _ = fs::remove_dir(old_dir);

    Ok(false)
}

/// 同步 Windows 当前用户开机自启注册表项。
pub fn apply_auto_start(enabled: bool) -> std::io::Result<()> {
    if enabled {
        let exe = std::env::current_exe()?;
        let exe_str = format!("\"{}\"", exe.display());
        let status = Command::new("reg")
            .args([
                "add",
                RUN_REG_KEY,
                "/v",
                RUN_VALUE_NAME,
                "/t",
                "REG_SZ",
                "/d",
                &exe_str,
                "/f",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .status()?;
        if !status.success() {
            return Err(std::io::Error::other("reg add failed"));
        }
    } else {
        let _ = Command::new("reg")
            .args(["delete", RUN_REG_KEY, "/v", RUN_VALUE_NAME, "/f"])
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }
    Ok(())
}

fn default_save_dir() -> PathBuf {
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let pics = PathBuf::from(&profile).join("Pictures").join("RustPin");
        return pics;
    }
    PathBuf::from("RustPinCaptures")
}

fn escape_toml(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn unescape_toml(raw: &str) -> String {
    let trimmed = raw.trim();
    let inner = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(trimmed);
    inner.replace("\\\"", "\"").replace("\\\\", "\\")
}

/// 校验配置中的主题色，坏值回退默认蓝或浅灰，避免手改配置后界面丢失颜色。
pub fn normalize_theme_color(raw: &str, fallback: &str) -> String {
    parse_theme_color(&unescape_toml(raw))
        .map(format_hex_rgb)
        .unwrap_or_else(|| fallback.into())
}
fn format_hex_rgb(c: Rgba) -> String {
    if c.a == 255 {
        format!("#{:02X}{:02X}{:02X}", c.r, c.g, c.b)
    } else {
        format!("#{:02X}{:02X}{:02X}{:02X}", c.r, c.g, c.b, c.a)
    }
}

pub fn parse_theme_color(s: &str) -> Option<Rgba> {
    let hex = s.trim().strip_prefix('#')?;
    match hex.len() {
        6 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            Some(Rgba::new(r, g, b, 255))
        }
        8 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
            Some(Rgba::new(r, g, b, a))
        }
        _ => None,
    }
}

const fn shape_kind_key(k: ShapeKind) -> &'static str {
    match k {
        ShapeKind::Rect => "rect",
        ShapeKind::Ellipse => "ellipse",
    }
}

fn parse_shape_kind(s: &str) -> ShapeKind {
    match s {
        "ellipse" => ShapeKind::Ellipse,
        _ => ShapeKind::Rect,
    }
}

const fn line_style_key(s: LineStyle) -> &'static str {
    match s {
        LineStyle::Solid => "solid",
        LineStyle::Dash => "dash",
        LineStyle::Dot => "dot",
        LineStyle::DashDot => "dash_dot",
        LineStyle::DashDotDot => "dash_dot_dot",
    }
}

fn parse_line_style(s: &str) -> LineStyle {
    match s {
        "dash" => LineStyle::Dash,
        "dot" => LineStyle::Dot,
        "dash_dot" => LineStyle::DashDot,
        "dash_dot_dot" => LineStyle::DashDotDot,
        _ => LineStyle::Solid,
    }
}

const fn arrow_style_key(s: ArrowStyle) -> &'static str {
    match s {
        ArrowStyle::OpenSingle => "open_single",
        ArrowStyle::OpenDouble => "open_double",
        ArrowStyle::FilledSingle => "filled_single",
        ArrowStyle::FilledDouble => "filled_double",
        ArrowStyle::Tapered => "tapered",
        ArrowStyle::Dimension => "dimension",
        ArrowStyle::DimensionArrow => "dimension_arrow",
    }
}

fn parse_arrow_style(s: &str) -> ArrowStyle {
    match s {
        "open_double" => ArrowStyle::OpenDouble,
        "filled_single" => ArrowStyle::FilledSingle,
        "filled_double" => ArrowStyle::FilledDouble,
        "tapered" => ArrowStyle::Tapered,
        "dimension" => ArrowStyle::Dimension,
        "dimension_arrow" => ArrowStyle::DimensionArrow,
        _ => ArrowStyle::OpenSingle,
    }
}

const fn step_format_key(f: StepFormat) -> &'static str {
    match f {
        StepFormat::Arabic => "arabic",
        StepFormat::Roman => "roman",
        StepFormat::LowerAlpha => "lower_alpha",
        StepFormat::UpperAlpha => "upper_alpha",
        StepFormat::Chinese => "chinese",
    }
}

fn parse_step_format(s: &str) -> StepFormat {
    match s {
        "roman" => StepFormat::Roman,
        "lower_alpha" => StepFormat::LowerAlpha,
        "upper_alpha" => StepFormat::UpperAlpha,
        "chinese" => StepFormat::Chinese,
        _ => StepFormat::Arabic,
    }
}

const fn stroke_mode_key(m: StrokeMode) -> &'static str {
    match m {
        StrokeMode::Rect => "rect",
        StrokeMode::Brush => "brush",
    }
}

fn parse_stroke_mode(s: &str) -> StrokeMode {
    match s {
        "rect" => StrokeMode::Rect,
        _ => StrokeMode::Brush,
    }
}

const fn mosaic_effect_key(e: MosaicEffect) -> &'static str {
    match e {
        MosaicEffect::Pixelate => "pixelate",
        MosaicEffect::Blur => "blur",
    }
}

fn parse_mosaic_effect(s: &str) -> MosaicEffect {
    match s {
        "blur" => MosaicEffect::Blur,
        _ => MosaicEffect::Pixelate,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_round_trip_preserves_fields() {
        let cfg = AppConfig {
            auto_save: true,
            save_dir: r"C:\Users\Demo\Pictures\RustPin".into(),
            file_prefix: "Shot".into(),
            save_name_format: "timestamp".into(),
            pin_card_style: "minimal".into(),
            pin_double_click: "reset".into(),
            pin_default_topmost: false,
            record_format: "gif".into(),
            record_fps: 15,
            record_delay: 5,
            ocr_engine: "ai".into(),
            ocr_fallback_windows: false,
            local_ocr_bridge: r"C:\Tools\ocr_bridge.exe".into(),
            local_ocr_exe: r"C:\Tools\WeChatOCR.exe".into(),
            local_ocr_dir: r"C:\Tools\runtime".into(),
            pp_ocr_worker: r"C:\Tools\ppocr.exe".into(),
            pp_ocr_models: r"C:\Tools\models".into(),
            ai_ocr_protocol: "ollama".into(),
            ai_ocr_endpoint: "https://api.example.com/v1/chat/completions".into(),
            ai_ocr_model: "gpt-4o-mini".into(),
            ai_ocr_api_key: "sk-test-123".into(),
            translate_engine: "ai".into(),
            translate_protocol: "anthropic".into(),
            translate_endpoint: "https://api.example.com/v1/messages".into(),
            translate_model: "claude-sonnet-5-5".into(),
            translate_api_key: "sk-translate-123".into(),
            translate_target_lang: "ja".into(),
            translate_free_priority: "google".into(),
            auto_start: true,
            notify_on_startup: false,
            update_source: "github".into(),
            auto_check_update: false,
            ignored_update_version: "v0.4.0".into(),
            update_check_interval: "manual".into(),
            last_check_time: 1_700_000_000,
            skipped_version: "v0.4.0".into(),
            update_etag: "W/\"release-test\"".into(),
            update_retry_at: 1_700_003_600,
            update_failures: 2,
            show_shortcut_guide: false,
            default_window_snap: true,
            history_limit: 80,
            hotkey_capture: "Ctrl+Alt+A".into(),
            hotkey_capture_extra: vec!["PrintScreen".into(), "Ctrl+Shift+S".into()],
            hotkey_quick_copy: "Ctrl+~".into(),
            hotkey_delayed_capture: "Ctrl+Shift+F8".into(),
            hotkey_pin: "Ctrl+Alt+P".into(),
            hotkey_toggle_pins: "Ctrl+Shift+H".into(),
            hotkey_translate: "Ctrl+Alt+Y".into(),
            recent_colors: vec!["#2589FF".into(), "rgb(255, 71, 87)".into()],
            theme_button_color: "#123456".into(),
            theme_button_hover_color: "#234567".into(),
            theme_border_color: "#345678".into(),
            theme_control_border_color: "#456789".into(),
            last_selection: Some(PhysicalRect::new(100, 200, 640, 480)),
            annotation: AnnotationPrefs {
                palette: [
                    Rgba::new(0xD8, 0x4A, 0x2F, 0xCC),
                    Rgba::new(0xE5, 0xC1, 0x58, 0xFF),
                    Rgba::new(0x68, 0xAD, 0x64, 0xFF),
                    Rgba::new(0x5D, 0x92, 0xE8, 0xFF),
                    Rgba::new(0x1F, 0x23, 0x29, 0xFF),
                    Rgba::new(0xFF, 0xFF, 0xFF, 0xFF),
                ],
                color: Rgba::new(0x5D, 0x92, 0xE8, 0xCC),
                thickness: 14,
                shape_kind: ShapeKind::Ellipse,
                shape_filled: true,
                shape_corner_radius: 18,
                line_style: LineStyle::DashDot,
                arrow_style: ArrowStyle::FilledDouble,
                text_size: 32,
                text_bold: false,
                text_italic: true,
                text_outline: false,
                step_format: StepFormat::Roman,
                step_size: 48,
                mosaic_mode: StrokeMode::Brush,
                mosaic_effect: MosaicEffect::Blur,
                mosaic_strength: 24,
                mosaic_brush_size: 36,
                eraser_mode: StrokeMode::Rect,
                eraser_size: 28,
                watermark_text: "机密文档".into(),
                watermark_color: Rgba::new(0x1F, 0x23, 0x29, 0xFF),
                watermark_size: 30,
                watermark_opacity: 42,
                watermark_angle: -45,
                watermark_spacing: 120,
                arrow_group_polyline: true,
                text_group_watermark: true,
            },
        };
        let toml = cfg.to_toml_string();
        let parsed = AppConfig::from_toml_str(&toml);
        assert_eq!(cfg, parsed);
        assert_eq!(parsed.record_delay, 5);

        let defaults = AppConfig::from_toml_str("");
        assert!(defaults.notify_on_startup);
        assert!(!AppConfig::from_toml_str("notify_on_startup = false\n").notify_on_startup);

        let redacted = AppConfig::from_toml_str(&cfg.to_toml_string_redacted());
        assert!(redacted.ai_ocr_api_key.is_empty());
        assert_eq!(redacted.ai_ocr_endpoint, cfg.ai_ocr_endpoint);
        assert!(redacted.translate_api_key.is_empty());
        assert_eq!(redacted.translate_endpoint, cfg.translate_endpoint);
    }

    #[test]
    fn update_settings_migrate_old_configs_and_keep_new_frequency() {
        let defaults = AppConfig::from_toml_str("");
        assert!(defaults.auto_check_update);
        assert_eq!(defaults.update_check_interval, "daily");
        let old = AppConfig::from_toml_str(
            "auto_check_update = false\nignored_update_version = \"v1.2.3\"\n",
        );
        assert_eq!(old.update_check_interval, "manual");
        assert_eq!(old.skipped_version, "v1.2.3");
        let weekly = AppConfig::from_toml_str(
            "auto_check_update = false\nupdate_check_interval = \"weekly\"\n",
        );
        assert!(weekly.auto_check_update);
        assert_eq!(weekly.update_check_interval, "weekly");
        assert_eq!(AppConfig::from_toml_str(&weekly.to_toml_string()), weekly);
    }

    #[test]
    fn successful_and_failed_checks_update_only_schedule_metadata() {
        use crate::updater::{ReleaseCheck, UpdateCheckResult};
        let mut cfg = AppConfig {
            update_etag: "old".into(),
            ..AppConfig::default()
        };
        let original_theme = cfg.theme_button_color.clone();
        let failed = ReleaseCheck {
            result: UpdateCheckResult::Failed("offline".into()),
            etag: None,
        };
        cfg.record_update_check(&failed, true);
        assert_eq!(cfg.last_check_time, 0);
        assert_eq!(cfg.update_failures, 1);
        assert!(cfg.update_retry_at > crate::update_schedule::unix_now());
        cfg.record_update_check(&failed, false);
        assert_eq!(cfg.update_failures, 1);
        cfg.record_update_check(
            &ReleaseCheck {
                result: UpdateCheckResult::NotModified,
                etag: Some("new".into()),
            },
            true,
        );
        assert!(cfg.last_check_time > 0);
        assert_eq!(cfg.update_retry_at, 0);
        assert_eq!(cfg.update_failures, 0);
        assert_eq!(cfg.update_etag, "new");
        assert_eq!(cfg.theme_button_color, original_theme);
    }

    #[test]
    fn theme_color_config_parses_and_falls_back() {
        let cfg = AppConfig::from_toml_str(
            "theme_button_color = \"#336699CC\"\n\
             theme_button_hover_color = \"bad\"\n\
             theme_border_color = \"#AABBCC\"\n\
             theme_control_border_color = \"#112233\"\n",
        );
        assert_eq!(cfg.theme_accent_rgba(), Rgba::new(0x33, 0x66, 0x99, 0xCC));
        assert_eq!(cfg.theme_accent_hover_rgba(), theme::ACCENT_HOVER);
        assert_eq!(
            cfg.theme_border_color_rgba(),
            Rgba::new(0xAA, 0xBB, 0xCC, 0xFF)
        );
        assert_eq!(
            cfg.theme_control_border_color_rgba(),
            Rgba::new(0x11, 0x22, 0x33, 0xFF)
        );
    }
    #[test]
    fn merge_record_prefs_from_takes_disk_values() {
        let mut mem = AppConfig {
            record_format: "mp4".into(),
            record_fps: 60,
            record_delay: 0,
            history_limit: 20,
            ..Default::default()
        };
        let disk = AppConfig {
            record_format: "gif".into(),
            record_fps: 30,
            record_delay: 5,
            history_limit: 80,
            ..Default::default()
        };
        mem.merge_record_prefs_from(&disk);
        assert_eq!(mem.record_format, "gif");
        assert_eq!(mem.record_fps, 30);
        assert_eq!(mem.record_delay, 5);
        assert_eq!(mem.history_limit, 20, "非录屏字段不应被磁盘快照覆盖");
    }

    #[test]
    fn push_recent_color_deduplicates_and_caps_at_ten() {
        let mut cfg = AppConfig::default();
        for i in 0..12 {
            cfg.push_recent_color(&format!("#0000{i:02X}"));
        }
        assert_eq!(cfg.recent_colors.len(), 10);
        assert_eq!(cfg.recent_colors[0], "#00000B");
        cfg.push_recent_color("#000005");
        assert_eq!(cfg.recent_colors.len(), 10);
        assert_eq!(cfg.recent_colors[0], "#000005");
    }

    #[test]
    fn extra_capture_hotkeys_deduplicate_and_exclude_primary() {
        let out = normalize_extra_capture_hotkeys(
            "",
            vec![
                "f1".into(),
                "printscreen".into(),
                "Ctrl+Alt+A".into(),
                "alt+ctrl+a".into(),
                "A".into(),
                "F4".into(),
                "F5".into(),
                "F6".into(),
                "F7".into(),
            ],
        );
        assert_eq!(out, vec!["PrintScreen", "Ctrl+Alt+A", "F4", "F5", "F6"]);
    }

    #[test]
    fn migrate_data_dir_moves_config_and_rewrites_history_index() {
        let base = std::env::temp_dir().join(format!(
            "rustpin_migrate_test_{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let old_dir = base.join("old");
        let new_dir = base.join("new");
        fs::create_dir_all(old_dir.join("history")).unwrap();
        fs::write(old_dir.join("config.toml"), "auto_save = true\n").unwrap();
        fs::write(old_dir.join("error.log"), "warn\n").unwrap();
        let shot_src = old_dir.join("history").join("shot_1.png");
        fs::write(&shot_src, b"pngdata").unwrap();
        fs::write(
            old_dir.join("history").join("index.tsv"),
            format!("1\t100\t10\t10\t复制\t{}\n", shot_src.display()),
        )
        .unwrap();

        let used_existing = migrate_data_dir_files(&old_dir, &new_dir).unwrap();
        assert!(!used_existing);
        assert!(new_dir.join("config.toml").is_file());
        assert!(new_dir.join("error.log").is_file());
        assert!(new_dir.join("history").join("shot_1.png").is_file());
        let idx = fs::read_to_string(new_dir.join("history").join("index.tsv")).unwrap();
        assert!(idx.contains(
            &new_dir
                .join("history")
                .join("shot_1.png")
                .to_string_lossy()
                .to_string()
        ));
        assert!(!old_dir.exists());

        let _ = fs::remove_dir_all(&base);
    }
}
