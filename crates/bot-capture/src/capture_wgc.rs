//! Windows Graphics Capture（WGC）捕获后端。
//!
//! 与 DXGI 桌面复制互补：DXGI 抓的是屏幕上的合成结果（窗口被遮挡/移出屏幕即黑），
//! WGC 抓的是窗口自己（被遮挡、后台、虚拟显示器/远程会话都能出图），
//! 正是主程序默认走 WGC 的原因。Rust 这边通过 WinRT 互操作拿
//! `GraphicsCaptureItem` → `Direct3D11CaptureFramePool` → 帧表面 → D3D11 纹理 → staging 回读。

use std::io;
use std::sync::{Arc, Condvar, Mutex, Once};

use windows::core::{Interface, HSTRING};
use windows::Foundation::{EventRegistrationToken, TimeSpan, TypedEventHandler};
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{HINSTANCE, HWND};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_STAGING, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGIResource};
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RoGetActivationFactory, RoInitialize, RO_INIT_MULTITHREADED};

use crate::capture::{client_box_of, GrabResult};

static RO_INIT: Once = Once::new();

/// WinRT 必须在任何 RoGetActivationFactory 之前初始化一次（MTA 适合后台线程捕获）。
fn ensure_winrt() {
    RO_INIT.call_once(|| unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
    });
}

// Map 成功后无论因何退出都解除映射。
struct MappedTexture<'a>(&'a ID3D11DeviceContext, &'a ID3D11Texture2D);

impl Drop for MappedTexture<'_> {
    fn drop(&mut self) {
        unsafe { self.0.Unmap(self.1, 0) }
    }
}

/// Safety: src 指向映射中的 height 行，每行至少 stride 字节可读，与 dst 不重叠。
unsafe fn copy_rows(
    src: *const u8,
    pitch: usize,
    stride: usize,
    height: usize,
    dst: &mut Vec<u8>,
) -> io::Result<()> {
    if src.is_null() || pitch < stride || stride == 0 || height == 0
        || pitch.checked_mul(height).is_none_or(|n| n > isize::MAX as usize)
    {
        return Err(io::Error::other("WGC 映射行距或尺寸无效"));
    }
    dst.resize(stride * height, 0);
    for (row, out) in dst.chunks_exact_mut(stride).enumerate() {
        std::ptr::copy_nonoverlapping(src.add(row * pitch), out.as_mut_ptr(), stride);
    }
    Ok(())
}

/// `recycle_buf` 的核心逻辑（拆成自由函数，便于无窗口单测）。
fn recycle_buffer(slot: &mut Vec<u8>, mut buf: Vec<u8>) {
    const MAX_RECYCLE_BUF: usize = 64 * 1024 * 1024;
    if buf.capacity() > slot.capacity() && buf.capacity() <= MAX_RECYCLE_BUF {
        buf.clear();
        *slot = buf;
    }
    // 不满足条件时 `buf` 在此 drop 并释放内存，防止超大块被长期占用。
}

pub struct WgcCapturer {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    winrt_device: IDirect3DDevice,
    staging: Option<(ID3D11Texture2D, D3D11_TEXTURE2D_DESC)>,
    frame_size: (u32, u32),
    /// 客户区：`(off_x, off_y, w, h)`。
    ///
    /// WGC 的 item 是**整个窗口**（含标题栏与边框），而我们要的是客户区，
    /// 所以必须同时记住「客户区相对窗口左上角的偏移」与尺寸，裁剪时从偏移处起，
    /// 不能从 (0,0) 起。2026-12-02 实测：整窗 1280×760、客户区 1258×704、偏移 (11, 45)；
    /// 旧代码只取宽高、从 (0,0) 裁 → 预览与 OCR 帧顶部多出 30px 高的 Windows 标题条，底部被切。
    client: (u32, u32, u32, u32),
    /// 被捕获的窗口句柄：窗口尺寸变化时要重新量客户区偏移。
    hwnd: isize,
    buf: Vec<u8>,
    pub last_frame_time: TimeSpan,
    /// `FrameArrived` 事件驱动唤醒器（替代 `sleep(2ms)` 忙轮询，静态画面 0 CPU 唤醒）。
    frame_signal: Arc<(Mutex<bool>, Condvar)>,
    frame_arrived_token: Option<EventRegistrationToken>,
}

/// D3D_DRIVER_TYPE_WARP：软渲染（CPU）。
///
/// windows 0.58 的 `D3D_DRIVER_TYPE` 只暴露了 HARDWARE / REFERENCE 等少数几个变体，
/// WARP 没有绑定，所以自己定常量。
const D3D_DRIVER_TYPE_WARP: windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE =
    windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE(5);

