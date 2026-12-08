//! 系统原生 DWM 缩略图预览（与 Windows 任务栏悬停预览同一套 API）。
//!
//! 直接调用 `dwmapi.dll` 的 `DwmRegisterThumbnail` / `DwmUpdateThumbnailProperties`：
//! 由 Windows 桌面窗口管理器（DWM）在 GPU 合成阶段把游戏窗口表面直接合成到本程序
//! 的预览区域。零抓帧、零 CPU 拷贝、零 GPUI 纹理重建，帧率同步显示器刷新率，无闪烁。
//!
//! 关键 ABI 约束：`<dwmapi.h>` 使用 `#include <pshpack1.h>`，因此
//! `DWM_THUMBNAIL_PROPERTIES` 必须是 **`#[repr(C, packed(1))]`**（总长 45 字节：
//! `flags(4) + dest(16) + src(16) + opacity(1) + visible(4) + source_client_area_only(4)`），
//! 否则 `fVisible` 与 `fSourceClientAreaOnly` 偏移错位 3 字节。

/// 摆放目标矩形（本窗口客户区物理像素）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// 一张已注册的系统 DWM 缩略图。`Drop` 时自动调用 `DwmUnregisterThumbnail`。
pub struct DwmThumbnail {
    thumb: isize,
    src: isize,
    dest: isize,
}

impl DwmThumbnail {
    /// 把源窗口 `src` 的原生 DWM 缩略图注册到目标顶层窗口 `dest` 上。
    pub fn attach(dest: isize, src: isize) -> Result<Self, String> {
        if dest == 0 || src == 0 {
            return Err("窗口句柄为空".to_string());
        }
        if unsafe { win::IsWindow(src) } == 0 {
            return Err("游戏窗口句柄已失效".to_string());
        }
        if !composition_enabled() {
            return Err("系统未启用桌面合成（DWM Composition）".to_string());
        }
        let mut thumb: isize = 0;
        let hr = unsafe { win::DwmRegisterThumbnail(dest, src, &mut thumb) };
        if hr != 0 || thumb == 0 {
            return Err(format!("DwmRegisterThumbnail 失败（hr=0x{hr:08X}）"));
        }
        Ok(Self { thumb, src, dest })
    }

    pub fn source_handle(&self) -> isize {
        self.src
    }

    #[allow(dead_code)]
    pub fn dest_handle(&self) -> isize {
        self.dest
    }

    /// 查询源窗口 DWM 合成表面尺寸（最小化时 DWM 仍保留最后一帧尺寸）。
    pub fn source_size(&self) -> Option<(i32, i32)> {
        if self.thumb == 0 {
            return None;
        }
        let mut size = win::Size { cx: 0, cy: 0 };
        let hr = unsafe { win::DwmQueryThumbnailSourceSize(self.thumb, &mut size) };
        if hr != 0 || size.cx <= 0 || size.cy <= 0 {
            return None;
        }
        Some((size.cx, size.cy))
    }

    /// 按源比例等比居中摆放到 `dest`（仅客户区，不透明度 255，直接可见）。
    pub fn update_placement(&self, dest: Rect) {
        if self.thumb == 0 || dest.w <= 0 || dest.h <= 0 {
            return;
        }
        // 留 2px 内缩，不压住外层圆角描边。
        let inner = Rect {
            x: dest.x + 2,
            y: dest.y + 2,
            w: (dest.w - 4).max(1),
            h: (dest.h - 4).max(1),
        };

        let (sw, sh) = client_size(self.src)
            .or_else(|| self.source_size())
            .unwrap_or((16, 9));

        let scale = (inner.w as f64 / sw as f64).min(inner.h as f64 / sh as f64);
        let w = ((sw as f64 * scale).round() as i32).max(1).min(inner.w);
        let h = ((sh as f64 * scale).round() as i32).max(1).min(inner.h);
        let x = inner.x + (inner.w - w) / 2;
        let y = inner.y + (inner.h - h) / 2;

        let props = win::ThumbnailProperties {
            flags: win::DWM_TNP_RECTDESTINATION
                | win::DWM_TNP_VISIBLE
                | win::DWM_TNP_OPACITY
                | win::DWM_TNP_SOURCECLIENTAREAONLY,
            dest: win::Rect {
                left: x,
                top: y,
                right: x + w,
                bottom: y + h,
            },
            src: win::Rect::default(),
            opacity: 255,
            visible: 1,
            source_client_area_only: 1,
        };
        unsafe {
            win::DwmUpdateThumbnailProperties(self.thumb, &props);
        }
    }

    /// 显式隐藏缩略图（右栏收起、切换页面或主窗口最小化时调用）。
    pub fn set_visible(&self, visible: bool) {
        if self.thumb == 0 {
            return;
        }
        let props = win::ThumbnailProperties {
            flags: win::DWM_TNP_VISIBLE,
            dest: win::Rect::default(),
            src: win::Rect::default(),
            opacity: 255,
            visible: i32::from(visible),
            source_client_area_only: 1,
        };
        unsafe {
            win::DwmUpdateThumbnailProperties(self.thumb, &props);
        }
    }
}

impl Drop for DwmThumbnail {
    fn drop(&mut self) {
        if self.thumb != 0 {
            unsafe {
                win::DwmUnregisterThumbnail(self.thumb);
            }
            self.thumb = 0;
        }
    }
}

/// 窗口客户区尺寸（物理像素）。
pub fn client_size(hwnd: isize) -> Option<(i32, i32)> {
    if hwnd == 0 {
        return None;
    }
    let mut rc = win::Rect::default();
    if unsafe { win::GetClientRect(hwnd, &mut rc) } == 0 {
        return None;
    }
    let w = rc.right - rc.left;
    let h = rc.bottom - rc.top;
    if w <= 0 || h <= 0 {
        return None;
    }
    Some((w, h))
}

