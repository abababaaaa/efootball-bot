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
            self.frame_size = (fw, fh);
            self.staging = None;
            if let Ok((ox, oy, w, h)) = client_box_of(HWND(self.hwnd as *mut _)) {
                self.client = (ox, oy, w, h);
            }
            let _ = self.pool.Recreate(
                &self.winrt_device,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                2,
                windows::Graphics::SizeInt32 { Width: fw as i32, Height: fh as i32 },
            );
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

        let src_ptr = mapped.pData as *const u8;
        let src_pitch = mapped.RowPitch as usize;
        let stride = box_w * 4;
        let need = (stride as usize) * (box_h as usize);
        if self.buf.len() != need {
            self.buf.resize(need, 0);
        }
        for row in 0..box_h as usize {
            let src = src_ptr.add(row * src_pitch);
            let dst = self.buf.as_mut_ptr().add(row * stride as usize);
            std::ptr::copy_nonoverlapping(src, dst, stride as usize);
        }

        let mut probe_nonzero = 0usize;
        let probe_len = (src_pitch * 64).min(1 << 20);
        for i in (0..probe_len).step_by(16) {
            if *src_ptr.add(i) != 0 {
                probe_nonzero += 1;
            }
        }

        self.ctx.Unmap(staging, 0);

        let _: Option<IDXGIResource> = None; // 保持 import 使用，避免 cfg 差异
        Ok(Some(GrabResult {
            w: box_w,
            h: box_h,
            stride,
            bgra: std::mem::take(&mut self.buf),
            dbg: format!(
                "backend=wgc RowPitch={} frame={}x{} crop={}x{}@({},{}) probe_nonzero={}/{}",
                mapped.RowPitch,
                fw,
                fh,
                box_w,
                box_h,
                off_x,
                off_y,
                probe_nonzero,
                probe_len / 16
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