fn make_device_with(driver: windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE) -> io::Result<(ID3D11Device, ID3D11DeviceContext)> {
    unsafe {
        let levels = [
            windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0,
            windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_10_1,
        ];
        let mut device: Option<ID3D11Device> = None;
        let mut ctx: Option<ID3D11DeviceContext> = None;
        let mut level = windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL::default();
        D3D11CreateDevice(
            None,
            driver,
            HINSTANCE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut device as *mut _),
            Some(&mut level),
            Some(&mut ctx as *mut _),
        )
        .map_err(|e| io::Error::other(format!("WGC 建 D3D11 设备失败: {e}")))?;
        let device = device.ok_or_else(|| io::Error::other("WGC 未返回设备"))?;
        let ctx = ctx.ok_or_else(|| io::Error::other("WGC 未返回设备上下文"))?;
        Ok((device, ctx))
    }
}

/// 建 D3D11 设备：先硬件，失败再 WARP（三级尝试等价物）。
///
/// ## 为什么不无条件用 WARP
///
/// 正式版原文：「WGC 帧池建在 WARP 设备上会**确定性触发 dwm.exe
/// (d3d10warp.dll) 崩溃**」。WARP 是兼容模式，只在硬件设备根本建不起来时用：
/// 虚拟显示器、远程桌面会话、以及跨适配器表面失效的机器。
///
/// 反过来，硬件设备在这些环境里会「反复无帧」——表面夸适配器失效，
/// 观察服务熔断前必须强制切 WARP（表面为系统内存，CPU 拷贝必达）。
fn make_device() -> io::Result<(ID3D11Device, ID3D11DeviceContext)> {
    make_device_with(D3D_DRIVER_TYPE_HARDWARE).or_else(|e| {
        eprintln!("WGC 硬件 D3D11 设备不可用（{e}），改走 WARP 软渲染");
        make_device_with(D3D_DRIVER_TYPE_WARP)
    })
}

impl WgcCapturer {
    pub fn new(hwnd: isize) -> io::Result<WgcCapturer> {
        Self::new_with_warp(hwnd, false)
    }

    /// `force_warp` = 上一次运行已判定本机必须走 WARP 兼容模式（记忆命中时直连）。
    ///
    /// 正式版原文（`WindowCapture.cs:259`）：「兼容模式：硬件设备 WGC 在虚拟显示器/远程会话
    /// 机器上反复无帧（跨适配器表面失效），观察服务熔断前强制切 WARP——表面为系统内存，
    /// CPU 拷贝必达」。记忆命中时不该再去撞一遍硬件探测（那要等 WGC 会话建好、
    /// 若干轮无帧才熔断，实测约 64 秒）。
    pub fn new_with_warp(hwnd: isize, force_warp: bool) -> io::Result<WgcCapturer> {
        if hwnd == 0 {
            return Err(io::Error::other("WGC 需要窗口句柄（hwnd=0 的整屏模式请用 DXGI）"));
        }
        ensure_winrt();

        let (device, ctx) = if force_warp {
            eprintln!("WGC 按本机判定直连 WARP 软渲染设备（跳过硬件探测）");
            make_device_with(D3D_DRIVER_TYPE_WARP)?
        } else {
            make_device()?
        };

        unsafe {
            let factory: IGraphicsCaptureItemInterop =
                RoGetActivationFactory(&HSTRING::from("Windows.Graphics.Capture.GraphicsCaptureItem"))
                    .map_err(|e| io::Error::other(format!("拿 GraphicsCaptureItem 工厂失败: {e}")))?;
            let item: GraphicsCaptureItem = factory
                .CreateForWindow(HWND(hwnd as *mut _))
                .map_err(|e| io::Error::other(format!("CreateForWindow 失败（窗口是否已销毁？）: {e}")))?;

            let size = item
                .Size()
                .map_err(|e| io::Error::other(format!("读窗口尺寸失败: {e}")))?;

            let dxgi_device: IDXGIDevice = device
                .cast()
                .map_err(|e| io::Error::other(format!("IDXGIDevice 转换失败: {e}")))?;
            let inspectable = CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device)
                .map_err(|e| io::Error::other(format!("包装 WinRT 设备失败: {e}")))?;
            let winrt_device: IDirect3DDevice = inspectable
                .cast()
                .map_err(|e| io::Error::other(format!("IDirect3DDevice 转换失败: {e}")))?;

            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &winrt_device,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                2,
                size,
            )
            .map_err(|e| io::Error::other(format!("CreateFreeThreaded 失败: {e}")))?;

