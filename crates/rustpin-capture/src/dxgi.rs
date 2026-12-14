use rustpin_core::color::f16_hdr_to_srgb_u8;
use rustpin_core::{CapturedFrame, PhysicalRect};
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709, DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
    DXGI_COLOR_SPACE_RGB_STUDIO_G2084_NONE_P2020, DXGI_COLOR_SPACE_TYPE,
    DXGI_COLOR_SPACE_YCBCR_FULL_GHLG_TOPLEFT_P2020, DXGI_COLOR_SPACE_YCBCR_STUDIO_G2084_LEFT_P2020,
    DXGI_COLOR_SPACE_YCBCR_STUDIO_G2084_TOPLEFT_P2020,
    DXGI_COLOR_SPACE_YCBCR_STUDIO_GHLG_TOPLEFT_P2020, DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM,
    DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_MODE_ROTATION_IDENTITY,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory1, IDXGIOutput, IDXGIOutput1, IDXGIOutput5,
    IDXGIOutput6, IDXGIOutputDuplication, IDXGIResource, DXGI_ERROR_NOT_FOUND,
    DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
};

use crate::error::CaptureError;

/// SDR 输出只申请 8 位帧并原样直出，不做任何色调映射。
const SDR_FORMATS: &[DXGI_FORMAT] = &[DXGI_FORMAT_B8G8R8A8_UNORM];

/// HDR 输出额外申请 FP16 帧，交付后再走 ACES 色调映射。
const HDR_FORMATS: &[DXGI_FORMAT] = &[DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT];

/// 属于 HDR 传递函数（scRGB 线性 / PQ / HLG）的输出色彩空间。
/// SDR（BT.709/BT.2020 的 G22/G24）即使是 10 位输出也不在此列：
/// 决定是否需要色调映射的是传递函数而非位深。
const HDR_COLOR_SPACES: &[DXGI_COLOR_SPACE_TYPE] = &[
    DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709,
    DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
    DXGI_COLOR_SPACE_RGB_STUDIO_G2084_NONE_P2020,
    DXGI_COLOR_SPACE_YCBCR_STUDIO_G2084_LEFT_P2020,
    DXGI_COLOR_SPACE_YCBCR_STUDIO_G2084_TOPLEFT_P2020,
    DXGI_COLOR_SPACE_YCBCR_FULL_GHLG_TOPLEFT_P2020,
    DXGI_COLOR_SPACE_YCBCR_STUDIO_GHLG_TOPLEFT_P2020,
];

struct FrameReleaseGuard<'a>(&'a IDXGIOutputDuplication);

impl Drop for FrameReleaseGuard<'_> {
    fn drop(&mut self) {
        unsafe {
            let _ = self.0.ReleaseFrame();
        }
    }
}

pub fn capture_dxgi(virtual_bounds: PhysicalRect) -> Result<CapturedFrame, CaptureError> {
    if virtual_bounds.is_empty() {
        return Err(CaptureError::NoMonitors);
    }

    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
    let mut canvas =
        vec![0u8; (virtual_bounds.width as usize) * (virtual_bounds.height as usize) * 4];
    let mut captured_outputs = 0usize;

    let mut adapter_idx = 0u32;
    loop {
        let adapter = match unsafe { factory.EnumAdapters1(adapter_idx) } {
            Ok(a) => a,
            Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
            Err(e) => return Err(e.into()),
        };
        adapter_idx += 1;

        let mut output_idx = 0u32;
        let mut device_pair: Option<(ID3D11Device, ID3D11DeviceContext)> = None;

        loop {
            let output = match unsafe { adapter.EnumOutputs(output_idx) } {
                Ok(o) => o,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(e) => return Err(e.into()),
            };
            output_idx += 1;

            let desc = unsafe { output.GetDesc()? };
            if !desc.AttachedToDesktop.as_bool() {
                continue;
            }
            // 竖屏/旋转屏幕的输出帧为未旋转传感器方向，交由 GDI 兜底保证坐标严格对齐。
            if desc.Rotation != DXGI_MODE_ROTATION_IDENTITY {
                return Err(CaptureError::DxgiUnavailable(
                    "rotated display uses GDI fallback".into(),
                ));
            }

            let (device, context) = match &device_pair {
                Some(pair) => pair,
                None => {
                    let base_adapter: IDXGIAdapter = adapter.cast()?;
                    device_pair = Some(create_d3d11_device(&base_adapter)?);
                    device_pair.as_ref().unwrap()
                }
            };

            let duplication = create_duplication(&output, device)?;
            let r = desc.DesktopCoordinates;
            let output_rect = PhysicalRect::from_ltrb(r.left, r.top, r.right, r.bottom);
            capture_output_into(
                device,
                context,
                &duplication,
                output_rect,
                virtual_bounds,
                &mut canvas,
            )?;
            captured_outputs += 1;
        }
    }

    if captured_outputs == 0 {
        return Err(CaptureError::DxgiUnavailable(
            "no DXGI desktop outputs captured".into(),
        ));
    }

    Ok(CapturedFrame::new(virtual_bounds, canvas)?)
}

