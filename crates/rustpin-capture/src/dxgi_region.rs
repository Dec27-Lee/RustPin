//! 录屏专用的 DXGI 桌面复制采集器。
//!
//! 与 [`crate::dxgi::capture_dxgi`] 的差别：
//!
//! - 桌面复制会话、D3D11 设备和 staging 纹理在 [`DxgiRegionCapturer::new`] 时建立一次，
//!   整个录制期间复用（`capture_dxgi` 每次调用都重建，只适合单次截图）；
//! - 每帧只把与录制选区相交的那块 `CopySubresourceRegion` 回读，不下载整块桌面；
//! - `AcquireNextFrame` 使用零超时非阻塞语义，桌面静止时返回 `false` 由调用方复用上一帧
//!   （DXGI 在画面无变化时不产生新帧，这是正常语义而非错误）；
//! - 系统光标按 `GetFramePointerShape` 提供的形状合成进帧，与 GDI 路径的可见效果一致。
//!
//! 截图 / 贴图 / 长截图链路仍走 `capture_desktop`，本模块不影响它们。

use std::time::{Duration, Instant};

use rustpin_core::{CapturedFrame, PhysicalRect};
use tracing::{debug, warn};
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_BOX,
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_MODE_ROTATION_IDENTITY, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput, IDXGIOutput1,
    IDXGIOutput5, IDXGIOutputDuplication, IDXGIResource, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_POINTER_SHAPE_INFO,
    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR,
};

use crate::error::CaptureError;

/// 首帧等待预算：桌面静止时 DXGI 不出帧，超过这个时间才判定本次采集失败。
const FIRST_FRAME_BUDGET: Duration = Duration::from_millis(300);

struct FrameRelease(IDXGIOutputDuplication);

impl Drop for FrameRelease {
    fn drop(&mut self) {
        unsafe {
            let _ = self.0.ReleaseFrame();
        }
    }
}

/// 缓存最近一次光标形状与位置。DXGI 只在指针变化时更新这两项。
#[derive(Default)]
struct CursorCache {
    visible: bool,
    /// 相对所属输出左上角的物理像素坐标。
    position: (i32, i32),
    shape: Vec<u8>,
    info: DXGI_OUTDUPL_POINTER_SHAPE_INFO,
    is_color: bool,
}

struct OutputSession {
    duplication: IDXGIOutputDuplication,
    staging: ID3D11Texture2D,
    context: ID3D11DeviceContext,
    /// 该输出在全局物理坐标中的矩形。
    output_rect: PhysicalRect,
    /// 录制选区与该输出的交集（全局物理坐标）。
    region: PhysicalRect,
    tex_w: u32,
    tex_h: u32,
    cursor: CursorCache,
}

impl OutputSession {
    /// 抓一次。`Ok(true)` 表示拿到新帧并已写入 `dst`；`Ok(false)` 表示桌面无变化。
    fn refresh(
        &mut self,
        dst: &mut CapturedFrame,
        bounds: PhysicalRect,
        draw_cursor: bool,
    ) -> Result<bool, CaptureError> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        let mut fresh = false;

        match unsafe {
            self.duplication
                .AcquireNextFrame(0, &mut info, &mut resource)
        } {
            Ok(()) => {
                let _release = FrameRelease(self.duplication.clone());
                self.update_pointer(&info);

                // 新建会话的首帧可能是未初始化的全黑纹理（AccumulatedFrames/LastPresentTime 均为 0）。
                let initialized = info.AccumulatedFrames > 0 || info.LastPresentTime != 0;
                if initialized {
                    if let Some(res) = resource {
                        let texture: ID3D11Texture2D = res.cast()?;
                        self.blit_to(texture, dst, bounds)?;
                        fresh = true;
                    }
                }
            }
            Err(err) if err.code() == DXGI_ERROR_WAIT_TIMEOUT => {}
            Err(err) => return Err(err.into()),
        }

