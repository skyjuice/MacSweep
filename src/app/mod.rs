//! MacSweep desktop app: native AppKit window (`tao`) + behind-window `NSVisualEffectView`
//! + transparent `WKWebView` (`wry`). Same shell and Liquid/Frosted Glass look as MacMouse.

pub mod backend;

use backend::Backend;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool};
use objc2::{class, msg_send, sel};
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSColor, NSView, NSVisualEffectBlendingMode, NSVisualEffectMaterial,
    NSVisualEffectState, NSVisualEffectView, NSWindow, NSWindowOrderingMode,
};
use objc2_foundation::{MainThreadMarker, NSString};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tao::dpi::{LogicalPosition, LogicalSize};
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::platform::macos::{WindowBuilderExtMacOS, WindowExtMacOS};
use tao::window::WindowBuilder;
use wry::WebViewBuilder;

const STYLE: &str = include_str!("../ui/style.css");
const BODY: &str = include_str!("../ui/app.html");
const SCRIPT: &str = include_str!("../ui/app.js");

static EFFECT_VIEW_PTR: AtomicUsize = AtomicUsize::new(0);

/// The full page: MacMouse design tokens + MacSweep markup + app script.
pub fn page_html() -> String {
    format!(
        "<!doctype html><html lang=\"en\" data-surface=\"liquid\" data-tone=\"light\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><meta name=\"color-scheme\" content=\"light dark\">\
<title>MacSweep</title><style>{STYLE}</style></head><body>{BODY}<script>{SCRIPT}</script></body></html>"
    )
}

#[derive(Debug)]
enum UserEvent {
    Ipc(String),
    Emit(String),
}

pub fn run(db_path: PathBuf, smoke_exit_ms: Option<u64>) -> Result<(), String> {
    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let (surface, tone) = crate::store::Store::open(&db_path)
        .ok()
        .map(|s| {
            (
                s.setting_or("ui.surface", "liquid").unwrap_or_else(|_| "liquid".into()),
                s.setting_or("ui.tone", "auto").unwrap_or_else(|_| "auto".into()),
            )
        })
        .unwrap_or(("liquid".into(), "auto".into()));

    let window = WindowBuilder::new()
        .with_title("MacSweep")
        .with_inner_size(LogicalSize::new(1120.0, 760.0))
        .with_min_inner_size(LogicalSize::new(860.0, 600.0))
        .with_titlebar_transparent(true)
        .with_title_hidden(true)
        .with_fullsize_content_view(true)
        .with_traffic_light_inset(LogicalPosition::new(18.0, 18.0))
        .build(&event_loop)
        .map_err(|e| format!("Failed to create window: {e}"))?;

    install_macos_menu_bar();
    install_native_backdrop(&window, &surface, &tone);

    let ipc_proxy = proxy.clone();
    let webview = WebViewBuilder::new()
        .with_transparent(true)
        .with_html(page_html())
        .with_ipc_handler(move |req| {
            let _ = ipc_proxy.send_event(UserEvent::Ipc(req.body().to_string()));
        })
        .build(&window)
        .map_err(|e| format!("Failed to create WKWebView: {e}"))?;
    force_embedded_webview_transparent(&window);

    let emit_proxy = proxy.clone();
    let backend = Backend::new(
        db_path,
        Arc::new(move |v: Value| {
            let _ = emit_proxy.send_event(UserEvent::Emit(v.to_string()));
        }),
    );

    let deadline = smoke_exit_ms.map(|ms| std::time::Instant::now() + std::time::Duration::from_millis(ms));
    if let Some(ms) = smoke_exit_ms {
        let p = proxy.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(ms + 50));
            let _ = p.send_event(UserEvent::Emit("{}".into()));
        });
    }

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        if let Some(d) = deadline {
            if std::time::Instant::now() >= d {
                *control_flow = ControlFlow::Exit;
                return;
            }
        }
        match event {
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => *control_flow = ControlFlow::Exit,
            Event::UserEvent(UserEvent::Emit(json)) => {
                let _ = webview.evaluate_script(&format!("window.__ms && window.__ms({json});"));
            }
            Event::UserEvent(UserEvent::Ipc(raw)) => {
                // Window-level commands are handled here; everything else goes to the backend.
                let cmd = serde_json::from_str::<Value>(&raw)
                    .ok()
                    .and_then(|v| v.get("cmd").and_then(Value::as_str).map(str::to_string))
                    .unwrap_or_default();
                match cmd.as_str() {
                    "dragWindow" => {
                        let _ = window.drag_window();
                    }
                    "applyAppearance" => {
                        if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                            let s = v.get("surface").and_then(Value::as_str).unwrap_or("liquid");
                            let t = v.get("tone").and_then(Value::as_str).unwrap_or("auto");
                            apply_native_appearance(&window, s, t);
                        }
                        backend.handle(&raw.replace("applyAppearance", "setAppearance"));
                    }
                    "quit" => *control_flow = ControlFlow::Exit,
                    _ => backend.handle(&raw),
                }
            }
            _ => {}
        }
    });
}

