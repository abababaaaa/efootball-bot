//! DWM 缩略图预览：让 Windows 合成器自己把游戏画面搬进本窗口。
//!
//! ## 为什么用这个而不是抓帧
//!
//! 抓帧预览的路子是「WGC 取一帧 → BGRA 拷进内存 → 转 image → 上传 GPU 贴图」，
//! 每帧都要过一遍 CPU 与 GPUI 的重绘节拍，实测只有 3 帧/秒左右，看起来就是卡。
//!
//! `DwmRegisterThumbnail` 完全不同：它让 DWM 在**自己的合成阶段**把源窗口的
//! 合成表面搬到目标窗口客户区的指定矩形里。全程在 GPU 合成器内部完成 ——
//! 零拷贝、不过 CPU、不抓帧、不进内存、不经命名管道，帧率等于显示器刷新率，
//! CPU 占用接近 0。任务栏悬停预览比自截图流畅，靠的就是它。
//!
//! ## 已知限制（照抄正式版 `DwmLivePreview.cs` 的实测结论）
//!
//! 1. **只能看，读不到像素**。喂 OCR / YOLO 仍然必须走 WGC，所以这条路径只服务预览。
//! 2. 缩略图是硬边矩形，DWM 不做圆角（外层容器自己留内缩）。
//! 3. 目标窗口不能是分层窗口（本程序不是）。
//! 4. 源窗口最小化时 DWM 会冻结在最后一帧。
//! 5. **源窗口完全移出所有显示器范围时，DWM 可能不再维持合成表面 → 缩略图空白**。
//!    后台停靠正好是这种情况，所以调用方必须做可用性自检并回退帧流预览
//!    （见 [`DwmThumbnail::source_size`] 与 `main.rs` 里的自检节拍）。
//!
//! 以上第 5 条是硬约束：停靠与 DWM 预览天生互斥，只能二选一或自动降级。

use std::ffi::c_void;

/// 摆放目标矩形（客户区像素，原点 = 本窗口客户区左上角）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// 一张已注册的 DWM 缩略图。`Drop` 时自动注销。
pub struct DwmThumbnail {
    /// 缩略图句柄（`DwmRegisterThumbnail` 产出），0 表示未注册。
    thumb: isize,
    /// 源窗口（游戏）句柄，用于自检与日志。
    src: isize,
    /// 目标窗口（本程序主窗口）句柄。
    dest: isize,
}

impl DwmThumbnail {
    /// 把 `src`（游戏窗口）的合成表面挂到 `dest`（主窗口）上。
    ///
    /// 与正式版 `DwmLivePreview.TryAttach` 对齐：先查合成是否启用，再注册，
    /// 失败时把 HRESULT 原样带出来 —— 这个错误码是判断「是 DWM 关了还是
    /// 窗口不合法」的唯一线索。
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

    pub fn dest_handle(&self) -> isize {
        self.dest
    }

    /// 源窗口的合成表面尺寸。返回 `None` = DWM 没为它维持表面
    /// （典型原因：窗口被停靠到所有显示器之外 / 已销毁），调用方应回退。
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

