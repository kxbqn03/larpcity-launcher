use crate::types::TelemetrySnapshot;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, ANTIALIASED_QUALITY, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    BLENDFUNCTION, CLIP_DEFAULT_PRECIS, ClientToScreen, CreateCompatibleDC, CreateDIBSection,
    CreateFontW, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DT_CALCRECT, DT_END_ELLIPSIS,
    DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, FF_DONTCARE, FW_BOLD,
    FW_NORMAL, FW_SEMIBOLD, HBITMAP, HDC, HFONT, HGDIOBJ, MONITOR_DEFAULTTOPRIMARY, MONITORINFO,
    MonitorFromPoint, OUT_DEFAULT_PRECIS, SelectObject, SetBkColor, SetBkMode, SetTextColor,
    TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, EnumWindows, GetClientRect,
    GetMessageW, GetWindowLongPtrW, GetWindowThreadProcessId, HTTRANSPARENT, HWND_TOPMOST,
    IsWindowVisible, MSG, PostMessageW, PostQuitMessage, RegisterClassExW, SPI_GETWORKAREA, SW_HIDE,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, SystemParametersInfoW, TranslateMessage, ULW_ALPHA, UpdateLayeredWindow, WM_APP,
    WM_DESTROY, WM_ERASEBKGND, WM_NCHITTEST, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{BOOL, PCWSTR, PWSTR, w};

const WM_OSD_SYNC: u32 = WM_APP + 1;
const WM_OSD_QUIT: u32 = WM_APP + 2;

#[derive(Debug, Clone)]
struct OsdState {
    visible: bool,
    style: String,
    corner: String,
    opacity: f64,
    snapshot: TelemetrySnapshot,
}

impl Default for OsdState {
    fn default() -> Self {
        Self {
            visible: false,
            style: "bar".to_string(),
            corner: "top-left".to_string(),
            opacity: 0.82,
            snapshot: TelemetrySnapshot::default(),
        }
    }
}

/// Pure Win32 GDI + 32-bit ARGB DIBSection layered topmost click-through OSD overlay.
pub struct OsdOverlay {
    state: Arc<Mutex<OsdState>>,
    visible_flag: Arc<AtomicBool>,
    hwnd_raw: isize,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Default for OsdOverlay {
    fn default() -> Self {
        Self::new()
    }
}

impl OsdOverlay {
    pub fn new() -> Self {
        let state = Arc::new(Mutex::new(OsdState::default()));
        let visible_flag = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel::<isize>();

        let state_bg = Arc::clone(&state);
        let thread = thread::Builder::new()
            .name("larp-osd-ui".to_string())
            .spawn(move || {
                run_osd_message_loop(state_bg, tx);
            })
            .ok();

        let hwnd_raw = rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap_or(0);

        Self {
            state,
            visible_flag,
            hwnd_raw,
            thread: Mutex::new(thread),
        }
    }

    pub fn set_visible(&self, visible: bool) {
        self.visible_flag.store(visible, Ordering::Release);
        if let Ok(mut s) = self.state.lock() {
            s.visible = visible;
        }
        self.post_sync();
    }

    pub fn is_visible(&self) -> bool {
        self.visible_flag.load(Ordering::Acquire)
    }

    pub fn apply_config(&self, style: &str, corner: &str, opacity: f64) {
        let norm_style = if style.eq_ignore_ascii_case("card") {
            "card"
        } else {
            "bar"
        };
        let norm_corner = match corner {
            "top-right" | "bottom-left" | "bottom-right" => corner,
            _ => "top-left",
        };
        let norm_opacity = opacity.clamp(0.35, 0.98);

        if let Ok(mut s) = self.state.lock() {
            s.style = norm_style.to_string();
            s.corner = norm_corner.to_string();
            s.opacity = norm_opacity;
        }
        self.post_sync();
    }

    pub fn update_telemetry(&self, snap: &TelemetrySnapshot) {
        if let Ok(mut s) = self.state.lock() {
            s.snapshot = snap.clone();
        }
        if self.is_visible() {
            self.post_sync();
        }
    }