        if draw_cursor && self.cursor.visible {
            self.composite_cursor(dst, bounds);
        }
        Ok(fresh)
    }

    fn update_pointer(&mut self, info: &DXGI_OUTDUPL_FRAME_INFO) {
        if info.PointerPosition.Visible.as_bool() {
            self.cursor.visible = true;
            self.cursor.position = (
                info.PointerPosition.Position.x,
                info.PointerPosition.Position.y,
            );
        } else {
            self.cursor.visible = false;
        }

        let size = info.PointerShapeBufferSize;
        if size == 0 {
            return;
        }

        let mut shape = vec![0u8; size as usize];
        let mut shape_info = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
        let mut required = 0u32;
        let ok = unsafe {
            self.duplication.GetFramePointerShape(
                size,
                shape.as_mut_ptr().cast(),
                &mut required,
                &mut shape_info,
            )
        };
        if ok.is_err() {
            debug!("GetFramePointerShape failed, cursor skipped this frame");
            return;
        }
        self.cursor.is_color = shape_info.Type as i32 == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0;
        self.cursor.info = shape_info;
        self.cursor.shape = shape;
    }

    fn blit_to(
        &mut self,
        texture: ID3D11Texture2D,
        dst: &mut CapturedFrame,
        bounds: PhysicalRect,
    ) -> Result<(), CaptureError> {
        let left = (self.region.x - self.output_rect.x).max(0) as u32;
        let top = (self.region.y - self.output_rect.y).max(0) as u32;
        let right = (left + self.region.width).min(self.tex_w);
        let bottom = (top + self.region.height).min(self.tex_h);
        if right <= left || bottom <= top {
            return Ok(());
        }
        let copy_w = (right - left) as usize;
        let copy_h = (bottom - top) as usize;

        let region = D3D11_BOX {
            left,
            top,
            front: 0,
            right,
            bottom,
            back: 1,
        };
        unsafe {
            self.context.CopySubresourceRegion(
                &self.staging,
                0,
                0,
                0,
                0,
                &texture,
                0,
                Some(&region),
            );
        }

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            self.context
                .Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        }

        let dst_x = (self.region.x - bounds.x).max(0) as usize;
        let dst_y = (self.region.y - bounds.y).max(0) as usize;
        let dst_stride = bounds.width as usize * 4;
        let row_bytes = copy_w * 4;
        for row in 0..copy_h {
            let src = unsafe { (mapped.pData as *const u8).add(row * mapped.RowPitch as usize) };
            let offset = (dst_y + row) * dst_stride + dst_x * 4;
            if offset + row_bytes > dst.bgra.len() {
                break;
            }
            unsafe {
                std::ptr::copy_nonoverlapping(src, dst.bgra[offset..].as_mut_ptr(), row_bytes);
            }
        }

        unsafe {
            self.context.Unmap(&self.staging, 0);
        }
        Ok(())
    }

    fn composite_cursor(&self, dst: &mut CapturedFrame, bounds: PhysicalRect) {
        let cursor = &self.cursor;
        if !cursor.is_color || cursor.shape.is_empty() {
            // 单色 / 掩码光标极少见，且 Windows 10+ 默认使用彩色光标；跳过时不阻塞录制。
            return;
        }
        let info = &cursor.info;
        if info.Width == 0 || info.Height == 0 {
            return;
        }
        let shape_w = info.Width as usize;
        let shape_h = info.Height as usize;
        let pitch = info.Pitch as usize;
        if pitch < shape_w * 4 || cursor.shape.len() < pitch * shape_h {
            return;
        }

        let dst_w = bounds.width as usize;
        let dst_h = bounds.height as usize;
        let origin_x = self.output_rect.x + cursor.position.0;
        let origin_y = self.output_rect.y + cursor.position.1;

        for row in 0..shape_h {
            let dst_y = origin_y - bounds.y + row as i32;
            if dst_y < 0 || dst_y >= dst_h as i32 {
                continue;
            }
            for col in 0..shape_w {
                let dst_x = origin_x - bounds.x + col as i32;
                if dst_x < 0 || dst_x >= dst_w as i32 {
                    continue;
                }
                let src = row * pitch + col * 4;
                let alpha = cursor.shape[src + 3] as u32;
                if alpha == 0 {
                    continue;
                }
                let dst_idx = (dst_y as usize * dst_w + dst_x as usize) * 4;
                // DXGI 彩色光标为预乘 alpha：dst = src + dst * (1 - a)。
                let inv = 255 - alpha;
                for channel in 0..3 {
                    let value = cursor.shape[src + channel] as u32
                        + dst.bgra[dst_idx + channel] as u32 * inv / 255;
                    dst.bgra[dst_idx + channel] = value.min(255) as u8;
                }
            }
        }
    }
}