    /// 把缩略图摆到 `dest`（客户区像素）。内部按源尺寸做 letterbox：
    /// DWM 自己会把画面拉伸填满整个矩形、不保比例，所以正方形预览框里
    /// 直接给满框会把 16:9 的游戏画面拉扁。
    pub fn update_placement(&self, dest: Rect) {
        if self.thumb == 0 || dest.w <= 0 || dest.h <= 0 {
            return;
        }
        // 给外层圆角边框留 2px 内缩，避免硬边 DWM 表面盖住容器描边。
        let inner = Rect {
            x: dest.x + 2,
            y: dest.y + 2,
            w: (dest.w - 4).max(1),
            h: (dest.h - 4).max(1),
        };

        // Win11 窗口模式下，直接开 `source_client_area_only = 1` 在 GPU 双线性缩小时
        // 仍会把标题栏底部 1~2px 白线渗进缩略图顶部。改用显式 `DWM_TNP_RECTSOURCE`
        // 精确裁出客户区并向内再收 (2, 4, 2, 2) 像素，彻底消除顶部白线与左右黑边。
        let explicit_src = self
            .source_size()
            .and_then(|(fw, fh)| client_src_rect_in_surface(self.src, fw, fh));

        let (sw, sh) = match explicit_src {
            Some(r) => ((r.right - r.left).max(1), (r.bottom - r.top).max(1)),
            None => client_size(self.src)
                .or_else(|| self.source_size())
                .unwrap_or((16, 9)),
        };

        // 等比缩放到能装进目标框，再居中。
        let scale = (inner.w as f64 / sw as f64).min(inner.h as f64 / sh as f64);
        let w = ((sw as f64 * scale).round() as i32).max(1).min(inner.w);
        let h = ((sh as f64 * scale).round() as i32).max(1).min(inner.h);
        let x = inner.x + (inner.w - w) / 2;
        let y = inner.y + (inner.h - h) / 2;

        let props = if let Some(src_rect) = explicit_src {
            win::ThumbnailProperties {
                flags: win::DWM_TNP_RECTDESTINATION
                    | win::DWM_TNP_RECTSOURCE
                    | win::DWM_TNP_VISIBLE
                    | win::DWM_TNP_OPACITY
                    | win::DWM_TNP_SOURCECLIENTAREAONLY,
                dest: win::Rect {
                    left: x,
                    top: y,
                    right: x + w,
                    bottom: y + h,
                },
                src: src_rect,
                opacity: 255,
                visible: 1,
                source_client_area_only: 0,
            }
        } else {
            win::ThumbnailProperties {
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
            }
        };
        unsafe { win::DwmUpdateThumbnailProperties(self.thumb, &props) };
    }

    /// 显式隐藏（右栏折叠、切到别的页、窗口最小化时调用）。
    ///
    /// 缩略图是直接合成在窗口表面**之上**的，不跟随布局的可见性 ——
    /// 不隐藏就会一直浮在原位置挡住界面。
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
            source_client_area_only: 0,
        };
        unsafe { win::DwmUpdateThumbnailProperties(self.thumb, &props) };
    }
}

impl Drop for DwmThumbnail {
    fn drop(&mut self) {
        if self.thumb != 0 {
            unsafe { win::DwmUnregisterThumbnail(self.thumb) };
            self.thumb = 0;
        }
    }
}

/// 计算源窗口客户区在 DWM 缩略图表面 `(full_w, full_h)` 内的安全裁剪矩形，
/// 向内再收 `(left=2, top=4, right=2, bottom=2)` 像素以防 Win11 白色标题栏双线性渗色。
fn client_src_rect_in_surface(hwnd: isize, full_w: i32, full_h: i32) -> Option<win::Rect> {
    if hwnd == 0 || full_w <= 16 || full_h <= 16 {
        return None;
    }
    let (cw, ch) = client_size(hwnd)?;
    let mut pt = win::Point { x: 0, y: 0 };
    if unsafe { win::ClientToScreen(hwnd, &mut pt) } == 0 {
        return None;
    }
    let mut wr = win::Rect::default();
    let hr = unsafe {
        win::DwmGetWindowAttribute(
            hwnd,
            9, // DWMWA_EXTENDED_FRAME_BOUNDS
            &mut wr,
            std::mem::size_of::<win::Rect>() as u32,
        )
    };
    if hr != 0 && unsafe { win::GetWindowRect(hwnd, &mut wr) } == 0 {
        return None;
    }
    let off_x = (pt.x - wr.left).max(0);
    let off_y = (pt.y - wr.top).max(0);
    let left = (off_x + 2).min(full_w - 4);
    let top = (off_y + 4).min(full_h - 4);
    let right = (off_x + cw - 2).clamp(left + 4, full_w);
    let bottom = (off_y + ch - 2).clamp(top + 4, full_h);
    if right - left < 16 || bottom - top < 16 {
        return None;
    }
    Some(win::Rect {
        left,
        top,
        right,
        bottom,
    })
}

/// 主窗口客户区尺寸（物理像素）。
pub fn client_size(hwnd: isize) -> Option<(i32, i32)> {
    if hwnd == 0 {
        return None;
    }
    let mut rc = win::Rect::default();
    let ok = unsafe { win::GetClientRect(hwnd, &mut rc) };
    if ok == 0 {
        return None;
    }
    let w = rc.right - rc.left;
    let h = rc.bottom - rc.top;
    if w <= 0 || h <= 0 {
        return None;
    }
    Some((w, h))
}