    /// Renders both `bar` and `card` layouts into offscreen ARGB DIBSections and verifies
    /// non-empty layered pixel buffers and valid Win32 window state without flashing on screen.
    pub fn run_osd_self_test(&self, snap: &TelemetrySnapshot) -> bool {
        if self.hwnd_raw == 0 {
            return false;
        }
        let bar_state = OsdState {
            visible: false,
            style: "bar".to_string(),
            corner: "top-left".to_string(),
            opacity: 0.86,
            snapshot: snap.clone(),
        };
        let card_state = OsdState {
            visible: false,
            style: "card".to_string(),
            corner: "bottom-right".to_string(),
            opacity: 0.86,
            snapshot: snap.clone(),
        };
        let Some((bw, bh, bpixels)) = render_state_to_argb_buffer(&bar_state) else {
            return false;
        };
        let Some((cw, ch, cpixels)) = render_state_to_argb_buffer(&card_state) else {
            return false;
        };
        let bar_has_alpha = bpixels.iter().any(|&px| (px >> 24) > 0);
        let card_has_alpha = cpixels.iter().any(|&px| (px >> 24) > 0);
        bw > 100 && bh >= 24 && cw >= 220 && ch >= 120 && bar_has_alpha && card_has_alpha
    }

    fn post_sync(&self) {
        if self.hwnd_raw != 0 {
            let hwnd = HWND(self.hwnd_raw as *mut c_void);
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_OSD_SYNC, WPARAM(0), LPARAM(0));
            }
        }
    }
}

impl Drop for OsdOverlay {
    fn drop(&mut self) {
        if self.hwnd_raw != 0 {
            let hwnd = HWND(self.hwnd_raw as *mut c_void);
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_OSD_QUIT, WPARAM(0), LPARAM(0));
            }
        }
        if let Ok(mut guard) = self.thread.lock() {
            if let Some(handle) = guard.take() {
                let _ = handle.join();
            }
        }
    }
}

struct WindowCtx {
    state: Arc<Mutex<OsdState>>,
}

unsafe extern "system" fn osd_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_OSD_SYNC => {
            let ptr = unsafe { GetWindowLongPtrW(hwnd, windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA) };
            if ptr != 0 {
                let ctx = unsafe { &*(ptr as *const WindowCtx) };
                if let Ok(snapshot_state) = ctx.state.lock().map(|g| g.clone()) {
                    sync_layered_window(hwnd, &snapshot_state);
                }
            }
            LRESULT(0)
        }
        WM_OSD_QUIT => {
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn run_osd_message_loop(state: Arc<Mutex<OsdState>>, ready_tx: mpsc::Sender<isize>) {
    let hinstance = unsafe { GetModuleHandleW(None).unwrap_or_default() };
    let class_name = w!("LarpCityOsdLayeredWindow");

    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(osd_wnd_proc),
        hInstance: hinstance.into(),
        lpszClassName: class_name,
        ..Default::default()
    };
    unsafe {
        let _ = RegisterClassExW(&wc);
    }

    let ex_style = WS_EX_TOPMOST
        | WS_EX_TRANSPARENT
        | WS_EX_LAYERED
        | WS_EX_TOOLWINDOW
        | WS_EX_NOACTIVATE;

    let hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            class_name,
            w!("LarpCity OSD"),
            WS_POPUP,
            -32000,
            -32000,
            1,
            1,
            None,
            None,
            Some(hinstance.into()),
            None,
        )
    };

    let Ok(hwnd) = hwnd else {
        let _ = ready_tx.send(0);
        return;
    };

    let ctx = Box::new(WindowCtx { state });
    let ctx_ptr = Box::into_raw(ctx);
    unsafe {
        SetWindowLongPtrW(
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
            ctx_ptr as isize,
        );
    }

    let _ = ready_tx.send(hwnd.0 as isize);

    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        SetWindowLongPtrW(
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
            0,
        );
        drop(Box::from_raw(ctx_ptr));
    }
}

fn sync_layered_window(hwnd: HWND, state: &OsdState) {
    if !state.visible {
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
        return;
    }

    let Some((width, height, pixels)) = render_state_to_argb_buffer(state) else {
        return;
    };

    let target = resolve_dock_bounds();
    let pad = 14i32;
    let x = if state.corner.ends_with("right") {
        target.right - width - pad
    } else {
        target.left + pad
    };
    let y = if state.corner.starts_with("bottom") {
        target.bottom - height - pad
    } else {
        target.top + pad
    };

    if apply_argb_buffer_to_layered_window(hwnd, x, y, width, height, &pixels) {
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                width,
                height,
                SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOMOVE | SWP_NOSIZE,
            );
        }
    }
}

fn resolve_dock_bounds() -> RECT {
    if let Some(game_rc) = find_larp_client_rect() {
        return game_rc;
    }
    let mut work = RECT::default();
    if unsafe {
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some((&mut work as *mut RECT).cast::<c_void>()),
            Default::default(),
        )
    }
    .is_ok()
        && (work.right - work.left) > 0
        && (work.bottom - work.top) > 0
    {
        return work;
    }
    let mon = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
    let mut mi = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { windows::Win32::Graphics::Gdi::GetMonitorInfoW(mon, &mut mi) }.as_bool() {
        return mi.rcWork;
    }
    RECT {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1080,
    }
}