/// 面向录屏的常驻 DXGI 采集器。
pub struct DxgiRegionCapturer {
    bounds: PhysicalRect,
    outputs: Vec<OutputSession>,
    has_frame: bool,
}

impl DxgiRegionCapturer {
    /// 为 `bounds` 建立覆盖所有相交输出的复制会话。
    ///
    /// 任何一步失败都返回 `Err`，由调用方回落到 GDI 采集。
    pub fn new(bounds: PhysicalRect) -> Result<Self, CaptureError> {
        if bounds.is_empty() {
            return Err(CaptureError::NoMonitors);
        }

        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
        let mut outputs: Vec<OutputSession> = Vec::new();

        let mut adapter_idx = 0u32;
        loop {
            let adapter1: IDXGIAdapter1 = match unsafe { factory.EnumAdapters1(adapter_idx) } {
                Ok(adapter) => adapter,
                Err(_) => break,
            };
            adapter_idx += 1;
            let adapter: IDXGIAdapter = adapter1.cast()?;

            let mut output_idx = 0u32;
            let mut device_pair: Option<(ID3D11Device, ID3D11DeviceContext)> = None;
            loop {
                let output: IDXGIOutput = match unsafe { adapter.EnumOutputs(output_idx) } {
                    Ok(output) => output,
                    Err(_) => break,
                };
                output_idx += 1;

                let desc = unsafe { output.GetDesc() }?;
                if !desc.AttachedToDesktop.as_bool() {
                    continue;
                }
                if desc.Rotation != DXGI_MODE_ROTATION_IDENTITY {
                    return Err(CaptureError::DxgiUnavailable(
                        "rotated display uses GDI fallback".into(),
                    ));
                }
                let rect = desc.DesktopCoordinates;
                let output_rect =
                    PhysicalRect::from_ltrb(rect.left, rect.top, rect.right, rect.bottom);
                let Some(region) = output_rect.intersect(&bounds) else {
                    continue;
                };

                let (device, context) = match device_pair.take() {
                    Some(pair) => pair,
                    None => create_device(&adapter)?,
                };

                let duplication = create_duplication(&output, &device)?;
                let dup_desc = unsafe { duplication.GetDesc() };
                let (tex_w, tex_h) = (dup_desc.ModeDesc.Width, dup_desc.ModeDesc.Height);
                if tex_w < output_rect.width || tex_h < output_rect.height {
                    return Err(CaptureError::DxgiUnavailable(format!(
                        "duplication texture {tex_w}x{tex_h} smaller than output {}x{}",
                        output_rect.width, output_rect.height
                    )));
                }

                let staging = create_staging(&device, region.width, region.height)?;
                device_pair = Some((device.clone(), context.clone()));

                debug!(
                    output = ?desc.DeviceName,
                    region = ?region,
                    tex = ?(tex_w, tex_h),
                    "dxgi recording session established"
                );
                outputs.push(OutputSession {
                    duplication,
                    staging,
                    context,
                    output_rect,
                    region,
                    tex_w,
                    tex_h,
                    cursor: CursorCache::default(),
                });
            }
        }

        if outputs.is_empty() {
            return Err(CaptureError::DxgiUnavailable(
                "no DXGI output intersects the recording region".into(),
            ));
        }

        let mut capturer = Self {
            bounds,
            outputs,
            has_frame: false,
        };
        capturer.warm_up();
        Ok(capturer)
    }