/// 自检连续失败多少拍后放弃 DWM、回退帧流预览。
///
/// 正式版是 8 拍 × 80ms ≈ 0.64 秒；这里节拍挂在 250ms 的 ticker 上，
/// 8 拍 = 2 秒 —— 比正式版宽松一档。理由是停靠/还原瞬间 DWM 会短暂
/// 失去表面，2 秒窗口能吃掉这类抖动，避免「一停靠就闪回帧流」。
pub const UNHEALTHY_LIMIT: u32 = 8;

/// 一拍摆放的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// 摆放成功，且源表面健康。
    Ok,
    /// 源表面暂时查不到尺寸（第 n 拍），还没到放弃阈值。
    Unhealthy(u32),
    /// 连续 `UNHEALTHY_LIMIT` 拍查不到源尺寸 —— 调用方应回退帧流预览。
    Lost,
}

/// DWM 预览的生命周期宿主：注册、摆放、可见性、自检。
///
/// 与正式版 `MainWindow.Preview.cs` 里的 `_dwmPreview / _dwmLayoutTimer /
/// _dwmUnhealthyTicks` 三个成员一一对应，只是把「定时器」交给调用方的节拍。
pub struct PreviewHost {
    thumb: Option<DwmThumbnail>,
    dest: isize,
    src: isize,
    /// 上一次摆放的矩形，用于判断要不要重新下发（DWM 调用有成本）。
    rect: Option<Rect>,
    /// 最近一次是否要求可见。
    want_visible: bool,
    /// 连续查不到源尺寸的拍数。
    unhealthy: u32,
    /// 摆放是否真的下发过（可见性从 false → true 时必须重下发）。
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
            unhealthy: 0,
            placed: false,
        }
    }

    pub fn is_attached(&self) -> bool {
        self.thumb.is_some()
    }

    pub fn source_handle(&self) -> isize {
        self.src
    }

    /// 注册（或换源后重注册）。`dest` 是本程序主窗口客户区。
    pub fn attach(&mut self, dest: isize, src: isize) -> Result<(), String> {
        if self.thumb.is_some() && self.dest == dest && self.src == src {
            return Ok(());
        }
        self.thumb = None;
        self.rect = None;
        self.placed = false;
        self.unhealthy = 0;
        let thumb = DwmThumbnail::attach(dest, src)?;
        self.thumb = Some(thumb);
        self.dest = dest;
        self.src = src;
        Ok(())
    }

    /// 源窗口还活着吗（句柄有效且客户区不是 0×0）。
    pub fn source_alive(&self) -> bool {
        if self.src == 0 || unsafe { win::IsWindow(self.src) } == 0 {
            return false;
        }
        matches!(client_size(self.src), Some((w, h)) if w > 8 && h > 8)
    }

    /// 摆一拍。`rect` 是目标矩形（本窗口客户区物理像素）。
    pub fn place(&mut self, rect: Rect) -> Placement {
        let Some(thumb) = self.thumb.as_ref() else {
            return Placement::Lost;
        };
        if !self.source_alive() {
            self.unhealthy += 1;
            return if self.unhealthy >= UNHEALTHY_LIMIT {
                Placement::Lost
            } else {
                Placement::Unhealthy(self.unhealthy)
            };
        }
        // 尺寸没变就不重复下发（DWM 每帧调一次也扛得住，但没必要）。
        if self.rect != Some(rect) || !self.placed || !self.want_visible {
            thumb.update_placement(rect);
            self.rect = Some(rect);
            self.placed = true;
            self.want_visible = true;
        }
        if thumb.source_size().is_none() {
            self.unhealthy += 1;
            return if self.unhealthy >= UNHEALTHY_LIMIT {
                Placement::Lost
            } else {
                Placement::Unhealthy(self.unhealthy)
            };
        }
        self.unhealthy = 0;
        Placement::Ok
    }

    /// 清掉累计的 `unhealthy` 计数（退避到期、允许重试时用）。
    ///
    /// 不清的话：`place()` 里 `unhealthy` 只增不减，一旦到过 `UNHEALTHY_LIMIT`，
    /// 之后每一拍都会立刻返回 `Lost` —— 调用方的退避再正确也永远不会成功，
    /// 只能等用户手动重开预览。
    pub fn reset_health(&mut self) {
        self.unhealthy = 0;
    }

    /// 藏起来（右栏折叠 / 关闭预览 / 不在挂机页）。
    ///
    /// DWM 缩略图直接合成在窗口表面之上，不跟随布局可见性 ——
    /// 不显式 `set_visible(false)` 就会浮在原位置挡住界面
    /// （正式版注释里记的「折叠右栏画面还在」就是漏了这一步）。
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