fn install_native_backdrop(window: &tao::window::Window, surface: &str, tone: &str) {
    unsafe {
        let ns_win_ptr = window.ns_window() as *mut NSWindow;
        if ns_win_ptr.is_null() {
            return;
        }
        let ns_window: &NSWindow = &*ns_win_ptr;
        ns_window.setOpaque(false);
        ns_window.setBackgroundColor(Some(&NSColor::clearColor()));
        let Some(content_view) = ns_window.contentView() else { return };
        let Some(mtm) = MainThreadMarker::new() else { return };
        let alloc = mtm.alloc::<NSVisualEffectView>();
        let effect_view: Retained<NSVisualEffectView> = NSVisualEffectView::initWithFrame(alloc, content_view.bounds());
        effect_view.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
        effect_view.setState(NSVisualEffectState::Active);
        effect_view.setAutoresizingMask(
            NSAutoresizingMaskOptions::NSViewWidthSizable | NSAutoresizingMaskOptions::NSViewHeightSizable,
        );
        EFFECT_VIEW_PTR.store(Retained::as_ptr(&effect_view) as usize, Ordering::SeqCst);
        let effect_as_view: &NSView = &effect_view;
        content_view.addSubview_positioned_relativeTo(effect_as_view, NSWindowOrderingMode::NSWindowBelow, None);
        // Keep the view alive for the window's lifetime.
        std::mem::forget(effect_view);
    }
    apply_native_appearance(window, surface, tone);
}

fn apply_native_appearance(window: &tao::window::Window, surface: &str, tone: &str) {
    unsafe {
        let ns_win = window.ns_window() as *mut AnyObject;
        if !ns_win.is_null() {
            let name = match tone {
                "light" => Some("NSAppearanceNameVibrantLight"),
                "dark" => Some("NSAppearanceNameVibrantDark"),
                _ => None,
            };
            match name {
                None => {
                    let nil: *mut AnyObject = std::ptr::null_mut();
                    let _: () = msg_send![ns_win, setAppearance: nil];
                }
                Some(n) => {
                    let n = NSString::from_str(n);
                    let ap: *mut AnyObject = msg_send![class!(NSAppearance), appearanceNamed: &*n];
                    if !ap.is_null() {
                        let _: () = msg_send![ns_win, setAppearance: ap];
                    }
                }
            }
        }
        let vev_ptr = EFFECT_VIEW_PTR.load(Ordering::SeqCst) as *const NSVisualEffectView;
        if !vev_ptr.is_null() {
            (*vev_ptr).setMaterial(if surface == "frosted" {
                NSVisualEffectMaterial::Sidebar
            } else {
                NSVisualEffectMaterial::HUDWindow
            });
        }
    }
}

