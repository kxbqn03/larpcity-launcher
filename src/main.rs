#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![recursion_limit = "256"]

mod adaptive;
mod bridge;
mod config;
mod controls;
mod easytier;
mod fg_addons;
mod game_runner;
mod hardware;
mod logger;
mod osd;
mod rpc;
mod self_update;
mod sixm;
mod translator;
mod tunnel;
mod types;
mod version;

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::Duration;

use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop, EventLoopBuilder, EventLoopProxy};
use tao::platform::windows::WindowExtWindows;
use tao::window::{ResizeDirection, WindowBuilder};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, RegisterHotKey, UnregisterHotKey, MOD_ALT, VK_F12, VK_LBUTTON,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, DefWindowProcW, GetWindowRect, IsZoomed, SetWindowLongPtrW, GWLP_WNDPROC,
    HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT,
    WM_HOTKEY, WM_NCHITTEST, WNDPROC,
};
use wry::{http::Response, WebContext, WebViewBuilder, WebViewBuilderExtWindows};

use crate::rpc::{handle_custom_protocol_request, AppCore, HostAction, HostActionSender};

const HOTKEY_OSD_TOGGLE: i32 = 0x51A1;

const WEBVIEW_SHIM_JS: &str = r#"
(function() {
  window.__larpQueue = window.__larpQueue || [];
  window.__larpRecv = function(msg) {
    if (typeof window.__larpDispatch === "function") {
      try { window.__larpDispatch(msg); } catch (_) {}
    } else {
      window.__larpQueue.push(msg);
    }
  };
})();
"#;

struct SubclassCtx {
    orig_proc: WNDPROC,
    on_hotkey: Arc<dyn Fn() + Send + Sync>,
}

static SUBCLASS_CTX: OnceLock<SubclassCtx> = OnceLock::new();