/// 桌面合成是否启用。关掉合成时缩略图一定注册不上，先查能给出更准的错因。
pub fn composition_enabled() -> bool {
    let mut on = 0i32;
    let hr = unsafe { win::DwmIsCompositionEnabled(&mut on) };
    hr == 0 && on != 0
}

#[allow(non_snake_case, non_camel_case_types)]
mod win {
    use super::c_void;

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
    pub struct Point {
        pub x: i32,
        pub y: i32,
    }

    #[repr(C)]
    #[derive(Debug, Clone, Copy, Default)]
    pub struct Size {
        pub cx: i32,
        pub cy: i32,
    }

    #[repr(C)]
    #[derive(Debug, Clone, Copy, Default)]
    pub struct ThumbnailProperties {
        pub flags: u32,
        pub dest: Rect,
        pub src: Rect,
        pub opacity: u8,
        pub visible: i32,
        pub source_client_area_only: i32,
    }

    pub const DWM_TNP_RECTDESTINATION: u32 = 0x0000_0001;
    pub const DWM_TNP_RECTSOURCE: u32 = 0x0000_0002;
    pub const DWM_TNP_OPACITY: u32 = 0x0000_0004;
    pub const DWM_TNP_VISIBLE: u32 = 0x0000_0008;
    pub const DWM_TNP_SOURCECLIENTAREAONLY: u32 = 0x0000_0010;

    #[link(name = "dwmapi")]
    extern "system" {
        pub fn DwmIsCompositionEnabled(enabled: *mut i32) -> i32;
        pub fn DwmRegisterThumbnail(dest: isize, src: isize, thumb: *mut isize) -> i32;
        pub fn DwmUnregisterThumbnail(thumb: isize) -> i32;
        pub fn DwmUpdateThumbnailProperties(thumb: isize, props: *const ThumbnailProperties) -> i32;
        pub fn DwmQueryThumbnailSourceSize(thumb: isize, size: *mut Size) -> i32;
        pub fn DwmGetWindowAttribute(
            hwnd: isize,
            dw_attribute: u32,
            pv_attribute: *mut Rect,
            cb_attribute: u32,
        ) -> i32;
    }

    #[link(name = "user32")]
    extern "system" {
        pub fn IsWindow(hwnd: isize) -> i32;
        pub fn GetClientRect(hwnd: isize, rect: *mut Rect) -> i32;
        pub fn GetWindowRect(hwnd: isize, rect: *mut Rect) -> i32;
        pub fn ClientToScreen(hwnd: isize, pt: *mut Point) -> i32;
    }

    // 让 `c_void` 的引入在不同编译器版本下都不被当成未使用（部分 extern 签名
    // 在 32 位目标上会用到裸指针）。
    #[allow(dead_code)]
    type _Unused = *mut c_void;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letterbox_keeps_aspect_inside_box() {
        // 16:9 源进正方形框：宽度撑满、上下留黑边。
        let (sw, sh) = (1920.0f64, 1080.0f64);
        let (dw, dh) = (400i32, 400i32);
        let scale = (dw as f64 / sw).min(dh as f64 / sh);
        let w = ((sw * scale).round() as i32).max(1).min(dw);
        let h = ((sh * scale).round() as i32).max(1).min(dh);
        assert_eq!(w, 400);
        assert_eq!(h, 225);
        assert!(h < dh);
    }

    #[test]
    fn zero_handle_attach_fails() {
        assert!(DwmThumbnail::attach(0, 0).is_err());
    }
}