fn find_larp_client_rect() -> Option<RECT> {
    struct Search {
        found: Option<HWND>,
    }
    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
            return BOOL(1);
        }
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid == 0 {
            return BOOL(1);
        }
        if let Ok(proc_handle) = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
            let mut path_buf = [0u16; 520];
            let mut size = path_buf.len() as u32;
            let ok = unsafe {
                QueryFullProcessImageNameW(
                    proc_handle,
                    PROCESS_NAME_WIN32,
                    PWSTR(path_buf.as_mut_ptr()),
                    &mut size,
                )
            }
            .is_ok();
            let _ = unsafe { windows::Win32::Foundation::CloseHandle(proc_handle) };
            if ok && size > 0 {
                let exe = String::from_utf16_lossy(&path_buf[..size as usize]);
                let fname = exe.rsplit(['\\', '/']).next().unwrap_or("");
                if fname.eq_ignore_ascii_case("larp.exe") {
                    let mut rc = RECT::default();
                    if unsafe { GetClientRect(hwnd, &mut rc) }.is_ok()
                        && (rc.right - rc.left) > 300
                        && (rc.bottom - rc.top) > 200
                    {
                        let search = unsafe { &mut *(lparam.0 as *mut Search) };
                        search.found = Some(hwnd);
                        return BOOL(0);
                    }
                }
            }
        }
        BOOL(1)
    }

    let mut search = Search { found: None };
    let _ = unsafe { EnumWindows(Some(enum_proc), LPARAM((&mut search as *mut Search) as isize)) };
    let hwnd = search.found?;
    let mut rc = RECT::default();
    if unsafe { GetClientRect(hwnd, &mut rc) }.is_err() {
        return None;
    }
    let mut tl = POINT {
        x: rc.left,
        y: rc.top,
    };
    let mut br = POINT {
        x: rc.right,
        y: rc.bottom,
    };
    if !unsafe { ClientToScreen(hwnd, &mut tl) }.as_bool()
        || !unsafe { ClientToScreen(hwnd, &mut br) }.as_bool()
    {
        return None;
    }
    Some(RECT {
        left: tl.x,
        top: tl.y,
        right: br.x,
        bottom: br.y,
    })
}

#[derive(Clone, Copy)]
struct Rgb(u8, u8, u8);

impl Rgb {
    fn from_hex(hex: u32) -> Self {
        Self(((hex >> 16) & 0xFF) as u8, ((hex >> 8) & 0xFF) as u8, (hex & 0xFF) as u8)
    }
}

fn thermal_color(temp_c: Option<f64>, fallback: Rgb) -> Rgb {
    match temp_c {
        Some(t) if t >= 80.0 => Rgb::from_hex(0xFB7185),
        Some(t) if t >= 65.0 => Rgb::from_hex(0xFBBF24),
        Some(_) => Rgb::from_hex(0x34D399),
        None => fallback,
    }
}

struct DibSurface {
    hdc: HDC,
    bitmap: HBITMAP,
    old_obj: HGDIOBJ,
    bits: *mut u32,
    width: i32,
    height: i32,
}