    /// 等待首个真实帧，避免录制开头出现纯黑画面。桌面完全静止时允许超时后继续。
    fn warm_up(&mut self) {
        let deadline = Instant::now() + FIRST_FRAME_BUDGET;
        while Instant::now() < deadline {
            let mut got = false;
            for session in &mut self.outputs {
                let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
                let mut resource: Option<IDXGIResource> = None;
                match unsafe {
                    session
                        .duplication
                        .AcquireNextFrame(30, &mut info, &mut resource)
                } {
                    Ok(()) => {
                        let _release = FrameRelease(session.duplication.clone());
                        session.update_pointer(&info);
                        if info.AccumulatedFrames > 0 || info.LastPresentTime != 0 {
                            got = true;
                        }
                    }
                    Err(err) if err.code() == DXGI_ERROR_WAIT_TIMEOUT => {}
                    Err(err) => {
                        debug!("dxgi warm-up acquire failed: {err}");
                        return;
                    }
                }
            }
            if got {
                self.has_frame = true;
                return;
            }
        }
        warn!("dxgi warm-up timed out (desktop static), first frames may repeat");
    }

    pub const fn bounds(&self) -> PhysicalRect {
        self.bounds
    }

    /// 本次采集覆盖的输出数量（选区跨屏时 > 1）。
    pub fn output_count(&self) -> usize {
        self.outputs.len()
    }

    /// 抓一帧到 `dst`。
    ///
    /// 返回 `true` 表示至少一个输出产生了新内容；返回 `false` 表示整块选区这一拍都没有变化，
    /// `dst` 保持上一次的内容，调用方应复用上一帧。
    pub fn capture_into(
        &mut self,
        dst: &mut CapturedFrame,
        draw_cursor: bool,
    ) -> Result<bool, CaptureError> {
        let expected = self.bounds.width as usize * self.bounds.height as usize * 4;
        if dst.bgra.len() != expected {
            dst.bgra.resize(expected, 0);
        }
        dst.bounds = self.bounds;

        let mut fresh = false;
        for session in &mut self.outputs {
            fresh |= session.refresh(dst, self.bounds, draw_cursor)?;
        }
        if fresh {
            self.has_frame = true;
        }
        Ok(fresh)
    }
}

fn create_device(
    adapter: &IDXGIAdapter,
) -> Result<(ID3D11Device, ID3D11DeviceContext), CaptureError> {
    let feature_levels = [D3D_FEATURE_LEVEL_11_0];
    let mut device = None;
    let mut context = None;
    unsafe {
        D3D11CreateDevice(
            adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            None,
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&feature_levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )?;
    }
    match (device, context) {
        (Some(device), Some(context)) => Ok((device, context)),
        _ => Err(CaptureError::DxgiUnavailable(
            "D3D11CreateDevice returned null interface".into(),
        )),
    }
}

fn create_duplication(
    output: &IDXGIOutput,
    device: &ID3D11Device,
) -> Result<IDXGIOutputDuplication, CaptureError> {
    if let Ok(output5) = output.cast::<IDXGIOutput5>() {
        if let Ok(duplication) =
            unsafe { output5.DuplicateOutput1(device, 0, &[DXGI_FORMAT_B8G8R8A8_UNORM]) }
        {
            return Ok(duplication);
        }
    }
    let output1: IDXGIOutput1 = output.cast()?;
    Ok(unsafe { output1.DuplicateOutput(device)? })
}

fn create_staging(
    device: &ID3D11Device,
    width: u32,
    height: u32,
) -> Result<ID3D11Texture2D, CaptureError> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_STAGING,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        ..Default::default()
    };
    let mut texture = None;
    unsafe {
        device.CreateTexture2D(&desc, None, Some(&mut texture))?;
    }
    texture.ok_or_else(|| CaptureError::DxgiUnavailable("staging texture allocation failed".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn region_intersection_matches_output() {
        let output = PhysicalRect::from_ltrb(0, 0, 3840, 2160);
        let selection = PhysicalRect::from_ltrb(100, 200, 2020, 1280);
        let region = output.intersect(&selection).expect("intersects");
        assert_eq!(region, selection);
    }

    #[test]
    fn cross_output_selection_splits() {
        let left = PhysicalRect::from_ltrb(-3072, 146, 0, 2066);
        let right = PhysicalRect::from_ltrb(0, 0, 3840, 2160);
        let selection = PhysicalRect::from_ltrb(-500, 300, 500, 900);
        assert_eq!(
            left.intersect(&selection),
            Some(PhysicalRect::from_ltrb(-500, 300, 0, 900))
        );
        assert_eq!(
            right.intersect(&selection),
            Some(PhysicalRect::from_ltrb(0, 300, 500, 900))
        );
    }
}
