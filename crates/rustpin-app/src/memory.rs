//! 空闲常驻内存回收协调模块。
//!
//! 统一在截屏、贴图、录屏、长截图、设置与历史等瞬态界面关闭，或进入托盘空闲巡检时：
//! 1. 关闭超时闲置的本地 OCR（MMMojo）后台子进程会话；
//! 2. 在完全无活跃浮窗与贴图时释放线程级 Direct2D / DirectWrite 渲染目标与缓存；
//! 3. 紧缩进程默认堆并修剪工作集，使静默托盘常驻内存及时回落至低位。

use std::time::Duration;

const OCR_IDLE_TTL: Duration = Duration::from_secs(180);

/// 判断所有瞬态窗口与贴图是否均已关闭（纯托盘待机状态）。
pub fn is_fully_idle(has_active_overlay: bool) -> bool {
    !has_active_overlay
        && crate::pin::active_pin_count() == 0
        && !crate::settings_ui::is_open()
        && !crate::history_ui::is_open()
        && crate::translate_ui::active_count() == 0
        && crate::image_editor::active_count() == 0
        && !crate::stitch_ui::is_active()
        && !crate::record_ui::is_active()
}

/// 瞬态窗口（设置、历史、贴图、翻译、长截图、录屏等）关闭后触发内存回收。
pub fn reclaim_after_transient_close() {
    reclaim_with_overlay_state(false);
}

/// 截屏 Overlay 结束或定时巡检时按当前活跃状态回收空闲缓存与工作集。
pub fn reclaim_with_overlay_state(has_active_overlay: bool) {
    let _ = rustpin_ocr::mmmojo_ocr::shutdown_idle_session(OCR_IDLE_TTL);
    if is_fully_idle(has_active_overlay) {
        crate::text::release_dwrite_cache();
    }
    rustpin_platform::trim_working_set();
}

/// 低频托盘空闲巡检（如每 60 秒一次）：仅在回收过期 OCR 会话或彻底空闲时修剪工作集。
pub fn periodic_idle_maintenance(has_active_overlay: bool) {
    let ocr_closed = rustpin_ocr::mmmojo_ocr::shutdown_idle_session(OCR_IDLE_TTL);
    if is_fully_idle(has_active_overlay) {
        crate::text::release_dwrite_cache();
        rustpin_platform::trim_working_set();
    } else if ocr_closed {
        rustpin_platform::trim_working_set();
    }
}