impl DibSurface {
    fn new(width: i32, height: i32) -> Option<Self> {
        if width <= 0 || height <= 0 {
            return None;
        }
        let hdc = unsafe { CreateCompatibleDC(None) };
        if hdc.is_invalid() {
            return None;
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height, // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits_ptr: *mut c_void = std::ptr::null_mut();
        let bitmap = unsafe {
            CreateDIBSection(Some(hdc), &bmi as *const BITMAPINFO, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
        }
        .ok()?;
        if bits_ptr.is_null() {
            unsafe {
                let _ = DeleteObject(bitmap.into());
                let _ = DeleteDC(hdc);
            }
            return None;
        }
        let old_obj = unsafe { SelectObject(hdc, bitmap.into()) };
        let len = (width as usize) * (height as usize);
        unsafe {
            std::ptr::write_bytes(bits_ptr.cast::<u32>(), 0, len);
        }
        Some(Self {
            hdc,
            bitmap,
            old_obj,
            bits: bits_ptr.cast::<u32>(),
            width,
            height,
        })
    }

    fn pixels_mut(&mut self) -> &mut [u32] {
        let len = (self.width as usize) * (self.height as usize);
        unsafe { std::slice::from_raw_parts_mut(self.bits, len) }
    }
}

impl Drop for DibSurface {
    fn drop(&mut self) {
        unsafe {
            let _ = SelectObject(self.hdc, self.old_obj);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.hdc);
        }
    }
}

fn create_osd_font(height: i32, weight: i32, face: PCWSTR) -> HFONT {
    unsafe {
        CreateFontW(
            -height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            ANTIALIASED_QUALITY,
            DEFAULT_PITCH.0 as u32 | FF_DONTCARE.0 as u32,
            face,
        )
    }
}

fn measure_text(hdc: HDC, font: HFONT, text: &str) -> (i32, i32) {
    let old = unsafe { SelectObject(hdc, font.into()) };
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    let mut rc = RECT::default();
    if !wide.is_empty() {
        unsafe {
            DrawTextW(
                hdc,
                &mut wide,
                &mut rc,
                DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
            );
        }
    }
    unsafe {
        let _ = SelectObject(hdc, old);
    }
    (rc.right - rc.left, rc.bottom - rc.top)
}

#[inline]
fn blend_premul(dst: u32, sr: u8, sg: u8, sb: u8, sa: u8) -> u32 {
    if sa == 0 {
        return dst;
    }
    if sa == 255 {
        return ((sa as u32) << 24) | ((sr as u32) << 16) | ((sg as u32) << 8) | (sb as u32);
    }
    let da = ((dst >> 24) & 0xFF) as u32;
    let dr = ((dst >> 16) & 0xFF) as u32;
    let dg = ((dst >> 8) & 0xFF) as u32;
    let db = (dst & 0xFF) as u32;

    let sa_u = sa as u32;
    let inv_sa = 255 - sa_u;
    let sr_p = (sr as u32 * sa_u + 127) / 255;
    let sg_p = (sg as u32 * sa_u + 127) / 255;
    let sb_p = (sb as u32 * sa_u + 127) / 255;

    let out_a = (sa_u + (da * inv_sa + 127) / 255).min(255);
    let out_r = (sr_p + (dr * inv_sa + 127) / 255).min(255);
    let out_g = (sg_p + (dg * inv_sa + 127) / 255).min(255);
    let out_b = (sb_p + (db * inv_sa + 127) / 255).min(255);

    (out_a << 24) | (out_r << 16) | (out_g << 8) | out_b
}

fn draw_text_antialiased(
    canvas: &mut [u32],
    cw: i32,
    ch: i32,
    font: HFONT,
    text: &str,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    color: Rgb,
    align_right: bool,
) {
    if text.is_empty() || w <= 0 || h <= 0 {
        return;
    }
    let Some(mut mask) = DibSurface::new(w, h) else {
        return;
    };
    unsafe {
        let _ = SelectObject(mask.hdc, font.into());
        SetBkColor(mask.hdc, COLORREF(0x0000_0000));
        SetBkMode(mask.hdc, TRANSPARENT);
        SetTextColor(mask.hdc, COLORREF(0x00FF_FFFF));
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        let mut rc = RECT {
            left: 0,
            top: 0,
            right: w,
            bottom: h,
        };
        let fmt = (if align_right { DT_RIGHT } else { DT_LEFT })
            | DT_VCENTER
            | DT_SINGLELINE
            | DT_NOPREFIX
            | DT_END_ELLIPSIS;
        DrawTextW(mask.hdc, &mut wide, &mut rc, fmt);
    }

    let mask_px = mask.pixels_mut();
    for py in 0..h {
        let dy = y + py;
        if dy < 0 || dy >= ch {
            continue;
        }
        for px in 0..w {
            let dx = x + px;
            if dx < 0 || dx >= cw {
                continue;
            }
            let m = mask_px[(py * w + px) as usize];
            let r = (m >> 16) & 0xFF;
            let g = (m >> 8) & 0xFF;
            let b = m & 0xFF;
            let cov = ((r + g * 2 + b) / 4) as u8;
            if cov > 0 {
                let idx = (dy * cw + dx) as usize;
                canvas[idx] = blend_premul(canvas[idx], color.0, color.1, color.2, cov);
            }
        }
    }
}

fn lerp_rgb(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    Rgb(
        (a.0 as f32 + (b.0 as f32 - a.0 as f32) * t).round() as u8,
        (a.1 as f32 + (b.1 as f32 - a.1 as f32) * t).round() as u8,
        (a.2 as f32 + (b.2 as f32 - a.2 as f32) * t).round() as u8,
    )
}

fn fill_backdrop_panel(pixels: &mut [u32], width: i32, height: i32, radius: f32, bg_alpha: u8) {
    let bg = Rgb::from_hex(0x0A0E1A);
    let border_tl = Rgb(255, 255, 255);
    let border_br = Rgb::from_hex(0xA78BFA);
    let n1 = Rgb::from_hex(0x8B5CF6);
    let n2 = Rgb::from_hex(0x22D3EE);
    let n3 = Rgb::from_hex(0xF43F5E);

    let half_w = width as f32 * 0.5;
    let half_h = height as f32 * 0.5;

    for y in 0..height {
        for x in 0..width {
            let px = x as f32 + 0.5 - half_w;
            let py = y as f32 + 0.5 - half_h;
            let qx = px.abs() - (half_w - radius);
            let qy = py.abs() - (half_h - radius);
            let dist = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius;

            let coverage = (0.5 - dist).clamp(0.0, 1.0);
            if coverage <= 0.0 {
                continue;
            }

            let fill_a = ((bg_alpha as f32) * coverage).round() as u8;
            let mut col = blend_premul(0, bg.0, bg.1, bg.2, fill_a);

            // Top 2px Vice City neon gradient hairline
            if y < 2 {
                let t = x as f32 / (width.max(1) as f32);
                let neon = if t < 0.52 {
                    lerp_rgb(n1, n2, t / 0.52)
                } else {
                    lerp_rgb(n2, n3, (t - 0.52) / 0.48)
                };
                let na = (235.0 * coverage).round() as u8;
                col = blend_premul(col, neon.0, neon.1, neon.2, na);
            } else if dist > -1.2 {
                // 1px glass border
                let bt = ((x as f32 / width.max(1) as f32) + (y as f32 / height.max(1) as f32)) * 0.5;
                let bcol = lerp_rgb(border_tl, border_br, bt);
                let ba = (85.0 * coverage * (1.0 - ((-dist).clamp(0.0, 1.2) / 1.2) * 0.35)).round() as u8;
                col = blend_premul(col, bcol.0, bcol.1, bcol.2, ba);
            }

            pixels[(y * width + x) as usize] = col;
        }
    }
}

fn fill_rect_alpha(
    pixels: &mut [u32],
    cw: i32,
    ch: i32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    color: Rgb,
    alpha: u8,
) {
    let x0 = x.max(0);
    let y0 = y.max(0);
    let x1 = (x + w).min(cw);
    let y1 = (y + h).min(ch);
    for py in y0..y1 {
        for px in x0..x1 {
            let idx = (py * cw + px) as usize;
            pixels[idx] = blend_premul(pixels[idx], color.0, color.1, color.2, alpha);
        }
    }
}

fn format_bar_segments(snap: &TelemetrySnapshot) -> Vec<(String, Rgb)> {
    let fps_text = match snap.fps {
        Some(fps) => format!("{:.0} FPS", fps),
        None => "待机 (未进游戏)".to_string(),
    };
    let fps_col = if snap.fps.is_some() {
        Rgb::from_hex(0x34D399)
    } else {
        Rgb::from_hex(0x94A3B8)
    };

    let gpu_util = snap
        .gpu_util_pct
        .map(|u| format!("{:.0}%", u))
        .unwrap_or_else(|| "--%".to_string());
    let gpu_temp = match (snap.gpu_temp_c, snap.gpu_hotspot_c) {
        (Some(t), Some(hs)) if (hs - t).abs() >= 3.0 => format!("{:.0}°C(热{:.0}°)", t, hs),
        (Some(t), _) => format!("{:.0}°C", t),
        _ => "--°C".to_string(),
    };
    let gpu_pwr = snap
        .gpu_power_w
        .map(|w| format!(" {:.0}W", w))
        .unwrap_or_default();
    let vram = match (snap.vram_used_mb, snap.vram_total_mb) {
        (Some(u), Some(t)) => format!(" {:.1}/{:.1}G", u / 1024.0, t / 1024.0),
        (Some(u), None) => format!(" {:.1}G", u / 1024.0),
        _ => String::new(),
    };
    let gpu_text = format!("GPU {gpu_util} {gpu_temp}{gpu_pwr}{vram}");
    let gpu_col = thermal_color(snap.gpu_temp_c, Rgb::from_hex(0xC084FC));

    let cpu_temp = snap
        .cpu_temp_c
        .map(|t| format!("{:.0}°C", t))
        .unwrap_or_else(|| "--°C".to_string());
    let cpu_pwr = snap
        .cpu_power_w
        .map(|w| format!(" {:.0}W", w))
        .unwrap_or_default();
    let cpu_text = format!("CPU {:.0}% {cpu_temp}{cpu_pwr}", snap.cpu_util_pct);
    let cpu_col = thermal_color(snap.cpu_temp_c, Rgb::from_hex(0x38BDF8));

    let ram_text = format!(
        "RAM {:.1}/{:.0}G ({:.0}%)",
        snap.ram_used_gb, snap.ram_total_gb, snap.ram_util_pct
    );
    let ram_col = Rgb::from_hex(0xE2E8F0);

    let mut segs = vec![
        (fps_text, fps_col),
        (gpu_text, gpu_col),
        (cpu_text, cpu_col),
        (ram_text, ram_col),
    ];
    if let Some(net_seg) = format_net_bar_segment(snap) {
        segs.push(net_seg);
    }
    segs
}

fn ping_color(ping_ms: Option<u32>, loss_pct: Option<u32>) -> Rgb {
    let ms = ping_ms.unwrap_or(0);
    let loss = loss_pct.unwrap_or(0);
    if ms > 180 || loss > 5 {
        Rgb::from_hex(0xFB7185)
    } else if ms >= 80 || loss > 0 {
        Rgb::from_hex(0xFBBF24)
    } else {
        Rgb::from_hex(0x34D399)
    }
}

fn format_kbps(kbps: f64) -> String {
    if kbps >= 1024.0 {
        format!("{:.1}M", kbps / 1024.0)
    } else {
        format!("{:.0}K", kbps.max(0.0))
    }
}

fn format_net_bar_segment(snap: &TelemetrySnapshot) -> Option<(String, Rgb)> {
    let down = snap.net_down_kbps.map(format_kbps);
    let up = snap.net_up_kbps.map(format_kbps);
    let speed = match (down, up) {
        (Some(d), Some(u)) => format!(" ↓{d} ↑{u}"),
        _ => String::new(),
    };
    if let Some(ms) = snap.net_ping_ms {
        let loss_str = snap
            .net_loss_pct
            .filter(|&l| l > 0)
            .map(|l| format!(" 丢{l}%"))
            .unwrap_or_default();
        Some((
            format!("NET {ms}ms{loss_str}{speed}"),
            ping_color(Some(ms), snap.net_loss_pct),
        ))
    } else if !speed.is_empty() {
        Some((format!("NET{speed}"), Rgb::from_hex(0x38BDF8)))
    } else {
        None
    }
}

fn render_state_to_argb_buffer(state: &OsdState) -> Option<(i32, i32, Vec<u32>)> {
    let alpha_u8 = (state.opacity.clamp(0.35, 0.98) * 255.0).round() as u8;
    let measure_dc = unsafe { CreateCompatibleDC(None) };
    if measure_dc.is_invalid() {
        return None;
    }

    let font_main = create_osd_font(15, FW_SEMIBOLD.0 as i32, w!("Microsoft YaHei UI"));
    let font_bold = create_osd_font(15, FW_BOLD.0 as i32, w!("Microsoft YaHei UI"));
    let font_sub = create_osd_font(13, FW_NORMAL.0 as i32, w!("Microsoft YaHei UI"));
    let font_hdr = create_osd_font(13, FW_BOLD.0 as i32, w!("Microsoft YaHei UI"));

    let result = if state.style == "card" {
        render_card_layout(
            measure_dc,
            font_hdr,
            font_bold,
            font_sub,
            alpha_u8,
            &state.snapshot,
        )
    } else {
        render_bar_layout(measure_dc, font_bold, font_main, alpha_u8, &state.snapshot)
    };

    unsafe {
        let _ = DeleteObject(font_main.into());
        let _ = DeleteObject(font_bold.into());
        let _ = DeleteObject(font_sub.into());
        let _ = DeleteObject(font_hdr.into());
        let _ = DeleteDC(measure_dc);
    }
    result
}

fn render_bar_layout(
    measure_dc: HDC,
    font_bold: HFONT,
    font_main: HFONT,
    bg_alpha: u8,
    snap: &TelemetrySnapshot,
) -> Option<(i32, i32, Vec<u32>)> {
    let segments = format_bar_segments(snap);
    let mut widths = Vec::with_capacity(segments.len());
    let mut max_h = 20i32;
    for (idx, (text, _)) in segments.iter().enumerate() {
        let f = if idx == 0 { font_bold } else { font_main };
        let (w, h) = measure_text(measure_dc, f, text);
        widths.push(w + 2);
        max_h = max_h.max(h);
    }

    let pad_x = 14i32;
    let div_gap = 18i32;
    let content_w: i32 = widths.iter().sum::<i32>() + div_gap * (segments.len().saturating_sub(1) as i32);
    let width = (content_w + pad_x * 2).max(180);
    let height = (max_h + 14).max(32);

    let mut pixels = vec![0u32; (width as usize) * (height as usize)];
    fill_backdrop_panel(&mut pixels, width, height, 11.0, bg_alpha);

    let div_col = Rgb::from_hex(0x64748B);
    let seg_count = segments.len();
    let mut cursor_x = pad_x;
    for (idx, ((text, col), seg_w)) in segments.into_iter().zip(widths.into_iter()).enumerate() {
        let f = if idx == 0 { font_bold } else { font_main };
        draw_text_antialiased(
            &mut pixels,
            width,
            height,
            f,
            &text,
            cursor_x,
            4,
            seg_w,
            height - 6,
            col,
            false,
        );
        cursor_x += seg_w;
        if idx + 1 < seg_count {
            fill_rect_alpha(
                &mut pixels,
                width,
                height,
                cursor_x + div_gap / 2,
                9,
                1,
                height - 16,
                div_col,
                95,
            );
            cursor_x += div_gap;
        }
    }

    Some((width, height, pixels))
}

fn render_card_layout(
    _measure_dc: HDC,
    font_hdr: HFONT,
    font_bold: HFONT,
    font_sub: HFONT,
    bg_alpha: u8,
    snap: &TelemetrySnapshot,
) -> Option<(i32, i32, Vec<u32>)> {
    let width = 264i32;
    let height = 258i32;
    let pad_x = 14i32;
    let inner_w = width - pad_x * 2;

    let mut pixels = vec![0u32; (width as usize) * (height as usize)];
    fill_backdrop_panel(&mut pixels, width, height, 12.0, bg_alpha);

    draw_text_antialiased(
        &mut pixels,
        width,
        height,
        font_hdr,
        "LARPCITY · 实时硬件监控",
        pad_x,
        8,
        170,
        18,
        Rgb::from_hex(0xC4B5FD),
        false,
    );
    draw_text_antialiased(
        &mut pixels,
        width,
        height,
        font_sub,
        "Alt+F12",
        width - pad_x - 66,
        8,
        66,
        18,
        Rgb::from_hex(0x94A3B8),
        true,
    );

    struct Row<'a> {
        label: &'a str,
        label_col: Rgb,
        val: String,
        val_col: Rgb,
        sub: String,
        bar: Option<(f64, Rgb)>,
    }

