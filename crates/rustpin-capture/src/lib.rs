pub mod dxgi;
pub mod error;
pub mod gdi;

use rustpin_core::{virtual_bounds, CapturedFrame, MonitorInfo};
use tracing::{debug, warn};

pub use error::CaptureError;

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