fn force_embedded_webview_transparent(window: &tao::window::Window) {
    unsafe {
        let ns_win = window.ns_window() as *mut AnyObject;
        if ns_win.is_null() {
            return;
        }
        let content_view: *mut AnyObject = msg_send![ns_win, contentView];
        if content_view.is_null() {
            return;
        }
        let subviews: *mut AnyObject = msg_send![content_view, subviews];
        if subviews.is_null() {
            return;
        }
        let enumerator: *mut AnyObject = msg_send![subviews, objectEnumerator];
        let clear: *mut AnyObject = msg_send![class!(NSColor), clearColor];
        let false_num: *mut AnyObject = msg_send![class!(NSNumber), numberWithBool: Bool::NO];
        let key_str = NSString::from_str("drawsBackground");
        while !enumerator.is_null() {
            let sub: *mut AnyObject = msg_send![enumerator, nextObject];
            if sub.is_null() {
                break;
            }
            let responds: Bool = msg_send![sub, respondsToSelector: sel!(setUnderPageBackgroundColor:)];
            if responds.as_bool() {
                let _: () = msg_send![sub, setUnderPageBackgroundColor: clear];
                let _: () = msg_send![sub, setValue: false_num, forKey: &*key_str];
                let _: () = msg_send![sub, setWantsLayer: Bool::YES];
                let layer: *mut AnyObject = msg_send![sub, layer];
                if !layer.is_null() {
                    let cg_clear: *mut AnyObject = msg_send![clear, CGColor];
                    let _: () = msg_send![layer, setBackgroundColor: cg_clear];
                    let _: () = msg_send![layer, setOpaque: Bool::NO];
                }
            }
        }
    }
}

/// Standard macOS menu bar so ⌘Q / ⌘W / ⌘H / ⌘M and Edit shortcuts work.
fn install_macos_menu_bar() {
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        if app.is_null() {
            return;
        }
        let menubar_alloc: *mut AnyObject = msg_send![class!(NSMenu), alloc];
        let menubar: *mut AnyObject = msg_send![menubar_alloc, init];

        let submenu = |title: &str, items: &[(&str, objc2::runtime::Sel, &str)]| {
            let item_alloc: *mut AnyObject = msg_send![class!(NSMenuItem), alloc];
            let item: *mut AnyObject = msg_send![item_alloc, init];
            let t = NSString::from_str(title);
            let menu_alloc: *mut AnyObject = msg_send![class!(NSMenu), alloc];
            let menu: *mut AnyObject = msg_send![menu_alloc, initWithTitle: &*t];
            for (label, action, key) in items {
                if label.is_empty() {
                    let sep: *mut AnyObject = msg_send![class!(NSMenuItem), separatorItem];
                    let _: () = msg_send![menu, addItem: sep];
                    continue;
                }
                let l = NSString::from_str(label);
                let k = NSString::from_str(key);
                let mi_alloc: *mut AnyObject = msg_send![class!(NSMenuItem), alloc];
                let mi: *mut AnyObject = msg_send![mi_alloc, initWithTitle: &*l, action: *action, keyEquivalent: &*k];
                if !mi.is_null() {
                    let _: () = msg_send![menu, addItem: mi];
                }
            }
            let _: () = msg_send![item, setSubmenu: menu];
            let _: () = msg_send![menubar, addItem: item];
        };

        submenu(
            "MacSweep",
            &[
                ("Hide MacSweep", sel!(hide:), "h"),
                ("Show All", sel!(unhideAllApplications:), ""),
                ("", sel!(hide:), ""),
                ("Quit MacSweep", sel!(terminate:), "q"),
            ],
        );
        submenu(
            "Edit",
            &[
                ("Cut", sel!(cut:), "x"),
                ("Copy", sel!(copy:), "c"),
                ("Paste", sel!(paste:), "v"),
                ("Select All", sel!(selectAll:), "a"),
            ],
        );
        submenu(
            "Window",
            &[("Minimize", sel!(performMiniaturize:), "m"), ("Close Window", sel!(performClose:), "w")],
        );
        let _: () = msg_send![app, setMainMenu: menubar];
    }
}