    let fps_val = snap
        .fps
        .map(|f| format!("{:.1} FPS", f))
        .unwrap_or_else(|| "待机".to_string());
    let fps_sub = match snap.larp_vram_mb {
        Some(v) => format!("游戏显存 {:.0} MB", v),
        None => "进入游戏自动显示帧率".to_string(),
    };

    let gpu_util_str = snap
        .gpu_util_pct
        .map(|u| format!("{:.0}%", u))
        .unwrap_or_else(|| "--%".to_string());
    let gpu_temp_str = snap
        .gpu_temp_c
        .map(|t| format!("{:.0}°C", t))
        .unwrap_or_else(|| "--°C".to_string());
    let mut gpu_extras = Vec::new();
    if let Some(hs) = snap.gpu_hotspot_c {
        gpu_extras.push(format!("热点 {:.0}°C", hs));
    }
    if let Some(w) = snap.gpu_power_w {
        gpu_extras.push(format!("{:.0}W", w));
    }
    if let Some(v) = snap.vram_used_mb {
        gpu_extras.push(format!("显存 {:.0}MB", v));
    }
    let gpu_sub = if gpu_extras.is_empty() {
        snap.gpu_name.clone()
    } else {
        gpu_extras.join(" · ")
    };

    let cpu_temp_str = snap
        .cpu_temp_c
        .map(|t| format!("{:.0}°C", t))
        .unwrap_or_else(|| "--°C".to_string());
    let cpu_sub = snap
        .cpu_power_w
        .map(|w| format!("封装功耗 {:.0}W", w))
        .unwrap_or_else(|| snap.cpu_name.clone());

