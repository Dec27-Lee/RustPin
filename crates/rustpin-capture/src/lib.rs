pub mod dxgi;
pub mod dxgi_region;
pub mod error;
pub mod gdi;

use rustpin_core::{virtual_bounds, CapturedFrame, MonitorInfo, PhysicalRect};
use tracing::{debug, warn};

pub use error::CaptureError;

/// 录屏专用的常驻采集器：优先 DXGI 持久复制会话，初始化失败时回落 GDI。
///
/// 与 [`capture_desktop`] 分开，避免影响截图 / 贴图 / 长截图链路。
pub enum RecordingCapturer {
    Dxgi(dxgi_region::DxgiRegionCapturer),
    Gdi(gdi::GdiRegionCapturer),
}

impl RecordingCapturer {
    /// 建立采集器；DXGI 不可用时只告警并回落 GDI。
    pub fn new(bounds: PhysicalRect) -> Result<Self, CaptureError> {
        match dxgi_region::DxgiRegionCapturer::new(bounds) {
            Ok(capturer) => Ok(Self::Dxgi(capturer)),
            Err(err) => {
                warn!("DXGI recording capture unavailable ({err}), falling back to GDI BitBlt");
                gdi::GdiRegionCapturer::new(bounds).map(Self::Gdi)
            }
        }
    }

    /// 当前生效的采集后端，用于日志与完成卡片。
    pub const fn backend(&self) -> &'static str {
        match self {
            Self::Dxgi(_) => "dxgi",
            Self::Gdi(_) => "gdi",
        }
    }

    /// DXGI 后端覆盖的输出数量（跨屏选区 > 1）；GDI 恒为 1。
    pub fn output_count(&self) -> usize {
        match self {
            Self::Dxgi(capturer) => capturer.output_count(),
            Self::Gdi(_) => 1,
        }
    }

    /// 抓一帧到 `dst`。返回 `true` 表示有新内容；
    /// 返回 `false` 表示这一拍画面没有变化（DXGI 静止语义），`dst` 保持上一帧内容。
    pub fn capture_into(
        &mut self,
        dst: &mut CapturedFrame,
        draw_cursor: bool,
    ) -> Result<bool, CaptureError> {
        match self {
            Self::Dxgi(capturer) => capturer.capture_into(dst, draw_cursor),
            Self::Gdi(capturer) => capturer.capture_into(dst, draw_cursor).map(|()| true),
        }
    }
}

/// 优先走 DXGI GPU 抓屏（HDR 显示器才做 FP16 色调映射，SDR 显示器原样直出），远程桌面、受限环境或驱动返回全黑帧时自动降级到 GDI BitBlt。
pub fn capture_desktop(monitors: &[MonitorInfo]) -> Result<CapturedFrame, CaptureError> {
    let bounds = virtual_bounds(monitors).ok_or(CaptureError::NoMonitors)?;

    match dxgi::capture_dxgi(bounds) {
        Ok(frame) if !is_likely_black_frame(&frame) => {
            debug!(
                width = frame.width(),
                height = frame.height(),
                "captured desktop via DXGI"
            );
            Ok(frame)
        }
        Ok(_) => {
            warn!("DXGI returned an uninitialized black frame, falling back to GDI BitBlt");
            gdi::capture_gdi(bounds)
        }
        Err(err) => {
            warn!("DXGI capture unavailable ({err}), falling back to GDI BitBlt");
            gdi::capture_gdi(bounds)
        }
    }
}

/// 均匀采样 64 个像素点，快速识别部分显卡驱动在新建 DXGI 复制会话时返回的未初始化全黑帧。
fn is_likely_black_frame(frame: &CapturedFrame) -> bool {
    let pixels = frame.bgra.as_chunks::<4>().0;
    if pixels.is_empty() {
        return true;
    }
    let step = (pixels.len() / 64).max(1);
    pixels
        .iter()
        .step_by(step)
        .all(|&[b, g, r, _]| r == 0 && g == 0 && b == 0)
}