unsafe extern "system" fn launcher_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_HOTKEY && wparam.0 as i32 == HOTKEY_OSD_TOGGLE {
        if let Some(ctx) = SUBCLASS_CTX.get() {
            (ctx.on_hotkey)();
        }
        return LRESULT(0);
    }

    if msg == WM_NCHITTEST && !unsafe { IsZoomed(hwnd).as_bool() } {
        let mut rect = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut rect).is_ok() } {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            const BORDER: i32 = 6;
            let left = x < rect.left + BORDER;
            let right = x >= rect.right - BORDER;
            let top = y < rect.top + BORDER;
            let bottom = y >= rect.bottom - BORDER;
            if top && left { return LRESULT(HTTOPLEFT as isize); }
            if top && right { return LRESULT(HTTOPRIGHT as isize); }
            if bottom && left { return LRESULT(HTBOTTOMLEFT as isize); }
            if bottom && right { return LRESULT(HTBOTTOMRIGHT as isize); }
            if left { return LRESULT(HTLEFT as isize); }
            if right { return LRESULT(HTRIGHT as isize); }
            if top { return LRESULT(HTTOP as isize); }
            if bottom { return LRESULT(HTBOTTOM as isize); }
        }
    }

    if let Some(ctx) = SUBCLASS_CTX.get() {
        if let Some(orig) = ctx.orig_proc {
            return unsafe { CallWindowProcW(Some(orig), hwnd, msg, wparam, lparam) };
        }
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn resolve_larp_root() -> PathBuf {
    let exe_dir = logger::resolve_exe_dir();

    if exe_dir.join("bin").join("larp.exe").exists() || exe_dir.join("larpcity-ui-config.json").exists() {
        return exe_dir;
    }
    if exe_dir.join("Larp").join("bin").join("larp.exe").exists() {
        return exe_dir.join("Larp");
    }
    if let Some(p2) = exe_dir.parent().and_then(|p| p.parent()) {
        if p2.join("bin").join("larp.exe").exists() {
            return p2.to_path_buf();
        }
    }
    if let Some(p3) = exe_dir.parent().and_then(|p| p.parent()).and_then(|p| p.parent()) {
        if p3.join("bin").join("larp.exe").exists() {
            return p3.to_path_buf();
        }
    }
    exe_dir
}

fn write_report_file(out_path: Option<&str>, text: &str) {
    if let Some(p) = out_path {
        let path = Path::new(p);
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(path, text.as_bytes());
    } else {
        print!("{text}");
    }
}

fn is_left_mouse_down() -> bool {
    unsafe { (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0 }
}

fn hit_test_to_resize_dir(hit_test: u32) -> Option<ResizeDirection> {
    match hit_test {
        10 => Some(ResizeDirection::West),
        11 => Some(ResizeDirection::East),
        12 => Some(ResizeDirection::North),
        13 => Some(ResizeDirection::NorthWest),
        14 => Some(ResizeDirection::NorthEast),
        15 => Some(ResizeDirection::South),
        16 => Some(ResizeDirection::SouthWest),
        17 => Some(ResizeDirection::SouthEast),
        _ => None,
    }
}

fn main() {
    let _log_path = logger::init_in_exe_dir();
    self_update::cleanup_old_exe();
    let args: Vec<String> = env::args().collect();
    let larp_root = resolve_larp_root();
    logger::log_info(&format!("resolved larp_root={}", larp_root.display()));

    let find_flag = |flag: &str| -> Option<usize> {
        args.iter().position(|a| a == flag)
    };

    if let Some(idx) = find_flag("--test-osd") {
        let out_path = args.get(idx + 1).map(|s| s.as_str());
        let noop: HostActionSender = Arc::new(|_| {});
        let core = AppCore::new(larp_root, true, noop);
        let rep = core.run_osd_self_test_report();
        write_report_file(out_path, &rep);
        std::process::exit(if rep.contains("OSD_MONITOR_OK=True") { 0 } else { 6 });
    }

    if let Some(idx) = find_flag("--test-translate") {
        let out_path = args.get(idx + 1).map(|s| s.as_str());
        let noop: HostActionSender = Arc::new(|_| {});
        let core = AppCore::new(larp_root, true, noop);
        let rep = core.run_translate_self_test_report();
        write_report_file(out_path, &rep);
        std::process::exit(0);
    }

    if let Some(idx) = find_flag("--test-load") {
        let out_path = args.get(idx + 1).map(|s| s.as_str());
        let noop: HostActionSender = Arc::new(|_| {});
        let core = AppCore::new(larp_root, true, noop);
        let rep = core.run_self_test();
        write_report_file(out_path, &rep);
        std::process::exit(0);
    }

    if let Some(idx) = find_flag("--test-update-check") {
        let out_path = args.get(idx + 1).map(|s| s.as_str());
        let noop: HostActionSender = Arc::new(|_| {});
        let core = AppCore::new(larp_root, true, noop);
        let rep = core.run_update_check_self_test();
        write_report_file(out_path, &rep);
        std::process::exit(0);
    }

    // GUI Mode (Zero black screen: hidden until first liquid glass frame paints)
    let event_loop: EventLoop<HostAction> = EventLoopBuilder::with_user_event().build();
    let proxy: EventLoopProxy<HostAction> = event_loop.create_proxy();

    let host_sender: HostActionSender = Arc::new(move |act| {
        let _ = proxy.send_event(act);
    });

    let core = AppCore::new(larp_root.clone(), false, host_sender.clone());

    let window = WindowBuilder::new()
        .with_title("LarpCity · 全卡统一控制台 (AMD / NVIDIA / Intel 全适配)")
        .with_inner_size(LogicalSize::new(1280.0, 820.0))
        .with_min_inner_size(LogicalSize::new(1060.0, 700.0))
        .with_resizable(true)
        .with_decorations(false)
        .with_visible(false)
        .build(&event_loop)
        .expect("Failed to create main window");

    // Apply Windows 11 rounded corners, dark title attribute & Alt+F12 hotkey
    let hwnd = HWND(window.hwnd() as *mut std::ffi::c_void);
    unsafe {
        let dark: i32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const _ as *const _,
            std::mem::size_of::<i32>() as u32,
        );
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const _,
            std::mem::size_of_val(&corner) as u32,
        );
        let _ = RegisterHotKey(Some(hwnd), HOTKEY_OSD_TOGGLE, MOD_ALT, VK_F12.0 as u32);

        let hotkey_core = Arc::clone(&core);
        let prev = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, launcher_wnd_proc as isize);
        let orig_proc: WNDPROC = if prev == 0 {
            None
        } else {
            Some(std::mem::transmute::<isize, unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT>(prev))
        };
        let _ = SUBCLASS_CTX.set(SubclassCtx {
            orig_proc,
            on_hotkey: Arc::new(move || hotkey_core.toggle_osd_from_hotkey()),
        });
    }

    let local_app_data = env::var("LOCALAPPDATA").unwrap_or_else(|_| {
        larp_root.join("_wv2").to_string_lossy().to_string()
    });
    let udf = PathBuf::from(local_app_data)
        .join("LarpCityLauncher")
        .join("WebView2");
    let _ = fs::create_dir_all(&udf);

    let mut web_ctx = WebContext::new(Some(udf));
    let proto_root = larp_root.clone();
    let ipc_core = Arc::clone(&core);

    let webview = WebViewBuilder::new_with_web_context(&mut web_ctx)
        .with_background_color((9, 10, 14, 255))
        .with_devtools(true)
        .with_https_scheme(true)
        .with_initialization_script(WEBVIEW_SHIM_JS)
        .with_custom_protocol("larpcity".into(), move |_id, request| {
            let uri = request.uri().to_string();
            let (status, mime, cache, body) = handle_custom_protocol_request(&proto_root, &uri);
            Response::builder()
                .status(status)
                .header("Content-Type", mime)
                .header("Cache-Control", cache)
                .body(std::borrow::Cow::Owned(body))
                .unwrap()
        })
        .with_ipc_handler(move |req| {
            ipc_core.handle_rpc_json(req.body());
        })
        .with_url("https://larpcity.localhost/app.html")
        .build(&window)
        .expect("Failed to initialize WebView2");
    window.set_visible(false);

    // Failsafe timer: never stay hidden >900ms even if WebView2 init is slow
    let failsafe_sender = host_sender.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(900));
        failsafe_sender(HostAction::RevealWindow);
    });

    let shutdown_and_exit = move |win: &tao::window::Window, core_ref: &Arc<rpc::AppCore>| -> ! {
        win.set_visible(false);
        unsafe { let _ = UnregisterHotKey(Some(hwnd), HOTKEY_OSD_TOGGLE); }
        thread::spawn(|| {
            thread::sleep(Duration::from_millis(1500));
            std::process::exit(0);
        });
        core_ref.sixm_tunnel.stop_playit();
        // 游戏仍在运行时保留 EasyTier 组网，避免关闭启动器导致联机断开（下次启动会自动回收）。
        if !game_runner::is_larp_running() {
            core_ref.easytier.stop();
        }
        if let Ok(mut srv) = core_ref.server_handle.try_lock() {
            if let Some(h) = srv.take() {
                let _ = h.stop();
            }
        }
        std::process::exit(0);
    };

    let mut shown_once = false;
    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::UserEvent(action) => match action {
                HostAction::EmitWebJson(json_str) => {
                    let js = format!("window.__larpRecv && window.__larpRecv({json_str});");
                    let _ = webview.evaluate_script(&js);
                }
                HostAction::RevealWindow => {
                    if !shown_once {
                        shown_once = true;
                        window.set_visible(true);
                        window.set_focus();
                    }
                }
                HostAction::DragWindow => {
                    if is_left_mouse_down() {
                        let _ = window.drag_window();
                    }
                }
                HostAction::ResizeWindow(hit_test) => {
                    if is_left_mouse_down() {
                        if let Some(dir) = hit_test_to_resize_dir(hit_test) {
                            let _ = window.drag_resize_window(dir);
                        }
                    }
                }
                HostAction::MinimizeWindow => {
                    window.set_minimized(true);
                }
                HostAction::ToggleMaxWindow => {
                    window.set_maximized(!window.is_maximized());
                }
                HostAction::CloseWindow => {
                    shutdown_and_exit(&window, &core);
                }
            },
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                shutdown_and_exit(&window, &core);
            }
            _ => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::hit_test_to_resize_dir;
    use tao::window::ResizeDirection;

    #[test]
    fn resize_hit_test_maps_all_eight_directions() {
        assert_eq!(hit_test_to_resize_dir(10), Some(ResizeDirection::West));
        assert_eq!(hit_test_to_resize_dir(11), Some(ResizeDirection::East));
        assert_eq!(hit_test_to_resize_dir(12), Some(ResizeDirection::North));
        assert_eq!(hit_test_to_resize_dir(13), Some(ResizeDirection::NorthWest));
        assert_eq!(hit_test_to_resize_dir(14), Some(ResizeDirection::NorthEast));
        assert_eq!(hit_test_to_resize_dir(15), Some(ResizeDirection::South));
        assert_eq!(hit_test_to_resize_dir(16), Some(ResizeDirection::SouthWest));
        assert_eq!(hit_test_to_resize_dir(17), Some(ResizeDirection::SouthEast));
    }

    #[test]
    fn resize_hit_test_rejects_invalid_values() {
        assert_eq!(hit_test_to_resize_dir(0), None);
        assert_eq!(hit_test_to_resize_dir(9), None);
        assert_eq!(hit_test_to_resize_dir(18), None);
    }
}