    let net_val = match snap.net_ping_ms {
        Some(ms) => {
            if let Some(loss) = snap.net_loss_pct.filter(|&l| l > 0) {
                format!("{ms} ms · 丢包 {loss}%")
            } else {
                format!("{ms} ms · 联机中")
            }
        }
        None => {
            if let (Some(d), Some(u)) = (snap.net_down_kbps, snap.net_up_kbps) {
                format!("↓{} ↑{}", format_kbps(d), format_kbps(u))
            } else {
                "待机".to_string()
            }
        }
    };
    let net_val_col = if snap.net_ping_ms.is_some() {
        ping_color(snap.net_ping_ms, snap.net_loss_pct)
    } else {
        Rgb::from_hex(0x38BDF8)
    };
    let net_sub = match (snap.net_down_kbps, snap.net_up_kbps) {
        (Some(d), Some(u)) => format!("下行 {}/s · 上行 {}/s", format_kbps(d), format_kbps(u)),
        _ => "聊天输入 /net 开关游戏内延迟浮条".to_string(),
    };

    let rows = [
        Row {
            label: "FPS",
            label_col: Rgb::from_hex(0x34D399),
            val: fps_val,
            val_col: Rgb::from_hex(0xFFFFFF),
            sub: fps_sub,
            bar: None,
        },
        Row {
            label: "GPU",
            label_col: Rgb::from_hex(0xC084FC),
            val: format!("{gpu_util_str} · {gpu_temp_str}"),
            val_col: thermal_color(snap.gpu_temp_c, Rgb::from_hex(0xE2E8F0)),
            sub: gpu_sub,
            bar: Some((snap.gpu_util_pct.unwrap_or(0.0), Rgb::from_hex(0xA855F7))),
        },
        Row {
            label: "CPU",
            label_col: Rgb::from_hex(0x38BDF8),
            val: format!("{:.0}% · {cpu_temp_str}", snap.cpu_util_pct),
            val_col: thermal_color(snap.cpu_temp_c, Rgb::from_hex(0xE2E8F0)),
            sub: cpu_sub,
            bar: Some((snap.cpu_util_pct, Rgb::from_hex(0x38BDF8))),
        },
        Row {
            label: "RAM",
            label_col: Rgb::from_hex(0x6EE7B7),
            val: format!("{:.1} / {:.0} GB", snap.ram_used_gb, snap.ram_total_gb),
            val_col: Rgb::from_hex(0xFFFFFF),
            sub: format!("系统内存占用 {:.0}%", snap.ram_util_pct),
            bar: Some((snap.ram_util_pct, Rgb::from_hex(0x34D399))),
        },
        Row {
            label: "NET",
            label_col: Rgb::from_hex(0x38BDF8),
            val: net_val,
            val_col: net_val_col,
            sub: net_sub,
            bar: None,
        },
    ];