            let frame_signal = Arc::new((Mutex::new(false), Condvar::new()));
            let sig_cb = frame_signal.clone();
            let handler = TypedEventHandler::<Direct3D11CaptureFramePool, windows::core::IInspectable>::new(
                move |_sender, _args| {
                    let (lock, cv) = &*sig_cb;
                    if let Ok(mut ready) = lock.lock() {
                        *ready = true;
                        cv.notify_one();
                    }
                    Ok(())
                },
            );
            let frame_arrived_token = pool.FrameArrived(&handler).ok();

            let session = pool
                .CreateCaptureSession(&item)
                .map_err(|e| io::Error::other(format!("CreateCaptureSession 失败: {e}")))?;
            let _ = session.SetIsCursorCaptureEnabled(false);
            // Windows 11 支持关闭 WGC 黄色采集提示框：避免后台透明穿透停靠时在桌面原位残留黄框。
            let _ = session.SetIsBorderRequired(false);
            session
                .StartCapture()
                .map_err(|e| io::Error::other(format!("StartCapture 失败: {e}")))?;

            let client = match client_box_of(HWND(hwnd as *mut _)) {
                Ok((ox, oy, w, h)) => (ox, oy, w, h),
                Err(_) => (0, 0, 0, 0),
            };

            Ok(WgcCapturer {
                device,
                ctx,
                pool,
                session,
                winrt_device,
                staging: None,
                frame_size: (size.Width.max(1) as u32, size.Height.max(1) as u32),
                client,
                hwnd,
                buf: Vec::new(),
                last_frame_time: TimeSpan::default(),
                frame_signal,
                frame_arrived_token,
            })
        }
    }

    pub fn backend_name(&self) -> &'static str {
        "wgc"
    }

    /// 回收一帧用完的 BGRA 缓冲，供下一帧复用。
    ///
    /// 调用方把 `GrabResult.bgra` 移回来。仅当传入缓冲的容量大于当前 `self.buf`
    /// 的容量、且尺寸合理（≤ 64 MiB）时才清空长度并回收；否则直接丢弃，防止外部
    /// 塞入超大块内存被长期占用。回收后 `self.buf` 容量保留、长度清零，下一帧
    /// `copy_rows` 的 `resize` 无需重新分配，消除每帧 3.7–8.3 MiB 的重分配。
    pub fn recycle_buf(&mut self, buf: Vec<u8>) {
        recycle_buffer(&mut self.buf, buf);
    }

    /// 取最新一帧（事件驱动等待 `FrameArrived`，零忙轮询）；超时返回 Ok(None)。
    pub fn next_frame(&mut self, timeout_ms: u32) -> io::Result<Option<GrabResult>> {
        let deadline =
            std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms as u64);
        loop {
            // 尽量清空帧池里积压的旧帧，只回读最新一帧（降低延迟、减少不必要的 GPU→CPU 拷贝）
            let mut latest = None;
            while let Ok(frame) = self.pool.TryGetNextFrame() {
                if let Some(prev) = latest.replace(frame) {
                    let _ = prev.Close();
                }
            }
            if let Some(frame) = latest {
                self.last_frame_time = frame.SystemRelativeTime().unwrap_or_default();
                let result = unsafe { self.copy_frame(&frame) };
                let _ = frame.Close();
                return result;
            }

            let now = std::time::Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            let remain = deadline.saturating_duration_since(now);
            if self.frame_arrived_token.is_some() {
                let (lock, cv) = &*self.frame_signal;
                if let Ok(mut ready) = lock.lock() {
                    if !*ready {
                        let wait_res = cv.wait_timeout(ready, remain);
                        if let Ok((mut g, _)) = wait_res {
                            *g = false;
                        }
                    } else {
                        *ready = false;
                    }
                }
            } else {
                std::thread::sleep(remain.min(std::time::Duration::from_millis(8)));
            }
        }
    }

    unsafe fn copy_frame(&mut self, frame: &windows::Graphics::Capture::Direct3D11CaptureFrame) -> io::Result<Option<GrabResult>> {
        let size = frame.ContentSize().unwrap_or(windows::Graphics::SizeInt32 {
            Width: self.frame_size.0 as i32,
            Height: self.frame_size.1 as i32,
        });
        let (fw, fh) = (size.Width.max(1) as u32, size.Height.max(1) as u32);

        if (fw, fh) != self.frame_size {
            // 窗口尺寸变化：重建帧池与 staging，并重新量客户区偏移
            // （窗口被拖动/缩放/改 DPI 后客户区在窗口内的位置会变，不重量就会裁歪）
            self.staging = None;
            if let Ok((ox, oy, w, h)) = client_box_of(HWND(self.hwnd as *mut _)) {
                self.client = (ox, oy, w, h);
            }
            self.pool.Recreate(
                &self.winrt_device,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                2,
                windows::Graphics::SizeInt32 { Width: fw as i32, Height: fh as i32 },
            ).map_err(|e| io::Error::other(format!("WGC 重建帧池失败: {e}")))?;
            self.frame_size = (fw, fh);
            // 本帧仍来自旧尺寸的纹理，不能按新尺寸裁剪。
            return Ok(None);
        }

        let surface = frame
            .Surface()
            .map_err(|e| io::Error::other(format!("取帧表面失败: {e}")))?;
        let access: IDirect3DDxgiInterfaceAccess = surface
            .cast()
            .map_err(|e| io::Error::other(format!("IDirect3DDxgiInterfaceAccess 转换失败: {e}")))?;
        let texture: ID3D11Texture2D = access
            .GetInterface()
            .map_err(|e| io::Error::other(format!("GetInterface(ID3D11Texture2D) 失败: {e}")))?;

        // 只回读目标客户区。WGC 帧是**整窗**内容（含标题栏/边框），所以必须从
        // 客户区偏移 (off_x, off_y) 处起裁；从 (0,0) 起会把标题条一起带进来。
        // self.client 是创建捕获器时量的；窗口被拖动/缩放后尺寸对不上时按帧尺寸收敛。
        let (off_x, off_y, client_w, client_h) = self.client;
        let off_x = if off_x >= fw { 0 } else { off_x };
        let off_y = if off_y >= fh { 0 } else { off_y };
        let cw = if client_w == 0 { fw } else { (off_x + client_w).min(fw) };
        let ch = if client_h == 0 { fh } else { (off_y + client_h).min(fh) };
        let box_w = cw.saturating_sub(off_x).max(1);
        let box_h = ch.saturating_sub(off_y).max(1);

        let need_new = match &self.staging {
            None => true,
            Some((_, d)) => d.Width != box_w || d.Height != box_h,
        };
        if need_new {
            let sdesc = D3D11_TEXTURE2D_DESC {
                Width: box_w,
                Height: box_h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut staging: Option<ID3D11Texture2D> = None;
            self.device
                .CreateTexture2D(&sdesc, None, Some(&mut staging as *mut _))
                .map_err(|e| io::Error::other(format!("CreateTexture2D(staging) 失败: {e}")))?;
            let staging = staging.ok_or_else(|| io::Error::other("staging 纹理创建失败"))?;
            self.staging = Some((staging, sdesc));
        }

        let (staging, _) = self.staging.as_ref().unwrap();
        let src_box = D3D11_BOX {
            left: off_x,
            top: off_y,
            front: 0,
            right: off_x + box_w,
            bottom: off_y + box_h,
            back: 1,
        };
        self.ctx.CopySubresourceRegion(staging, 0, 0, 0, 0, &texture, 0, Some(&src_box as *const _));

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        self.ctx
            .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped as *mut _))
            .map_err(|e| io::Error::other(format!("Map(staging) 失败: {e}")))?;

        let guard = MappedTexture(&self.ctx, staging);
        let stride = box_w * 4;
        copy_rows(
            mapped.pData.cast(),
            mapped.RowPitch as usize,
            stride as usize,
            box_h as usize,
            &mut self.buf,
        )?;
        drop(guard);

        let _: Option<IDXGIResource> = None; // 保持 import 使用，避免 cfg 差异
        Ok(Some(GrabResult {
            w: box_w,
            h: box_h,
            stride,
            bgra: std::mem::take(&mut self.buf),
            dbg: format!(
                "backend=wgc RowPitch={} frame={}x{} crop={}x{}@({},{})",
                mapped.RowPitch,
                fw,
                fh,
                box_w,
                box_h,
                off_x,
                off_y
            ),
        }))
    }
}

