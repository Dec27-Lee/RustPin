//! 使用 Windows 原生 Direct2D 按显示尺寸渲染 SVG；仅在首次绘制该尺寸时临时创建资源。

use windows::core::Interface;
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT, D2D_SIZE_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1DeviceContext5, ID2D1Factory1, D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
    D2D1_BITMAP_OPTIONS_CPU_READ, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1,
    D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_MAP_OPTIONS_READ,
};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::UI::Shell::SHCreateMemStream;

/// 渲染为非预乘 RGBA，供软件画布复用；失败时由调用方选择兼容资源。
pub(super) fn rasterize(svg: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    if width == 0 || height == 0 || width > 2048 || height > 2048 {
        return None;
    }
    // 所有 COM 资源局限在本次调用，不在托盘常驻期间保留 D3D 设备和纹理。
    unsafe {
        let mut d3d = None;
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_WARP,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut d3d),
            None,
            None,
        )
        .ok()?;
        let dxgi: IDXGIDevice = d3d?.cast().ok()?;
        let factory: ID2D1Factory1 =
            D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).ok()?;
        let device = factory.CreateDevice(&dxgi).ok()?;
        let context: ID2D1DeviceContext5 = device
            .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)
            .ok()?
            .cast()
            .ok()?;
        let stream = SHCreateMemStream(Some(svg))?;
        let document = context
            .CreateSvgDocument(
                &stream,
                D2D_SIZE_F {
                    width: 256.0,
                    height: 256.0,
                },
            )
            .ok()?;
        let size = D2D_SIZE_U { width, height };
        let mut properties = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
            ..Default::default()
        };
        let target = context.CreateBitmap(size, None, 0, &properties).ok()?;
        context.SetTarget(&target);
        context.BeginDraw();
        context.Clear(None);
        context.SetTransform(&Matrix3x2 {
            M11: width as f32 / 256.0,
            M22: height as f32 / 256.0,
            ..Default::default()
        });
        context.DrawSvgDocument(&document);
        context.EndDraw(None, None).ok()?;
        context.SetTarget(None);
        properties.bitmapOptions = D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW;
        let readable = context.CreateBitmap(size, None, 0, &properties).ok()?;
        readable.CopyFromBitmap(None, &target, None).ok()?;
        let mapped = readable.Map(D2D1_MAP_OPTIONS_READ).ok()?;
        let mut rgba = vec![0u8; width as usize * height as usize * 4];
        for y in 0..height as usize {
            // 每行有效像素由创建位图的宽度保证，驱动可在行尾补齐 pitch。
            let row = std::slice::from_raw_parts(
                mapped.bits.add(y * mapped.pitch as usize),
                width as usize * 4,
            );
            let (src_pixels, _) = row.as_chunks::<4>();
            let (dst_pixels, _) = rgba[y * width as usize * 4..].as_chunks_mut::<4>();
            for (src, dst) in src_pixels.iter().zip(dst_pixels) {
                let alpha = src[3] as u32;
                for channel in 0..3 {
                    dst[channel] = (src[2 - channel] as u32 * 255 + alpha / 2)
                        .checked_div(alpha)
                        .unwrap_or(0)
                        .min(255) as u8;
                }
                dst[3] = alpha as u8;
            }
        }
        readable.Unmap().ok()?;
        Some(rgba)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn product_svg_renders_at_display_size_without_png_fallback() {
        for size in [24, 64, 128] {
            let pixels = rasterize(include_bytes!("../../../../assets/icon.svg"), size, size)
                .expect("Windows 原生 SVG 渲染失败");
            assert_eq!(pixels.len(), size as usize * size as usize * 4);
            assert!(pixels
                .as_chunks::<4>()
                .0
                .iter()
                .any(|p| p[3] > 200 && p[0] > p[2].saturating_add(30)));
            assert_eq!(pixels[3], 0);
        }
    }
}
