use anyhow::{Context, Result};
use std::sync::Arc;
use std::time::Duration;
use tracing::{info, warn};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use windows::Win32::Foundation::{HANDLE, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE, WM_QUIT,
};

use crate::audio::devices::list_audio_devices;
use crate::audio::preferred_virtual_sink;
use crate::server::network::primary_lan_ip;
use crate::stream::hub::{AppState, StartBroadcastRequest};

const CF_UNICODETEXT: u32 = 13;

/// Runs the native Windows System Tray icon & Win32 message loop on the main thread
/// until the user clicks Quit or Ctrl+C triggers shutdown.
pub fn run_tray_loop(state: Arc<AppState>, rt_handle: tokio::runtime::Handle) -> Result<()> {
    let menu = Menu::new();
    let item_open = MenuItem::new(format!("Open Dashboard (127.0.0.1:{})", state.port), true, None);
    let item_toggle = MenuItem::new("Start Broadcast (Silent Mode)", true, None);
    let item_copy = MenuItem::new("Copy Listener URL", true, None);
    let item_quit = MenuItem::new("Quit", true, None);

    menu.append(&item_open)?;
    menu.append(&item_toggle)?;
    menu.append(&item_copy)?;
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&item_quit)?;

    let icon_idle = build_icon(false)?;
    let icon_live = build_icon(true)?;

    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("LAN Audio Cast — Idle")
        .with_icon(icon_idle.clone())
        .build()
        .context("Failed to create Windows System Tray icon")?;

    let menu_rx = MenuEvent::receiver();
    let tray_rx = TrayIconEvent::receiver();
    let mut shutdown_rx = state.subscribe_shutdown();

    let mut last_live = false;
    let mut last_clients = 0usize;

    info!("Windows System Tray active");

    loop {
        // Pump Win32 window messages required for the tray icon & context menu
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, HWND::default(), 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    state.trigger_shutdown();
                    return Ok(());
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        if *shutdown_rx.borrow_and_update() {
            break;
        }

        // Handle tray icon clicks (left-click release opens the dashboard)
        while let Ok(ev) = tray_rx.try_recv() {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = ev
            {
                let url = format!("http://127.0.0.1:{}/admin", state.port);
                let _ = open::that(&url);
            }
        }

        // Handle tray context menu selections
        while let Ok(ev) = menu_rx.try_recv() {
            if ev.id == item_open.id() {
                let url = format!("http://127.0.0.1:{}/admin", state.port);
                let _ = open::that(&url);
            } else if ev.id == item_toggle.id() {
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
                        };
                        if let Err(err) = st.start_broadcast(req) {
                            warn!("Tray Start Broadcast failed: {err:#}");
                        }
                    }
                });
            } else if ev.id == item_copy.id() {
                let url = format!("http://{}:{}", primary_lan_ip(), state.port);
                if let Err(err) = copy_text_to_clipboard(&url) {
                    warn!("Failed to copy URL to clipboard: {err:#}");
                } else {
                    info!("Copied listener URL to clipboard: {url}");
                }
            } else if ev.id == item_quit.id() {
                info!("Quit selected from System Tray");
                state.trigger_shutdown();
                return Ok(());
            }
        }

        // Keep tray icon, tooltip, and toggle label synced with live broadcast state
        let snap = state.status_snapshot();
        if snap.live != last_live || snap.client_count != last_clients {
            last_live = snap.live;
            last_clients = snap.client_count;
            let _ = tray.set_icon(Some(if snap.live {
                icon_live.clone()
            } else {
                icon_idle.clone()
            }));
            let tooltip = if snap.live {
                format!(
                    "LAN Audio Cast — LIVE ({} {})",
                    snap.client_count,
                    if snap.client_count == 1 { "phone" } else { "phones" }
                )
            } else {
                "LAN Audio Cast — Idle".to_string()
            };
            let _ = tray.set_tooltip(Some(tooltip));
            item_toggle.set_text(if snap.live {
                "Stop Broadcast (Restore Speakers)"
            } else {
                "Start Broadcast (Silent Mode)"
            });
        }

        std::thread::sleep(Duration::from_millis(40));
    }

    Ok(())
}

/// Procedurally draws a crisp 32x32 circular broadcast icon (blue when idle, green when live).
fn build_icon(live: bool) -> Result<Icon> {
    const SIZE: usize = 32;
    let mut rgba = vec![0u8; SIZE * SIZE * 4];
    let bg = if live {
        [34u8, 197, 94, 255] // emerald green
    } else {
        [37u8, 99, 235, 255] // cobalt blue
    };
    let fg = [255u8, 255, 255, 255];

    let center = 15.5f32;
    for y in 0..SIZE {
        for x in 0..SIZE {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let dist = (dx * dx + dy * dy).sqrt();
            let idx = (y * SIZE + x) * 4;

            if dist <= 14.5 {
                // Draw 3 symmetric equalizer/soundwave bars in the center
                let in_bar = (x >= 9 && x <= 11 && y >= 13 && y <= 19)
                    || (x >= 14 && x <= 17 && y >= 8 && y <= 23)
                    || (x >= 20 && x <= 22 && y >= 11 && y <= 21);

                let px = if in_bar { fg } else { bg };
                rgba[idx..idx + 4].copy_from_slice(&px);
            }
        }
    }

    Icon::from_rgba(rgba, SIZE as u32, SIZE as u32).context("Icon::from_rgba failed")
}

fn copy_text_to_clipboard(text: &str) -> Result<()> {
    let utf16: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_len = utf16.len() * std::mem::size_of::<u16>();

    unsafe {
        OpenClipboard(HWND::default()).context("OpenClipboard failed")?;
        let res = (|| -> Result<()> {
            EmptyClipboard().context("EmptyClipboard failed")?;
            let hmem: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, byte_len).context("GlobalAlloc failed")?;
            let ptr = GlobalLock(hmem) as *mut u16;
            if ptr.is_null() {
                return Err(anyhow::anyhow!("GlobalLock returned null"));
            }
            std::ptr::copy_nonoverlapping(utf16.as_ptr(), ptr, utf16.len());
            let _ = GlobalUnlock(hmem);
            SetClipboardData(CF_UNICODETEXT, HANDLE(hmem.0))
                .context("SetClipboardData failed")?;
            Ok(())
        })();
        let _ = CloseClipboard();
        res
    }
}