impl Drop for WgcCapturer {
    fn drop(&mut self) {
        if let Some(tok) = self.frame_arrived_token.take() {
            let _ = self.pool.RemoveFrameArrived(tok);
        }
        let _ = self.session.Close();
        let _ = self.pool.Close();
        self.staging = None;
        unsafe {
            self.ctx.Flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{copy_rows, recycle_buffer};

    #[test]
    fn recycle_buffer_keeps_capacity_and_zeroes_len() {
        let mut slot = Vec::new();
        let mut buf = Vec::with_capacity(1024);
        buf.extend_from_slice(&[7u8; 512]);
        recycle_buffer(&mut slot, buf);
        assert_eq!(slot.capacity(), 1024, "容量必须保留供下一帧复用");
        assert_eq!(slot.len(), 0, "长度必须清零");
    }

    #[test]
    fn recycle_buffer_rejects_oversized_buffer() {
        let mut slot = Vec::new();
        let oversized = Vec::<u8>::with_capacity(64 * 1024 * 1024 + 1);
        recycle_buffer(&mut slot, oversized);
        assert_eq!(slot.capacity(), 0, "超过 64 MiB 的缓冲不得被回收");
    }

    #[test]
    fn recycle_buffer_keeps_larger_existing_slot() {
        let mut slot = Vec::with_capacity(4096);
        let smaller = Vec::with_capacity(1024);
        recycle_buffer(&mut slot, smaller);
        assert_eq!(slot.capacity(), 4096, "容量更小的缓冲不应覆盖更大的复用槽");
    }

    #[test]
    fn copy_only_visible_bgra_across_resizes() {
        let mut out = Vec::new();
        for (stride, pitch, height) in [
            (12, 64, 1), (12, 64, 16), (8, 8, 63), (24, 32, 64),
            (12, 64, 65), (5120, 5120, 720), (5120, 5632, 720), (4, 4096, 1),
        ] {
            // 末行之后不留填充。
            let mut src = vec![0xff; (height - 1) * pitch + stride];
            for row in 0..height {
                src[row * pitch..row * pitch + stride].fill((row % 255) as u8);
            }
            unsafe { copy_rows(src.as_ptr(), pitch, stride, height, &mut out).unwrap() };
            assert_eq!(out.len(), stride * height);
            for (i, row) in out.chunks_exact(stride).enumerate() {
                assert!(row.iter().all(|&p| p == (i % 255) as u8));
            }
        }
    }

    /// 用自建的底层白色小窗测试真正的 D3D 映射和帧池重建。
    #[test]
    #[ignore = "需要支持 Windows Graphics Capture 的交互桌面"]
    fn wgc_resize_roundtrip() {
        use windows::core::w;
        use windows::Win32::UI::WindowsAndMessaging::*;
        use windows::Win32::Graphics::Gdi::{GetDC, PatBlt, ReleaseDC, WHITENESS};

        unsafe {
            let hwnd = CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, w!("STATIC"), w!(""),
                WS_POPUP | WS_VISIBLE | WINDOW_STYLE(6), // SS_WHITERECT
                -128, 0, 128, 64, None, None, None, None,
            ).unwrap();
            {
                let mut cap = super::WgcCapturer::new(hwnd.0 as isize).unwrap();
                for h in [64, 16, 1, 63, 65, 64] {
                    let width = if h == 64 { 128 } else { 130 };
                    SetWindowPos(hwnd, HWND_BOTTOM, 5, 5, width, h, SWP_NOACTIVATE).unwrap();
                    let mut good = false;
                    for _ in 0..25 {
                        let mut msg = MSG::default();
                        while PeekMessageW(&mut msg, hwnd, 0, 0, PM_REMOVE).as_bool() {
                            DispatchMessageW(&msg);
                        }
                        let dc = GetDC(hwnd);
                        assert!(PatBlt(dc, 0, 0, width, h, WHITENESS).as_bool());
                        ReleaseDC(hwnd, dc);
                        std::thread::sleep(std::time::Duration::from_millis(32));
                        if let Some(frame) = cap.next_frame(100).unwrap() {
                            if (frame.w, frame.h) != (width as u32, h as u32) {
                                continue;
                            }
                            assert_eq!(frame.stride, frame.w * 4);
                            assert_eq!(frame.bgra.len(), (frame.stride * frame.h) as usize);
                            // DWM 可能先交付还没绘制完成的空白帧。
                            if crate::mostly_black(&frame) {
                                continue;
                            }
                            let center = frame.bgra.len() / 2;
                            assert!(frame.bgra[center..center + 3].iter().all(|&v| v > 200));
                            eprintln!("{}", frame.dbg);
                            good = true;
                            break;
                        }
                    }
                    assert!(good, "WGC 未收到目标帧 {width}x{h}");
                }
            }
            DestroyWindow(hwnd).unwrap();
        }
    }

    #[test]
    fn invalid_mapping_is_rejected_before_copy() {
        let mut out = vec![42];
        unsafe {
            assert!(copy_rows([0; 4].as_ptr(), 4, 4, 0, &mut out).is_err());
            assert!(copy_rows(std::ptr::null(), 4, 4, 1, &mut out).is_err());
            assert!(copy_rows([0; 4].as_ptr(), 3, 4, 1, &mut out).is_err());
        }
        assert_eq!(out, [42]);
    }
}