/// 摆放结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// 源窗口有效，缩略图已由系统 DWM 接管渲染。
    Ok,
    /// 源窗口句柄已失效（游戏关闭），需要注销重建。
    Lost,
}

/// 原生 DWM 缩略图预览宿主：只负责注册、按矩形变化更新位置、隐藏与注销。
pub struct PreviewHost {
    thumb: Option<DwmThumbnail>,
    dest: isize,
    src: isize,
    rect: Option<Rect>,
    want_visible: bool,
    placed: bool,
}

impl Default for PreviewHost {
    fn default() -> Self {
        Self::new()
    }
}

impl PreviewHost {
    pub fn new() -> Self {
        Self {
            thumb: None,
            dest: 0,
            src: 0,
            rect: None,
            want_visible: false,
            placed: false,
        }
    }

    pub fn is_attached(&self) -> bool {
        self.thumb.is_some()
    }

    pub fn source_handle(&self) -> isize {
        self.src
    }

    /// 注册（或切换目标/源窗口时重新注册）。
    pub fn attach(&mut self, dest: isize, src: isize) -> Result<(), String> {
        if self.thumb.is_some() && self.dest == dest && self.src == src {
            return Ok(());
        }
        self.detach();
        let thumb = DwmThumbnail::attach(dest, src)?;
        self.thumb = Some(thumb);
        self.dest = dest;
        self.src = src;
        Ok(())
    }

    /// 注销缩略图并清空状态。
    pub fn detach(&mut self) {
        self.thumb = None;
        self.dest = 0;
        self.src = 0;
        self.rect = None;
        self.want_visible = false;
        self.placed = false;
    }

    /// 更新摆放位置：仅当矩形改变或从隐藏切回显示时才调用 `DwmUpdateThumbnailProperties`，
    /// 其余时间零调用、零重绘。源窗口最小化时仍保持 `Ok`（与任务栏悬停预览一致）。
    pub fn place(&mut self, rect: Rect) -> Placement {
        let Some(thumb) = self.thumb.as_ref() else {
            return Placement::Lost;
        };
        if self.src == 0 || unsafe { win::IsWindow(self.src) } == 0 {
            return Placement::Lost;
        }
        if self.rect != Some(rect) || !self.placed || !self.want_visible {
            thumb.update_placement(rect);
            self.rect = Some(rect);
            self.placed = true;
            self.want_visible = true;
        }
        Placement::Ok
    }

    /// 兼容旧调用点（不再维护 unhealthy 计数）。
    pub fn reset_health(&mut self) {}

    /// 隐藏缩略图（不注销，切回显示时可立即恢复）。
    pub fn hide(&mut self) {
        if !self.want_visible {
            return;
        }
        if let Some(thumb) = self.thumb.as_ref() {
            thumb.set_visible(false);
        }
        self.want_visible = false;
        self.placed = false;
    }
}

impl Drop for PreviewHost {
    fn drop(&mut self) {
        self.hide();
    }
}

/// 桌面合成是否启用。
pub fn composition_enabled() -> bool {
    let mut on = 0i32;
    let hr = unsafe { win::DwmIsCompositionEnabled(&mut on) };
    hr == 0 && on != 0
}

#[allow(non_snake_case, non_camel_case_types)]
mod win {
    #[repr(C)]
    #[derive(Debug, Clone, Copy, Default)]
    pub struct Rect {
        pub left: i32,
        pub top: i32,
        pub right: i32,
        pub bottom: i32,
    }

    #[repr(C)]
    #[derive(Debug, Clone, Copy, Default)]
    pub struct Size {
        pub cx: i32,
        pub cy: i32,
    }

    /// 对齐 Windows SDK `<dwmapi.h>` 的 `#include <pshpack1.h>` 1 字节对齐布局（总长 45 字节）。
    #[repr(C, packed(1))]
    #[derive(Debug, Clone, Copy, Default)]
    pub struct ThumbnailProperties {
        pub flags: u32,
        pub dest: Rect,
        pub src: Rect,
        pub opacity: u8,
        pub visible: i32,
        pub source_client_area_only: i32,
    }

    const _: () = assert!(std::mem::size_of::<ThumbnailProperties>() == 45);

    pub const DWM_TNP_RECTDESTINATION: u32 = 0x0000_0001;
    pub const DWM_TNP_OPACITY: u32 = 0x0000_0004;
    pub const DWM_TNP_VISIBLE: u32 = 0x0000_0008;
    pub const DWM_TNP_SOURCECLIENTAREAONLY: u32 = 0x0000_0010;

    #[link(name = "dwmapi")]
    extern "system" {
        pub fn DwmIsCompositionEnabled(enabled: *mut i32) -> i32;
        pub fn DwmRegisterThumbnail(dest: isize, src: isize, thumb: *mut isize) -> i32;
        pub fn DwmUnregisterThumbnail(thumb: isize) -> i32;
        pub fn DwmUpdateThumbnailProperties(
            thumb: isize,
            props: *const ThumbnailProperties,
        ) -> i32;
        pub fn DwmQueryThumbnailSourceSize(thumb: isize, size: *mut Size) -> i32;
    }

    #[link(name = "user32")]
    extern "system" {
        pub fn IsWindow(hwnd: isize) -> i32;
        pub fn GetClientRect(hwnd: isize, rect: *mut Rect) -> i32;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumbnail_properties_matches_win32_pshpack1_size() {
        assert_eq!(std::mem::size_of::<win::ThumbnailProperties>(), 45);
    }

    #[test]
    fn zero_handle_attach_fails() {
        assert!(DwmThumbnail::attach(0, 0).is_err());
    }
}
