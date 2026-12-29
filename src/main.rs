#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod desktop;
mod server;
mod stream;
mod tray;

use anyhow::{Context, Result};
use std::net::SocketAddr;
use std::sync::Arc;
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

use crate::audio::policy::{
    emergency_restore_default_device, recover_stale_virtual_sink_on_startup,
};
use crate::server::build_router;
use crate::server::network::primary_lan_ip;
use crate::stream::hub::AppState;

struct CliOptions {
    port: u16,
    headless: bool,
    print_token: bool,
}

fn attach_parent_console_if_present() {
    #[cfg(windows)]
    {
        use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
        unsafe {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

fn parse_cli() -> CliOptions {
    let mut opts = CliOptions {
        port: 8080,
        headless: false,
        print_token: false,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--port" | "-p" => {
                if let Some(val) = args.next() {
                    if let Ok(p) = val.parse::<u16>() {
                        opts.port = p;
                    }
                }
            }
            "--headless" => {
                opts.headless = true;
            }
            "--print-token" => {
                opts.print_token = true;
            }
            "--help" | "-h" => {
                println!(
                    "LAN Audio Cast — Native Windows Desktop Multi-Phone Audio Broadcaster\n\
                     Usage: lan-audio-cast [OPTIONS]\n\n\
                     Options:\n\
                       -p, --port <PORT>   HTTP/WebSocket port to bind (default: 8080)\n\
                       --headless          Run without the native desktop window (console mode)\n\
                       --print-token       Print internal desktop API token in headless mode\n\
                       -h, --help          Show this help message"
                );
                std::process::exit(0);
            }
            _ => {}
        }
    }
    opts
}

fn show_startup_error_dialog(title: &str, message: &str) {
    #[cfg(windows)]
    {
        use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
        use windows_core::{HSTRING, PCWSTR};

        let wide_title = HSTRING::from(title);
        let wide_msg = HSTRING::from(message);
        unsafe {
            let _ = MessageBoxW(
                None,
                PCWSTR(wide_msg.as_ptr()),
                PCWSTR(wide_title.as_ptr()),
                MB_ICONERROR | MB_OK,
            );
        }
    }
}

fn main() -> Result<()> {
    attach_parent_console_if_present();

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    // Panic safety net: always restore Windows default playback device if anything panics.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        emergency_restore_default_device();
        default_hook(info);
    }));

    let opts = parse_cli();
    let headless = opts.headless;
    let port = opts.port;

    if let Err(err) = run_app(opts) {
        error!("Startup failed: {err:#}");
        if !headless {
            let is_addr_in_use = err
                .chain()
                .filter_map(|e| e.downcast_ref::<std::io::Error>())
                .any(|io_err| io_err.kind() == std::io::ErrorKind::AddrInUse);
            let msg = if is_addr_in_use {
                format!(
                    "Port {port} is already in use.\n\n\
                     LAN Audio Cast may already be running in your Windows System Tray \
                     (near the clock in the taskbar). Click the tray icon to open the window, \
                     or launch with --port <PORT>."
                )
            } else {
                format!("LAN Audio Cast could not start:\n\n{err:#}")
            };
            show_startup_error_dialog("LAN Audio Cast", &msg);
        }
        return Err(err);
    }
    Ok(())
}

fn run_app(opts: CliOptions) -> Result<()> {
    let state = AppState::new_persistent(opts.port);

    // Ctrl+C handler: stop broadcast & restore Windows speakers cleanly.
    {
        let ctrlc_state = Arc::clone(&state);
        if let Err(err) = ctrlc::set_handler(move || {
            info!("Interrupt received — shutting down and restoring audio output...");
            ctrlc_state.trigger_shutdown();
            emergency_restore_default_device();
        }) {
            warn!("Could not register Ctrl+C handler: {err}");
        }
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("Failed to initialize Tokio runtime")?;

    let bind_addr = SocketAddr::from(([0, 0, 0, 0], opts.port));
    let server_state = Arc::clone(&state);

    let listener = rt.block_on(async {
        tokio::net::TcpListener::bind(bind_addr).await.with_context(|| {
            format!(
                "Failed to bind {bind_addr} — is another instance already using port {}?",
                opts.port
            )
        })
    })?;

    // Now that we own the host port (no live tray instance running), recover any crashed virtual-sink switch.
    recover_stale_virtual_sink_on_startup();

    let lan_ip = primary_lan_ip();
    let listener_url = format!("http://{}:{}", lan_ip, opts.port);

    info!("========================================================");
    info!(" LAN Audio Cast Desktop is running!");
    info!(" Phone Listener URL : {listener_url}");
    if opts.headless && opts.print_token {
        println!("DESKTOP_TOKEN={}", state.desktop_token);
    }
    info!("========================================================");

    let udp_socket = rt.block_on(crate::server::udp_audio::bind_udp_audio_socket(&state));

    let discovery_state = Arc::clone(&state);
    let _discovery_handle = rt.spawn(async move {
        let _ = crate::server::discovery::spawn_discovery_service(discovery_state).await;
    });

    let udp_audio_state = Arc::clone(&state);
    let _udp_audio_handle = rt.spawn(async move {
        let _ = crate::server::udp_audio::spawn_udp_audio_service(udp_audio_state, udp_socket).await;
    });

    let mut shutdown_rx = state.subscribe_shutdown();
    let server_handle = rt.spawn(async move {
        let router = build_router(server_state);
        let serve = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            loop {
                if *shutdown_rx.borrow_and_update() {
                    break;
                }
                if shutdown_rx.changed().await.is_err() {
                    break;
                }
            }
        });

        if let Err(err) = serve.await {
            error!("HTTP server error: {err:#}");
        }
    });

    if opts.headless {
        state.set_window_visible(true);
        let mut wait_shutdown = state.subscribe_shutdown();
        rt.block_on(async move {
            while !*wait_shutdown.borrow_and_update() {
                if wait_shutdown.changed().await.is_err() {
                    break;
                }
            }
        });
    } else if let Err(err) = desktop::run_desktop_app(Arc::clone(&state), rt.handle().clone()) {
        error!("Native desktop window error: {err:#}");
    }

    // Final guaranteed cleanup
    state.trigger_shutdown();
    emergency_restore_default_device();
    rt.block_on(async {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), server_handle).await;
    });
    info!("LAN Audio Cast exited cleanly");
    Ok(())
}
