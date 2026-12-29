use anyhow::{Context, Result};
use tray_icon::menu::{Menu, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon as TrayIconImage, TrayIcon, TrayIconBuilder};
use windows::Win32::Foundation::{HANDLE, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};

const CF_UNICODETEXT: u32 = 13;
pub const ICON_SIZE: u32 = 32;

pub struct TrayBundle {
    pub tray: TrayIcon,
    pub item_show: MenuItem,
    pub item_toggle: MenuItem,
    pub item_copy: MenuItem,
    pub item_quit: MenuItem,
    pub icon_idle: TrayIconImage,
    pub icon_live: TrayIconImage,
}

impl TrayBundle {
    pub fn show_id(&self) -> &MenuId {
        self.item_show.id()
    }

    pub fn toggle_id(&self) -> &MenuId {
        self.item_toggle.id()
    }

    pub fn copy_id(&self) -> &MenuId {
        self.item_copy.id()
    }

    pub fn quit_id(&self) -> &MenuId {
        self.item_quit.id()
    }

    pub fn sync_status(
        &self,
        live: bool,
        silent_mode: bool,
        has_virtual_sink: bool,
        client_count: usize,
        window_visible: bool,
    ) {
        let _ = self.tray.set_icon(Some(if live {
            self.icon_live.clone()
        } else {
            self.icon_idle.clone()
        }));

        let tooltip = if live {
            format!(
                "LAN Audio Cast — LIVE ({} {})",
                client_count,
                if client_count == 1 { "phone" } else { "phones" }
            )
        } else {
            "LAN Audio Cast — Idle".to_string()
        };
        let _ = self.tray.set_tooltip(Some(tooltip));

        self.item_show.set_text(if window_visible {
            "Focus LAN Audio Cast"
        } else {
            "Show LAN Audio Cast"
        });
        self.item_toggle.set_text(if live {
            if silent_mode {
                "Stop Broadcast (Restore Speakers)"
            } else {
                "Stop Broadcast"
            }
        } else if has_virtual_sink {
            "Start Broadcast (Silent Mode)"
        } else {
            "Start Broadcast"
        });
    }
}

pub fn create_tray(has_virtual_sink: bool) -> Result<TrayBundle> {
    let menu = Menu::new();
    let item_show = MenuItem::new("Focus LAN Audio Cast", true, None);
    let initial_toggle_label = if has_virtual_sink {
        "Start Broadcast (Silent Mode)"
    } else {
        "Start Broadcast"
    };
    let item_toggle = MenuItem::new(initial_toggle_label, true, None);
    let item_copy = MenuItem::new("Copy Phone Listener URL", true, None);
    let item_quit = MenuItem::new("Quit LAN Audio Cast", true, None);

    menu.append(&item_show)?;
    menu.append(&item_toggle)?;
    menu.append(&item_copy)?;
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&item_quit)?;

    let icon_idle = TrayIconImage::from_rgba(build_icon_rgba(false), ICON_SIZE, ICON_SIZE)
        .context("Tray idle icon failed")?;
    let icon_live = TrayIconImage::from_rgba(build_icon_rgba(true), ICON_SIZE, ICON_SIZE)
        .context("Tray live icon failed")?;

    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("LAN Audio Cast — Idle")
        .with_icon(icon_idle.clone())
        .build()
        .context("Failed to create Windows System Tray icon")?;

    Ok(TrayBundle {
        tray,
        item_show,
        item_toggle,
        item_copy,
        item_quit,
        icon_idle,
        icon_live,
    })
}

/// Procedurally draws a crisp 32x32 circular broadcast icon (cobalt blue when idle, emerald when live).
pub fn build_icon_rgba(live: bool) -> Vec<u8> {
    const SIZE: usize = ICON_SIZE as usize;
    let mut rgba = vec![0u8; SIZE * SIZE * 4];
    let bg = if live {
        [34u8, 197, 94, 255]
    } else {
        [37u8, 99, 235, 255]
    };
    let ring = if live {
        [134u8, 239, 172, 255]
    } else {
        [56u8, 189, 248, 255]
    };
    let fg = [255u8, 255, 255, 255];

    let center = 15.5f32;
    for y in 0..SIZE {
        for x in 0..SIZE {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let dist = (dx * dx + dy * dy).sqrt();
            let idx = (y * SIZE + x) * 4;

            if dist <= 14.8 {
                let in_bar = ((9..=11).contains(&x) && (13..=19).contains(&y))
                    || ((14..=17).contains(&x) && (8..=23).contains(&y))
                    || ((20..=22).contains(&x) && (11..=21).contains(&y));

                let px = if in_bar {
                    fg
                } else if dist >= 13.0 {
                    ring
                } else {
                    bg
                };
                rgba[idx..idx + 4].copy_from_slice(&px);
            }
        }
    }
    rgba
}

pub fn copy_text_to_clipboard(text: &str) -> Result<()> {
    let utf16: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_len = utf16.len() * std::mem::size_of::<u16>();

    unsafe {
        OpenClipboard(HWND::default()).context("OpenClipboard failed")?;
        let res = (|| -> Result<()> {
            EmptyClipboard().context("EmptyClipboard failed")?;
            let hmem: HGLOBAL =
                GlobalAlloc(GMEM_MOVEABLE, byte_len).context("GlobalAlloc failed")?;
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
