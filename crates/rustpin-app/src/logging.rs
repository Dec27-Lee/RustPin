//! 零外部依赖的轻量级 `tracing` 日志订阅器与诊断日志导出模块。
//!
//! - Debug 构建：输出 `INFO/WARN/ERROR` 到标准错误，同时将 `WARN/ERROR` 追加写入 `error.log`；
//! - Release 构建：配合 `tracing/release_max_level_warn` 编译期裁剪 `INFO/DEBUG`，
//!   仅在发生 `WARN/ERROR` 时惰性追加写入 `<data_dir>\error.log`（自动截断上限 256 KB），
//!   彻底移除 `tracing-subscriber` + `regex-automata` 带来的数百 KB 体积与初始化开销；
//! - 诊断导出：按需汇总版本、环境、显示器 DPI、脱敏配置与 `error.log`，供用户反馈问题排查。

use std::fmt::{self, Write as _};
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Mutex;

use rustpin_core::MonitorInfo;
use rustpin_platform::{enumerate_monitors, local_datetime_stamp};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Level, Metadata, Subscriber};

use crate::config::AppConfig;
use crate::updater::CURRENT_VERSION;

const MAX_LOG_BYTES: u64 = 256 * 1024;
const ERROR_LOG_FILE: &str = "error.log";

struct FieldCollector {
    message: String,
    fields: String,
}

impl FieldCollector {
    fn new() -> Self {
        Self {
            message: String::new(),
            fields: String::new(),
        }
    }
}

impl Visit for FieldCollector {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message.push_str(value);
        } else {
            let _ = write!(self.fields, " {}={}", field.name(), value);
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if field.name() == "message" {
            let _ = write!(self.message, "{value:?}");
        } else {
            let _ = write!(self.fields, " {}={value:?}", field.name());
        }
    }
}

struct LiteSubscriber {
    file_lock: Mutex<()>,
}

impl LiteSubscriber {
    fn append_error_log(&self, level: &Level, target: &str, collector: &FieldCollector) {
        let _guard = self.file_lock.lock();
        let dir = AppConfig::app_data_dir();
        if fs::create_dir_all(&dir).is_err() {
            return;
        }
        let path = dir.join(ERROR_LOG_FILE);
        if let Ok(meta_file) = fs::metadata(&path) {
            if meta_file.len() > MAX_LOG_BYTES {
                let _ = fs::remove_file(&path);
            }
        }
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
            let stamp = local_datetime_stamp();
            let _ = writeln!(
                file,
                "[{stamp}] [{level}] {target}: {}{}",
                collector.message, collector.fields
            );
        }
    }
}

impl Subscriber for LiteSubscriber {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        #[cfg(debug_assertions)]
        {
            *metadata.level() <= Level::INFO
        }
        #[cfg(not(debug_assertions))]
        {
            *metadata.level() <= Level::WARN
        }
    }

    fn new_span(&self, _span: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }

    fn record(&self, _span: &Id, _values: &Record<'_>) {}

    fn record_follows_from(&self, _span: &Id, _follows: &Id) {}

    fn event(&self, event: &Event<'_>) {
        let meta = event.metadata();
        if !self.enabled(meta) {
            return;
        }
        let mut collector = FieldCollector::new();
        event.record(&mut collector);
        let level = meta.level();
        let target = meta.target();

        #[cfg(debug_assertions)]
        {
            eprintln!(
                "[{level}] {target}: {}{}",
                collector.message, collector.fields
            );
        }

        if *level <= Level::WARN {
            self.append_error_log(level, target, &collector);
        }
    }

    fn enter(&self, _span: &Id) {}

    fn exit(&self, _span: &Id) {}
}

/// 注册全局轻量级日志订阅器。
pub fn init_logging() {
    let subscriber = LiteSubscriber {
        file_lock: Mutex::new(()),
    };
    let _ = tracing::subscriber::set_global_default(subscriber);
}

/// 获取当前数据目录下的错误日志文件路径。
pub fn log_file_path() -> PathBuf {
    AppConfig::app_data_dir().join(ERROR_LOG_FILE)
}

/// 生成导出日志的默认文件名（带本地日期时间，避免覆盖历史反馈文件）。
pub fn default_export_log_filename() -> String {
    format!("RustPin_log_{}.log", local_datetime_stamp())
}

/// 导出日志默认保存目录：优先桌面，不可用时回退至应用数据目录。
pub fn default_export_log_dir() -> PathBuf {
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        let desktop = PathBuf::from(profile).join("Desktop");
        if desktop.is_dir() {
            return desktop;
        }
    }
    AppConfig::app_data_dir()
}

