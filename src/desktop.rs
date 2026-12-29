use anyhow::{Context, Result};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::platform::run_return::EventLoopExtRunReturn;
use tao::platform::windows::WindowBuilderExtWindows;
use tao::window::{Icon as WindowIcon, WindowBuilder};
use tracing::{info, warn};
use tray_icon::menu::MenuEvent;
use tray_icon::{MouseButton, MouseButtonState, TrayIconEvent};
use wry::{WebContext, WebViewBuilder};

use crate::audio::devices::list_audio_devices;
use crate::audio::preferred_virtual_sink;
use crate::server::network::primary_lan_ip;
use crate::stream::hub::{AppState, StartBroadcastRequest};
use crate::tray::{build_icon_rgba, copy_text_to_clipboard, create_tray, ICON_SIZE};

#[derive(Debug)]
enum DesktopEvent {
    Ipc(String),
    TrayClick,
    TrayMenu(tray_icon::menu::MenuId),
    StatusTick,
    Shutdown,
}

fn webview_data_dir() -> PathBuf {
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        PathBuf::from(local_app_data)
            .join("lan-audio-cast")
            .join("webview")
    } else {
        std::env::temp_dir().join("lan-audio-cast-webview")
    }
}

/// Runs the native frameless Windows desktop application window (`tao` + `wry` WebView2)
/// unified with the Windows System Tray on the main UI thread.
pub fn run_desktop_app(state: Arc<AppState>, rt_handle: tokio::runtime::Handle) -> Result<()> {
    let mut event_loop = EventLoopBuilder::<DesktopEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let win_icon = WindowIcon::from_rgba(build_icon_rgba(false), ICON_SIZE, ICON_SIZE).ok();

    let window = WindowBuilder::new()
        .with_title("LAN Audio Cast")
        .with_decorations(false)
        .with_undecorated_shadow(true)
        .with_inner_size(LogicalSize::new(1180.0, 820.0))
        .with_min_inner_size(LogicalSize::new(920.0, 660.0))
        .with_window_icon(win_icon)
        .build(&event_loop)
        .context("Failed to create native Windows desktop window")?;

    let mut web_context = WebContext::new(Some(webview_data_dir()));
    let admin_url = format!(
        "http://127.0.0.1:{}/admin?token={}",
        state.port, state.desktop_token
    );

    let ipc_proxy = proxy.clone();
    let _webview = WebViewBuilder::new_with_web_context(&mut web_context)
        .with_url(&admin_url)
        .with_background_color((0, 0, 0, 255))
        .with_devtools(cfg!(debug_assertions))
        .with_ipc_handler(move |req| {
            let _ = ipc_proxy.send_event(DesktopEvent::Ipc(req.body().to_string()));
        })
        .build(&window)
        .context("Failed to initialize WebView2 desktop surface")?;

    let has_virtual_sink = list_audio_devices()
        .ok()
        .and_then(|devs| preferred_virtual_sink(&devs))
        .is_some();

    let tray_bundle = match create_tray(has_virtual_sink) {
        Ok(b) => Some(b),
        Err(err) => {
            warn!("System Tray unavailable ({err:#}); continuing with desktop window only");
            None
        }
    };

    // Forward tray clicks, tray menu events, shutdown signal, and periodic status sync into the tao event loop
    {
        let bg_proxy = proxy.clone();
        let mut shutdown_rx = state.subscribe_shutdown();
        std::thread::Builder::new()
            .name("desktop-event-bridge".to_string())
            .spawn(move || {
                let tray_rx = TrayIconEvent::receiver();
                let menu_rx = MenuEvent::receiver();
                let mut tick_count: u32 = 0;

                loop {
                    if *shutdown_rx.borrow_and_update() {
                        let _ = bg_proxy.send_event(DesktopEvent::Shutdown);
                        break;
                    }

                    while let Ok(ev) = tray_rx.try_recv() {
                        if let TrayIconEvent::Click {
                            button: MouseButton::Left,
                            button_state: MouseButtonState::Up,
                            ..
                        } = ev
                        {
                            let _ = bg_proxy.send_event(DesktopEvent::TrayClick);
                        }
                    }

                    while let Ok(ev) = menu_rx.try_recv() {
                        let _ = bg_proxy.send_event(DesktopEvent::TrayMenu(ev.id));
                    }

                    tick_count = tick_count.wrapping_add(1);
                    if tick_count.is_multiple_of(8) {
                        let _ = bg_proxy.send_event(DesktopEvent::StatusTick);
                    }

                    std::thread::sleep(Duration::from_millis(30));
                }
            })
            .context("Failed to spawn desktop event bridge thread")?;
    }

    let mut is_visible = true;
    let mut last_live = false;
    let mut last_silent = false;
    let mut last_clients = 0usize;
    let mut last_tray_visible = true;
    state.set_window_visible(true);

    info!("Native desktop window launched");

    event_loop.run_return(|event, _, control_flow| {
        *control_flow = ControlFlow::Wait;

        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                if state.close_to_tray() && tray_bundle.is_some() {
                    info!("Hiding desktop window to System Tray (smart-idle enabled)");
                    window.set_visible(false);
                    is_visible = false;
                    state.set_window_visible(false);
                } else {
                    info!("Closing desktop window and exiting app");
                    state.trigger_shutdown();
                    *control_flow = ControlFlow::Exit;
                }
            }
            Event::UserEvent(DesktopEvent::Ipc(msg)) => match msg.as_str() {
                "drag" => {
                    let _ = window.drag_window();
                }
                "minimize" => {
                    window.set_minimized(true);
                }
                "toggle_maximize" => {
                    window.set_maximized(!window.is_maximized());
                }
                "close" => {
                    if state.close_to_tray() && tray_bundle.is_some() {
                        window.set_visible(false);
                        is_visible = false;
                        state.set_window_visible(false);
                    } else {
                        state.trigger_shutdown();
                        *control_flow = ControlFlow::Exit;
                    }
                }
                "quit" => {
                    state.trigger_shutdown();
                    *control_flow = ControlFlow::Exit;
                }
                other => {
                    if let Some(val) = other.strip_prefix("set_close_to_tray:") {
                        let enabled = val == "true";
                        state.set_close_to_tray(enabled);
                    } else if let Some(text) = other.strip_prefix("copy:") {
                        if let Err(err) = copy_text_to_clipboard(text) {
                            warn!("Clipboard copy failed: {err:#}");
                        }
                    }
                }
            },
            Event::UserEvent(DesktopEvent::TrayClick) => {
                window.set_visible(true);
                window.set_minimized(false);
                window.set_focus();
                is_visible = true;
                state.set_window_visible(true);
            }
            Event::UserEvent(DesktopEvent::TrayMenu(menu_id)) => {
                if let Some(ref tb) = tray_bundle {
                    if menu_id == *tb.show_id() {
                        window.set_visible(true);
                        window.set_minimized(false);
                        window.set_focus();
                        is_visible = true;
                        state.set_window_visible(true);
                    } else if menu_id == *tb.toggle_id() {
                        let st = Arc::clone(&state);
                        rt_handle.spawn_blocking(move || {
                            if st.is_live() {
                                st.stop_broadcast();
                            } else {
                                let devices = list_audio_devices().unwrap_or_default();
                                let sink = preferred_virtual_sink(&devices);
                                let req = StartBroadcastRequest {
                                    silent_mode: sink.is_some(),
                                    capture_device_id: None,
                                    virtual_sink_id: sink,
                                    follow_default: true,
                                    local_monitor: false,
                                };
                                if let Err(err) = st.start_broadcast(req) {
                                    warn!("Tray Start Broadcast failed: {err:#}");
                                }
                            }
                        });
                    } else if menu_id == *tb.copy_id() {
                        let url = format!("http://{}:{}", primary_lan_ip(), state.port);
                        let _ = copy_text_to_clipboard(&url);
                    } else if menu_id == *tb.quit_id() {
                        info!("Quit selected from System Tray");
                        state.trigger_shutdown();
                        *control_flow = ControlFlow::Exit;
                    }
                }
            }
            Event::UserEvent(DesktopEvent::StatusTick) => {
                let snap = state.status_snapshot();
                let minimized = window.is_minimized();
                let effectively_visible = is_visible && !minimized;
                state.set_window_visible(effectively_visible);

                if snap.live != last_live
                    || snap.silent_mode != last_silent
                    || snap.client_count != last_clients
                    || is_visible != last_tray_visible
                {
                    let live_changed = snap.live != last_live;
                    last_live = snap.live;
                    last_silent = snap.silent_mode;
                    last_clients = snap.client_count;
                    last_tray_visible = is_visible;
                    if let Some(ref tb) = tray_bundle {
                        tb.sync_status(
                            snap.live,
                            snap.silent_mode,
                            has_virtual_sink,
                            snap.client_count,
                            is_visible,
                        );
                    }
                    if live_changed {
                        if let Ok(icon) =
                            WindowIcon::from_rgba(build_icon_rgba(snap.live), ICON_SIZE, ICON_SIZE)
                        {
                            window.set_window_icon(Some(icon));
                        }
                    }
                }
            }
            Event::UserEvent(DesktopEvent::Shutdown) => {
                *control_flow = ControlFlow::Exit;
            }
            _ => {}
        }
    });

    Ok(())
}