fn create_d3d11_device(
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
        (Some(d), Some(c)) => Ok((d, c)),
        _ => Err(CaptureError::DxgiUnavailable(
            "D3D11CreateDevice returned null interface".into(),
        )),
    }
}

fn create_duplication(
    output: &IDXGIOutput,
    device: &ID3D11Device,
) -> Result<IDXGIOutputDuplication, CaptureError> {
    // 优先使用 DuplicateOutput1 按输出色彩空间申请帧格式。
    // 向 DuplicateOutput1 声明支持 FP16 时，即便是 SDR 显示器，DWM 也会把画面
    // 转成线性 FP16 帧交付；若再对其做 ACES，就会把 SDR 白（线性 1.0）当作
    // HDR 亮度压缩，出现白被压灰、颜色过饱和的偏色。因此只有 HDR 输出才
    // 申请 FP16，SDR 输出只申请 8 位帧原样直出。
    let formats: &[DXGI_FORMAT] = if output_supports_hdr(output) {
        HDR_FORMATS
    } else {
        SDR_FORMATS
    };
    if let Ok(output5) = output.cast::<IDXGIOutput5>() {
        if let Ok(dupl) = unsafe { output5.DuplicateOutput1(device, 0, formats) } {
            return Ok(dupl);
        }
    }
    let output1: IDXGIOutput1 = output.cast()?;
    let dupl = unsafe { output1.DuplicateOutput(device)? };
    Ok(dupl)
}

/// 判断单个输出当前是否处于 HDR 色彩空间。
///
/// GetDesc1 需要 IDXGIOutput6（Windows 10 1809+）；查询失败时按 SDR 处理，
/// 走 8 位直出路径保证颜色正确，至多损失 HDR 动态范围，不会产生偏色。
fn output_supports_hdr(output: &IDXGIOutput) -> bool {
    let Ok(output6) = output.cast::<IDXGIOutput6>() else {
        return false;
    };
    let desc = match unsafe { output6.GetDesc1() } {
        Ok(desc) => desc,
        Err(_) => return false,
    };
    is_hdr_color_space(desc.ColorSpace)
}

/// 判断输出色彩空间是否属于 HDR 传递函数（scRGB/PQ/HLG）。纯逻辑，便于单测。
fn is_hdr_color_space(color_space: DXGI_COLOR_SPACE_TYPE) -> bool {
    HDR_COLOR_SPACES.contains(&color_space)
}

fn capture_output_into(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    duplication: &IDXGIOutputDuplication,
    output_rect: PhysicalRect,
    virtual_bounds: PhysicalRect,
    dst_bgra: &mut [u8],
) -> Result<(), CaptureError> {
    // 新建的桌面复制对象在 DWM 未提交实际桌面画面前，可能返回 AccumulatedFrames == 0（仅光标更新）
    // 或 LastPresentTime == 0（未初始化全黑纹理），必须跳过并在超时后回退到 GDI。
    for _ in 0..3 {
        let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;

        match unsafe { duplication.AcquireNextFrame(30, &mut frame_info, &mut resource) } {
            Ok(()) => {
                let _release = FrameReleaseGuard(duplication);
                if frame_info.AccumulatedFrames == 0 || frame_info.LastPresentTime == 0 {
                    continue;
                }
                let Some(res) = resource else {
                    continue;
                };
                let gpu_tex: ID3D11Texture2D = res.cast()?;
                copy_texture_into(
                    device,
                    context,
                    &gpu_tex,
                    output_rect,
                    virtual_bounds,
                    dst_bgra,
                )?;
                return Ok(());
            }
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => continue,
            Err(e) => return Err(e.into()),
        }
    }

    Err(CaptureError::DxgiUnavailable(
        "timed out acquiring initial DXGI frame".into(),
    ))
}

fn copy_texture_into(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    gpu_tex: &ID3D11Texture2D,
    output_rect: PhysicalRect,
    virtual_bounds: PhysicalRect,
    dst_bgra: &mut [u8],
) -> Result<(), CaptureError> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { gpu_tex.GetDesc(&mut desc) };

    let staging_desc = D3D11_TEXTURE2D_DESC {
        Width: desc.Width,
        Height: desc.Height,
        MipLevels: 1,
        ArraySize: 1,
        Format: desc.Format,
        SampleDesc: desc.SampleDesc,
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
    };

    let mut staging: Option<ID3D11Texture2D> = None;
    unsafe {
        device.CreateTexture2D(&staging_desc, None, Some(&mut staging))?;
    }
    let staging = staging.ok_or_else(|| {
        CaptureError::DxgiUnavailable("CreateTexture2D returned null staging texture".into())
    })?;

    unsafe {
        context.CopyResource(&staging, gpu_tex);
    }

    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    unsafe {
        context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
    }

    let copy_result = blit_mapped_to_virtual(
        &mapped,
        desc.Format,
        desc.Width,
        desc.Height,
        output_rect,
        virtual_bounds,
        dst_bgra,
    );

    unsafe {
        context.Unmap(&staging, 0);
    }
    copy_result
}