/// 采集当前版本、显示器 DPI、脱敏配置与运行错误日志，生成便于问题排查的完整诊断日志文本。
pub fn build_diagnostic_log(config: &AppConfig) -> String {
    let exported_at = local_datetime_stamp();
    let data_dir = AppConfig::app_data_dir();
    let monitors = enumerate_monitors().map_err(|e| e.to_string());
    let log_path = log_file_path();
    let error_log = match fs::read_to_string(&log_path) {
        Ok(content) => Ok(Some(content)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.to_string()),
    };
    let build_mode = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    format_diagnostic_log(
        &exported_at,
        CURRENT_VERSION,
        build_mode,
        std::env::consts::ARCH,
        &data_dir.to_string_lossy(),
        monitors.as_deref().map_err(String::as_str),
        &config.to_toml_string_redacted(),
        error_log
            .as_ref()
            .map(|opt| opt.as_deref())
            .map_err(String::as_str),
    )
}

#[allow(clippy::too_many_arguments)]
fn format_diagnostic_log(
    exported_at: &str,
    version: &str,
    build_mode: &str,
    arch: &str,
    data_dir: &str,
    monitors: Result<&[MonitorInfo], &str>,
    redacted_config: &str,
    error_log: Result<Option<&str>, &str>,
) -> String {
    let mut out = String::with_capacity(2048);
    let _ = writeln!(out, "=== RustPin 诊断日志 ===");
    let _ = writeln!(out, "导出时间: {exported_at}");
    let _ = writeln!(out, "软件版本: v{version}");
    let _ = writeln!(out, "构建信息: {build_mode} ({arch})");
    let _ = writeln!(out, "数据目录: {data_dir}");
    let _ = writeln!(out);

    let _ = writeln!(out, "=== 显示器与 DPI ===");
    match monitors {
        Ok(list) if !list.is_empty() => {
            for m in list {
                let scale_pct = ((m.dpi as f32 / 96.0) * 100.0).round() as u32;
                let primary = if m.is_primary { " [主屏]" } else { "" };
                let _ = writeln!(
                    out,
                    "#{}: {} {}x{} @ ({},{}) DPI={} ({}%){primary}",
                    m.id,
                    m.name,
                    m.bounds.width,
                    m.bounds.height,
                    m.bounds.x,
                    m.bounds.y,
                    m.dpi,
                    scale_pct
                );
            }
        }
        Ok(_) => {
            let _ = writeln!(out, "(未检测到显示器)");
        }
        Err(err) => {
            let _ = writeln!(out, "(枚举显示器失败: {err})");
        }
    }
    let _ = writeln!(out);

    let _ = writeln!(out, "=== 当前配置（已脱敏） ===");
    out.push_str(redacted_config.trim_end());
    let _ = writeln!(out);
    let _ = writeln!(out);

    let _ = writeln!(out, "=== 运行日志 ({ERROR_LOG_FILE}) ===");
    match error_log {
        Ok(Some(text)) if !text.trim().is_empty() => {
            out.push_str(text.trim_end());
            let _ = writeln!(out);
        }
        Ok(_) => {
            let _ = writeln!(out, "(暂无错误或警告日志记录)");
        }
        Err(err) => {
            let _ = writeln!(out, "(读取日志文件失败: {err})");
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use rustpin_core::{MonitorInfo, PhysicalRect};

    use super::*;

    #[test]
    fn diagnostic_log_includes_metadata_redacted_config_and_error_log() {
        let cfg = AppConfig {
            ai_ocr_api_key: "sk-super-secret-value".into(),
            ..Default::default()
        };
        let monitors = [MonitorInfo {
            id: 0,
            name: r"\\.\DISPLAY1".into(),
            bounds: PhysicalRect::new(0, 0, 2560, 1440),
            dpi: 144,
            is_primary: true,
        }];
        let report = format_diagnostic_log(
            "2026-12-14_15-30-00",
            "0.4.0",
            "release",
            "x86_64",
            r"C:\Users\demo\AppData\Roaming\RustPin",
            Ok(&monitors),
            &cfg.to_toml_string_redacted(),
            Ok(Some(
                "[2026-12-14_15-20-00] [ERROR] rustpin: sample error\n",
            )),
        );

        assert!(report.contains("软件版本: v0.4.0"));
        assert!(report.contains("2560x1440"));
        assert!(report.contains("150%"));
        assert!(report.contains("[主屏]"));
        assert!(report.contains("sample error"));
        assert!(!report.contains("sk-super-secret-value"));
    }

    #[test]
    fn diagnostic_log_handles_missing_error_log_gracefully() {
        let cfg = AppConfig::default();
        let report = format_diagnostic_log(
            "2026-12-14_15-30-00",
            "0.4.0",
            "debug",
            "x86_64",
            r"C:\RustPin",
            Ok(&[]),
            &cfg.to_toml_string_redacted(),
            Ok(None),
        );

        assert!(report.contains("(未检测到显示器)"));
        assert!(report.contains("(暂无错误或警告日志记录)"));
    }
}