    let mut y = 32i32;
    for row in rows {
        draw_text_antialiased(
            &mut pixels,
            width,
            height,
            font_bold,
            row.label,
            pad_x,
            y,
            42,
            18,
            row.label_col,
            false,
        );
        draw_text_antialiased(
            &mut pixels,
            width,
            height,
            font_bold,
            &row.val,
            pad_x + 42,
            y,
            inner_w - 42,
            18,
            row.val_col,
            true,
        );
        draw_text_antialiased(
            &mut pixels,
            width,
            height,
            font_sub,
            &row.sub,
            pad_x,
            y + 19,
            inner_w,
            16,
            Rgb::from_hex(0x94A3B8),
            true,
        );
        if let Some((pct, fill_col)) = row.bar {
            let bar_y = y + 37;
            fill_rect_alpha(
                &mut pixels,
                width,
                height,
                pad_x,
                bar_y,
                inner_w,
                4,
                Rgb::from_hex(0x1E293B),
                130,
            );
            let fill_w = ((inner_w as f64) * (pct.clamp(0.0, 100.0) / 100.0)).round() as i32;
            if fill_w > 0 {
                fill_rect_alpha(
                    &mut pixels,
                    width,
                    height,
                    pad_x,
                    bar_y,
                    fill_w,
                    4,
                    fill_col,
                    245,
                );
            }
            y += 47;
        } else {
            y += 40;
        }
    }

    Some((width, height, pixels))
}

fn apply_argb_buffer_to_layered_window(
    hwnd: HWND,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    pixels: &[u32],
) -> bool {
    let Some(mut dib) = DibSurface::new(width, height) else {
        return false;
    };
    let dst = dib.pixels_mut();
    if dst.len() != pixels.len() {
        return false;
    }
    dst.copy_from_slice(pixels);

    let pt_dst = POINT { x, y };
    let size = SIZE {
        cx: width,
        cy: height,
    };
    let pt_src = POINT { x: 0, y: 0 };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };

    unsafe {
        UpdateLayeredWindow(
            hwnd,
            None,
            Some(&pt_dst),
            Some(&size),
            Some(dib.hdc),
            Some(&pt_src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        )
        .is_ok()
    }
}

// Keep unused zeroed helper clean
const _: fn() = || {
    let _ = unsafe { zeroed::<RECT>() };
};