fn blit_mapped_to_virtual(
    mapped: &D3D11_MAPPED_SUBRESOURCE,
    format: DXGI_FORMAT,
    tex_w: u32,
    tex_h: u32,
    output_rect: PhysicalRect,
    virtual_bounds: PhysicalRect,
    dst_bgra: &mut [u8],
) -> Result<(), CaptureError> {
    let Some(clipped) = output_rect.intersect(&virtual_bounds) else {
        return Ok(());
    };

    let src_x0 = (clipped.x - output_rect.x) as usize;
    let src_y0 = (clipped.y - output_rect.y) as usize;
    let dst_x0 = (clipped.x - virtual_bounds.x) as usize;
    let dst_y0 = (clipped.y - virtual_bounds.y) as usize;
    let copy_w = (clipped.width as usize).min(tex_w.saturating_sub(src_x0 as u32) as usize);
    let copy_h = (clipped.height as usize).min(tex_h.saturating_sub(src_y0 as u32) as usize);
    let dst_stride = virtual_bounds.width as usize * 4;
    let src_pitch = mapped.RowPitch as usize;

    match format {
        DXGI_FORMAT_B8G8R8A8_UNORM => {
            for row in 0..copy_h {
                let src_row = unsafe {
                    std::slice::from_raw_parts(
                        (mapped.pData as *const u8).add((src_y0 + row) * src_pitch + src_x0 * 4),
                        copy_w * 4,
                    )
                };
                let dst_start = (dst_y0 + row) * dst_stride + dst_x0 * 4;
                dst_bgra[dst_start..dst_start + copy_w * 4].copy_from_slice(src_row);
            }
            Ok(())
        }
        DXGI_FORMAT_R16G16B16A16_FLOAT => {
            for row in 0..copy_h {
                let src_row = unsafe {
                    std::slice::from_raw_parts(
                        (mapped.pData as *const u8).add((src_y0 + row) * src_pitch + src_x0 * 8),
                        copy_w * 8,
                    )
                };
                let dst_start = (dst_y0 + row) * dst_stride + dst_x0 * 4;
                let dst_row = &mut dst_bgra[dst_start..dst_start + copy_w * 4];
                for (src_px, dst_px) in src_row
                    .as_chunks::<8>()
                    .0
                    .iter()
                    .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
                {
                    let r = u16::from_le_bytes([src_px[0], src_px[1]]);
                    let g = u16::from_le_bytes([src_px[2], src_px[3]]);
                    let b = u16::from_le_bytes([src_px[4], src_px[5]]);
                    *dst_px = [
                        f16_hdr_to_srgb_u8(b),
                        f16_hdr_to_srgb_u8(g),
                        f16_hdr_to_srgb_u8(r),
                        255,
                    ];
                }
            }
            Ok(())
        }
        other => Err(CaptureError::DxgiUnavailable(format!(
            "unsupported DXGI surface format: {}",
            other.0
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::is_hdr_color_space;
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709, DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
        DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P2020, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
        DXGI_COLOR_SPACE_RGB_STUDIO_G2084_NONE_P2020, DXGI_COLOR_SPACE_RGB_STUDIO_G22_NONE_P709,
        DXGI_COLOR_SPACE_YCBCR_FULL_GHLG_TOPLEFT_P2020,
    };

    #[test]
    fn hdr_transfer_functions_are_hdr() {
        // scRGB（Windows HDR 桌面）与 PQ（HDR10）都必须走 FP16+ACES 路径。
        assert!(is_hdr_color_space(DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709));
        assert!(is_hdr_color_space(
            DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
        ));
        assert!(is_hdr_color_space(
            DXGI_COLOR_SPACE_RGB_STUDIO_G2084_NONE_P2020
        ));
        assert!(is_hdr_color_space(
            DXGI_COLOR_SPACE_YCBCR_FULL_GHLG_TOPLEFT_P2020
        ));
    }

    #[test]
    fn sdr_transfer_functions_are_not_hdr() {
        // 普通 SDR 显示器（含 BT.2020 广色域但 gamma 2.2 的输出）必须直出，
        // 否则会对 SDR 白做 ACES 压缩导致偏色。
        assert!(!is_hdr_color_space(DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709));
        assert!(!is_hdr_color_space(
            DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P2020
        ));
        assert!(!is_hdr_color_space(
            DXGI_COLOR_SPACE_RGB_STUDIO_G22_NONE_P709
        ));
    }
}
